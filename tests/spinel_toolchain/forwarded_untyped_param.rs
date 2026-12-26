//! The native lane of `support/forwarded_untyped_param_app.rs` (#2909).

use super::forwarded_untyped_param_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_forwarded_value_answers_as_ruby_does_natively() {
    let run = app().run_spinel_with_rbs(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("forwarded passed"), "{}", run.stdout);
}
