//! The native half of `emit_and_run::class_side_delegate`.

use super::class_side_delegate_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_class_side_delegate_hands_on_what_it_is_given_natively() {
    let run = app().run_spinel(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("class side delegate passed"), "{}", run.stdout);
}
