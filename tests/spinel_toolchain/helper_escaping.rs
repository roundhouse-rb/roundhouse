use super::helper_escaping_app::{app, script};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_helpers_text_is_escaped_unless_marked_natively() {
    let run = app().run_spinel_with_db(&script());
    run.assert_passes();
    assert!(run.stdout.contains("helper escaping passed"), "{}", run.stdout);
}
