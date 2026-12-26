use super::collection_writes_app::{app, SCRIPT};

#[test]
fn a_collection_gives_up_and_takes_records_as_active_record_does() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("collection writes passed"), "{}", run.stdout);
}
