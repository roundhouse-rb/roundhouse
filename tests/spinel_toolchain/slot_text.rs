use super::slot_text_app::{app, SCRIPT};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn content_for_escapes_what_it_puts_into_a_slot_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("slots passed"), "{}", run.stdout);
}
