//! Provider-backed evidence attached to each plan by `Planner::plan`. Every
//! function here degrades a provider failure to a `PlanningWarning` instead
//! of failing the report (AGENTS.md §21.5).

use crate::composition::Composition;
use crate::condition_precedents::{
    ConditionConflict, ConditionPrecedent, ProcessPrecedent, apply_condition_precedents,
};
use crate::error::ProviderError;
use crate::evidence::{EvidenceKind, EvidenceScope, EvidenceStrength, PlanningEvidence};
use crate::literature_evidence::LiteratureRouteEvidence;
use crate::prior_experiment_evidence::PriorExperimentEvidence;
use crate::process::{PlannedStep, RouteFamily};
use crate::provider::{
    LiteratureEvidenceProvider, PriorExperimentEvidenceProvider, RouteSuitabilityProvider,
};
use crate::reaction::{BalancedReaction, CompetingPhase, ReactionEnergy};
use crate::report::{PlanningWarning, WarningSeverity};
use crate::route_suitability::RouteSuitabilityAssessment;

pub(super) fn route_suitability_assessments(
    provider: Option<&dyn RouteSuitabilityProvider>,
    composition: &Composition,
    warnings: &mut Vec<PlanningWarning>,
) -> Vec<RouteSuitabilityAssessment> {
    // Phase 15A: computed once per report, independent of which
    // precursor sets get accepted below -- suitability is a
    // (target, route_family) property, not a per-plan one. Correlate a
    // specific SynthesisPlan back to its assessment via
    // SynthesisPlan.route_family. Same two variants
    // applicable_route_family_templates calls unconditionally
    // (process.rs); update both together if a third route family is
    // ever added.
    let mut route_suitability = Vec::new();
    if let Some(provider) = provider {
        // Exhaustive, wildcard-free match purely to fail to compile
        // the moment `RouteFamily` gains a new variant -- the array
        // literal below can't enforce that on its own. See the
        // identical assertion in `process.rs`'s
        // `applicable_route_family_templates`.
        let _ = |rf: RouteFamily| match rf {
            RouteFamily::ConventionalSolidState | RouteFamily::Mechanochemical => {}
        };
        for route_family in [
            RouteFamily::ConventionalSolidState,
            RouteFamily::Mechanochemical,
        ] {
            match provider.assess(composition, route_family) {
                Ok(findings) => route_suitability.push(RouteSuitabilityAssessment {
                    route_family,
                    findings,
                }),
                Err(err) => warnings.push(PlanningWarning {
                    message: format!(
                        "route suitability provider failed for {route_family:?}, \
                            continuing without it: {err}"
                    ),
                    severity: WarningSeverity::Info,
                }),
            }
        }
    }
    route_suitability
}

pub(super) fn reaction_energy_evidence(
    cached_energy: &Result<Option<ReactionEnergy>, ProviderError>,
    evidence: &mut Vec<PlanningEvidence>,
    provider_warnings: &mut Vec<PlanningWarning>,
) {
    match cached_energy.clone() {
        Ok(Some(energy)) => evidence.push(PlanningEvidence {
            kind: EvidenceKind::ThermodynamicData,
            source_id: None,
            statement: format!(
                "reaction energy {:.4} eV/atom from the configured \
                            ThermodynamicProvider",
                energy.value_ev_per_atom()
            ),
            strength: EvidenceStrength::Moderate,
            applicable_to: EvidenceScope::ExactTarget,
            limitations: vec![
                "a raw reaction energy is not converted into a favorability \
                                judgment: thermodynamic favorability is not experimental \
                                likelihood (AGENTS.md §4.3)"
                    .to_string(),
            ],
        }),
        Ok(None) => {}
        Err(err) => provider_warnings.push(PlanningWarning {
            message: format!(
                "thermodynamic provider failed for this candidate, \
                            continuing without its data: {err}"
            ),
            severity: WarningSeverity::Info,
        }),
    }
}

pub(super) fn competing_phase_evidence(
    cached_phases: &Result<Vec<CompetingPhase>, ProviderError>,
    reaction: &BalancedReaction,
    evidence: &mut Vec<PlanningEvidence>,
    provider_warnings: &mut Vec<PlanningWarning>,
) {
    // Phase 13: context-only, same as reaction_energy above --
    // never folded into score.rs's numeric scoring (AGENTS.md
    // §4.3, ThermodynamicProvider::competing_phases's own doc
    // comment).
    //
    // `competing_phases` is a target-only query (no reaction
    // in its signature) -- a provider's honest answer can
    // include this specific plan's own precursors/byproducts,
    // since they're real phases in the same chemical system.
    // But labeling a plan's own reaction participants as
    // "competing" with it, on the evidence attached to that
    // *same* plan, would be a false-confidence-shaped claim
    // (AGENTS.md §21 audit) -- so anything exactly matching
    // this reaction's own reactants/products is filtered out
    // here, where the reaction is in scope, rather than in
    // the provider (which reasonably has no reaction to
    // compare against).
    let this_reaction_species: Vec<_> = reaction
        .reactants()
        .iter()
        .chain(reaction.products())
        .map(|s| s.composition.clone())
        .collect();
    match cached_phases.clone() {
        Ok(phases) => {
            let phases: Vec<_> = phases
                .into_iter()
                .filter(|p| !this_reaction_species.contains(&p.composition))
                .collect();
            if !phases.is_empty() {
                evidence.push(PlanningEvidence {
                    kind: EvidenceKind::ThermodynamicData,
                    source_id: None,
                    statement: format!(
                        "{} competing phase(s) with known formation energy \
                                        reported near this target composition by the \
                                        configured ThermodynamicProvider, excluding this \
                                        plan's own precursors and reaction products",
                        phases.len()
                    ),
                    strength: EvidenceStrength::Weak,
                    applicable_to: EvidenceScope::ExactTarget,
                    limitations: vec![
                        "competing-phase energetics do not account for \
                                        kinetics, particle size, or atmosphere, and are not \
                                        converted into a selectivity judgment (AGENTS.md §4.3)"
                            .to_string(),
                    ],
                });
            }
        }
        Err(err) => provider_warnings.push(PlanningWarning {
            message: format!(
                "thermodynamic provider's competing-phase lookup failed for \
                            this candidate, continuing without it: {err}"
            ),
            severity: WarningSeverity::Info,
        }),
    }
}

/// Adds precedent evidence and splices structured condition data into
/// `steps`, returning any conflicts between precedents.
pub(super) fn precedent_evidence(
    cached_precedents: &Result<Vec<ProcessPrecedent>, ProviderError>,
    steps: &mut [PlannedStep],
    evidence: &mut Vec<PlanningEvidence>,
    provider_warnings: &mut Vec<PlanningWarning>,
) -> Vec<ConditionConflict> {
    let mut condition_conflicts = Vec::new();
    match cached_precedents.clone() {
        Ok(precedents) => {
            let mut all_conditions: Vec<ConditionPrecedent> = Vec::new();
            for precedent in precedents {
                // An empty description means this precedent has nothing
                // prose-only to add (Phase 10's literature condition
                // provider, for one) -- pushing a blank statement as
                // evidence would be noise, not information.
                if !precedent.description.is_empty() {
                    evidence.push(PlanningEvidence {
                        kind: EvidenceKind::UserProvidedPrecedent,
                        source_id: None,
                        statement: precedent.description,
                        strength: EvidenceStrength::Weak,
                        applicable_to: EvidenceScope::SimilarMaterial,
                        limitations: vec![
                            "this precedent's free-text description alone \
                                            carries no structured method/condition detail"
                                .to_string(),
                        ],
                    });
                }
                all_conditions.extend(precedent.conditions);
            }
            // Phase 10: splice any structured, cited condition data into
            // this template's still-unresolved Heat steps before scoring,
            // rather than only ever adding free-text evidence that never
            // changes what's actually planned. Phase 19: every matching
            // precedent across every returned ProcessPrecedent is
            // collected first and applied in one order-independent call,
            // rather than one ProcessPrecedent at a time -- calling this
            // once per precedent let whichever one happened to run first
            // silently win any field two precedents both supplied.
            let (condition_evidence, conflicts) =
                apply_condition_precedents(steps, &all_conditions);
            evidence.extend(condition_evidence);
            condition_conflicts.extend(conflicts);
        }
        Err(err) => provider_warnings.push(PlanningWarning {
            message: format!(
                "process evidence provider failed for this candidate, \
                            continuing without its data: {err}"
            ),
            severity: WarningSeverity::Info,
        }),
    }
    condition_conflicts
}

/// v0.4.0 Integration: looked up *after* score_plan has
/// already run and returned, deliberately -- this evidence
/// is never a score_plan input (it isn't in that call's
/// argument list at all, unlike `evidence`/
/// `condition_conflicts`/`process_evidence_provider_consulted`
/// above), so nothing about its ordering here can affect
/// `assessment`. Restricted to ConventionalSolidState even
/// though `LiteratureObservationCorpusProvider` already
/// enforces the same restriction internally -- checked at
/// this call site too, so the "never applied to
/// Mechanochemical" claim doesn't rely on any one
/// implementation's internals alone.
pub(super) fn literature_route_evidence(
    provider: Option<&dyn LiteratureEvidenceProvider>,
    composition: &Composition,
    route_family: RouteFamily,
    reaction: &BalancedReaction,
    provider_warnings: &mut Vec<PlanningWarning>,
) -> Option<LiteratureRouteEvidence> {
    if route_family == RouteFamily::ConventionalSolidState
        && let Some(provider) = provider
    {
        let precursor_compositions: Vec<_> = reaction
            .reactants()
            .iter()
            .map(|s| s.composition.clone())
            .collect();
        match provider.route_evidence(composition, route_family, &precursor_compositions) {
            Ok(Some(route_evidence)) => {
                let found = &route_evidence.assessment;
                // Always disclosed, not just for the
                // Conflict/shape-diversity cases -- a clean
                // unanimous Agreement is exactly the result
                // most likely to be misread as "the corpus
                // endorses this temperature" if it were the
                // one case left silent (pre-commit advisor
                // review finding).
                provider_warnings.push(PlanningWarning {
                    message: format!(
                        "literature evidence for this exact route: {} \
                                        independent DOI(s) found{}{} -- reference-only, \
                                        never applied to conditions or score",
                        found.independent_doi_count(),
                        if found.has_multiple_operation_shapes {
                            ", with differing reported step counts across \
                                            DOIs"
                        } else {
                            ""
                        },
                        if found.has_any_conflict() {
                            ", including a field-level disagreement among \
                                            independent DOIs"
                        } else {
                            ""
                        },
                    ),
                    severity: WarningSeverity::Info,
                });
                return Some(route_evidence);
            }
            Ok(None) => {}
            Err(err) => provider_warnings.push(PlanningWarning {
                message: format!(
                    "literature evidence provider failed for this candidate, \
                                    continuing without it: {err}"
                ),
                severity: WarningSeverity::Info,
            }),
        }
    }
    None
}

/// Phase 26: same reasoning as the literature-evidence
/// lookup above -- looked up after score_plan has already
/// run and returned, never a score_plan input. Unlike
/// literature evidence, not restricted to
/// ConventionalSolidState: route_family is already part
/// of the match key, so cross-family leakage can't
/// happen regardless of which route families this
/// provider is asked about.
pub(super) fn prior_experiment_route_evidence(
    provider: Option<&dyn PriorExperimentEvidenceProvider>,
    composition: &Composition,
    route_family: RouteFamily,
    reaction: &BalancedReaction,
    provider_warnings: &mut Vec<PlanningWarning>,
) -> Option<PriorExperimentEvidence> {
    if let Some(provider) = provider {
        let precursor_compositions: Vec<_> = reaction
            .reactants()
            .iter()
            .map(|s| s.composition.clone())
            .collect();
        match provider.prior_experiments(composition, route_family, &precursor_compositions) {
            Ok(Some(evidence)) => {
                // Always disclosed, same "a clean/unanimous
                // result is exactly the case most likely to
                // be misread as endorsement if left silent"
                // reasoning as the literature-evidence
                // warning above.
                let tally = evidence.outcome_tally();
                let tally_prose = tally
                    .iter()
                    .map(|(outcome, count)| format!("{count} {outcome:?}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                provider_warnings.push(PlanningWarning {
                    message: format!(
                        "{} prior experiment record(s) for this exact route: {} \
                                    -- reference-only; recorded conditions, grades and \
                                    catalogs differ between records, so this is not a \
                                    success rate, and none of it is applied to conditions \
                                    or score",
                        evidence.records.len(),
                        tally_prose,
                    ),
                    severity: WarningSeverity::Info,
                });
                return Some(evidence);
            }
            Ok(None) => {}
            Err(err) => provider_warnings.push(PlanningWarning {
                message: format!(
                    "prior experiment evidence provider failed for this \
                                candidate, continuing without it: {err}"
                ),
                severity: WarningSeverity::Info,
            }),
        }
    }
    None
}
