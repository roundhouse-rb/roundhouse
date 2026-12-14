use super::has_many_new_attrs_app::{SCRIPT, app};

#[test]
fn a_new_records_has_many_key_goes_through_its_writer() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("new attrs passed"), "{}", run.stdout);
}
