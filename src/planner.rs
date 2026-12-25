use crate::composition::Element;
use crate::condition_precedents::ProcessPrecedent;
use crate::config::PlanningConfig;
use crate::error::{ProviderError, Result};
use crate::precursor::{
    AcceptedPrecursorSet, PrecursorId, PrecursorSelection, search_precursor_sets,
};
use crate::process::{ProcessTemplateResult, RouteFamily, applicable_route_family_templates};
use crate::provenance::PlanningProvenance;
use crate::provider::{
    LiteratureEvidenceProvider, PrecursorCatalog, PriorExperimentEvidenceProvider,
    ProcessEvidenceProvider, RouteSuitabilityProvider, ThermodynamicProvider,
};
use crate::reaction::{BalancedReaction, CompetingPhase, ReactionEnergy, ThermodynamicConditions};
use crate::rejection::{RejectedCandidate, RejectionCode};
use crate::report::{
    ApplicabilityAssessment, ApplicabilityLevel, NotRecommendedPlan, PlanId, PlanningWarning,
    SCHEMA_VERSION, SynthesisPlan, SynthesisPlanningReport, TargetSummary, UnresolvedRequirement,
    WarningSeverity,
};
use crate::route_suitability::{
    RouteRecommendation, RouteSuitabilityAssessment, SuitabilityVerdict, derive_recommendation,
};
use crate::score::{ranking_weights_digest, score_plan};
use crate::target::TargetSpecification;

mod enrichment;
use enrichment::{
    competing_phase_evidence, literature_route_evidence, precedent_evidence,
    prior_experiment_route_evidence, reaction_energy_evidence, route_suitability_assessments,
};

/// Orchestrates every subsystem built in Phases 2-5 into the single public
/// entry point AGENTS.md §18 illustrates: catalog lookup, bounded precursor
/// search, process templating, and scoring, assembled into one
/// [`SynthesisPlanningReport`].
///
/// `thermodynamic_provider` and `process_evidence_provider` are optional
/// (AGENTS.md §18's `Planner::offline_minimal`); `catalog` is not, since
/// there is nothing to plan from without it. A failure from either optional
/// provider degrades to a `PlanningWarning` on the affected plan rather
/// than failing the whole report (AGENTS.md §21.5); a catalog failure
/// propagates, since planning cannot proceed without one at all.
pub struct Planner {
    catalog: Box<dyn PrecursorCatalog>,
    thermodynamic_provider: Option<Box<dyn ThermodynamicProvider>>,
    process_evidence_provider: Option<Box<dyn ProcessEvidenceProvider>>,
    route_suitability_provider: Option<Box<dyn RouteSuitabilityProvider>>,
    literature_evidence_provider: Option<Box<dyn LiteratureEvidenceProvider>>,
    prior_experiment_evidence_provider: Option<Box<dyn PriorExperimentEvidenceProvider>>,
    config: PlanningConfig,
}

/// Builds a [`Planner`] with any combination of its 5 optional providers
/// (v0.5.0, Phase 23B) -- `catalog`/`config` are required up front (there is
/// nothing to plan from without a catalog), each provider is attached by
/// name in any order or combination, and `build()` is infallible (no
/// constructor, named or builder, performs any validation beyond field
/// assignment). The crate's first builder pattern; created because the 5
/// named constructors below only covered 3 of the real 2+-optional-provider
/// combinations.
pub struct PlannerBuilder {
    catalog: Box<dyn PrecursorCatalog>,
    config: PlanningConfig,
    thermodynamic_provider: Option<Box<dyn ThermodynamicProvider>>,
    process_evidence_provider: Option<Box<dyn ProcessEvidenceProvider>>,
    route_suitability_provider: Option<Box<dyn RouteSuitabilityProvider>>,
    literature_evidence_provider: Option<Box<dyn LiteratureEvidenceProvider>>,
    prior_experiment_evidence_provider: Option<Box<dyn PriorExperimentEvidenceProvider>>,
}

impl PlannerBuilder {
    pub fn thermodynamic_provider(
        mut self,
        provider: impl ThermodynamicProvider + 'static,
    ) -> Self {
        self.thermodynamic_provider = Some(Box::new(provider));
        self
    }

    pub fn process_evidence_provider(
        mut self,
        provider: impl ProcessEvidenceProvider + 'static,
    ) -> Self {
        self.process_evidence_provider = Some(Box::new(provider));
        self
    }

    pub fn route_suitability_provider(
        mut self,
        provider: impl RouteSuitabilityProvider + 'static,
    ) -> Self {
        self.route_suitability_provider = Some(Box::new(provider));
        self
    }

    pub fn literature_evidence_provider(
        mut self,
        provider: impl LiteratureEvidenceProvider + 'static,
    ) -> Self {
        self.literature_evidence_provider = Some(Box::new(provider));
        self
    }

    pub fn prior_experiment_evidence_provider(
        mut self,
        provider: impl PriorExperimentEvidenceProvider + 'static,
    ) -> Self {
        self.prior_experiment_evidence_provider = Some(Box::new(provider));
        self
    }

    pub fn build(self) -> Planner {
        Planner {
            catalog: self.catalog,
            thermodynamic_provider: self.thermodynamic_provider,
            process_evidence_provider: self.process_evidence_provider,
            route_suitability_provider: self.route_suitability_provider,
            literature_evidence_provider: self.literature_evidence_provider,
            prior_experiment_evidence_provider: self.prior_experiment_evidence_provider,
            config: self.config,
        }
    }
}

impl Planner {
    /// Starts a [`PlannerBuilder`] -- the general construction path,
    /// covering any combination of the 5 optional providers (v0.5.0,
    /// Phase 23B). Superseded the 5 named constructors below, none of
    /// which covered the real 2+-optional-provider combination space; kept
    /// as `#[deprecated]` wrappers around this builder for one release.
    pub fn builder(
        catalog: impl PrecursorCatalog + 'static,
        config: PlanningConfig,
    ) -> PlannerBuilder {
        PlannerBuilder {
            catalog: Box::new(catalog),
            config,
            thermodynamic_provider: None,
            process_evidence_provider: None,
            route_suitability_provider: None,
            literature_evidence_provider: None,
            prior_experiment_evidence_provider: None,
        }
    }

    /// Full configuration: a catalog plus both optional providers.
    #[deprecated(
        since = "0.5.0",
        note = "use Planner::builder(catalog, config).process_evidence_provider(p).thermodynamic_provider(t).build() instead"
    )]
    pub fn new(
        catalog: impl PrecursorCatalog + 'static,
        process_evidence_provider: impl ProcessEvidenceProvider + 'static,
        thermodynamic_provider: impl ThermodynamicProvider + 'static,
        config: PlanningConfig,
    ) -> Self {
        Self::builder(catalog, config)
            .process_evidence_provider(process_evidence_provider)
            .thermodynamic_provider(thermodynamic_provider)
            .build()
    }

    /// Catalog only -- no thermodynamic or process-evidence provider.
    /// AGENTS.md §18: "providerがなくても最低限のstoichiometric planningを
    /// 実行できる構成" -- but conditions are still never fabricated to make
    /// up for the missing providers; they stay unresolved instead.
    #[deprecated(
        since = "0.5.0",
        note = "use Planner::builder(catalog, config).build() instead"
    )]
    pub fn offline_minimal(
        catalog: impl PrecursorCatalog + 'static,
        config: PlanningConfig,
    ) -> Self {
        Self::builder(catalog, config).build()
    }

    /// Catalog plus a process-evidence provider (e.g.
    /// `InMemoryLiteratureConditionProvider`, Phase 10) -- no thermodynamic
    /// provider. The one new two-provider combination Phase 10 needs; see
    /// `new`/`offline_minimal` for the other two.
    #[deprecated(
        since = "0.5.0",
        note = "use Planner::builder(catalog, config).process_evidence_provider(p).build() instead"
    )]
    pub fn with_process_evidence_provider(
        catalog: impl PrecursorCatalog + 'static,
        process_evidence_provider: impl ProcessEvidenceProvider + 'static,
        config: PlanningConfig,
    ) -> Self {
        Self::builder(catalog, config)
            .process_evidence_provider(process_evidence_provider)
            .build()
    }

    /// Catalog plus a route-suitability provider (e.g.
    /// `InMemoryRouteSuitabilityProvider`, Phase 15A) -- no thermodynamic or
    /// process-evidence provider. Mirrors `with_process_evidence_provider`'s
    /// shape; see `new`/`offline_minimal` for the other combinations.
    #[deprecated(
        since = "0.5.0",
        note = "use Planner::builder(catalog, config).route_suitability_provider(p).build() instead"
    )]
    pub fn with_route_suitability_provider(
        catalog: impl PrecursorCatalog + 'static,
        route_suitability_provider: impl RouteSuitabilityProvider + 'static,
        config: PlanningConfig,
    ) -> Self {
        Self::builder(catalog, config)
            .route_suitability_provider(route_suitability_provider)
            .build()
    }

    /// Catalog plus a literature-evidence provider (e.g.
    /// `LiteratureObservationCorpusProvider`, v0.4.0 Integration) -- no
    /// other optional provider. Mirrors `with_route_suitability_provider`'s
    /// shape; see `new`/`offline_minimal` for the other combinations. The
    /// resulting reports carry `SynthesisPlan.literature_evidence` but are
    /// otherwise identical to what `offline_minimal` alone would have
    /// produced -- score, confidence, ranking, and `steps` are unaffected
    /// by construction (`literature_evidence.rs`'s module doc comment).
    #[deprecated(
        since = "0.5.0",
        note = "use Planner::builder(catalog, config).literature_evidence_provider(p).build() instead"
    )]
    pub fn with_literature_evidence_provider(
        catalog: impl PrecursorCatalog + 'static,
        literature_evidence_provider: impl LiteratureEvidenceProvider + 'static,
        config: PlanningConfig,
    ) -> Self {
        Self::builder(catalog, config)
            .literature_evidence_provider(literature_evidence_provider)
            .build()
    }

    /// Plans for `target`, returning a complete report -- never a partial
    /// or panicking result for well-formed input (AGENTS.md §25).
    ///
    /// `execution_timestamp` is a parameter, not read from the system
    /// clock internally: `PlanningProvenance.execution_timestamp` is
    /// documented as caller-supplied precisely so the deterministic core
    /// never touches wall-clock time (AGENTS.md §25). This is one
    /// deliberate deviation from AGENTS.md §18's illustrative
    /// single-argument `plan(&target)` signature -- an unset provenance
    /// field would fail §29's "provenanceがある" completion criterion for
    /// every report the crate produces.
    pub fn plan(
        &self,
        target: &TargetSpecification,
        execution_timestamp: &str,
    ) -> Result<SynthesisPlanningReport> {
        let composition = &target.composition;
        let provenance = self.provenance(execution_timestamp);

        let contradictory = contradictory_elements(target);
        if !contradictory.is_empty() {
            return Ok(abstain(target, &contradictory, provenance));
        }

        let applicability = assess_applicability(target);
        let candidates = self
            .catalog
            .candidates_for(composition, &target.constraints)?;

        let mut warnings = Vec::new();
        if candidates.is_empty() {
            warnings.push(PlanningWarning {
                message: "the precursor catalog returned no candidates sharing any \
                    element with the target"
                    .to_string(),
                severity: WarningSeverity::Caution,
            });
        }

        // Phase 15A: computed once per report, independent of which
        // precursor sets get accepted below.
        let route_suitability = route_suitability_assessments(
            self.route_suitability_provider.as_deref(),
            composition,
            &mut warnings,
        );

        let outcome = search_precursor_sets(
            composition,
            &candidates,
            &target.constraints,
            &self.config.search_budget,
        )?;

        // `competing_phases` is a target-only query -- its answer cannot
        // vary across `accepted`/route-family iterations below, since
        // `composition` is fixed for this whole `plan()` call. Computed
        // once here (previously: once per (accepted, route_family) pair,
        // a known, accepted inefficiency the ROADMAP recorded) and reused
        // by every iteration. Gated on a non-empty accepted set, matching
        // the pre-fix call site's own scope (it lived inside `for accepted
        // in &outcome.accepted`) -- an empty search result must still make
        // zero provider calls, not one, since nothing below will ever read
        // this value.
        let competing_phases_cache: Option<
            std::result::Result<Vec<CompetingPhase>, ProviderError>,
        > = if outcome.accepted.is_empty() {
            None
        } else {
            self.thermodynamic_provider
                .as_ref()
                .map(|provider| provider.competing_phases(composition))
        };

        let mut plans: Vec<SynthesisPlan> = Vec::with_capacity(outcome.accepted.len());
        for accepted in &outcome.accepted {
            // Phase 12: one accepted precursor set can now produce a plan
            // under more than one route family (e.g. ConventionalSolidState
            // and Mechanochemical both apply unconditionally). Each gets its
            // own full pass through provider lookups below.
            //
            // `reaction_energy` depends only on `accepted.reaction` (fixed
            // `ThermodynamicConditions::default()`), not on which route
            // family's template is being scored, so it's computed once per
            // `accepted` here and reused across every route family sharing
            // it -- closes the other half of the same known inefficiency
            // `competing_phases_cache` above closes; process-evidence
            // provider calls further below still run once per route family,
            // deliberately not touched by this change (out of the scope
            // ROADMAP recorded for this fix).
            let reaction_energy_cache: Option<
                std::result::Result<Option<ReactionEnergy>, ProviderError>,
            > = self.thermodynamic_provider.as_ref().map(|provider| {
                provider.reaction_energy(&accepted.reaction, &ThermodynamicConditions::default())
            });

            // `precursors` and `precedents` both depend only on `accepted`
            // (via `accepted.precursors`/`accepted.reaction.reactants()`),
            // not on which route family's template is being scored -- same
            // reasoning as `reaction_energy_cache` above, now extended
            // (v0.5.0, Phase 23C) to close the "process-evidence provider
            // calls still run once per route family" gap that same fix
            // deliberately left open at the time.
            let precursors: Vec<PrecursorSelection> = accepted
                .precursors
                .iter()
                .zip(accepted.reaction.reactants())
                .map(|(id, species)| PrecursorSelection {
                    precursor: id.clone(),
                    formula_units: species.coefficient(),
                })
                .collect();
            let precedents_cache: Option<
                std::result::Result<Vec<ProcessPrecedent>, ProviderError>,
            > = self
                .process_evidence_provider
                .as_ref()
                .map(|provider| provider.precedents(target, &precursors));

            let context = PrecursorSetContext {
                target,
                applicability: &applicability,
                accepted,
                precursors: &precursors,
                reaction_energy: reaction_energy_cache.as_ref(),
                competing_phases: competing_phases_cache.as_ref(),
                precedents: precedents_cache.as_ref(),
            };
            for template in applicable_route_family_templates(composition, accepted) {
                plans.push(self.build_plan(&context, template));
            }
        }

        finalize_report(ReportFinalizationInput {
            target,
            applicability,
            route_suitability,
            plans,
            rejected_candidates: outcome.rejected,
            warnings,
            provenance,
            max_plans: self.config.search_budget.max_plans_returned,
        })
    }

    /// One route-family template applied to one accepted precursor set.
    fn build_plan(
        &self,
        context: &PrecursorSetContext<'_>,
        mut template: ProcessTemplateResult,
    ) -> SynthesisPlan {
        let target = context.target;
        let composition = &target.composition;
        let accepted = context.accepted;
        let mut evidence = std::mem::take(&mut template.evidence);
        let mut provider_warnings = Vec::new();
        let mut condition_conflicts = Vec::new();
        let process_evidence_provider_consulted = self.process_evidence_provider.is_some();

        if let (Some(cached_energy), Some(cached_phases)) =
            (context.reaction_energy, context.competing_phases)
        {
            reaction_energy_evidence(cached_energy, &mut evidence, &mut provider_warnings);
            competing_phase_evidence(
                cached_phases,
                &accepted.reaction,
                &mut evidence,
                &mut provider_warnings,
            );
        }

        if let Some(cached_precedents) = context.precedents {
            condition_conflicts = precedent_evidence(
                cached_precedents,
                &mut template.steps,
                &mut evidence,
                &mut provider_warnings,
            );
        }

        let assessment = score_plan(
            composition,
            context.applicability,
            Some(&accepted.reaction),
            &template.steps,
            &evidence,
            process_evidence_provider_consulted,
            &condition_conflicts,
            template.route_family,
            &self.config.ranking_weights,
        );

        // Both looked up only after `score_plan` has returned: neither is
        // ever a scoring input.
        let literature_evidence = literature_route_evidence(
            self.literature_evidence_provider.as_deref(),
            composition,
            template.route_family,
            &accepted.reaction,
            &mut provider_warnings,
        );
        let prior_experiment_evidence = prior_experiment_route_evidence(
            self.prior_experiment_evidence_provider.as_deref(),
            composition,
            template.route_family,
            &accepted.reaction,
            &mut provider_warnings,
        );

        let mut plan_warnings = template.warnings;
        plan_warnings.extend(assessment.warnings);
        plan_warnings.extend(provider_warnings);

        SynthesisPlan {
            plan_id: derive_plan_id(
                &accepted.precursors,
                &accepted.reaction,
                template.route_family,
            ),
            route_family: template.route_family,
            precursors: context.precursors.to_vec(),
            balanced_reaction: Some(accepted.reaction.clone()),
            steps: template.steps,
            score: assessment.score,
            confidence: assessment.confidence,
            applicability: assessment.applicability,
            evidence,
            warnings: plan_warnings,
            assumptions: assessment.assumptions,
            unresolved: assessment.unresolved,
            manual_review_required: assessment.manual_review_required,
            literature_evidence,
            prior_experiment_evidence,
        }
    }

    fn provenance(&self, execution_timestamp: &str) -> PlanningProvenance {
        PlanningProvenance {
            gugen_version: PlanningProvenance::gugen_version().to_string(),
            build_identifier: None,
            schema_version: SCHEMA_VERSION,
            chematic_crystal_version: None,
            mikiwame_version: None,
            precursor_catalog_version: None,
            thermodynamic_provider_version: None,
            process_template_version: None,
            ranking_config_digest: Some(ranking_weights_digest(&self.config.ranking_weights)),
            execution_timestamp: execution_timestamp.to_string(),
            deterministic_seed: self.config.deterministic_seed,
            enabled_features: enabled_features(),
        }
    }
}

/// What every route-family plan for one accepted precursor set shares,
/// including provider answers already fetched once for that set.
struct PrecursorSetContext<'a> {
    target: &'a TargetSpecification,
    applicability: &'a ApplicabilityAssessment,
    accepted: &'a AcceptedPrecursorSet,
    precursors: &'a [PrecursorSelection],
    reaction_energy: Option<&'a std::result::Result<Option<ReactionEnergy>, ProviderError>>,
    competing_phases: Option<&'a std::result::Result<Vec<CompetingPhase>, ProviderError>>,
    precedents: Option<&'a std::result::Result<Vec<ProcessPrecedent>, ProviderError>>,
}

/// Inputs to the final, non-provider-dependent report assembly phase.
struct ReportFinalizationInput<'a> {
    target: &'a TargetSpecification,
    applicability: ApplicabilityAssessment,
    route_suitability: Vec<RouteSuitabilityAssessment>,
    plans: Vec<SynthesisPlan>,
    rejected_candidates: Vec<RejectedCandidate>,
    warnings: Vec<PlanningWarning>,
    provenance: PlanningProvenance,
    max_plans: usize,
}

/// Applies route-suitability filtering, deterministic ranking, and the report
/// result budget after candidate plans have been built. Keeping this phase
/// separate makes it harder for evidence/provider changes to accidentally
/// alter the finalization contract.
fn finalize_report(input: ReportFinalizationInput<'_>) -> Result<SynthesisPlanningReport> {
    let ReportFinalizationInput {
        target,
        applicability,
        route_suitability,
        mut plans,
        mut rejected_candidates,
        warnings,
        provenance,
        max_plans,
    } = input;
    // Phase 15B: exclude NotRecommended plans before applying the output
    // budget, so the overflow warning cannot misdescribe an excluded plan.
    let mut not_recommended = Vec::new();
    if !route_suitability.is_empty() {
        let mut kept = Vec::with_capacity(plans.len());
        for plan in plans {
            let assessment = route_suitability
                .iter()
                .find(|assessment| assessment.route_family == plan.route_family);
            match assessment {
                Some(assessment)
                    if derive_recommendation(assessment) == RouteRecommendation::NotRecommended =>
                {
                    let contradicting_findings = assessment
                        .findings
                        .iter()
                        .filter(|finding| finding.verdict == SuitabilityVerdict::Contradicts)
                        .cloned()
                        .collect();
                    not_recommended.push(NotRecommendedPlan {
                        plan,
                        contradicting_findings,
                    });
                }
                _ => kept.push(plan),
            }
        }
        plans = kept;
    }

    let unresolved = if plans.is_empty() && !not_recommended.is_empty() {
        vec![UnresolvedRequirement {
            description: "route selection".to_string(),
            reason: format!(
                "every generated plan ({} total) was excluded as NotRecommended by \
                route-suitability findings with strong, uncontested contradicting \
                evidence -- see not_recommended for the specific plans and findings; \
                an explicit abstention, not an absence of valid chemistry",
                not_recommended.len()
            ),
        }]
    } else {
        Vec::new()
    };

    // Deterministic descending rank; ties break on plan_id.
    plans.sort_by(|left, right| {
        right
            .score
            .total_ranking_score
            .value()
            .partial_cmp(&left.score.total_ranking_score.value())
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.plan_id.0.cmp(&right.plan_id.0))
    });

    let overflow = plans.len().saturating_sub(max_plans);
    if overflow > 0 {
        rejected_candidates.push(RejectedCandidate {
            precursors: vec![],
            reason_codes: vec![RejectionCode::SearchBudgetExhausted],
            explanation: format!(
                "{overflow} additional valid plan(s) were found but are not included: only the \
                top {max_plans} by total_ranking_score are returned \
                (SearchBudget::max_plans_returned)"
            ),
        });
    }
    plans.truncate(max_plans);

    Ok(SynthesisPlanningReport {
        schema_version: SCHEMA_VERSION,
        target: TargetSummary {
            composition: target.composition.clone(),
            structure_present: target.structure.is_some(),
            desired_phase: target
                .desired_phase
                .as_ref()
                .map(|phase| phase.phase_name.clone()),
        },
        applicability,
        route_suitability,
        plans,
        not_recommended,
        rejected_candidates,
        unresolved,
        warnings,
        provenance,
    })
}

fn enabled_features() -> Vec<String> {
    let mut features = Vec::new();
    if cfg!(feature = "serde") {
        features.push("serde".to_string());
    }
    if cfg!(feature = "clap") {
        features.push("clap".to_string());
    }
    if cfg!(feature = "mikiwame") {
        features.push("mikiwame".to_string());
    }
    if cfg!(feature = "chematic_crystal") {
        features.push("chematic_crystal".to_string());
    }
    if cfg!(feature = "materials_project") {
        features.push("materials_project".to_string());
    }
    if cfg!(feature = "literature_corpus") {
        features.push("literature_corpus".to_string());
    }
    features
}

/// Target elements that `constraints.forbidden_elements` also forbids --
/// self-contradictory input no plan can ever satisfy (AGENTS.md §26 Phase
/// 6 "invalid target handling"). Distinct from "no candidates cover the
/// target," which is a catalog-coverage outcome, not a domain judgment.
fn contradictory_elements(target: &TargetSpecification) -> Vec<Element> {
    target
        .composition
        .elements()
        .filter(|e| target.constraints.forbidden_elements.contains(e))
        .collect()
}

fn abstain(
    target: &TargetSpecification,
    contradictory: &[Element],
    provenance: PlanningProvenance,
) -> SynthesisPlanningReport {
    let symbols = contradictory
        .iter()
        .map(Element::symbol)
        .collect::<Vec<_>>()
        .join(", ");
    SynthesisPlanningReport {
        schema_version: SCHEMA_VERSION,
        target: TargetSummary {
            composition: target.composition.clone(),
            structure_present: target.structure.is_some(),
            desired_phase: target.desired_phase.as_ref().map(|p| p.phase_name.clone()),
        },
        applicability: ApplicabilityAssessment {
            level: ApplicabilityLevel::OutOfDomain,
            rationale: vec![format!(
                "target composition requires element(s) {symbols} that \
                PlanningConstraints.forbidden_elements also forbids -- no plan can \
                ever satisfy both"
            )],
        },
        // Abstained before any route family was ever considered -- no
        // suitability assessment to report, same reasoning as `plans: []`.
        route_suitability: vec![],
        plans: vec![],
        not_recommended: vec![],
        rejected_candidates: vec![],
        unresolved: vec![UnresolvedRequirement {
            description: "planning".to_string(),
            reason: format!(
                "target and constraints are self-contradictory over element(s) {symbols}"
            ),
        }],
        warnings: vec![],
        provenance,
    }
}

/// Content-derived, not position-derived (AGENTS.md §20: "plan IDを決定的
/// にする"): the same precursor set, reaction, and route family always get
/// the same id regardless of where it lands in ranked order or catalog
/// insertion order. `route_family` is part of the hash (Phase 12): since
/// Phase 12, the same accepted precursor set can produce a plan under more
/// than one route family, and those are different plans that must not
/// collide on `plan_id`.
fn derive_plan_id(
    precursors: &[PrecursorId],
    reaction: &BalancedReaction,
    route_family: RouteFamily,
) -> PlanId {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut ids: Vec<&str> = precursors.iter().map(|p| p.0.as_str()).collect();
    ids.sort_unstable();
    for id in &ids {
        id.hash(&mut hasher);
    }
    for species in reaction.reactants().iter().chain(reaction.products()) {
        for (element, amount) in species.composition.iter() {
            element.symbol().hash(&mut hasher);
            amount.to_bits().hash(&mut hasher);
        }
        species.coefficient().hash(&mut hasher);
    }
    format!("{route_family:?}").hash(&mut hasher);
    PlanId(format!("plan-{:016x}", hasher.finish()))
}

/// AGENTS.md §16 lists `InDomain` for "bulk inorganic solid-state" but
/// `OutOfDomain` for MOF/thin-film -- and gugen cannot currently tell those
/// apart. `TargetStructure { description: String }` is free text with no
/// classification; a structure gugen can't classify is not evidence of
/// being in-domain, so this stays `PartiallyInDomain` regardless of
/// whether structure is present. Only a real classifier (mikiwame, once
/// wired with actual structure data -- see the `mikiwame` adapter) or a
/// published `chematic-crystal` could justify `InDomain` here.
fn assess_applicability(target: &TargetSpecification) -> ApplicabilityAssessment {
    let rationale = if target.structure.is_some() {
        "structure provided, but gugen has no structural classifier wired in \
        to confirm it's in the validated bulk-inorganic domain (AGENTS.md §16 \
        lists both in-domain and out-of-domain examples with structure present)"
            .to_string()
    } else {
        "formula-only target, no structure provided (AGENTS.md §16's own \
        example for this level)"
            .to_string()
    };
    ApplicabilityAssessment {
        level: ApplicabilityLevel::PartiallyInDomain,
        rationale: vec![rationale],
    }
}

#[cfg(test)]
mod tests;
