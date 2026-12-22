//! Phase 28 (Exploration Benchmark Lock): computes today's
//! (pre-Phase-29) precursor-set recall against the frozen, deliberately-
//! pressured decoy catalog, and writes the immutable baseline result
//! Phase 29's own gate is measured against.
//!
//! Run: `cargo run --example exploration_recall_baseline --features serde`
//! after regenerating the (gitignored, too large to commit -- see
//! `benchmarks/exploration_build_frozen_decoy_catalog.py`'s own module
//! doc) input locally:
//!   python3 benchmarks/exploration_build_recall_manifest.py
//!   python3 benchmarks/exploration_build_frozen_decoy_catalog.py
//!
//! Reads `benchmarks/data/exploration_frozen_catalog_manifest.json` at
//! *runtime* (`std::fs::read_to_string`, deliberately not `include_str!`
//! -- that file is gitignored and regenerable, so a fresh checkout must
//! still compile cleanly without it existing; only running this example
//! needs it present).
//!
//! For each row, calls `search_precursor_sets` directly (not the full
//! `Planner::plan` -- this benchmark is about the search algorithm
//! itself, not process templates or scoring) with
//! `SearchBudget::default()`, exactly as `Planner::plan` does in
//! production. "Recovered" means the row's own known route (a set of
//! precursor formulas) is present, as a set, among `outcome.accepted`
//! -- the identical comparison `tests/exploration_recall.rs` pins down
//! with small synthetic fixtures.
//!
//! Writes `benchmarks/data/exploration_baseline_v0_6_0.json`: per-row
//! results plus the headroom diagnostics Phase 28's own gate criterion
//! #4 needs (recall R0, budget-exhaustion rate, and recall/exhaustion
//! broken out by route arity -- today's search truncates from the
//! high-arity end, so arity-4 routes are where headroom should
//! concentrate). This file's own filename embeds the version it was
//! computed against (`v0_6_0`) and is never overwritten by a later
//! Phase 29 run, which writes a differently-named result file instead
//! (`exploration_result_v0_7_0.json`) -- immutability by construction,
//! not by convention alone.

mod common;
use common::{route_recovered, sha256_hex, try_composition};

use gugen::{
    PlanningConstraints, PrecursorCandidate, PrecursorId, RejectionCode, SearchBudget,
    search_precursor_sets,
};
use std::collections::BTreeMap;
use std::path::Path;

const CATALOG_PATH: &str = "benchmarks/data/exploration_frozen_catalog_manifest.json";
const OUTPUT_PATH: &str = "benchmarks/data/exploration_baseline_v0_6_0.json";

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

    let mut out = String::new();
    out.push_str("{\n");
    out.push_str("  \"gugen_version\": \"0.6.0\",\n");
    out.push_str(&format!("  \"catalog_path\": {CATALOG_PATH:?},\n"));
    out.push_str(&format!("  \"catalog_sha256\": {:?},\n", sha256_hex(&raw)));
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

    std::fs::write(OUTPUT_PATH, &out).expect("failed to write baseline result");

    println!("gugen 0.6.0 exploration recall baseline");
    println!("total rows: {total} ({skipped_unrepresentable} skipped, unrepresentable)");
    println!("recall (R0): {recovered_count}/{total} = {recall:.4}");
    println!("budget-exhaustion rate: {exhausted_count}/{total} = {exhaustion_rate:.4}");
    println!("by route arity:");
    for (arity, (n, recovered, exhausted)) in &by_arity {
        println!(
            "  arity {arity}: {n} routes, recall {:.4}, exhaustion rate {:.4}",
            *recovered as f64 / *n.max(&1) as f64,
            *exhausted as f64 / *n.max(&1) as f64,
        );
    }
    println!("wrote {OUTPUT_PATH}");
    let _ = Path::new(OUTPUT_PATH);
}
