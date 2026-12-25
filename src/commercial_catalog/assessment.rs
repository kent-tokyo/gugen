//! Public assessment API: `assess_commercial_precursors`/
//! `assess_commercial_plans`. Never mutates `SynthesisPlan` -- see the
//! module root doc comment for the structural invariance argument.

use super::model::{
    CommercialCatalogError, CommercialCombination, CommercialExclusion, CommercialExclusionCode,
    CommercialOfferId, CommercialPlanAssessment, CommercialPlanningConfig,
    CommercialPlanningRequest, CommercialPrecursorCatalog, CommercialPrecursorOffer,
    CommercialRankingPolicy, CommercialWarning, Money, SearchBudgetSummary,
    UnresolvedCommercialField,
};
use super::quantity::{compute_offer_quantity, molar_mass_g_per_mol, unresolved_fields_for};
use super::search::{
    OfferCandidate, build_combination, hard_constraint_violations, offer_rank_order, pareto_search,
    ranked_search_by_policy, search_combinations,
};
use crate::composition::Composition;
use crate::precursor::PrecursorId;
use crate::reaction::BalancedReaction;
use crate::report::{SynthesisPlan, WarningSeverity};
use std::collections::BTreeSet;

fn validate_request(request: &CommercialPlanningRequest) -> Result<(), CommercialCatalogError> {
    if request.target_batch_mass_grams.is_some() && request.target_composition.is_none() {
        return Err(CommercialCatalogError::InconsistentRequest {
            reason: "target_batch_mass_grams was set without target_composition".to_string(),
        });
    }
    Ok(())
}

fn degraded_assessment(
    plan: &SynthesisPlan,
    message: String,
    severity: WarningSeverity,
) -> CommercialPlanAssessment {
    CommercialPlanAssessment {
        plan_id: plan.plan_id.clone(),
        every_precursor_has_a_match: false,
        combinations: Vec::new(),
        unmatched_precursors: Vec::new(),
        rejected_offers: Vec::new(),
        unresolved_commercial_fields: Vec::new(),
        warnings: vec![CommercialWarning { message, severity }],
        search_budget: SearchBudgetSummary {
            combinations_evaluated: 0,
            combinations_omitted: 0,
            is_exhaustive: true,
        },
    }
}

/// Resolves the target's stoichiometric scale factor from
/// `request.target_batch_mass_grams`/`target_composition`, if both are set
/// and the target composition is actually found among this specific plan's
/// reaction products. Falls back to `1.0` (the reaction's own minimal
/// integer scale) otherwise, with a warning explaining why -- this is a
/// per-plan condition, not a request-level error (a batch mass request
/// legitimately doesn't apply to every plan in a heterogeneous batch).
fn resolve_target_scale(
    request: &CommercialPlanningRequest,
    reaction: &BalancedReaction,
    warnings: &mut Vec<CommercialWarning>,
) -> f64 {
    let (Some(target_mass), Some(target_composition)) =
        (request.target_batch_mass_grams, &request.target_composition)
    else {
        return 1.0;
    };
    let Some(target_species) = reaction
        .products()
        .iter()
        .find(|species| &species.composition == target_composition)
    else {
        warnings.push(CommercialWarning {
            message: "target_composition was not found among this plan's reaction products; \
                stoichiometric quantities use the reaction's own minimal integer scale instead \
                of the requested batch mass"
                .to_string(),
            severity: WarningSeverity::Caution,
        });
        return 1.0;
    };
    let target_basis_grams =
        target_species.coefficient() as f64 * molar_mass_g_per_mol(&target_species.composition);
    if target_basis_grams <= 0.0 {
        return 1.0;
    }
    target_mass / target_basis_grams
}

/// The catalog offers surviving hard constraints, one row per precursor.
struct PrecursorMatches<'a> {
    rows: Vec<Vec<OfferCandidate<'a>>>,
    row_meta: Vec<(PrecursorId, Composition, u64, f64)>,
    unmatched_precursors: Vec<(PrecursorId, Composition)>,
    rejected_offers: Vec<CommercialExclusion>,
    any_row_truncated: bool,
}

fn match_offers<'a>(
    plan: &SynthesisPlan,
    reaction: &'a BalancedReaction,
    catalog: &'a CommercialPrecursorCatalog,
    request: &CommercialPlanningRequest,
    config: &CommercialPlanningConfig,
    scale: f64,
    warnings: &mut Vec<CommercialWarning>,
) -> PrecursorMatches<'a> {
    let mut unmatched_precursors = Vec::new();
    let mut rejected_offers = Vec::new();
    let mut any_row_truncated = false;
    let mut rows: Vec<Vec<OfferCandidate>> = Vec::new();
    let mut row_meta: Vec<(PrecursorId, Composition, u64, f64)> = Vec::new();

    for (selection, species) in plan.precursors.iter().zip(reaction.reactants()) {
        let theoretical_pure_mass_required_grams =
            scale * species.coefficient() as f64 * molar_mass_g_per_mol(&species.composition);
        row_meta.push((
            selection.precursor.clone(),
            species.composition.clone(),
            species.coefficient(),
            theoretical_pure_mass_required_grams,
        ));

        let raw_candidates: Vec<&CommercialPrecursorOffer> =
            catalog.offers_matching(&species.composition).collect();
        if raw_candidates.is_empty() {
            unmatched_precursors.push((selection.precursor.clone(), species.composition.clone()));
            rows.push(Vec::new());
            continue;
        }

        let mut survivors: Vec<OfferCandidate> = Vec::new();
        for offer in raw_candidates {
            let quantity = compute_offer_quantity(offer, theoretical_pure_mass_required_grams);
            let mut codes = hard_constraint_violations(offer, request);
            if quantity.cost_overflowed {
                codes.push(CommercialExclusionCode::CostOverflow);
            }
            if codes.is_empty() {
                survivors.push(OfferCandidate {
                    offer,
                    unresolved_fields: unresolved_fields_for(offer),
                    quantity,
                });
            } else {
                rejected_offers.push(CommercialExclusion {
                    precursor: selection.precursor.clone(),
                    offer_id: Some(offer.offer_id.clone()),
                    reason_codes: codes,
                    explanation: format!(
                        "offer {} excluded from precursor {}",
                        offer.offer_id, selection.precursor
                    ),
                });
            }
        }

        survivors.sort_by(offer_rank_order);

        if survivors.len() > config.max_offers_per_precursor {
            any_row_truncated = true;
            for dropped in survivors.split_off(config.max_offers_per_precursor) {
                rejected_offers.push(CommercialExclusion {
                    precursor: selection.precursor.clone(),
                    offer_id: Some(dropped.offer.offer_id.clone()),
                    reason_codes: vec![CommercialExclusionCode::OfferCountCapExceeded],
                    explanation: format!(
                        "more than max_offers_per_precursor ({}) offers matched this precursor; \
                         lower-ranked offers were dropped",
                        config.max_offers_per_precursor
                    ),
                });
            }
            warnings.push(CommercialWarning {
                message: format!(
                    "precursor {} had more matching offers than max_offers_per_precursor; \
                     the result set is not exhaustive for this precursor",
                    selection.precursor
                ),
                severity: WarningSeverity::Info,
            });
        }

        if survivors.is_empty() {
            unmatched_precursors.push((selection.precursor.clone(), species.composition.clone()));
        }
        rows.push(survivors);
    }

    PrecursorMatches {
        rows,
        row_meta,
        unmatched_precursors,
        rejected_offers,
        any_row_truncated,
    }
}

/// Returns the chosen index vectors, how many combinations were evaluated,
/// and the size of the whole combination space.
fn search_by_policy(
    rows: &[Vec<OfferCandidate<'_>>],
    config: &CommercialPlanningConfig,
    max_total_cost: Option<Money>,
    policy: CommercialRankingPolicy,
    pareto_excluded_for_missing_data: &mut usize,
) -> (Vec<Vec<usize>>, usize, u64) {
    match policy {
        // `MinimumUnresolvedData` is `Balanced`'s ordering by
        // construction (see the enum variant's own doc comment) --
        // both reuse `search_combinations` unmodified.
        CommercialRankingPolicy::Balanced | CommercialRankingPolicy::MinimumUnresolvedData => {
            search_combinations(rows, config, max_total_cost)
        }
        CommercialRankingPolicy::CostFirst
        | CommercialRankingPolicy::LeadTimeFirst
        | CommercialRankingPolicy::PurityFirst => {
            ranked_search_by_policy(rows, config, max_total_cost, policy)
        }
        CommercialRankingPolicy::Pareto => {
            let (indices, evaluated, total_space, excluded) =
                pareto_search(rows, config, max_total_cost);
            *pareto_excluded_for_missing_data = excluded;
            (indices, evaluated, total_space)
        }
    }
}

fn unresolved_fields_in(combinations: &[CommercialCombination]) -> Vec<UnresolvedCommercialField> {
    let mut unresolved_commercial_fields: Vec<UnresolvedCommercialField> = Vec::new();
    let mut unresolved_seen: BTreeSet<(PrecursorId, CommercialOfferId, &'static str)> =
        BTreeSet::new();
    for combination in combinations {
        for selection in &combination.selections {
            for &field in &selection.unresolved_fields {
                let key = (
                    selection.precursor.clone(),
                    selection.offer_id.clone(),
                    field,
                );
                if unresolved_seen.insert(key) {
                    unresolved_commercial_fields.push(UnresolvedCommercialField {
                        precursor: selection.precursor.clone(),
                        offer_id: selection.offer_id.clone(),
                        field,
                    });
                }
            }
        }
    }
    unresolved_commercial_fields
}

fn warn_about_cost_ceiling(
    request: &CommercialPlanningRequest,
    every_precursor_has_a_match: bool,
    evaluated: usize,
    combinations: &[CommercialCombination],
    warnings: &mut Vec<CommercialWarning>,
) {
    if request.max_total_cost.is_some()
        && every_precursor_has_a_match
        && evaluated > 0
        && combinations.is_empty()
    {
        // `evaluated > 0` rules out a zero-precursor plan (nothing was ever
        // searched, so there's nothing to blame on the ceiling). Phrased
        // over "the evaluated search space", not the whole combination
        // space -- the heuristic tier can exhaust its budget without
        // examining every combination, so claiming "all combinations
        // exceeded the ceiling" would overclaim on that path (the
        // is_exhaustive warning already flags that the search was
        // incomplete; this warning must not contradict it).
        warnings.push(CommercialWarning {
            message: "no combination in the evaluated search space satisfied max_total_cost"
                .to_string(),
            severity: WarningSeverity::Caution,
        });
    } else if let Some(max_total_cost) = request.max_total_cost
        && combinations.iter().any(|c| {
            c.total_cost
                .is_none_or(|cost| cost.currency() != max_total_cost.currency())
        })
    {
        warnings.push(CommercialWarning {
            message: "max_total_cost could not be verified for one or more combinations \
                whose total cost is unknown or in a different currency"
                .to_string(),
            severity: WarningSeverity::Caution,
        });
    }
}

/// Always ranks via `CommercialRankingPolicy::Balanced` -- unchanged from
/// this function's pre-24C behavior. See
/// `assess_commercial_precursors_with_policy` for named-policy selection.
pub fn assess_commercial_precursors(
    plan: &SynthesisPlan,
    catalog: &CommercialPrecursorCatalog,
    request: &CommercialPlanningRequest,
    config: &CommercialPlanningConfig,
) -> Result<CommercialPlanAssessment, CommercialCatalogError> {
    assess_commercial_precursors_with_policy(
        plan,
        catalog,
        request,
        config,
        CommercialRankingPolicy::Balanced,
    )
}

pub fn assess_commercial_precursors_with_policy(
    plan: &SynthesisPlan,
    catalog: &CommercialPrecursorCatalog,
    request: &CommercialPlanningRequest,
    config: &CommercialPlanningConfig,
    policy: CommercialRankingPolicy,
) -> Result<CommercialPlanAssessment, CommercialCatalogError> {
    validate_request(request)?;

    let Some(reaction) = &plan.balanced_reaction else {
        return Ok(degraded_assessment(
            plan,
            "plan has no balanced reaction; nothing to match against the catalog".to_string(),
            WarningSeverity::Caution,
        ));
    };

    if plan.precursors.len() != reaction.reactants().len() {
        return Ok(degraded_assessment(
            plan,
            format!(
                "plan.precursors (len {}) and plan.balanced_reaction.reactants (len {}) are not \
                 the same length; cannot align precursor identities with reaction stoichiometry",
                plan.precursors.len(),
                reaction.reactants().len()
            ),
            WarningSeverity::Severe,
        ));
    }

    let mut warnings = Vec::new();
    let scale = resolve_target_scale(request, reaction, &mut warnings);

    let PrecursorMatches {
        rows,
        row_meta,
        unmatched_precursors,
        rejected_offers,
        any_row_truncated,
    } = match_offers(
        plan,
        reaction,
        catalog,
        request,
        config,
        scale,
        &mut warnings,
    );

    let every_precursor_has_a_match = unmatched_precursors.is_empty();
    let mut pareto_excluded_for_missing_data = 0usize;
    let (index_vectors, evaluated, total_space) = if every_precursor_has_a_match {
        search_by_policy(
            &rows,
            config,
            request.max_total_cost,
            policy,
            &mut pareto_excluded_for_missing_data,
        )
    } else {
        (Vec::new(), 0, 0)
    };

    let combinations_omitted = total_space.saturating_sub(evaluated as u64);
    let is_exhaustive =
        every_precursor_has_a_match && !any_row_truncated && combinations_omitted == 0;
    if every_precursor_has_a_match && !is_exhaustive {
        warnings.push(CommercialWarning {
            message: format!(
                "combination search is not exhaustive: {evaluated} combination(s) evaluated, \
                 {combinations_omitted} omitted"
            ),
            severity: WarningSeverity::Info,
        });
    }
    if pareto_excluded_for_missing_data > 0 {
        warnings.push(CommercialWarning {
            message: format!(
                "{pareto_excluded_for_missing_data} combination(s) excluded from the Pareto \
                 frontier: cost, lead time, purity, or excess mass was unknown, or the cost \
                 was not comparable (a different currency than the rest of the evaluated set)"
            ),
            severity: WarningSeverity::Info,
        });
    }

    // max_total_cost was already applied as a hard filter *inside* the
    // search, before max_results_returned truncation -- see
    // `passes_max_total_cost`'s doc comment for why filtering here, after
    // truncation, would be wrong (it could return zero combinations even
    // when a lower-ranked, budget-satisfying one exists).
    let combinations: Vec<CommercialCombination> = index_vectors
        .iter()
        .map(|indices| build_combination(indices, &rows, &row_meta))
        .collect();

    let unresolved_commercial_fields = unresolved_fields_in(&combinations);
    warn_about_cost_ceiling(
        request,
        every_precursor_has_a_match,
        evaluated,
        &combinations,
        &mut warnings,
    );

    Ok(CommercialPlanAssessment {
        plan_id: plan.plan_id.clone(),
        every_precursor_has_a_match,
        combinations,
        unmatched_precursors,
        rejected_offers,
        unresolved_commercial_fields,
        warnings,
        search_budget: SearchBudgetSummary {
            combinations_evaluated: evaluated,
            combinations_omitted,
            is_exhaustive,
        },
    })
}

/// Maps `assess_commercial_precursors` over each plan independently (fresh
/// `max_combinations_evaluated` budget per plan). `Err` is reserved for a
/// self-contradictory `request` -- checked once, up front, since it is
/// identical for every plan in the batch; a single malformed *plan* never
/// aborts the batch (see `assess_commercial_precursors`'s degraded-`Ok`
/// handling for plan-shape issues).
/// Always ranks via `CommercialRankingPolicy::Balanced` -- unchanged from
/// this function's pre-24C behavior. See `assess_commercial_plans_with_policy`
/// for named-policy selection.
pub fn assess_commercial_plans(
    plans: &[SynthesisPlan],
    catalog: &CommercialPrecursorCatalog,
    request: &CommercialPlanningRequest,
    config: &CommercialPlanningConfig,
) -> Result<Vec<CommercialPlanAssessment>, CommercialCatalogError> {
    assess_commercial_plans_with_policy(
        plans,
        catalog,
        request,
        config,
        CommercialRankingPolicy::Balanced,
    )
}

pub fn assess_commercial_plans_with_policy(
    plans: &[SynthesisPlan],
    catalog: &CommercialPrecursorCatalog,
    request: &CommercialPlanningRequest,
    config: &CommercialPlanningConfig,
    policy: CommercialRankingPolicy,
) -> Result<Vec<CommercialPlanAssessment>, CommercialCatalogError> {
    validate_request(request)?;
    plans
        .iter()
        .map(|plan| {
            assess_commercial_precursors_with_policy(plan, catalog, request, config, policy)
        })
        .collect()
}

#[cfg(test)]
mod tests;
