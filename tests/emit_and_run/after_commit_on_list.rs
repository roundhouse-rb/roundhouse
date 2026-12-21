use super::after_commit_on_list_app::{SCRIPT, SCRIPT_REVERSED, app, app_reversed};

#[test]
fn an_after_commit_on_list_fires_on_each_lifecycle_it_names() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("after_commit on list passed"), "{}", run.stdout);
}

#[test]
fn transaction_callbacks_run_in_reverse_when_the_app_asks() {
    let run = app_reversed().run_ruby(SCRIPT_REVERSED);
    run.assert_passes();
    assert!(run.stdout.contains("after_commit on list passed"), "{}", run.stdout);
}
