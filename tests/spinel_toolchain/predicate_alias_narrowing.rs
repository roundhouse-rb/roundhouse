//! Native Spinel half of `emit_and_run::predicate_alias_narrowing`.

use super::predicate_alias_narrowing_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn predicate_alias_narrowing_runs_natively_on_spinel() {
    app().run_spin_test(TEST).assert_passes();
}
