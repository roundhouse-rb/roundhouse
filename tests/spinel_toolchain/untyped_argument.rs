//! The native lane of `support/untyped_argument_app.rs` (#1652).

use super::untyped_argument_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_argument_nobody_typed_answers_as_ruby_does_natively() {
    let run = app().run_spinel_slim(&[], SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("untyped arguments passed"), "{}", run.stdout);
}
