use super::link_and_form_methods_app::{app, SCRIPT};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn links_and_forms_send_the_method_they_are_given_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("methods passed"), "{}", run.stdout);
}
