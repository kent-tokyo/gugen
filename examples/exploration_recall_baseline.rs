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
#[path = "common/recall.rs"]
mod recall;

use recall::{CATALOG_PATH, RecallRun};

const OUTPUT_PATH: &str = "benchmarks/data/exploration_baseline_v0_6_0.json";

fn main() {
    let run = RecallRun::measure();

    let mut out = String::from("{\n");
    out.push_str("  \"gugen_version\": \"0.6.0\",\n");
    out.push_str(&format!("  \"catalog_path\": {CATALOG_PATH:?},\n"));
    out.push_str(&format!(
        "  \"catalog_sha256\": {:?},\n",
        run.catalog_sha256
    ));
    out.push_str(&run.counts_json());
    out.push_str(&run.by_arity_json());
    out.push_str(&run.rows_json());

    std::fs::write(OUTPUT_PATH, &out).expect("failed to write baseline result");

    println!("gugen 0.6.0 exploration recall baseline");
    run.print_totals("R0");
    run.print_by_arity();
    println!("wrote {OUTPUT_PATH}");
}
