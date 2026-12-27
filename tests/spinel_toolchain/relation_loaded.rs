use super::relation_loaded_app::{app, ANSWERS, SCRIPT};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_relation_says_whether_it_is_loaded_and_reloads_at_once_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(ANSWERS), "{}", run.stdout);
}
