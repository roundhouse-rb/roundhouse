use super::relation_merge_app::{app, ANSWERS, SCRIPT};

#[test]
fn a_merged_condition_replaces_the_one_on_its_column() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(ANSWERS), "{}", run.stdout);
}
