use super::account_errors_app::{listed_app, LISTED_SCRIPT};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn errors_are_written_by_attribute_natively() {
    let run = listed_app().run_spinel_with_db(LISTED_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("account passed"), "{}", run.stdout);
}
