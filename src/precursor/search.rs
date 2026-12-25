//! The bounded best-first frontier search behind [`search_precursor_sets`].

use super::{AcceptedPrecursorSet, PrecursorCandidate, PrecursorId, PrecursorSearchOutcome};
use crate::balance;
use crate::composition::{Composition, Element};
use crate::error::Result;
use crate::reaction::{BalancedReaction, ReactionSpecies};
use crate::rejection::{RejectedCandidate, RejectionCode};
use crate::target::PlanningConstraints;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

/// Wraps `f64` for use inside [`TieBreakKey`], ordered via `f64::total_cmp`
/// (never `partial_cmp`) so the frontier's ordering stays total and
/// panic-free even if a diagnostic-only fused-rank value were ever
/// non-finite -- mirrors `ThermodynamicStabilityGenerator`'s own
/// `total_cmp` convention (`src/candidate_generator.rs`). Diagnostic-only
/// (Phase 30.5): only ever constructed by [`TieBreakMode::FusionPrioritySum`].
///
/// `PartialEq` is defined as `cmp() == Equal`, not derived from `f64`'s own
/// `==` -- a derived `PartialEq` would disagree with `total_cmp` on `-0.0`
/// vs `0.0` (equal under `==`, distinct under `total_cmp`) and on NaN
/// (never equal under `==`, self-equal and totally ordered under
/// `total_cmp`), violating `Eq`/`Ord`'s contract that `Ord`-equal values
/// must be `PartialEq`-equal and vice versa. Defining `eq` in terms of
/// `cmp` makes the two impossible to drift apart again.
#[derive(Debug, Clone, Copy)]
pub(super) struct TotalF64(pub(super) f64);
impl PartialEq for TotalF64 {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for TotalF64 {}
impl PartialOrd for TotalF64 {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for TotalF64 {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

/// The frontier's final tie-break value for one [`SearchState`], computed
/// once at construction (`try_extend_state`) under whichever
/// [`TieBreakMode`] the search was called with. Every variant follows the
/// same convention: **a smaller `TieBreakKey` value pops first** (matches
/// `elements_missing`/`depth`'s own "fewer/shallower pops first"
/// convention above it) -- `MarginalCoverage` bakes its own "more
/// coverage pops first" intent into `Reverse` so the outer comparison in
/// `SearchState::cmp` never needs a variant-specific direction check.
/// `search_precursor_sets` (production, unconditionally compiled) only
/// ever constructs `IndexOrder` -- the other two variants exist solely
/// for Phase 30.5's diagnostic harness to A/B test against the exact same
/// frontier mechanism, never reachable from `search_precursor_sets`
/// itself.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum TieBreakKey {
    /// Production's own real tie-break: a lexicographically smaller
    /// `chosen` index-vector pops first. Byte-identical to the pre-Phase-
    /// 30.5 behavior (previously compared directly on `SearchState.chosen`
    /// inside `Ord for SearchState`, not via this key at all).
    IndexOrder(Vec<usize>),
    /// Diagnostic-only (Phase 30.5, tie-break T3): smaller summed fused
    /// rank (rank 0 = a generator's own top pick) pops first -- rewards
    /// combinations more consensus-supported across generators.
    FusionPrioritySum(TotalF64),
    /// Diagnostic-only (Phase 30.5, tie-break T4): `Reverse` so that a
    /// *larger* raw marginal-coverage value (how many new target elements
    /// the most-recently-added candidate alone covered) pops first.
    MarginalCoverage(std::cmp::Reverse<usize>),
}

/// Diagnostic-only (Phase 30.5): selects which [`TieBreakKey`] `try_extend_state`
/// computes for a new state. Always compiled (unconditionally, not
/// feature-gated) because production's own `search_precursor_sets` must
/// be able to select `IndexOrder` regardless of which Cargo features are
/// enabled -- only the *other* two variants, and the public
/// [`TieBreakPolicy`] callers use to select them, are feature-gated.
/// `#[allow(dead_code)]`: without `search_diagnostics`, nothing ever
/// constructs `FusionPrioritySum`/`MarginalCoverage` -- expected, not a
/// real dead branch left behind by mistake.
#[allow(dead_code)]
pub(super) enum TieBreakMode<'a> {
    IndexOrder,
    FusionPrioritySum(&'a BTreeMap<PrecursorId, f64>),
    MarginalCoverage,
}

/// One partial precursor selection under construction, explored by
/// `search_precursor_sets`'s guided best-first frontier (Phase 29).
/// `chosen` holds ascending indices into the search's own `candidates`
/// slice -- ascending order is this state's own canonical identity
/// (exactly one path builds a given `chosen`), so unlike a general graph
/// search, no separate visited-state set is needed to avoid revisiting
/// the same subset twice.
#[derive(Debug, Clone)]
pub(super) struct SearchState {
    pub(super) chosen: Vec<usize>,
    /// Union of the chosen candidates' elements, as an [`ElementMasks`] mask.
    pub(super) elements: u128,
    /// Target elements not covered yet, as an [`ElementMasks`] mask.
    pub(super) missing: u128,
    pub(super) priority: SearchPriority,
    /// Diagnostic-only field (Phase 30.5): production's own frontier
    /// behavior is unchanged, since `search_precursor_sets` only ever
    /// constructs `TieBreakKey::IndexOrder(chosen.clone())` here, which
    /// `SearchState::cmp` compares exactly as the pre-Phase-30.5 code
    /// compared `chosen` directly.
    pub(super) tie_break_key: TieBreakKey,
}

/// Ordering signal only -- deliberately not `Score01`/`PlanScoreBreakdown`-
/// shaped, and never compared against `total_ranking_score`: that type
/// needs a `BalancedReaction`, which doesn't exist yet at this point in
/// the search, and (per `score.rs`'s own doc comment) most of its seven
/// dimensions are structurally pinned constants for the current
/// generator anyway, carrying no ordering information here. Every field
/// is derived purely from element coverage of the partial combination
/// itself -- never literature frequency or availability (Phase 30's
/// `FrequencyPriorGenerator`'s concern, deliberately out of scope here).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SearchPriority {
    /// Target elements this state's chosen candidates don't cover yet.
    /// Primary signal: 0 means the combination is complete and ready for
    /// a stoichiometric-balance attempt.
    pub(super) elements_missing: usize,
    /// Candidates chosen so far. Secondary tie-break: among states
    /// tied on `elements_missing`, prefer the smaller one -- more
    /// runway left before `max_precursors_per_plan`, and a simpler
    /// combination if it does turn out to balance.
    pub(super) depth: usize,
}

/// `eq` is defined as `cmp() == Equal`, not as a `chosen`-only comparison
/// -- a `chosen`-only `PartialEq` would disagree with `Ord` (which also
/// compares `priority` and `tie_break_key`) whenever two states share a
/// `chosen` vector but differ in those other fields, violating `Eq`/`Ord`'s
/// contract. `chosen`-only identity is not needed anywhere outside this
/// impl (confirmed: `SearchState` is used only inside `BinaryHeap`, which
/// needs `Ord`; no call site compares two states for `chosen`-equality
/// directly) -- defining `eq` from `cmp` keeps the two impossible to drift
/// apart, rather than introducing a second identity notion no caller uses.
impl PartialEq for SearchState {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for SearchState {}

impl Ord for SearchState {
    fn cmp(&self, other: &Self) -> Ordering {
        // BinaryHeap is a max-heap, so "greater" must mean "explore
        // first": fewer missing elements, then fewer chosen candidates,
        // then a smaller `tie_break_key` as a final, always-decisive,
        // deterministic tie-break (production always uses `IndexOrder`,
        // an exact byte-identical stand-in for the pre-Phase-30.5 direct
        // `chosen` comparison -- see `TieBreakKey`'s own doc comment).
        other
            .priority
            .elements_missing
            .cmp(&self.priority.elements_missing)
            .then_with(|| other.priority.depth.cmp(&self.priority.depth))
            .then_with(|| other.tie_break_key.cmp(&self.tie_break_key))
    }
}
impl PartialOrd for SearchState {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Element sets as bit masks over every element one search can meet, so the
/// per-child set checks don't allocate. Bits follow `Element`'s own ordering
/// (at most 118 distinct elements exist, so `u128` always fits).
pub(super) struct ElementMasks {
    pub(super) table: Vec<Element>,
    pub(super) per_candidate: Vec<u128>,
    pub(super) target: u128,
    pub(super) byproduct: u128,
    pub(super) forbidden: u128,
}

impl ElementMasks {
    fn new(
        candidates: &[PrecursorCandidate],
        target: &Composition,
        byproducts: &[Composition],
        forbidden: &BTreeSet<Element>,
    ) -> Self {
        let table: BTreeSet<Element> = candidates
            .iter()
            .map(|c| &c.composition)
            .chain(std::iter::once(target))
            .chain(byproducts)
            .flat_map(Composition::elements)
            .collect();
        let table: Vec<Element> = table.into_iter().collect();
        let mask = |elements: &mut dyn Iterator<Item = Element>| -> u128 {
            elements
                .filter_map(|e| table.binary_search(&e).ok())
                .fold(0, |m, bit| m | (1 << bit))
        };
        let per_candidate = candidates
            .iter()
            .map(|c| mask(&mut c.composition.elements()))
            .collect();
        let target = mask(&mut target.elements());
        let byproduct = mask(&mut byproducts.iter().flat_map(Composition::elements));
        let forbidden = mask(&mut forbidden.iter().copied());
        Self {
            table,
            per_candidate,
            target,
            byproduct,
            forbidden,
        }
    }

    /// The elements in `mask`, in `Element` order.
    fn elements(&self, mask: u128) -> Vec<Element> {
        self.table
            .iter()
            .enumerate()
            .filter(|&(bit, _)| mask & (1 << bit) != 0)
            .map(|(_, &e)| e)
            .collect()
    }
}

/// What every [`try_extend_state`] call of one search shares.
#[derive(Clone, Copy)]
pub(super) struct SearchInputs<'a> {
    pub(super) candidates: &'a [PrecursorCandidate],
    pub(super) masks: &'a ElementMasks,
    pub(super) tie_break_mode: &'a TieBreakMode<'a>,
}

/// Builds the child state formed by adding candidate index `next` to
/// `parent` (`None` for a root state), or `None` if this specific addition is a monotonic
/// dead end (introduces a forbidden element, or an element neither the
/// target nor any curated byproduct can account for). Either violation
/// can never be undone by a later addition, so the whole subtree rooted
/// at this child is safe to prune here, without visiting any of its
/// descendants individually -- this is the real mechanism behind Phase
/// 29's efficiency gain over the previous exhaustive generator: a
/// pruned subtree never consumes a `SearchBudget::max_precursor_sets`
/// "combination considered" slot, so the same nominal budget lands on a
/// higher fraction of combinations that actually have a chance. Pushes
/// exactly one `RejectedCandidate` documenting the prune when it occurs.
pub(super) fn try_extend_state(
    inputs: &SearchInputs<'_>,
    parent: Option<&SearchState>,
    next: usize,
    rejected: &mut Vec<RejectedCandidate>,
) -> Option<SearchState> {
    let SearchInputs {
        candidates,
        masks,
        tie_break_mode,
    } = *inputs;
    let parent_chosen = parent.map_or(&[][..], |p| p.chosen.as_slice());
    let parent_elements = parent.map_or(0, |p| p.elements);
    let parent_missing_len = parent.map_or(masks.target, |p| p.missing).count_ones() as usize;

    let mut chosen = Vec::with_capacity(parent_chosen.len() + 1);
    chosen.extend_from_slice(parent_chosen);
    chosen.push(next);

    let elements = parent_elements | masks.per_candidate[next];

    let forbidden = elements & masks.forbidden;
    if forbidden != 0 {
        let bad = masks.table[forbidden.trailing_zeros() as usize];
        rejected.push(RejectedCandidate {
            precursors: chosen.iter().map(|&i| candidates[i].id.clone()).collect(),
            reason_codes: vec![RejectionCode::ForbiddenElementPresent],
            explanation: format!(
                "precursor set contains forbidden element {bad} -- every larger \
                combination built on this one is pruned for the same reason"
            ),
        });
        return None;
    }

    let unremovable = elements & !masks.target & !masks.byproduct;
    if unremovable != 0 {
        rejected.push(RejectedCandidate {
            precursors: chosen.iter().map(|&i| candidates[i].id.clone()).collect(),
            reason_codes: vec![RejectionCode::UnsupportedByproductRequired],
            explanation: format!(
                "precursor set introduces element(s) with no curated byproduct to remove \
                them: {} -- every larger combination built on this one is pruned for the \
                same reason",
                join_symbols(&masks.elements(unremovable))
            ),
        });
        return None;
    }

    let missing = masks.target & !elements;
    let priority = SearchPriority {
        elements_missing: missing.count_ones() as usize,
        depth: chosen.len(),
    };
    let tie_break_key = match tie_break_mode {
        TieBreakMode::IndexOrder => TieBreakKey::IndexOrder(chosen.clone()),
        TieBreakMode::FusionPrioritySum(ranks) => {
            let sum: f64 = chosen
                .iter()
                .map(|&i| ranks.get(&candidates[i].id).copied().unwrap_or(f64::MAX))
                .sum();
            TieBreakKey::FusionPrioritySum(TotalF64(sum))
        }
        TieBreakMode::MarginalCoverage => {
            // How many target elements did *only* the just-added `next`
            // candidate newly cover, relative to the parent state --
            // derivable from the two `missing` set sizes alone, no new
            // per-state data needed.
            let marginal = parent_missing_len.saturating_sub(missing.count_ones() as usize);
            TieBreakKey::MarginalCoverage(std::cmp::Reverse(marginal))
        }
    };
    Some(SearchState {
        chosen,
        elements,
        missing,
        priority,
        tie_break_key,
    })
}

pub(super) fn gcd_u64(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd_u64(b, a % b) }
}

/// Order-invariant, composition-based, coefficient-scale-invariant
/// identity for a solved [`BalancedReaction`] -- used only by
/// `evaluate_complete_state`'s dedup, never a public type. Deliberately
/// *not* a replacement for `BalancedReaction`'s own derived `PartialEq`
/// (Phase 30.6, `src/reaction.rs`), which stays reactant/product
/// *vector-order*-sensitive: that type is public, and this crate makes
/// no promise about how any other caller might rely on its `==` today.
///
/// Two `BalancedReaction`s canonicalize to the same key exactly when
/// they represent the same chemical equation:
/// - reactant side and product side are kept in **separate** sets, never
///   merged -- a reaction is never equal to itself with reactants and
///   products swapped.
/// - keyed on [`Composition`] (not `PrecursorId`), so two candidates
///   sharing a composition under different ids (e.g. a corpus's
///   "Fe2O3" / "α-Fe2O3" polymorph-label duplicate, Phase 30.5) resolve
///   to the same reactant slot.
/// - coefficients are reduced by their own GCD across both sides
///   together, independent of whatever scale `balance()` happened to
///   return them at -- computed here explicitly, not assumed from
///   `scale_to_integers`'s own (already-GCD-reduced) output, so this
///   type's own invariant doesn't silently depend on an upstream detail.
///
/// `Composition` has no `Hash` impl (only `Ord`/`Eq`, `src/composition.rs`),
/// so this uses `BTreeSet`, matching the crate's existing convention for
/// avoiding a `Hash` requirement on `BalancedReaction` (see this
/// function's own history: it previously used a linear `Vec` scan for
/// exactly this reason).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CanonicalReactionKey {
    reactants: BTreeSet<(Composition, u64)>,
    products: BTreeSet<(Composition, u64)>,
}

impl CanonicalReactionKey {
    pub(super) fn from_reaction(reaction: &BalancedReaction) -> Self {
        let g = reaction
            .reactants()
            .iter()
            .chain(reaction.products().iter())
            .map(ReactionSpecies::coefficient)
            .fold(0u64, gcd_u64)
            .max(1);
        let side = |species: &[ReactionSpecies]| -> BTreeSet<(Composition, u64)> {
            species
                .iter()
                .map(|s| (s.composition.clone(), s.coefficient() / g))
                .collect()
        };
        Self {
            reactants: side(reaction.reactants()),
            products: side(reaction.products()),
        }
    }
}

/// The straightforward form of `balance::balance_with_byproducts`: one
/// `balance::balance` call per byproduct subset.
pub(super) fn balance_each_subset(
    reactants: &[Composition],
    target: &Composition,
    byproducts: &[Composition],
    byproduct_subsets: &[Vec<usize>],
) -> Result<(Vec<BalancedReaction>, usize)> {
    for (index, subset) in byproduct_subsets.iter().enumerate() {
        let mut products = vec![target.clone()];
        products.extend(subset.iter().map(|&i| byproducts[i].clone()));
        let results = balance::balance(reactants, &products)?;
        // `balance()` only guarantees positive coefficients among the
        // species it *keeps* -- it silently drops any species (on either
        // side) whose solved coefficient is zero, including `target`
        // itself if the system admits a smaller independent
        // sub-solution not involving it at all (e.g. a candidate whose
        // composition exactly equals one of `subset`'s byproducts can
        // balance trivially against itself: `O2 -> O2`, with every other
        // species -- target included -- solved to zero and dropped).
        // Such a reaction is a real, self-consistent balance, just not
        // one that produces the target, so it must not be accepted here.
        let genuine: Vec<BalancedReaction> = results
            .into_iter()
            .filter(|reaction| reaction.products().iter().any(|s| &s.composition == target))
            .collect();
        if !genuine.is_empty() {
            return Ok((genuine, index + 1));
        }
    }
    Ok((Vec::new(), byproduct_subsets.len()))
}

/// Accepted precursor sets, deduplicated by canonical reaction.
#[derive(Default)]
pub(super) struct AcceptedSets {
    pub(super) sets: Vec<AcceptedPrecursorSet>,
    /// `CanonicalReactionKey` of each `sets` entry, same order.
    pub(super) keys: Vec<CanonicalReactionKey>,
}

impl AcceptedSets {
    fn record(
        &mut self,
        candidate_set: AcceptedPrecursorSet,
        rejected: &mut Vec<RejectedCandidate>,
    ) {
        // A larger combination can balance with one of its precursors'
        // coefficient solved to zero (`balance()` then drops it), which
        // collapses to the exact same reaction a smaller combination
        // already produced -- e.g. {BaCO3, BaO, TiO2} with BaCO3 zeroed
        // out equals {BaO, TiO2} outright. Two catalog entries sharing a
        // composition under different ids can also collapse to the same
        // reaction via two different combinations. Either way this is
        // one real route, not two: recording it twice would let it
        // silently double up in `Planner`'s ranked output and consume
        // two slots of `max_plans_returned` for what is really one plan.
        //
        // Dedup keys on `reaction`'s *canonical* identity (Phase 30.6,
        // `CanonicalReactionKey`) -- order-invariant, composition-based,
        // coefficient-scale-invariant -- not `BalancedReaction`'s own
        // derived, reactant/product-*vector-order*-sensitive `PartialEq`.
        // `balance()` builds a reaction's `reactants()`/`products()`
        // vectors by zipping positionally against its own input order,
        // which itself tracks `chosen`'s ascending indices into whichever
        // candidate array the search was given -- so the exact same
        // chemistry, discovered via two different combinations (a larger
        // combination's extra precursor solving to a zero coefficient
        // and collapsing to a smaller one already found; or two catalog
        // entries sharing a composition under different ids), could
        // previously fail to dedup if the two solves happened to order
        // their reactants differently (Phase 30.5's own investigation
        // found and reproduced this: 2 accepted entries for 1 real
        // chemistry, depending purely on candidate array order -- see
        // `duplicate_composition_candidates_keep_canonical_chemistry_order_invariant`).
        // Keeps whichever colliding `precursors` id list sorts
        // lexicographically smallest, not whichever arrived first --
        // this makes the result independent of evaluation order, which
        // matters now that the frontier visits combinations in priority
        // order rather than always dictionary order (Phase 29). A linear
        // scan is O(n) per check (O(n^2) overall) -- accepted counts
        // stay small at this crate's catalog/budget scale, so this is
        // simpler than adding Hash/Ord to `BalancedReaction` itself just
        // to use a set.
        let candidate_key = CanonicalReactionKey::from_reaction(&candidate_set.reaction);
        if let Some(existing_index) = self.keys.iter().position(|k| *k == candidate_key) {
            if candidate_set.precursors < self.sets[existing_index].precursors {
                let superseded = std::mem::replace(&mut self.sets[existing_index], candidate_set);
                rejected.push(RejectedCandidate {
                    precursors: superseded.precursors,
                    reason_codes: vec![RejectionCode::DuplicatePlan],
                    explanation: "this precursor set and balanced reaction were already \
                        found via a different combination of candidates; a \
                        lexicographically-smaller equivalent precursor set was found \
                        and is kept instead, so the result does not depend on which \
                        combination was evaluated first"
                        .to_string(),
                });
            } else {
                rejected.push(RejectedCandidate {
                    precursors: candidate_set.precursors,
                    reason_codes: vec![RejectionCode::DuplicatePlan],
                    explanation: "this precursor set and balanced reaction were already \
                        found via a different combination of candidates (a larger \
                        combination's extra precursor solved to a zero coefficient, \
                        collapsing to the same effective reactants, or a different \
                        catalog entry shares this composition)"
                        .to_string(),
                });
            }
            return;
        }
        self.sets.push(candidate_set);
        self.keys.push(candidate_key);
    }
}

/// What one search balances every complete state against.
pub(super) struct BalanceGoal<'a> {
    pub(super) target: &'a Composition,
    pub(super) byproducts: &'a [Composition],
    pub(super) byproduct_subsets: &'a [Vec<usize>],
}

/// Attempts a stoichiometric balance for a state whose chosen candidates
/// already cover every target element, recording an accept or a
/// `NoStoichiometricBalance`/`DuplicatePlan` rejection. Unchanged
/// balance-then-dedup logic from the previous exhaustive search, just
/// invoked once per complete frontier state instead of once per
/// eagerly-generated combination. Returns the number of `balance::balance`
/// calls made, so the caller can report it alongside budget-exhaustion
/// diagnostics (this function makes gugen's own only repeated expensive
/// operation inside `search_precursor_sets` -- candidates themselves
/// arrive pre-materialized, so this search makes no provider calls of
/// its own to budget separately).
pub(super) fn evaluate_complete_state(
    chosen: &[usize],
    candidates: &[PrecursorCandidate],
    goal: &BalanceGoal<'_>,
    accepted: &mut AcceptedSets,
    rejected: &mut Vec<RejectedCandidate>,
) -> Result<usize> {
    let BalanceGoal {
        target,
        byproducts,
        byproduct_subsets,
    } = *goal;
    let chosen_candidates: Vec<&PrecursorCandidate> =
        chosen.iter().map(|&i| &candidates[i]).collect();
    let ids: Vec<PrecursorId> = chosen_candidates.iter().map(|c| c.id.clone()).collect();
    let reactant_compositions: Vec<Composition> = chosen_candidates
        .iter()
        .map(|c| c.composition.clone())
        .collect();

    let (found, balance_calls) = match balance::balance_with_byproducts(
        &reactant_compositions,
        target,
        byproducts,
        byproduct_subsets,
    ) {
        Ok(result) => result,
        // Arithmetic overflow on the full matrix: retry one subset at a time,
        // where unused byproduct columns cannot overflow.
        Err(_) => balance_each_subset(
            &reactant_compositions,
            target,
            byproducts,
            byproduct_subsets,
        )?,
    };

    if found.is_empty() {
        rejected.push(RejectedCandidate {
            precursors: ids,
            reason_codes: vec![RejectionCode::NoStoichiometricBalance],
            explanation: "no integer balance exists for this precursor set against the target, \
                with or without curated byproducts"
                .to_string(),
        });
        return Ok(balance_calls);
    }

    for reaction in found {
        // `balance()` operates on bare `Composition`s and drops any
        // reactant whose solved coefficient is zero, so `reaction`'s
        // reactant list is not guaranteed to be `chosen` unfiltered --
        // re-derive the id list by matching composition rather than
        // assuming index alignment with `ids`.
        let matched_ids: Vec<PrecursorId> = reaction
            .reactants()
            .iter()
            .map(|species| {
                chosen_candidates
                    .iter()
                    .find(|c| c.composition == species.composition)
                    .map(|c| c.id.clone())
                    .expect(
                        "balance() only returns reactant species drawn from \
                        the compositions it was given",
                    )
            })
            .collect();
        let candidate_set = AcceptedPrecursorSet {
            precursors: matched_ids,
            reaction,
        };

        accepted.record(candidate_set, rejected);
    }
    Ok(balance_calls)
}

/// Searches for precursor sets that can plausibly produce `target`,
/// drawn from `candidates` (typically the output of a `PrecursorCatalog`
/// query), respecting `constraints` and `budget`.
///
/// Deterministic guided best-first search (Phase 29, AGENTS.md §9):
/// starting from each single candidate, a frontier of partial
/// combinations (`SearchState`) is explored in order of fewest missing
/// target elements first, popping and expanding one state at a time
/// (`budget.max_precursor_sets` counts states actually popped, i.e.
/// combinations genuinely considered -- see `try_extend_state`'s own
/// doc comment for why a pruned subtree never consumes this budget at
/// all). A state whose chosen candidates already cover every target
/// element attempts a stoichiometric balance immediately (target alone
/// first, then with each curated byproduct subset added -- smallest
/// subset first, never the whole curated set at once; see the
/// regression test on `balance()` documenting why: extra byproduct
/// columns can push a valid answer into a *combination* of null-space
/// basis vectors that `balance()`'s single-basis-vector check won't
/// find) and is still expanded further afterward (a larger superset may
/// balance too, or may collapse to the same route -- see
/// `evaluate_complete_state`'s duplicate handling), up to
/// `budget.max_precursors_per_plan` candidates. With an unlimited
/// budget this visits the exact same combinations, and produces the
/// exact same `accepted` set, as the crate's own brute-force generator
/// (pinned by `search_matches_brute_force_enumeration_under_an_unlimited_budget`)
/// -- only the *order* of exploration, and hence which combinations
/// survive a *limited* budget, differs from the dictionary-order
/// generator this replaced.
///
/// `budget.max_plans_returned` is deliberately **not** applied here: with
/// no ranking in this module, truncating `accepted` here would keep
/// whichever combinations happened to be explored first, not the best
/// ones. Callers that want a bounded final count (`Planner`, Phase 6) rank
/// `accepted` by score first and truncate after, explaining what didn't
/// make the cut.
///
/// `DUPLICATE_PLAN` is reachable, as above. `PRECURSOR_COUNT_EXCEEDED` is
/// now reachable too (unlike before Phase 29): a state that reaches
/// `max_precursors_per_plan` candidates while still missing target
/// element(s) is a genuine dead end -- it cannot grow further and never
/// covered the target, so it is rejected explicitly rather than merely
/// stopping silently. `ATMOSPHERE_CONFLICT`, `HAZARD_POLICY_BLOCKED`,
/// `THERMODYNAMIC_DATA_UNAVAILABLE`, and `USER_CONSTRAINT_VIOLATION`
/// belong to later phases (atmosphere/process modeling, safety, ranking,
/// and richer `PlanningConstraints` respectively) and are not emitted
/// here.
pub fn search_precursor_sets(
    target: &Composition,
    candidates: &[PrecursorCandidate],
    constraints: &PlanningConstraints,
    budget: &crate::config::SearchBudget,
) -> Result<PrecursorSearchOutcome> {
    let core = search_precursor_sets_core(
        target,
        candidates,
        constraints,
        budget,
        &TieBreakMode::IndexOrder,
        None,
    )?;
    Ok(PrecursorSearchOutcome {
        accepted: core.accepted,
        rejected: core.rejected,
    })
}

/// Returned by `search_precursor_sets_core`, the function shared by both
/// `search_precursor_sets` and (feature `search_diagnostics`)
/// `search_precursor_sets_diagnostic`. `accepted`/`rejected` become
/// `search_precursor_sets`'s own `PrecursorSearchOutcome`; every other
/// field is read only by the feature-gated diagnostic wrapper.
/// `#[allow(dead_code)]`: without `search_diagnostics`, those fields are
/// computed (cheaply) but never read -- expected, not a real dead branch.
#[allow(dead_code)]
pub(super) struct CoreOutcome {
    pub(super) accepted: Vec<AcceptedPrecursorSet>,
    pub(super) rejected: Vec<RejectedCandidate>,
    pub(super) considered: usize,
    pub(super) balance_calls: usize,
    pub(super) children_generated: usize,
    pub(super) complete_states_evaluated: usize,
    pub(super) budget_exhausted: bool,
    pub(super) gold_pushed_to_frontier: bool,
    pub(super) gold_pop_index: Option<usize>,
}

/// The real, shared frontier search -- `search_precursor_sets` (always
/// `TieBreakMode::IndexOrder`, `gold_indices: None`, byte-identical to
/// this function's pre-Phase-30.5 body) and
/// `search_precursor_sets_diagnostic` (feature-gated) both call this
/// directly; every pruning rule, budget-accounting rule, and dedup rule
/// is one single code path for both.
#[allow(clippy::too_many_arguments)]
pub(super) fn search_precursor_sets_core(
    target: &Composition,
    candidates: &[PrecursorCandidate],
    constraints: &PlanningConstraints,
    budget: &crate::config::SearchBudget,
    tie_break_mode: &TieBreakMode<'_>,
    gold_indices: Option<&[usize]>,
) -> Result<CoreOutcome> {
    let byproducts = balance::curated_byproducts()?;
    let byproduct_subsets = power_set(&(0..byproducts.len()).collect::<Vec<_>>());
    let masks = ElementMasks::new(
        candidates,
        target,
        &byproducts,
        &constraints.forbidden_elements,
    );

    let goal = BalanceGoal {
        target,
        byproducts: &byproducts,
        byproduct_subsets: &byproduct_subsets,
    };
    let mut accepted = AcceptedSets::default();
    let mut rejected = Vec::new();
    let mut frontier: BinaryHeap<SearchState> = BinaryHeap::new();
    let mut children_generated = 0usize;
    let mut gold_pushed_to_frontier = false;

    let inputs = SearchInputs {
        candidates,
        masks: &masks,
        tie_break_mode,
    };

    for next in 0..candidates.len() {
        if let Some(state) = try_extend_state(&inputs, None, next, &mut rejected) {
            children_generated += 1;
            if gold_indices == Some(state.chosen.as_slice()) {
                gold_pushed_to_frontier = true;
            }
            frontier.push(state);
        }
    }

    let mut considered = 0usize;
    let mut balance_calls = 0usize;
    let mut complete_states_evaluated = 0usize;
    let mut budget_exhausted = false;
    let mut gold_pop_index: Option<usize> = None;

    while let Some(state) = frontier.pop() {
        if considered >= budget.max_precursor_sets {
            budget_exhausted = true;
            break;
        }
        considered += 1;

        if gold_indices == Some(state.chosen.as_slice()) {
            gold_pop_index = Some(considered);
        }

        if state.missing == 0 {
            complete_states_evaluated += 1;
            balance_calls += evaluate_complete_state(
                &state.chosen,
                candidates,
                &goal,
                &mut accepted,
                &mut rejected,
            )?;
        }

        if state.chosen.len() >= budget.max_precursors_per_plan {
            if state.missing != 0 {
                rejected.push(RejectedCandidate {
                    precursors: state
                        .chosen
                        .iter()
                        .map(|&i| candidates[i].id.clone())
                        .collect(),
                    reason_codes: vec![RejectionCode::PrecursorCountExceeded],
                    explanation: format!(
                        "reached the {}-precursor limit (SearchBudget::max_precursors_per_plan) \
                        while still missing target element(s): {}",
                        budget.max_precursors_per_plan,
                        join_symbols(&masks.elements(state.missing))
                    ),
                });
            }
            continue;
        }

        let start = state.chosen.last().map_or(0, |&i| i + 1);
        for next in start..candidates.len() {
            if let Some(child) = try_extend_state(&inputs, Some(&state), next, &mut rejected) {
                children_generated += 1;
                if gold_indices == Some(child.chosen.as_slice()) {
                    gold_pushed_to_frontier = true;
                }
                frontier.push(child);
            }
        }
    }

    if budget_exhausted {
        rejected.push(RejectedCandidate {
            precursors: vec![],
            reason_codes: vec![RejectionCode::SearchBudgetExhausted],
            explanation: format!(
                "stopped after considering {considered} precursor-set combination(s) in \
                priority order ({balance_calls} balance() call(s) attempted); more were \
                possible"
            ),
        });
    }

    Ok(CoreOutcome {
        accepted: accepted.sets,
        rejected,
        considered,
        balance_calls,
        children_generated,
        complete_states_evaluated,
        budget_exhausted,
        gold_pushed_to_frontier,
        gold_pop_index,
    })
}

pub(super) fn join_symbols(elements: &[Element]) -> String {
    elements
        .iter()
        .map(Element::symbol)
        .collect::<Vec<_>>()
        .join(", ")
}

/// All subsets of `items`, ordered smallest-size-first (empty set first),
/// then by ascending index within each size.
pub(super) fn power_set<T: Clone>(items: &[T]) -> Vec<Vec<T>> {
    let mut subsets = Vec::with_capacity(1 << items.len());
    for size in 0..=items.len() {
        for combo in index_combinations(items.len(), size) {
            subsets.push(combo.iter().map(|&i| items[i].clone()).collect());
        }
    }
    subsets
}

/// Every combination of `size` indices from `0..n`, in lexicographic
/// order. Eager (collects into a `Vec`) rather than a lazy iterator --
/// simplest correct approach for the small catalog sizes this crate
/// targets; revisit only if a real catalog makes eager generation
/// measurably expensive.
pub(super) fn index_combinations(n: usize, size: usize) -> Vec<Vec<usize>> {
    fn recurse(
        start: usize,
        n: usize,
        size: usize,
        current: &mut Vec<usize>,
        out: &mut Vec<Vec<usize>>,
    ) {
        if current.len() == size {
            out.push(current.clone());
            return;
        }
        for i in start..n {
            current.push(i);
            recurse(i + 1, n, size, current, out);
            current.pop();
        }
    }
    let mut out = Vec::new();
    recurse(0, n, size, &mut Vec::new(), &mut out);
    out
}
