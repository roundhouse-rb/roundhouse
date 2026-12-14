use super::dirty_generic_receivers_app::{OVERRIDE_SCRIPT, SCRIPT, app, override_app};

#[test]
fn dirtys_generic_forms_answer_on_a_record() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("dirty passed"), "{}", run.stdout);
}

#[test]
fn an_included_modules_definition_stands_over_the_dirty_default() {
    let run = override_app().run_ruby(OVERRIDE_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("override passed"), "{}", run.stdout);
}
