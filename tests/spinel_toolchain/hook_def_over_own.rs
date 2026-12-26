//! The Spinel lane of `emit_and_run::hook_def_over_own`.

use super::hook_def_over_own_app::{app, script};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_included_def_replaces_the_includers_def_above_the_include_on_spinel() {
    app().run_spinel_with_db(&script()).assert_passes();
}
