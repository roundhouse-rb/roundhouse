use super::helper_escaping_app::{app, script};

#[test]
fn a_helpers_text_is_escaped_unless_marked() {
    let run = app().run_ruby(&script());
    run.assert_passes();
    assert!(run.stdout.contains("helper escaping passed"), "{}", run.stdout);
}
