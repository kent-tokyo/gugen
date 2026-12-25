//! Shared by the exploration-recall examples: every one of them runs the
//! same search over the same frozen catalog and reports it the same way.
//! Not part of `common/mod.rs` because it needs the `serde` feature, which
//! not every example that uses `common` enables.
#![allow(dead_code)]

use crate::common::{route_recovered, sha256_hex, try_composition};
use gugen::{
    PlanningConstraints, PrecursorCandidate, PrecursorId, RejectionCode, SearchBudget,
    search_precursor_sets,
};
use std::collections::BTreeMap;

pub const CATALOG_PATH: &str = "benchmarks/data/exploration_frozen_catalog_manifest.json";
pub const BASELINE_PATH: &str = "benchmarks/data/exploration_baseline_v0_6_0.json";

/// Owner-confirmed 2026-08-23 (via `AskUserQuestion`, from Phase 28's
/// real baseline recall of 0.4257): relative +20% on overall recall.
/// See `ROADMAP.md`'s Phase 29 entry and this session's own memory
/// record for the full confirmation trail.
pub const BASELINE_RECALL: f64 = 0.425661;
pub const GATE_MULTIPLIER: f64 = 1.20;

#[derive(serde::Deserialize)]
struct CatalogCandidate {
    formula: String,
    elements: BTreeMap<String, f64>,
}

#[derive(serde::Deserialize)]
struct CatalogRow {
    target_formula: String,
    target_elements: BTreeMap<String, f64>,
    route: Vec<String>,
    candidates: Vec<CatalogCandidate>,
}

#[derive(serde::Deserialize)]
struct FrozenCatalog {
    rows: Vec<CatalogRow>,
}

pub struct RowResult {
    pub target_formula: String,
    pub route_arity: usize,
    pub recovered: bool,
    pub budget_exhausted: bool,
}

/// One full pass of `search_precursor_sets` over the frozen catalog.
pub struct RecallRun {
    pub catalog_sha256: String,
    pub results: Vec<RowResult>,
    pub skipped_unrepresentable: usize,
    pub total: usize,
    pub recovered_count: usize,
    pub exhausted_count: usize,
    pub recall: f64,
    pub exhaustion_rate: f64,
    /// Route arity -> `(total, recovered, budget_exhausted)`.
    pub by_arity: BTreeMap<usize, (usize, usize, usize)>,
}

impl RecallRun {
    pub fn measure() -> Self {
        let raw = std::fs::read_to_string(CATALOG_PATH).unwrap_or_else(|e| {
            panic!(
                "could not read {CATALOG_PATH}: {e}\n\
            regenerate it first:\n\
            \x20 python3 benchmarks/exploration_build_recall_manifest.py\n\
            \x20 python3 benchmarks/exploration_build_frozen_decoy_catalog.py"
            )
        });
        let catalog: FrozenCatalog = serde_json::from_str(&raw).expect(
            "benchmarks/data/exploration_frozen_catalog_manifest.json must be valid JSON -- \
        regenerate with benchmarks/exploration_build_frozen_decoy_catalog.py",
        );
        let mut results = Vec::with_capacity(catalog.rows.len());
        let mut skipped_unrepresentable = 0usize;

        for row in &catalog.rows {
            let Some(target) = try_composition(&row.target_elements) else {
                skipped_unrepresentable += 1;
                continue;
            };
            let candidates: Option<Vec<PrecursorCandidate>> = row
                .candidates
                .iter()
                .map(|c| {
                    try_composition(&c.elements).map(|composition| PrecursorCandidate {
                        id: PrecursorId(c.formula.clone()),
                        composition,
                        availability: None,
                    })
                })
                .collect();
            let Some(candidates) = candidates else {
                skipped_unrepresentable += 1;
                continue;
            };

            let outcome = search_precursor_sets(
                &target,
                &candidates,
                &PlanningConstraints::default(),
                &SearchBudget::default(),
            )
            .expect("search_precursor_sets must not error on a well-formed synthetic catalog");

            let budget_exhausted = outcome
                .rejected
                .iter()
                .any(|r| r.reason_codes == vec![RejectionCode::SearchBudgetExhausted]);

            results.push(RowResult {
                target_formula: row.target_formula.clone(),
                route_arity: row.route.len(),
                recovered: route_recovered(&outcome.accepted, &row.route),
                budget_exhausted,
            });
        }

        let total = results.len();
        let recovered_count = results.iter().filter(|r| r.recovered).count();
        let exhausted_count = results.iter().filter(|r| r.budget_exhausted).count();

        let mut by_arity: BTreeMap<usize, (usize, usize, usize)> = BTreeMap::new();
        for r in &results {
            let entry = by_arity.entry(r.route_arity).or_insert((0, 0, 0));
            entry.0 += 1;
            if r.recovered {
                entry.1 += 1;
            }
            if r.budget_exhausted {
                entry.2 += 1;
            }
        }

        let recall = recovered_count as f64 / total.max(1) as f64;
        let exhaustion_rate = exhausted_count as f64 / total.max(1) as f64;
        Self {
            catalog_sha256: sha256_hex(&raw),
            results,
            skipped_unrepresentable,
            total,
            recovered_count,
            exhausted_count,
            recall,
            exhaustion_rate,
            by_arity,
        }
    }

    pub fn print_totals(&self, recall_label: &str) {
        let Self {
            total,
            skipped_unrepresentable,
            recovered_count,
            exhausted_count,
            recall,
            exhaustion_rate,
            ..
        } = self;
        println!("total rows: {total} ({skipped_unrepresentable} skipped, unrepresentable)");
        println!("recall ({recall_label}): {recovered_count}/{total} = {recall:.4}");
        println!("budget-exhaustion rate: {exhausted_count}/{total} = {exhaustion_rate:.4}");
    }

    pub fn print_by_arity(&self) {
        let by_arity = &self.by_arity;
        println!("by route arity:");
        for (arity, (n, recovered, exhausted)) in by_arity {
            println!(
                "  arity {arity}: {n} routes, recall {:.4}, exhaustion rate {:.4}",
                *recovered as f64 / *n.max(&1) as f64,
                *exhausted as f64 / *n.max(&1) as f64,
            );
        }
    }

    /// The `total_rows` through `exhaustion_rate` JSON members.
    pub fn counts_json(&self) -> String {
        let Self {
            total,
            skipped_unrepresentable,
            recovered_count,
            exhausted_count,
            recall,
            exhaustion_rate,
            ..
        } = self;
        format!(
            "  \"total_rows\": {total},\n  \
            \"skipped_unrepresentable_rows\": {skipped_unrepresentable},\n  \
            \"recovered_count\": {recovered_count},\n  \
            \"recall\": {recall:.6},\n  \
            \"budget_exhausted_count\": {exhausted_count},\n  \
            \"exhaustion_rate\": {exhaustion_rate:.6},\n"
        )
    }

    pub fn by_arity_json(&self) -> String {
        let by_arity = &self.by_arity;
        let mut out = String::new();
        out.push_str("  \"by_route_arity\": {\n");
        let arity_entries: Vec<String> = by_arity
            .iter()
            .map(|(arity, (n, recovered, exhausted))| {
                format!(
                    "    \"{arity}\": {{\"total\": {n}, \"recovered\": {recovered}, \
                \"budget_exhausted\": {exhausted}, \"recall\": {:.6}, \
                \"exhaustion_rate\": {:.6}}}",
                    *recovered as f64 / *n.max(&1) as f64,
                    *exhausted as f64 / *n.max(&1) as f64,
                )
            })
            .collect();
        out.push_str(&arity_entries.join(",\n"));
        out.push_str("\n  },\n");
        out
    }

    pub fn rows_json(&self) -> String {
        let results = &self.results;
        let mut out = String::new();
        out.push_str("  \"rows\": [\n");
        let row_entries: Vec<String> = results
            .iter()
            .map(|r| {
                format!(
                    "    {{\"target_formula\": {:?}, \"route_arity\": {}, \"recovered\": {}, \
                \"budget_exhausted\": {}}}",
                    r.target_formula, r.route_arity, r.recovered, r.budget_exhausted
                )
            })
            .collect();
        out.push_str(&row_entries.join(",\n"));
        out.push_str("\n  ]\n");
        out.push_str("}\n");

        out
    }

    /// Splits results by whether each row was budget-exhausted under the
    /// committed v0.6.0 baseline.
    pub fn stratify(&self, baseline_raw: &str) -> Stratified {
        let results = &self.results;
        // Stratify by whether each row was budget-exhausted under the
        // committed v0.6.0 baseline (per-row detail parsed from that file
        // directly, not re-derived) -- per this phase's own verification
        // plan, the gain should concentrate almost entirely in that bucket;
        // if it doesn't, the budget-semantics reinterpretation needs
        // auditing before this result is trusted at face value.
        let baseline_json: serde_json::Value =
            serde_json::from_str(baseline_raw).expect("committed baseline must be valid JSON");
        let mut baseline_exhausted_by_target: BTreeMap<String, bool> = BTreeMap::new();
        if let Some(rows) = baseline_json["rows"].as_array() {
            for row in rows {
                if let (Some(t), Some(e)) = (
                    row["target_formula"].as_str(),
                    row["budget_exhausted"].as_bool(),
                ) {
                    baseline_exhausted_by_target.insert(t.to_string(), e);
                }
            }
        }
        let (mut was_exhausted_n, mut was_exhausted_recovered) = (0usize, 0usize);
        let (mut was_not_exhausted_n, mut was_not_exhausted_recovered) = (0usize, 0usize);
        for r in results {
            match baseline_exhausted_by_target.get(&r.target_formula) {
                Some(true) => {
                    was_exhausted_n += 1;
                    if r.recovered {
                        was_exhausted_recovered += 1;
                    }
                }
                Some(false) => {
                    was_not_exhausted_n += 1;
                    if r.recovered {
                        was_not_exhausted_recovered += 1;
                    }
                }
                None => {}
            }
        }
        Stratified {
            was_exhausted_n,
            was_exhausted_recovered,
            was_not_exhausted_n,
            was_not_exhausted_recovered,
        }
    }
}

pub struct Stratified {
    was_exhausted_n: usize,
    was_exhausted_recovered: usize,
    was_not_exhausted_n: usize,
    was_not_exhausted_recovered: usize,
}

impl Stratified {
    pub fn print(&self) {
        let Self {
            was_exhausted_n,
            was_exhausted_recovered,
            was_not_exhausted_n,
            was_not_exhausted_recovered,
        } = *self;
        println!("stratified by v0.6.0 budget-exhaustion status:");
        println!(
            "  was exhausted under v0.6.0: {was_exhausted_recovered}/{was_exhausted_n} recovered \
        under Phase 29 ({:.4})",
            was_exhausted_recovered as f64 / was_exhausted_n.max(1) as f64
        );
        println!(
            "  was NOT exhausted under v0.6.0: {was_not_exhausted_recovered}/{was_not_exhausted_n} \
        recovered under Phase 29 ({:.4})",
            was_not_exhausted_recovered as f64 / was_not_exhausted_n.max(1) as f64
        );
    }

    pub fn json(&self) -> String {
        let Self {
            was_exhausted_n,
            was_exhausted_recovered,
            was_not_exhausted_n,
            was_not_exhausted_recovered,
        } = *self;
        let mut out = String::new();
        out.push_str("  \"stratified_by_v0_6_0_exhaustion_status\": {\n");
        out.push_str(&format!(
            "    \"was_exhausted\": {{\"total\": {was_exhausted_n}, \"recovered\": \
        {was_exhausted_recovered}, \"recall\": {:.6}}},\n",
            was_exhausted_recovered as f64 / was_exhausted_n.max(1) as f64
        ));
        out.push_str(&format!(
            "    \"was_not_exhausted\": {{\"total\": {was_not_exhausted_n}, \"recovered\": \
        {was_not_exhausted_recovered}, \"recall\": {:.6}}}\n",
            was_not_exhausted_recovered as f64 / was_not_exhausted_n.max(1) as f64
        ));
        out.push_str("  },\n");
        out
    }
}

pub fn read_baseline() -> String {
    std::fs::read_to_string(BASELINE_PATH)
        .unwrap_or_else(|e| panic!("could not read committed baseline {BASELINE_PATH}: {e}"))
}

/// One curated-byproduct fix, measured against the result committed just
/// before it.
pub struct ByproductFix {
    pub title: &'static str,
    pub description: &'static str,
    /// How the prior result is named in messages, e.g. `nitrate-fix`.
    pub prior_label: &'static str,
    /// How the closing note refers to it, e.g. `the nitrate-fix result`.
    pub prior_phrase: &'static str,
    /// Suffix of the `newly_*_vs_*` JSON keys, e.g. `nitrate_fix`.
    pub prior_key: &'static str,
    pub prior_result_path: &'static str,
    pub output_path: &'static str,
}

/// Targets whose `recovered` flag flipped since the prior result, as
/// `(newly_recovered, newly_lost)`.
fn diff_by_row<'a>(
    prior_raw: &str,
    results: &'a [RowResult],
    prior_label: &str,
) -> (Vec<&'a str>, Vec<&'a str>) {
    // Direct row-by-row diff against the committed v0.7.0 result (same
    // catalog, same search algorithm, the only code difference is
    // curated_byproducts()'s new NO2 entry) -- this isolates exactly
    // what this fix recovers, more precisely than any estimate made
    // ahead of running it.
    //
    // Deliberately indexed by row POSITION, not `target_formula`: 1866
    // of this catalog's 2798 rows share a `target_formula` with at
    // least one other row (up to 66 times -- distinct literature routes
    // to the same compound, e.g. four different BaTiO3 rows). An
    // earlier version of this diff keyed a `BTreeMap<String, bool>` by
    // `target_formula` alone, which silently collapsed those rows and
    // reported hundreds of bogus "newly lost" targets that were really
    // just a different row's prior status leaking through the
    // collision -- confirmed spurious by direct reproduction (every
    // BaTiO3 row's real recovered/not-recovered status was unchanged).
    // Row position is safe here because both runs read the byte-
    // identical (same sha256) catalog file in the same iteration order
    // with the same target/candidate-parseability skip predicate
    // (confirmed: identical `skipped_unrepresentable_rows` count and
    // zero `target_formula` mismatches at any shared index) -- asserted
    // below rather than assumed.
    let prior_json: serde_json::Value = serde_json::from_str(prior_raw)
        .unwrap_or_else(|e| panic!("committed {prior_label} result must be valid JSON: {e}"));
    let prior_rows: &Vec<serde_json::Value> = prior_json["rows"]
        .as_array()
        .unwrap_or_else(|| panic!("committed {prior_label} result must have a rows array"));
    assert_eq!(
        prior_rows.len(),
        results.len(),
        "prior result and this run must have the same row count (same catalog, same skip \
        predicate) for a row-by-row diff to be meaningful"
    );
    let mut newly_recovered: Vec<&str> = Vec::new();
    let mut newly_lost: Vec<&str> = Vec::new();
    for (prior_row, r) in prior_rows.iter().zip(results.iter()) {
        let prior_target = prior_row["target_formula"]
            .as_str()
            .expect("prior row must have a target_formula");
        assert_eq!(
            prior_target, r.target_formula,
            "row order drift between the prior result and this run -- a positional diff is \
            unsafe here"
        );
        let prior_recovered = prior_row["recovered"]
            .as_bool()
            .expect("prior row must have a recovered bool");
        match (prior_recovered, r.recovered) {
            (false, true) => newly_recovered.push(r.target_formula.as_str()),
            (true, false) => newly_lost.push(r.target_formula.as_str()),
            _ => {}
        }
    }
    (newly_recovered, newly_lost)
}

impl ByproductFix {
    pub fn run(&self) {
        let run = RecallRun::measure();
        let baseline_raw = read_baseline();
        let required_recall = BASELINE_RECALL * GATE_MULTIPLIER;
        let gate_pass = run.recall >= required_recall;
        let gate = if gate_pass { "PASS" } else { "FAIL" };

        println!("{}", self.title);
        run.print_totals("R1");
        println!(
            "baseline (R0, v0.6.0): {BASELINE_RECALL:.4} -- Phase 29's own (unrelated) +20% gate \
            reference point: {required_recall:.4} ({gate})"
        );
        println!(
            "this fix is not gated on that threshold -- see the diff vs. {} below for its \
            real, isolated effect",
            self.prior_phrase
        );
        run.print_by_arity();
        let stratified = run.stratify(&baseline_raw);
        stratified.print();

        let prior_raw = std::fs::read_to_string(self.prior_result_path).unwrap_or_else(|e| {
            panic!(
                "could not read committed prior result {}: {e}",
                self.prior_result_path
            )
        });
        let (newly_recovered, newly_lost) = diff_by_row(&prior_raw, &run.results, self.prior_label);
        println!(
            "diff vs. committed {} result (isolates this fix's effect): \
            {} newly recovered, {} newly lost",
            self.prior_label,
            newly_recovered.len(),
            newly_lost.len()
        );
        println!("  newly recovered targets: {newly_recovered:?}");
        println!("  newly lost targets: {newly_lost:?}");

        let mut out = String::from("{\n");
        out.push_str(&format!("  \"description\": \"{}\",\n", self.description));
        out.push_str(&format!("  \"catalog_path\": {CATALOG_PATH:?},\n"));
        out.push_str(&format!(
            "  \"catalog_sha256\": {:?},\n",
            run.catalog_sha256
        ));
        out.push_str(&format!(
            "  \"baseline_path\": {BASELINE_PATH:?},\n  \"baseline_sha256\": {:?},\n",
            sha256_hex(&baseline_raw)
        ));
        out.push_str(&format!(
            "  \"prior_result_path\": {:?},\n  \"prior_result_sha256\": {:?},\n",
            self.prior_result_path,
            sha256_hex(&prior_raw)
        ));
        out.push_str(&format!("  \"baseline_recall\": {BASELINE_RECALL:.6},\n"));
        out.push_str(&format!(
            "  \"gate_multiplier_reference_only\": {GATE_MULTIPLIER:.2},\n"
        ));
        out.push_str(&format!(
            "  \"required_recall_reference_only\": {required_recall:.6},\n"
        ));
        out.push_str(&run.counts_json());
        out.push_str(&format!("  \"gate_result_reference_only\": {gate:?},\n"));
        for (name, targets) in [("recovered", &newly_recovered), ("lost", &newly_lost)] {
            out.push_str(&format!(
                "  \"newly_{name}_vs_{}_count\": {},\n",
                self.prior_key,
                targets.len()
            ));
        }
        for (name, targets) in [("recovered", &newly_recovered), ("lost", &newly_lost)] {
            out.push_str(&format!(
                "  \"newly_{name}_vs_{}_targets\": {},\n",
                self.prior_key,
                serde_json::to_string(targets).unwrap()
            ));
        }
        out.push_str(&stratified.json());
        out.push_str(&run.by_arity_json());
        out.push_str(&run.rows_json());

        std::fs::write(self.output_path, &out).expect("failed to write result");
        println!("wrote {}", self.output_path);
    }
}
