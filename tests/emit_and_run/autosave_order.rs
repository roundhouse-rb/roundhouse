use super::autosave_order_app::{app, SCRIPT};

#[test]
fn built_records_are_saved_where_the_has_many_stands() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("autosave order passed"), "{}", run.stdout);
}
