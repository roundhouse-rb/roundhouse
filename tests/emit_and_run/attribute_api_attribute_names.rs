use super::attribute_api_names_app::{SCRIPT, app};

#[test]
fn an_attribute_name_is_one_of_the_records_attributes() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
