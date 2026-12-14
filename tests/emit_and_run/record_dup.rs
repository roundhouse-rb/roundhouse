use super::record_dup_app::{CALLBACK_SCRIPT, EDGES_SCRIPT, SCRIPT, STI_SCRIPT, app, callback_app, edges_app, sti_app};

#[test]
fn a_records_dup_is_a_new_record_without_its_key_timestamps_or_associations() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("dup passed"), "{}", run.stdout);
}

#[test]
fn an_after_initialize_push_lands_on_the_copy() {
    let run = callback_app().run_ruby(CALLBACK_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("dup callback passed"), "{}", run.stdout);
}

#[test]
fn a_dup_under_a_parent_model_clears_the_parents_association() {
    let run = sti_app().run_ruby(STI_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("dup sti passed"), "{}", run.stdout);
}

#[test]
fn a_dup_leaves_clone_peers_and_rollback_state_and_clears_the_declared_key() {
    let run = edges_app().run_ruby(EDGES_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("dup edges passed"), "{}", run.stdout);
}
