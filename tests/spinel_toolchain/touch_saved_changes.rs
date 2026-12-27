//! The Spinel half of `support/touch_saved_changes_app.rs`.

use super::touch_saved_changes_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_touch_is_the_last_save_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("touch passed"), "{}", run.stdout);
}
