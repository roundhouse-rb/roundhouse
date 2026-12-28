//! `temporal_attribute_values_app` on CRuby.

use super::temporal_attribute_values_app;

#[test]
fn an_attribute_read_by_name_is_what_its_reader_answers() {
    let run = temporal_attribute_values_app::app().run_ruby(temporal_attribute_values_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(temporal_attribute_values_app::EXPECTED), "{}", run.stdout);
}

#[test]
fn it_is_in_the_zone_of_the_app() {
    let run = temporal_attribute_values_app::app().run_ruby(temporal_attribute_values_app::ZONE_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(temporal_attribute_values_app::ZONE_EXPECTED), "{}", run.stdout);
}
