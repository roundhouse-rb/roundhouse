//! Block methods that yield one element at a time: over an Array of Arrays, a block of several params splits that
//! row (Ruby's auto-splat), which Crystal, Kotlin and Swift each spell differently.

pub fn yields_one_row(method: &str) -> bool {
    matches!(
        method,
        "each" | "map" | "select" | "filter" | "reject" | "find" | "detect" | "any?" | "all?" | "none?" | "count"
            | "flat_map" | "sum" | "min_by" | "max_by" | "sort_by" | "group_by" | "partition"
    )
}
