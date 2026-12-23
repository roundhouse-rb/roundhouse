use super::core_ext_calls_app::{app, SCRIPT};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn array_string_hash_and_integer_core_ext_answer_as_rails_does_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("core ext calls passed"), "{}", run.stdout);
}
