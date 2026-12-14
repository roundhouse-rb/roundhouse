//! The native half of `emit_and_run::has_many_push_answer`.

use super::has_many_push_answer_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_has_many_push_answers_the_association_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("push answer passed"), "{}", run.stdout);
}
