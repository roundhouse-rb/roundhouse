//! The native half of `emit_and_run::view_captured_local`.

use super::view_captured_local_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_view_s_captured_local_shows_its_markup_natively() {
    let run = app().run_spinel(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("captured local passed"), "{}", run.stdout);
}
