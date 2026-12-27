use super::association_reader_override_app::{app, ANSWERS, SCRIPT};

#[test]
fn a_models_own_reader_of_an_association_is_the_one_called() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(ANSWERS), "{}", run.stdout);
}

#[test]
fn a_models_own_reader_of_an_association_is_reported_for_a_strict_target() {
    for target in [roundhouse::project::BuildTarget::Rust, roundhouse::project::BuildTarget::Go] {
        let (_, errors) = app().emit(target);
        assert!(errors.iter().any(|e| e.contains("`Post#stat` overrides the reader its association defines")), "{target:?}: {errors:#?}");
    }
}
