//! `route_forms_app` on CRuby.

use super::route_forms_app;

#[test]
fn each_form_draws_what_rails_draws() {
    let run = route_forms_app::drawn_app().run_ruby(route_forms_app::DRAWN_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(route_forms_app::DRAWN), "{}", run.stdout);
}

#[test]
fn a_constraint_the_path_has_no_segment_for_is_asked_of_the_request() {
    let run = route_forms_app::asked_app().run_ruby(route_forms_app::ASKED_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(route_forms_app::ASKED), "{}", run.stdout);
}

#[test]
fn a_requirement_written_twice_is_the_one_rails_takes() {
    let run = route_forms_app::ordered_app().run_ruby(route_forms_app::ORDERED_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(route_forms_app::ORDERED), "{}", run.stdout);
}

#[test]
fn the_forms_beside_them_are_as_rails() {
    let run = route_forms_app::beside_app().run_ruby(route_forms_app::BESIDE_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(route_forms_app::BESIDE), "{}", run.stdout);
}

#[test]
fn a_helper_takes_its_optional_segments_as_rails_does() {
    let run = route_forms_app::optional_app().run_ruby(route_forms_app::OPTIONAL_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(route_forms_app::OPTIONAL), "{}", run.stdout);
}
