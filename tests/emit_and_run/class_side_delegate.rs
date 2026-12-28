use super::class_side_delegate_app::{SCRIPT, app};

#[test]
fn a_class_side_delegate_hands_on_what_it_is_given() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("class side delegate passed"), "{}", run.stdout);
}
