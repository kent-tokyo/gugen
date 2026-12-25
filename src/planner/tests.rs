use super::*;
use crate::composition::Composition;
use crate::condition_precedents::ProcessPrecedent;
use crate::config::SearchBudget;
use crate::error::ProviderError;
use crate::literature_evidence::{
    CrossDoiFieldStatus, LiteratureRouteEvidence, RouteObservationAssessment, SourcedValue,
    StepGroupAssessment, StepGroupKey,
};
use crate::precursor::{AvailabilityMetadata, InMemoryPrecursorCatalog, PrecursorCandidate};
use crate::prior_experiment_evidence::PriorExperimentEvidence;
use crate::reaction::ReactionEnergy;
use crate::target::PlanningConstraints;
use crate::test_support::{composition, element};

fn candidate(id: &str, pairs: &[(&str, f64)]) -> PrecursorCandidate {
    PrecursorCandidate {
        id: PrecursorId(id.to_string()),
        composition: composition(pairs),
        availability: None,
    }
}

fn barium_titanate_catalog() -> InMemoryPrecursorCatalog {
    InMemoryPrecursorCatalog::new(vec![
        candidate("BaCO3", &[("Ba", 1.0), ("C", 1.0), ("O", 3.0)]),
        candidate("BaO", &[("Ba", 1.0), ("O", 1.0)]),
        candidate("TiO2", &[("Ti", 1.0), ("O", 2.0)]),
    ])
}

fn barium_titanate_target() -> TargetSpecification {
    TargetSpecification {
        composition: composition(&[("Ba", 1.0), ("Ti", 1.0), ("O", 3.0)]),
        structure: None,
        desired_phase: None,
        constraints: PlanningConstraints::default(),
    }
}

fn generous_config() -> PlanningConfig {
    PlanningConfig {
        search_budget: SearchBudget {
            max_precursor_sets: 10_000,
            max_precursors_per_plan: 3,
            max_plans_returned: 20,
        },
        ..PlanningConfig::default()
    }
}

#[test]
fn offline_minimal_produces_ranked_plans_from_a_catalog_alone() {
    let planner = Planner::builder(barium_titanate_catalog(), generous_config()).build();
    let report = planner
        .plan(&barium_titanate_target(), "2026-08-14T00:00:00Z")
        .unwrap();

    assert!(!report.plans.is_empty(), "expected at least one plan");
    assert!(
        report
            .plans
            .iter()
            .all(|p| p.balanced_reaction.is_some() && p.manual_review_required),
    );
    assert_eq!(
        report.provenance.execution_timestamp,
        "2026-08-14T00:00:00Z"
    );
    assert!(report.provenance.ranking_config_digest.is_some());
    // Descending order by total_ranking_score.
    for window in report.plans.windows(2) {
        assert!(
            window[0].score.total_ranking_score.value()
                >= window[1].score.total_ranking_score.value()
        );
    }
    // plan_id must uniquely identify a plan within a report -- this is
    // the assertion that would have caught the search_precursor_sets
    // duplicate-acceptance bug automatically instead of by manually
    // inspecting `gugen plan` CLI output (see precursor.rs's
    // `a_redundant_larger_combination_is_rejected_as_a_duplicate_not_double_accepted`).
    let ids: std::collections::BTreeSet<&str> =
        report.plans.iter().map(|p| p.plan_id.0.as_str()).collect();
    assert_eq!(
        ids.len(),
        report.plans.len(),
        "plan_id must be unique across the report's plans: {:?}",
        report
            .plans
            .iter()
            .map(|p| &p.plan_id.0)
            .collect::<Vec<_>>()
    );
}

/// Phase 30 PR 1: `CandidateGeneratorEnsemble` implements
/// `PrecursorCatalog`, so it must be a real, working drop-in for
/// `Planner::builder`'s catalog argument -- not just a type that
/// happens to compile. Deliberately reuses the same fixtures as
/// `offline_minimal_produces_ranked_plans_from_a_catalog_alone` so the
/// only variable is the catalog implementation.
#[test]
fn candidate_generator_ensemble_works_as_a_planner_catalog() {
    let ensemble = crate::candidate_generator::CandidateGeneratorEnsemble::new(vec![Box::new(
        crate::candidate_generator::CatalogExactGenerator::new(barium_titanate_catalog()),
    )]);
    let planner = Planner::builder(ensemble, generous_config()).build();

    let report = planner
        .plan(&barium_titanate_target(), "2026-08-14T00:00:00Z")
        .unwrap();

    assert!(!report.plans.is_empty(), "expected at least one plan");
    assert!(
        report
            .plans
            .iter()
            .all(|p| p.balanced_reaction.is_some() && p.manual_review_required),
    );
}

#[test]
fn self_contradictory_target_abstains_with_no_plans() {
    let mut target = barium_titanate_target();
    target.constraints.forbidden_elements.insert(element("Ba"));
    let planner = Planner::builder(barium_titanate_catalog(), generous_config()).build();

    let report = planner.plan(&target, "2026-08-14T00:00:00Z").unwrap();

    assert!(report.plans.is_empty());
    assert_eq!(
        report.applicability.level,
        crate::report::ApplicabilityLevel::OutOfDomain
    );
}

#[test]
fn empty_catalog_result_produces_a_warning_not_a_panic() {
    let empty = InMemoryPrecursorCatalog::new(vec![]);
    let planner = Planner::builder(empty, generous_config()).build();

    let report = planner
        .plan(&barium_titanate_target(), "2026-08-14T00:00:00Z")
        .unwrap();

    assert!(report.plans.is_empty());
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.message.contains("no candidates"))
    );
}

struct FailingThermodynamicProvider;
impl ThermodynamicProvider for FailingThermodynamicProvider {
    fn reaction_energy(
        &self,
        _reaction: &BalancedReaction,
        _conditions: &ThermodynamicConditions,
    ) -> std::result::Result<Option<ReactionEnergy>, ProviderError> {
        Err(ProviderError::Unavailable("simulated outage".to_string()))
    }
}
struct FailingProcessEvidenceProvider;
impl ProcessEvidenceProvider for FailingProcessEvidenceProvider {
    fn precedents(
        &self,
        _target: &TargetSpecification,
        _precursors: &[PrecursorSelection],
    ) -> std::result::Result<Vec<ProcessPrecedent>, ProviderError> {
        Err(ProviderError::Unavailable("simulated outage".to_string()))
    }
}

/// Counts real calls rather than answering from a canned per-call
/// table, so the counters below directly measure how many times
/// `plan()` actually invokes the provider -- the thing the caching fix
/// (ROADMAP's "Known risks" duplicate-provider-call entry) changes.
#[derive(Default)]
struct CountingThermodynamicProvider {
    reaction_energy_calls: std::cell::Cell<usize>,
    competing_phases_calls: std::cell::Cell<usize>,
}
impl ThermodynamicProvider for CountingThermodynamicProvider {
    fn reaction_energy(
        &self,
        _reaction: &BalancedReaction,
        _conditions: &ThermodynamicConditions,
    ) -> std::result::Result<Option<ReactionEnergy>, ProviderError> {
        self.reaction_energy_calls
            .set(self.reaction_energy_calls.get() + 1);
        Ok(None)
    }

    fn competing_phases(
        &self,
        _target: &Composition,
    ) -> std::result::Result<Vec<CompetingPhase>, ProviderError> {
        self.competing_phases_calls
            .set(self.competing_phases_calls.get() + 1);
        Ok(Vec::new())
    }
}
// Planner::new takes ownership of its provider, but the test needs a
// handle to read the counters afterward -- an Arc clone shares the same
// Cells, so this impl just delegates to the wrapped provider.
impl ThermodynamicProvider for std::rc::Rc<CountingThermodynamicProvider> {
    fn reaction_energy(
        &self,
        reaction: &BalancedReaction,
        conditions: &ThermodynamicConditions,
    ) -> std::result::Result<Option<ReactionEnergy>, ProviderError> {
        self.as_ref().reaction_energy(reaction, conditions)
    }

    fn competing_phases(
        &self,
        target: &Composition,
    ) -> std::result::Result<Vec<CompetingPhase>, ProviderError> {
        self.as_ref().competing_phases(target)
    }
}
struct NoopProcessEvidenceProvider;
impl ProcessEvidenceProvider for NoopProcessEvidenceProvider {
    fn precedents(
        &self,
        _target: &TargetSpecification,
        _precursors: &[PrecursorSelection],
    ) -> std::result::Result<Vec<ProcessPrecedent>, ProviderError> {
        Ok(Vec::new())
    }
}

/// Same counting-not-canned-answer discipline as
/// `CountingThermodynamicProvider` above, for `precedents` (v0.5.0,
/// Phase 23C's dedup extension).
#[derive(Default)]
struct CountingProcessEvidenceProvider {
    precedents_calls: std::cell::Cell<usize>,
}
impl ProcessEvidenceProvider for CountingProcessEvidenceProvider {
    fn precedents(
        &self,
        _target: &TargetSpecification,
        _precursors: &[PrecursorSelection],
    ) -> std::result::Result<Vec<ProcessPrecedent>, ProviderError> {
        self.precedents_calls.set(self.precedents_calls.get() + 1);
        Ok(Vec::new())
    }
}
impl ProcessEvidenceProvider for std::rc::Rc<CountingProcessEvidenceProvider> {
    fn precedents(
        &self,
        target: &TargetSpecification,
        precursors: &[PrecursorSelection],
    ) -> std::result::Result<Vec<ProcessPrecedent>, ProviderError> {
        self.as_ref().precedents(target, precursors)
    }
}

/// Regression test for the ROADMAP "Known risks" entry: once Phase 12
/// (multiple route families per accepted precursor set) and Phase 13
/// (thermodynamic provider) are both configured, `reaction_energy`/
/// `competing_phases` must not be called once per route family sharing
/// the same accepted set or composition -- `reaction_energy` should run
/// at most once per distinct accepted reaction, and `competing_phases`
/// (a target-only query, invariant across the whole `plan()` call)
/// should run exactly once regardless of how many accepted sets or
/// route families exist.
#[test]
fn thermodynamic_provider_calls_are_not_duplicated_per_route_family() {
    let provider = std::rc::Rc::new(CountingThermodynamicProvider::default());
    let planner = Planner::builder(barium_titanate_catalog(), generous_config())
        .process_evidence_provider(NoopProcessEvidenceProvider)
        .thermodynamic_provider(provider.clone())
        .build();

    let report = planner
        .plan(&barium_titanate_target(), "2026-08-14T00:00:00Z")
        .unwrap();

    // Multiple route families (ConventionalSolidState, Mechanochemical)
    // apply unconditionally to every accepted set, so this fixture is
    // guaranteed to produce more plans than distinct accepted reactions
    // whenever the provider is actually configured -- otherwise this
    // test would trivially pass with 1 plan and prove nothing.
    assert!(
        report.plans.len() > 1,
        "fixture must produce multiple plans for this test to be meaningful, got {}",
        report.plans.len()
    );
    assert_eq!(
        provider.competing_phases_calls.get(),
        1,
        "competing_phases depends only on the target composition, which is fixed for \
        the whole plan() call -- it must be called exactly once, not once per plan"
    );
    assert!(
        provider.reaction_energy_calls.get() < report.plans.len(),
        "reaction_energy must be cached per accepted reaction, not called once per \
        route-family plan: {} calls for {} plans",
        provider.reaction_energy_calls.get(),
        report.plans.len()
    );
    assert!(
        provider.reaction_energy_calls.get() >= 1,
        "the provider must still actually be consulted at least once"
    );
}

/// The `competing_phases` cache is hoisted above the accepted-set loop
/// (see `plan()`'s comment), so it must stay gated on a non-empty
/// accepted set explicitly -- otherwise an empty search result would
/// still make one provider call for a report that ends up with zero
/// plans, unlike the pre-fix code (whose call site lived entirely
/// inside `for accepted in &outcome.accepted`, so an empty accepted set
/// made zero calls by construction).
#[test]
fn no_thermodynamic_provider_calls_when_nothing_is_accepted() {
    let provider = std::rc::Rc::new(CountingThermodynamicProvider::default());
    // A catalog that shares no element with the target: search_precursor_sets
    // accepts nothing, so this exercises the empty-accepted-set path
    // with a real (not offline_minimal) thermodynamic provider
    // configured.
    let unrelated_catalog =
        InMemoryPrecursorCatalog::new(vec![candidate("NaCl", &[("Na", 1.0), ("Cl", 1.0)])]);
    let planner = Planner::builder(unrelated_catalog, generous_config())
        .process_evidence_provider(NoopProcessEvidenceProvider)
        .thermodynamic_provider(provider.clone())
        .build();

    let report = planner
        .plan(&barium_titanate_target(), "2026-08-14T00:00:00Z")
        .unwrap();

    assert!(report.plans.is_empty());
    assert_eq!(provider.competing_phases_calls.get(), 0);
    assert_eq!(provider.reaction_energy_calls.get(), 0);
}

/// Regression test for Phase 23C's dedup extension: `precedents`
/// depends only on `accepted` (via `accepted.precursors`/
/// `accepted.reaction.reactants()`), not on which route family's
/// template is being scored, so it must be called at most once per
/// distinct accepted precursor set -- not once per route-family plan,
/// mirroring `thermodynamic_provider_calls_are_not_duplicated_per_route_family`
/// above for the sibling provider this same fix left un-deduplicated
/// at the time (PR #37).
#[test]
fn process_evidence_provider_calls_are_not_duplicated_per_route_family() {
    let provider = std::rc::Rc::new(CountingProcessEvidenceProvider::default());
    let planner = Planner::builder(barium_titanate_catalog(), generous_config())
        .process_evidence_provider(provider.clone())
        .build();

    let report = planner
        .plan(&barium_titanate_target(), "2026-08-14T00:00:00Z")
        .unwrap();

    assert!(
        report.plans.len() > 1,
        "fixture must produce multiple plans for this test to be meaningful, got {}",
        report.plans.len()
    );
    assert!(
        provider.precedents_calls.get() < report.plans.len(),
        "precedents must be cached per accepted precursor set, not called once per \
        route-family plan: {} calls for {} plans",
        provider.precedents_calls.get(),
        report.plans.len()
    );
    assert!(
        provider.precedents_calls.get() >= 1,
        "the provider must still actually be consulted at least once"
    );
}

/// Same "empty accepted set makes zero provider calls" guard as
/// `no_thermodynamic_provider_calls_when_nothing_is_accepted` above,
/// for `precedents`.
#[test]
fn no_process_evidence_provider_calls_when_nothing_is_accepted() {
    let provider = std::rc::Rc::new(CountingProcessEvidenceProvider::default());
    let unrelated_catalog =
        InMemoryPrecursorCatalog::new(vec![candidate("NaCl", &[("Na", 1.0), ("Cl", 1.0)])]);
    let planner = Planner::builder(unrelated_catalog, generous_config())
        .process_evidence_provider(provider.clone())
        .build();

    let report = planner
        .plan(&barium_titanate_target(), "2026-08-14T00:00:00Z")
        .unwrap();

    assert!(report.plans.is_empty());
    assert_eq!(provider.precedents_calls.get(), 0);
}

/// AGENTS.md §21.5: one provider failing must not fail the whole plan.
#[test]
fn a_failing_optional_provider_degrades_to_a_warning_not_a_failure() {
    let planner = Planner::builder(barium_titanate_catalog(), generous_config())
        .process_evidence_provider(FailingProcessEvidenceProvider)
        .thermodynamic_provider(FailingThermodynamicProvider)
        .build();

    let report = planner
        .plan(&barium_titanate_target(), "2026-08-14T00:00:00Z")
        .unwrap();

    assert!(!report.plans.is_empty());
    for plan in &report.plans {
        assert!(
            plan.warnings
                .iter()
                .filter(|w| w.message.contains("continuing without"))
                .count()
                >= 2,
            "expected both provider failures reflected as warnings: {:?}",
            plan.warnings
        );
    }
}

#[test]
fn overflow_beyond_max_plans_returned_is_explained_not_silently_dropped() {
    let tight_config = PlanningConfig {
        search_budget: SearchBudget {
            max_plans_returned: 1,
            ..generous_config().search_budget
        },
        ..generous_config()
    };
    let planner = Planner::builder(barium_titanate_catalog(), tight_config).build();

    let report = planner
        .plan(&barium_titanate_target(), "2026-08-14T00:00:00Z")
        .unwrap();

    assert_eq!(report.plans.len(), 1);
    assert!(report.rejected_candidates.iter().any(|r| {
        r.reason_codes
            .contains(&RejectionCode::SearchBudgetExhausted)
            && r.explanation.contains("additional valid plan")
    }));
}

/// `plan_id` must be derived from a plan's own content, not its
/// position: adding an unrelated candidate to the catalog (which
/// changes generation order and ranked position for everything after
/// it) must not change the id of a plan that doesn't use it.
#[test]
fn plan_id_is_stable_when_an_unrelated_candidate_is_added_to_the_catalog() {
    let target = barium_titanate_target();
    let baseline = Planner::builder(barium_titanate_catalog(), generous_config())
        .build()
        .plan(&target, "2026-08-14T00:00:00Z")
        .unwrap();

    let mut with_extra = vec![
        candidate("BaCO3", &[("Ba", 1.0), ("C", 1.0), ("O", 3.0)]),
        candidate("BaO", &[("Ba", 1.0), ("O", 1.0)]),
        candidate("TiO2", &[("Ti", 1.0), ("O", 2.0)]),
        // Shares no element with the target -- irrelevant to every
        // accepted plan, but changes catalog size/order.
        candidate("NaCl", &[("Na", 1.0), ("Cl", 1.0)]),
    ];
    with_extra.reverse();
    let augmented = Planner::builder(InMemoryPrecursorCatalog::new(with_extra), generous_config())
        .build()
        .plan(&target, "2026-08-14T00:00:00Z")
        .unwrap();

    // Since Phase 12, one precursor set can produce a plan under more
    // than one route family -- the key must include `route_family` too,
    // or two distinct plans (same precursors, different route family)
    // collide on this map's key and one is silently dropped, which
    // would make this assertion vacuous for whichever one survives.
    let plan_key = |plan: &SynthesisPlan| {
        let mut ids: Vec<String> = plan
            .precursors
            .iter()
            .map(|s| s.precursor.0.clone())
            .collect();
        ids.sort();
        (ids, plan.route_family)
    };
    let baseline_by_precursors: std::collections::BTreeMap<(Vec<String>, RouteFamily), &str> =
        baseline
            .plans
            .iter()
            .map(|p| (plan_key(p), p.plan_id.0.as_str()))
            .collect();
    assert_eq!(
        baseline_by_precursors.len(),
        baseline.plans.len(),
        "baseline plans must not collide on (precursor set, route family)"
    );

    for plan in &augmented.plans {
        if let Some(&expected_id) = baseline_by_precursors.get(&plan_key(plan)) {
            assert_eq!(
                plan.plan_id.0.as_str(),
                expected_id,
                "plan_id for precursor set {:?} changed after an unrelated catalog addition",
                plan_key(plan)
            );
        }
    }
}

#[test]
fn missing_availability_metadata_still_flows_through_planning() {
    let with_metadata = InMemoryPrecursorCatalog::new(vec![PrecursorCandidate {
        id: PrecursorId("BaO".to_string()),
        composition: composition(&[("Ba", 1.0), ("O", 1.0)]),
        availability: Some(AvailabilityMetadata {
            source: "curated_fixture".to_string(),
        }),
    }]);
    let target = TargetSpecification {
        composition: composition(&[("Ba", 1.0), ("O", 1.0)]),
        structure: None,
        desired_phase: None,
        constraints: PlanningConstraints::default(),
    };
    let report = Planner::builder(with_metadata, generous_config())
        .build()
        .plan(&target, "2026-08-14T00:00:00Z")
        .unwrap();
    assert!(!report.plans.is_empty());
}

// v0.4.0 Integration: LiteratureEvidenceProvider wiring. Ungated (the
// trait and its types are always compiled), so these run in the
// default test suite regardless of the `literature_corpus` feature --
// the score/ranking/steps non-interference guarantee is core enough
// that it should not depend on that feature being enabled.

fn conflicted_literature_evidence() -> LiteratureRouteEvidence {
    let assessment = RouteObservationAssessment {
        target: composition(&[("Ba", 1.0), ("Ti", 1.0), ("O", 3.0)]),
        precursors: [
            composition(&[("Ba", 1.0), ("C", 1.0), ("O", 3.0)]),
            composition(&[("Ti", 1.0), ("O", 2.0)]),
        ]
        .into_iter()
        .collect(),
        route_family: RouteFamily::ConventionalSolidState,
        has_multiple_operation_shapes: true,
        observed_operation_counts: vec![1, 2],
        step_groups: vec![StepGroupAssessment {
            key: StepGroupKey {
                heating_operation_count: 1,
                operation_index: 0,
            },
            source_dois: vec!["10.1/a".to_string(), "10.1/b".to_string()],
            temperature: CrossDoiFieldStatus::Conflict {
                values: vec![
                    SourcedValue {
                        value: crate::process::TemperatureRange::new(900.0, 900.0).unwrap(),
                        doi: "10.1/a".to_string(),
                    },
                    SourcedValue {
                        value: crate::process::TemperatureRange::new(950.0, 950.0).unwrap(),
                        doi: "10.1/b".to_string(),
                    },
                ],
            },
            duration: CrossDoiFieldStatus::Unresolved,
            atmosphere: CrossDoiFieldStatus::InsufficientIndependentSources,
        }],
    };
    LiteratureRouteEvidence {
        limitations: crate::literature_evidence::literature_evidence_limitations(&assessment),
        assessment,
    }
}

/// Always returns the same conflict-laden evidence, regardless of
/// query -- deliberately "bad news" (a real Conflict, real shape
/// diversity), used to prove that even disagreement-carrying evidence
/// never moves score/confidence/steps.
struct StubLiteratureEvidenceProvider;
impl LiteratureEvidenceProvider for StubLiteratureEvidenceProvider {
    fn route_evidence(
        &self,
        _target: &Composition,
        _route_family: RouteFamily,
        _precursors: &[Composition],
    ) -> std::result::Result<Option<LiteratureRouteEvidence>, ProviderError> {
        Ok(Some(conflicted_literature_evidence()))
    }
}

/// The opposite case from `conflicted_literature_evidence`: every
/// field is a clean, unanimous `Agreement`, no shape diversity. This
/// is the case most likely to be misread as "the corpus endorses this
/// temperature" if it were the one left with no disclosure warning at
/// all (pre-commit advisor review finding) -- so the warning must
/// still fire here too.
fn agreeing_literature_evidence() -> LiteratureRouteEvidence {
    let assessment = RouteObservationAssessment {
        target: composition(&[("Ba", 1.0), ("Ti", 1.0), ("O", 3.0)]),
        precursors: [
            composition(&[("Ba", 1.0), ("C", 1.0), ("O", 3.0)]),
            composition(&[("Ti", 1.0), ("O", 2.0)]),
        ]
        .into_iter()
        .collect(),
        route_family: RouteFamily::ConventionalSolidState,
        has_multiple_operation_shapes: false,
        observed_operation_counts: vec![1],
        step_groups: vec![StepGroupAssessment {
            key: StepGroupKey {
                heating_operation_count: 1,
                operation_index: 0,
            },
            source_dois: vec!["10.1/a".to_string(), "10.1/b".to_string()],
            temperature: CrossDoiFieldStatus::Agreement {
                value: crate::process::TemperatureRange::new(900.0, 900.0).unwrap(),
                source_dois: vec!["10.1/a".to_string(), "10.1/b".to_string()],
            },
            duration: CrossDoiFieldStatus::Unresolved,
            atmosphere: CrossDoiFieldStatus::InsufficientIndependentSources,
        }],
    };
    LiteratureRouteEvidence {
        limitations: crate::literature_evidence::literature_evidence_limitations(&assessment),
        assessment,
    }
}

struct AgreeingLiteratureEvidenceProvider;
impl LiteratureEvidenceProvider for AgreeingLiteratureEvidenceProvider {
    fn route_evidence(
        &self,
        _target: &Composition,
        _route_family: RouteFamily,
        _precursors: &[Composition],
    ) -> std::result::Result<Option<LiteratureRouteEvidence>, ProviderError> {
        Ok(Some(agreeing_literature_evidence()))
    }
}

struct FailingLiteratureEvidenceProvider;
impl LiteratureEvidenceProvider for FailingLiteratureEvidenceProvider {
    fn route_evidence(
        &self,
        _target: &Composition,
        _route_family: RouteFamily,
        _precursors: &[Composition],
    ) -> std::result::Result<Option<LiteratureRouteEvidence>, ProviderError> {
        Err(ProviderError::Unavailable("simulated outage".to_string()))
    }
}

/// Records every `(route_family)` it was ever asked about -- a test
/// that only checks `literature_evidence.is_none()` for a
/// Mechanochemical plan would pass even if the call-site guard were
/// deleted, since a real corpus-backed provider also returns nothing
/// for that route family; this makes the guard itself the thing under
/// test, not just its typical outcome. `Rc<RefCell<_>>`, not a bare
/// `RefCell`, so the test can keep its own handle to read the log
/// after the provider itself has been moved into the `Planner`.
struct RecordingLiteratureEvidenceProvider {
    queried_route_families: std::rc::Rc<std::cell::RefCell<Vec<RouteFamily>>>,
}
impl LiteratureEvidenceProvider for RecordingLiteratureEvidenceProvider {
    fn route_evidence(
        &self,
        _target: &Composition,
        route_family: RouteFamily,
        _precursors: &[Composition],
    ) -> std::result::Result<Option<LiteratureRouteEvidence>, ProviderError> {
        self.queried_route_families.borrow_mut().push(route_family);
        Ok(None)
    }
}

#[test]
fn no_provider_leaves_literature_evidence_none_on_every_plan() {
    let report = Planner::builder(barium_titanate_catalog(), generous_config())
        .build()
        .plan(&barium_titanate_target(), "2026-08-14T00:00:00Z")
        .unwrap();
    assert!(!report.plans.is_empty());
    assert!(report.plans.iter().all(|p| p.literature_evidence.is_none()));
}

#[test]
fn literature_evidence_provider_attaches_evidence_without_changing_score_or_steps() {
    let target = barium_titanate_target();
    let baseline = Planner::builder(barium_titanate_catalog(), generous_config())
        .build()
        .plan(&target, "2026-08-14T00:00:00Z")
        .unwrap();
    let with_evidence = Planner::builder(barium_titanate_catalog(), generous_config())
        .literature_evidence_provider(StubLiteratureEvidenceProvider)
        .build()
        .plan(&target, "2026-08-14T00:00:00Z")
        .unwrap();

    assert_eq!(baseline.plans.len(), with_evidence.plans.len());
    let mut any_conventional_solid_state = false;
    for (before, after) in baseline.plans.iter().zip(with_evidence.plans.iter()) {
        assert_eq!(before.plan_id, after.plan_id);
        assert_eq!(
            before.score, after.score,
            "a configured LiteratureEvidenceProvider must never change score"
        );
        assert_eq!(
            before.confidence, after.confidence,
            "a configured LiteratureEvidenceProvider must never change confidence"
        );
        assert_eq!(
            before.steps, after.steps,
            "a configured LiteratureEvidenceProvider must never auto-fill ProcessStep fields"
        );
        assert!(before.literature_evidence.is_none());
        if after.route_family == RouteFamily::ConventionalSolidState {
            any_conventional_solid_state = true;
            assert!(
                after.literature_evidence.is_some(),
                "the stub provider always returns evidence for ConventionalSolidState"
            );
            assert!(
                after
                    .warnings
                    .iter()
                    .any(|w| w.message.contains("literature evidence")
                        && w.message.contains("independent DOI")),
                "a Conflict-carrying evidence must surface a disclosure warning: {:?}",
                after.warnings
            );
        } else {
            assert!(
                after.literature_evidence.is_none(),
                "literature evidence must never be attached to a non-ConventionalSolidState plan"
            );
        }
    }
    assert!(
        any_conventional_solid_state,
        "test setup must actually exercise the ConventionalSolidState path"
    );

    // Ranking order itself (not just per-plan score) must also be
    // identical -- score equality alone wouldn't catch a change to
    // the *order* plans are placed in.
    let baseline_order: Vec<&str> = baseline
        .plans
        .iter()
        .map(|p| p.plan_id.0.as_str())
        .collect();
    let with_evidence_order: Vec<&str> = with_evidence
        .plans
        .iter()
        .map(|p| p.plan_id.0.as_str())
        .collect();
    assert_eq!(baseline_order, with_evidence_order);
}

#[test]
fn clean_agreement_still_surfaces_a_disclosure_warning() {
    let report = Planner::builder(barium_titanate_catalog(), generous_config())
        .literature_evidence_provider(AgreeingLiteratureEvidenceProvider)
        .build()
        .plan(&barium_titanate_target(), "2026-08-14T00:00:00Z")
        .unwrap();

    let mut any_conventional_solid_state = false;
    for plan in &report.plans {
        if plan.route_family != RouteFamily::ConventionalSolidState {
            continue;
        }
        any_conventional_solid_state = true;
        assert!(plan.literature_evidence.is_some());
        assert!(
            plan.warnings
                .iter()
                .any(|w| w.message.contains("literature evidence")
                    && w.message.contains("independent DOI")),
            "a clean, unanimous Agreement must still surface a disclosure warning -- \
            otherwise it's the one case that silently reads as endorsement: {:?}",
            plan.warnings
        );
    }
    assert!(
        any_conventional_solid_state,
        "test setup must actually exercise the ConventionalSolidState path"
    );
}

#[test]
fn literature_evidence_provider_failure_degrades_to_a_warning() {
    let report = Planner::builder(barium_titanate_catalog(), generous_config())
        .literature_evidence_provider(FailingLiteratureEvidenceProvider)
        .build()
        .plan(&barium_titanate_target(), "2026-08-14T00:00:00Z")
        .unwrap();

    assert!(!report.plans.is_empty());
    let mut any_conventional_solid_state = false;
    for plan in &report.plans {
        assert!(plan.literature_evidence.is_none());
        // Only ConventionalSolidState plans ever call the provider at
        // all (the Mechanochemical call-site guard) -- a Mechanochemical
        // plan correctly has no such warning, since it was never asked.
        if plan.route_family == RouteFamily::ConventionalSolidState {
            any_conventional_solid_state = true;
            assert!(
                plan.warnings
                    .iter()
                    .any(|w| w.message.contains("literature evidence provider failed")),
                "expected the provider failure reflected as a warning: {:?}",
                plan.warnings
            );
        }
    }
    assert!(
        any_conventional_solid_state,
        "test setup must actually exercise the ConventionalSolidState path"
    );
}

#[test]
fn literature_evidence_provider_is_never_asked_about_mechanochemical() {
    let log = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let recorder = RecordingLiteratureEvidenceProvider {
        queried_route_families: log.clone(),
    };
    let report = Planner::builder(barium_titanate_catalog(), generous_config())
        .literature_evidence_provider(recorder)
        .build()
        .plan(&barium_titanate_target(), "2026-08-14T00:00:00Z")
        .unwrap();

    // Sanity: this target really does produce Mechanochemical plans
    // too (Phase 12's unconditional route-family applicability), so
    // the absence of a Mechanochemical query below is a real
    // guard-is-working signal, not a vacuous "nothing to ask about."
    assert!(
        report
            .plans
            .iter()
            .any(|p| p.route_family == RouteFamily::Mechanochemical)
    );
    let queried = log.borrow();
    assert!(
        !queried.is_empty(),
        "the recorder must have been called at least once (for ConventionalSolidState)"
    );
    assert!(
        queried
            .iter()
            .all(|&rf| rf == RouteFamily::ConventionalSolidState),
        "the literature evidence provider must never be asked about a route family other \
        than ConventionalSolidState: {queried:?}"
    );
}

// Phase 26: PriorExperimentEvidenceProvider wiring. Ungated (the
// trait and its types are always compiled), mirroring the
// literature-evidence tests above -- but unlike that provider, this
// one is deliberately *not* restricted to ConventionalSolidState
// (route_family is already part of the match key, so cross-family
// leakage can't happen regardless of which route families it's
// asked about).

fn sample_execution_record(
    route_family: RouteFamily,
    outcome: crate::execution_record::SynthesisOutcome,
) -> crate::execution_record::SynthesisExecutionRecord {
    use crate::execution_record::{
        EXECUTION_RECORD_SCHEMA_VERSION, ExecutionCharacterization, ExecutionProvenance,
        PlanIdentity,
    };

    crate::execution_record::SynthesisExecutionRecord {
        schema_version: EXECUTION_RECORD_SCHEMA_VERSION.to_string(),
        plan_identity: PlanIdentity {
            plan_id: PlanId("plan-test".to_string()),
            route_family,
            target_composition: composition(&[("Ba", 1.0), ("Ti", 1.0), ("O", 3.0)]),
            precursor_compositions: [
                composition(&[("Ba", 1.0), ("C", 1.0), ("O", 3.0)]),
                composition(&[("Ti", 1.0), ("O", 2.0)]),
            ]
            .into_iter()
            .collect(),
        },
        commercial_catalog_source: None,
        selected_commercial_offers: Vec::new(),
        actual_precursor_amounts: Vec::new(),
        actual_process_conditions: Vec::new(),
        deviations_from_plan: Vec::new(),
        outcome,
        characterization: ExecutionCharacterization {
            phase_purity_fraction: None,
            yield_fraction: None,
            xrd_reference: None,
            measurement_method: None,
        },
        operator_notes: None,
        experiment_date: None,
        batch_id: None,
        provenance: ExecutionProvenance {
            gugen_version: "0.0.0-test".to_string(),
            recorded_by: None,
            recorded_at: "2026-08-14T00:00:00Z".to_string(),
        },
    }
}

fn sample_prior_experiment_evidence(route_family: RouteFamily) -> PriorExperimentEvidence {
    use crate::execution_record::SynthesisOutcome;
    PriorExperimentEvidence {
        records: vec![
            sample_execution_record(route_family, SynthesisOutcome::TargetPhaseObtained),
            sample_execution_record(route_family, SynthesisOutcome::TargetPhaseObtained),
            sample_execution_record(route_family, SynthesisOutcome::CompetingPhaseObserved),
        ],
    }
}

/// Always returns 3 matching records (2 `TargetPhaseObtained`, 1
/// `CompetingPhaseObserved`), regardless of query -- used to prove
/// the disclosure warning fires and never changes score/steps.
struct StubPriorExperimentEvidenceProvider;
impl PriorExperimentEvidenceProvider for StubPriorExperimentEvidenceProvider {
    fn prior_experiments(
        &self,
        _target: &Composition,
        route_family: RouteFamily,
        _precursors: &[Composition],
    ) -> std::result::Result<Option<PriorExperimentEvidence>, ProviderError> {
        Ok(Some(sample_prior_experiment_evidence(route_family)))
    }
}

struct FailingPriorExperimentEvidenceProvider;
impl PriorExperimentEvidenceProvider for FailingPriorExperimentEvidenceProvider {
    fn prior_experiments(
        &self,
        _target: &Composition,
        _route_family: RouteFamily,
        _precursors: &[Composition],
    ) -> std::result::Result<Option<PriorExperimentEvidence>, ProviderError> {
        Err(ProviderError::Unavailable("simulated outage".to_string()))
    }
}

#[test]
fn no_prior_experiment_evidence_without_a_provider() {
    let report = Planner::builder(barium_titanate_catalog(), generous_config())
        .build()
        .plan(&barium_titanate_target(), "2026-08-14T00:00:00Z")
        .unwrap();
    assert!(!report.plans.is_empty());
    assert!(
        report
            .plans
            .iter()
            .all(|p| p.prior_experiment_evidence.is_none())
    );
}

#[test]
fn prior_experiment_evidence_provider_attaches_evidence_without_changing_score_or_steps() {
    let target = barium_titanate_target();
    let baseline = Planner::builder(barium_titanate_catalog(), generous_config())
        .build()
        .plan(&target, "2026-08-14T00:00:00Z")
        .unwrap();
    let with_evidence = Planner::builder(barium_titanate_catalog(), generous_config())
        .prior_experiment_evidence_provider(StubPriorExperimentEvidenceProvider)
        .build()
        .plan(&target, "2026-08-14T00:00:00Z")
        .unwrap();

    assert_eq!(baseline.plans.len(), with_evidence.plans.len());
    for (before, after) in baseline.plans.iter().zip(with_evidence.plans.iter()) {
        assert_eq!(before.plan_id, after.plan_id);
        assert_eq!(
            before.score, after.score,
            "a configured PriorExperimentEvidenceProvider must never change score"
        );
        assert_eq!(
            before.confidence, after.confidence,
            "a configured PriorExperimentEvidenceProvider must never change confidence"
        );
        assert_eq!(
            before.steps, after.steps,
            "a configured PriorExperimentEvidenceProvider must never auto-fill ProcessStep \
            fields"
        );
        assert!(before.prior_experiment_evidence.is_none());
        assert!(
            after.prior_experiment_evidence.is_some(),
            "the stub provider always returns evidence, for every route family"
        );
        assert!(
            after
                .warnings
                .iter()
                .any(|w| w.message.contains("prior experiment")
                    && w.message.contains("not a success rate")),
            "a match must surface a disclosure warning: {:?}",
            after.warnings
        );
    }

    let baseline_order: Vec<&str> = baseline
        .plans
        .iter()
        .map(|p| p.plan_id.0.as_str())
        .collect();
    let with_evidence_order: Vec<&str> = with_evidence
        .plans
        .iter()
        .map(|p| p.plan_id.0.as_str())
        .collect();
    assert_eq!(baseline_order, with_evidence_order);
}

#[test]
fn prior_experiment_evidence_surfaced_for_mechanochemical_plans() {
    let report = Planner::builder(barium_titanate_catalog(), generous_config())
        .prior_experiment_evidence_provider(StubPriorExperimentEvidenceProvider)
        .build()
        .plan(&barium_titanate_target(), "2026-08-14T00:00:00Z")
        .unwrap();

    assert!(
        report
            .plans
            .iter()
            .any(|p| p.route_family == RouteFamily::Mechanochemical),
        "test setup must actually exercise the Mechanochemical path"
    );
    assert!(
        report
            .plans
            .iter()
            .all(|p| p.prior_experiment_evidence.is_some()),
        "unlike literature evidence, prior-experiment evidence is not restricted to \
        ConventionalSolidState -- every plan must have it here"
    );
}

#[test]
fn prior_experiment_evidence_provider_failure_degrades_to_a_warning() {
    let report = Planner::builder(barium_titanate_catalog(), generous_config())
        .prior_experiment_evidence_provider(FailingPriorExperimentEvidenceProvider)
        .build()
        .plan(&barium_titanate_target(), "2026-08-14T00:00:00Z")
        .unwrap();

    assert!(!report.plans.is_empty());
    for plan in &report.plans {
        assert!(plan.prior_experiment_evidence.is_none());
        assert!(
            plan.warnings.iter().any(|w| w
                .message
                .contains("prior experiment evidence provider failed")),
            "expected the provider failure reflected as a warning: {:?}",
            plan.warnings
        );
    }
}

#[test]
fn prior_experiment_warning_never_claims_a_success_rate() {
    let report = Planner::builder(barium_titanate_catalog(), generous_config())
        .prior_experiment_evidence_provider(StubPriorExperimentEvidenceProvider)
        .build()
        .plan(&barium_titanate_target(), "2026-08-14T00:00:00Z")
        .unwrap();

    let mut checked_any = false;
    for plan in &report.plans {
        for warning in plan
            .warnings
            .iter()
            .filter(|w| w.message.contains("prior experiment"))
        {
            checked_any = true;
            assert!(warning.message.contains("not a success rate"));
            assert!(
                !warning.message.contains('%'),
                "must never render as a percentage: {}",
                warning.message
            );
        }
    }
    assert!(checked_any, "test setup must actually surface a warning");
}
