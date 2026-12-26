use super::message_translations_app::{app, SCRIPT};

#[test]
fn a_message_from_a_translation_is_the_default_locales() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("messages passed"), "{}", run.stdout);
}
