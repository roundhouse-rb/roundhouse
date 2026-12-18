use super::attributes_writer_app::{SCRIPT, app};

#[test]
fn an_attributes_writer_assigns_as_assign_attributes_does() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("attributes writer passed"), "{}", run.stdout);
}

/// A strict target's runtime has no mass assignment, so it reports the call rather than emitting one nothing answers.
#[test]
fn a_strict_target_reports_the_attributes_writer() {
    let (_, errors) = app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.iter().any(|e| e.contains("#attributes= is only available on the ruby family and spinel")), "{errors:#?}");
}
