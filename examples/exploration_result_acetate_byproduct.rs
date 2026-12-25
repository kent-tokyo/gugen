//! Acetate byproduct support: re-runs the exact same exploration recall
//! measurement as `exploration_result_oxalate_byproduct.rs`, against the
//! same frozen catalog, with `curated_byproducts()`'s new acetone entry
//! (`src/balance.rs`) now also in place (on top of NO2/CO, already
//! merged). The only code difference from the oxalate result is the
//! acetone addition -- everything else (search algorithm, catalog,
//! budget) is unchanged, so a row-position diff against the committed
//! **post-oxalate** result isolates exactly what this one change
//! recovers. Deliberately diffs against
//! `exploration_result_oxalate_byproduct.json`, not the earlier nitrate
//! or v0.7.0 results -- those predate the oxalate fix and would
//! conflate gains.
//!
//! Run: `cargo run --release --example exploration_result_acetate_byproduct
//! --features serde` after regenerating the (gitignored) frozen catalog
//! locally (see `exploration_recall_baseline.rs`'s own doc comment for
//! the exact commands) -- release mode matters, not just for comfort.
//!
//! Writes `benchmarks/data/exploration_result_acetate_byproduct.json` --
//! a **separate** file from the committed, immutable
//! `exploration_baseline_v0_6_0.json` and
//! `exploration_result_oxalate_byproduct.json`, never overwriting
//! either. Chains back to the catalog and the v0.6.0 baseline via
//! sha256 checksums, same convention as
//! `exploration_result_oxalate_byproduct.rs`.

mod common;
#[path = "common/recall.rs"]
mod recall;

use recall::ByproductFix;

fn main() {
    ByproductFix {
        title: "gugen (acetate byproduct fix, on top of Phase 29 + nitrate + oxalate fixes) \
        exploration recall result",
        description: "acetate-byproduct-fix exploration recall result -- not a gated \
        change, this file reports the real measured effect of adding acetone to \
        curated_byproducts() on top of Phase 29's frontier search and the merged nitrate/ \
        oxalate fixes",
        prior_label: "oxalate-fix",
        prior_phrase: "the oxalate-fix result",
        prior_key: "oxalate_fix",
        prior_result_path: "benchmarks/data/exploration_result_oxalate_byproduct.json",
        output_path: "benchmarks/data/exploration_result_acetate_byproduct.json",
    }
    .run();
}
