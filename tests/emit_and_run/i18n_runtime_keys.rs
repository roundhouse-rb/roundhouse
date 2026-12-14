use super::i18n_runtime_keys_app::{SCRIPT, app};

#[test]
fn a_runtime_key_interpolates_an_array_reads_the_stored_locale_and_refuses_what_it_cannot_hold() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("runtime keys passed"), "{}", run.stdout);
}
