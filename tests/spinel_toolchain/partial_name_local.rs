//! The native half of `emit_and_run::partial_name_local`.

use super::partial_name_local_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_partial_named_by_its_caller_is_rendered_natively() {
    let run = app().run_spinel(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("partial name passed"), "{}", run.stdout);
}
