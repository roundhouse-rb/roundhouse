use super::attribute_defaults_app::{SCRIPT, app};

#[test]
fn an_attribute_s_default_is_a_new_record_s_value() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("attribute defaults passed"), "{}", run.stdout);
}
