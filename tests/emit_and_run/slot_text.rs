use super::slot_text_app::{app, SCRIPT};

#[test]
fn content_for_escapes_what_it_puts_into_a_slot() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("slots passed"), "{}", run.stdout);
}
