use super::view_captured_local_app::{SCRIPT, app};

#[test]
fn a_view_s_captured_local_shows_its_markup() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("captured local passed"), "{}", run.stdout);
}
