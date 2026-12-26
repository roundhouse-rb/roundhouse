use super::collection_writes_app::{app, SCRIPT};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_collection_gives_up_and_takes_records_as_active_record_does_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("collection writes passed"), "{}", run.stdout);
}
