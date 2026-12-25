//! Nitrate byproduct support: re-runs the exact same Phase 28/29 recall
//! measurement as `exploration_recall_result_v0_7_0.rs`, against the
//! same frozen catalog, with `curated_byproducts()`'s new NO2 entry
//! (`src/balance.rs`) now in place. The only code difference from that
//! prior run is the byproduct-allow-list widening -- everything else
//! (search algorithm, catalog, budget) is unchanged, so a target-by-
//! target diff against the committed v0.7.0 result isolates exactly
//! what this one change recovers.
//!
//! Run: `cargo run --release --example exploration_result_nitrate_byproduct
//! --features serde` after regenerating the (gitignored) frozen catalog
//! locally (see `exploration_recall_baseline.rs`'s own doc comment for
//! the exact commands) -- release mode matters, not just for comfort.
//!
//! Writes `benchmarks/data/exploration_result_nitrate_byproduct.json` --
//! a **separate** file from both the committed, immutable
//! `exploration_baseline_v0_6_0.json` and `exploration_result_v0_7_0.json`,
//! never overwriting either. Chains back to the catalog and the v0.6.0
//! baseline via sha256 checksums, same convention as
//! `exploration_recall_result_v0_7_0.rs`.

mod common;
#[path = "common/recall.rs"]
mod recall;

use recall::ByproductFix;

fn main() {
    ByproductFix {
        title: "gugen (nitrate byproduct fix, on top of Phase 29) exploration recall result",
        description: "nitrate-byproduct-fix exploration recall result -- not a gated \
        change, this file reports the real measured effect of adding NO2 to \
        curated_byproducts() on top of Phase 29's frontier search",
        prior_label: "v0.7.0",
        prior_phrase: "v0.7.0",
        prior_key: "v0_7_0",
        prior_result_path: "benchmarks/data/exploration_result_v0_7_0.json",
        output_path: "benchmarks/data/exploration_result_nitrate_byproduct.json",
    }
    .run();
}
