//! The Ruby half of `support/touch_saved_changes_app.rs`.

use super::touch_saved_changes_app::{SCRIPT, app};

#[test]
fn a_touch_is_the_last_save() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("touch passed"), "{}", run.stdout);
}
