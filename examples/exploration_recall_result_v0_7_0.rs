//! Phase 29 (Guided Precursor Frontier): computes precursor-set recall
//! against the same frozen catalog `examples/exploration_recall_baseline.rs`
//! measured, with the new best-first frontier search now in place, and
//! checks the result against the gate the owner confirmed from Phase
//! 28's real numbers (relative +20% on overall recall: 0.4257 -> ≥0.5112).
//!
//! Run: `cargo run --release --example exploration_recall_result_v0_7_0
//! --features serde` after regenerating the (gitignored) frozen catalog
//! locally (see `exploration_recall_baseline.rs`'s own doc comment for
//! the exact commands) -- release mode matters here, not just for
//! comfort: this ran for minutes unoptimized on the real 2879-row
//! catalog during Phase 28.
//!
//! Writes `benchmarks/data/exploration_result_v0_7_0.json` -- a
//! **separate** file from the committed, immutable
//! `exploration_baseline_v0_6_0.json`, never overwriting it (per that
//! file's own doc comment). Chains back to both the catalog and the
//! v0.6.0 baseline via sha256 checksums, mirroring
//! `analyze_oqmd_coverage_gate.py`'s own `source_manifest_checksum`
//! convention for verifiable-against-a-frozen-artifact results.

mod common;
use common::{route_recovered, sha256_hex, try_composition};

use gugen::{
    PlanningConstraints, PrecursorCandidate, PrecursorId, RejectionCode, SearchBudget,
    search_precursor_sets,
};
use std::collections::BTreeMap;

const CATALOG_PATH: &str = "benchmarks/data/exploration_frozen_catalog_manifest.json";
const BASELINE_PATH: &str = "benchmarks/data/exploration_baseline_v0_6_0.json";
const OUTPUT_PATH: &str = "benchmarks/data/exploration_result_v0_7_0.json";

/// Owner-confirmed 2026-08-23 (via `AskUserQuestion`, from Phase 28's
/// real baseline recall of 0.4257): relative +20% on overall recall.
/// See `ROADMAP.md`'s Phase 29 entry and this session's own memory
/// record for the full confirmation trail.
const BASELINE_RECALL: f64 = 0.425661;
const GATE_MULTIPLIER: f64 = 1.20;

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

struct RowResult {
    target_formula: String,
    route_arity: usize,
    recovered: bool,
    budget_exhausted: bool,
}

fn main() {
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
    let baseline_raw = std::fs::read_to_string(BASELINE_PATH)
        .unwrap_or_else(|e| panic!("could not read committed baseline {BASELINE_PATH}: {e}"));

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
    let required_recall = BASELINE_RECALL * GATE_MULTIPLIER;
    let gate_pass = recall >= required_recall;

    println!("gugen (post-Phase-29) exploration recall result");
    println!("total rows: {total} ({skipped_unrepresentable} skipped, unrepresentable)");
    println!("recall (R1): {recovered_count}/{total} = {recall:.4}");
    println!("budget-exhaustion rate: {exhausted_count}/{total} = {exhaustion_rate:.4}");
    println!(
        "baseline (R0, v0.6.0): {BASELINE_RECALL:.4} -- required (relative +20%): \
        {required_recall:.4}"
    );
    println!("GATE: {}", if gate_pass { "PASS" } else { "FAIL" });
    println!("by route arity:");
    for (arity, (n, recovered, exhausted)) in &by_arity {
        println!(
            "  arity {arity}: {n} routes, recall {:.4}, exhaustion rate {:.4}",
            *recovered as f64 / *n.max(&1) as f64,
            *exhausted as f64 / *n.max(&1) as f64,
        );
    }

    // Stratify by whether each row was budget-exhausted under the
    // committed v0.6.0 baseline (per-row detail parsed from that file
    // directly, not re-derived) -- per this phase's own verification
    // plan, the gain should concentrate almost entirely in that bucket;
    // if it doesn't, the budget-semantics reinterpretation needs
    // auditing before this result is trusted at face value.
    let baseline_json: serde_json::Value =
        serde_json::from_str(&baseline_raw).expect("committed baseline must be valid JSON");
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
    for r in &results {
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

    let mut out = String::new();
    out.push_str("{\n");
    out.push_str("  \"description\": \"post-Phase-29 guided frontier search result\",\n");
    out.push_str(&format!("  \"catalog_path\": {CATALOG_PATH:?},\n"));
    out.push_str(&format!("  \"catalog_sha256\": {:?},\n", sha256_hex(&raw)));
    out.push_str(&format!(
        "  \"baseline_path\": {BASELINE_PATH:?},\n  \"baseline_sha256\": {:?},\n",
        sha256_hex(&baseline_raw)
    ));
    out.push_str(&format!("  \"baseline_recall\": {BASELINE_RECALL:.6},\n"));
    out.push_str(&format!("  \"gate_multiplier\": {GATE_MULTIPLIER:.2},\n"));
    out.push_str(&format!("  \"required_recall\": {required_recall:.6},\n"));
    out.push_str(&format!("  \"total_rows\": {total},\n"));
    out.push_str(&format!(
        "  \"skipped_unrepresentable_rows\": {skipped_unrepresentable},\n"
    ));
    out.push_str(&format!("  \"recovered_count\": {recovered_count},\n"));
    out.push_str(&format!("  \"recall\": {recall:.6},\n"));
    out.push_str(&format!(
        "  \"budget_exhausted_count\": {exhausted_count},\n"
    ));
    out.push_str(&format!("  \"exhaustion_rate\": {exhaustion_rate:.6},\n"));
    out.push_str(&format!(
        "  \"gate_result\": {:?},\n",
        if gate_pass { "PASS" } else { "FAIL" }
    ));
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

    std::fs::write(OUTPUT_PATH, &out).expect("failed to write result");
    println!("wrote {OUTPUT_PATH}");
}
