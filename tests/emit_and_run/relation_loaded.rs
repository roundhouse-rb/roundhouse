use super::relation_loaded_app::{app, ANSWERS, SCRIPT};

#[test]
fn a_relation_says_whether_it_is_loaded_and_reloads_at_once() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(ANSWERS), "{}", run.stdout);
}
