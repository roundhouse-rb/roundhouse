//! The native half of `emit_and_run::response_status`.

use super::response_status_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_status_written_to_the_response_is_the_renders_natively() {
    app().run_spin_test(TEST).assert_passes();
}
