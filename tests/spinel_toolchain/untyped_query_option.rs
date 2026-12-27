//! The native lane of `support/untyped_query_option_app.rs` (#1652).

use super::untyped_query_option_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_query_option_nobody_typed_renders_as_rails_does_natively() {
    let run = app().run_spinel_slim(&["runtime/action_view"], SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("query options passed"), "{}", run.stdout);
}
