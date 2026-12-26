use super::autosave_order_app::{app, SCRIPT};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn built_records_are_saved_where_the_has_many_stands_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("autosave order passed"), "{}", run.stdout);
}
