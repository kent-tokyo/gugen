//! Feature-gated diagnostics for the bounded precursor frontier.
//!
//! The production search remains in the parent module. This file contains
//! only the caller-selected tie-break policy and the gold-route trace used by
//! offline experiments; it never changes the production search entry point.

use super::search::{TieBreakMode, search_precursor_sets_core};
use super::{AcceptedPrecursorSet, PrecursorCandidate, PrecursorId};
use crate::composition::Element;
use crate::error::{Result, require_finite};
use crate::rejection::RejectionCode;
use crate::target::PlanningConstraints;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
pub enum TieBreakPolicy {
    /// T1: production's own real tie-break, unchanged.
    IndexOrder,
    /// T3: fused-rank-sum tie-break.
    FusionPrioritySum(BTreeMap<PrecursorId, f64>),
    /// T4: marginal-target-element-coverage tie-break.
    MarginalCoverage,
}

impl TieBreakPolicy {
    fn as_mode(&self) -> TieBreakMode<'_> {
        match self {
            TieBreakPolicy::IndexOrder => TieBreakMode::IndexOrder,
            TieBreakPolicy::FusionPrioritySum(ranks) => TieBreakMode::FusionPrioritySum(ranks),
            TieBreakPolicy::MarginalCoverage => TieBreakMode::MarginalCoverage,
        }
    }
}

const ALL_REJECTION_CODES: &[RejectionCode] = &[
    RejectionCode::NoStoichiometricBalance,
    RejectionCode::MissingTargetElement,
    RejectionCode::ForbiddenElementPresent,
    RejectionCode::PrecursorCountExceeded,
    RejectionCode::UnsupportedByproductRequired,
    RejectionCode::AtmosphereConflict,
    RejectionCode::UserConstraintViolation,
    RejectionCode::HazardPolicyBlocked,
    RejectionCode::ThermodynamicDataUnavailable,
    RejectionCode::SearchBudgetExhausted,
    RejectionCode::DuplicatePlan,
];

#[derive(Debug, Clone)]
pub struct SearchDiagnosticTrace {
    pub recovered: bool,
    pub budget_exhausted: bool,
    pub states_popped: usize,
    pub children_generated: usize,
    pub complete_states_evaluated: usize,
    pub balance_calls: usize,
    pub prune_counts: Vec<(RejectionCode, usize)>,
    pub gold_present_in_candidates: bool,
    pub gold_pushed_to_frontier: bool,
    pub gold_pop_index: Option<usize>,
    pub gold_covers_all_target_elements: bool,
    pub gold_accepted: bool,
    pub accepted: Vec<AcceptedPrecursorSet>,
}

pub fn search_precursor_sets_diagnostic(
    target: &crate::composition::Composition,
    candidates: &[PrecursorCandidate],
    constraints: &PlanningConstraints,
    budget: &crate::config::SearchBudget,
    tie_break: &TieBreakPolicy,
    gold: &[PrecursorId],
) -> Result<SearchDiagnosticTrace> {
    if let TieBreakPolicy::FusionPrioritySum(ranks) = tie_break {
        for &rank in ranks.values() {
            require_finite("FusionPrioritySum rank", rank)?;
        }
    }

    let gold_indices: Option<Vec<usize>> = {
        let mut indices: Vec<usize> = candidates
            .iter()
            .enumerate()
            .filter(|(_, candidate)| gold.contains(&candidate.id))
            .map(|(index, _)| index)
            .collect();
        indices.sort_unstable();
        (indices.len() == gold.len()).then_some(indices)
    };

    let target_elements: BTreeSet<Element> = target.elements().collect();
    let gold_covers_all_target_elements = gold_indices.as_ref().is_some_and(|indices| {
        let covered: BTreeSet<Element> = indices
            .iter()
            .flat_map(|&index| candidates[index].composition.elements())
            .collect();
        target_elements
            .iter()
            .all(|element| covered.contains(element))
    });

    let core = search_precursor_sets_core(
        target,
        candidates,
        constraints,
        budget,
        &tie_break.as_mode(),
        gold_indices.as_deref(),
    )?;

    let gold_id_set: BTreeSet<&PrecursorId> = gold.iter().collect();
    let gold_accepted = core.accepted.iter().any(|accepted| {
        accepted.precursors.len() == gold.len()
            && accepted
                .precursors
                .iter()
                .all(|id| gold_id_set.contains(id))
    });
    let prune_counts = ALL_REJECTION_CODES
        .iter()
        .map(|&code| {
            let count = core
                .rejected
                .iter()
                .filter(|rejection| rejection.reason_codes.contains(&code))
                .count();
            (code, count)
        })
        .filter(|&(_, count)| count > 0)
        .collect();

    Ok(SearchDiagnosticTrace {
        recovered: gold_accepted,
        budget_exhausted: core.budget_exhausted,
        states_popped: core.considered,
        children_generated: core.children_generated,
        complete_states_evaluated: core.complete_states_evaluated,
        balance_calls: core.balance_calls,
        prune_counts,
        gold_present_in_candidates: gold_indices.is_some(),
        gold_pushed_to_frontier: core.gold_pushed_to_frontier,
        gold_pop_index: core.gold_pop_index,
        gold_covers_all_target_elements,
        gold_accepted,
        accepted: core.accepted,
    })
}
