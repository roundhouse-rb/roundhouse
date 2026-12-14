use super::sti_has_many_app::{SCRIPT, app};

#[test]
fn an_sti_subclass_holds_its_parents_has_many() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("sti has_many passed"), "{}", run.stdout);
}
