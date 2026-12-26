//! The native half of `support/closure_tree_app.rs`.

use super::closure_tree_app::{app, script};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_closure_tree_answers_as_the_gem_natively() {
    let run = app().run_spinel_with_db(&script());
    run.assert_passes();
    assert!(run.stdout.contains("closure trees passed"), "{}", run.stdout);
}
