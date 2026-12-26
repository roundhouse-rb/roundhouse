use super::link_and_form_methods_app::{app, SCRIPT};

#[test]
fn links_and_forms_send_the_method_they_are_given() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("methods passed"), "{}", run.stdout);
}
