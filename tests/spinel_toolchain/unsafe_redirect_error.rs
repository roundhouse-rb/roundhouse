//! `tests/emit_and_run/unsafe_redirect_error.rs` in the Spinel binary.

use super::unsafe_redirect_error_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_refused_redirect_raises_what_rails_raises() {
    unsafe_redirect_error_app::app().run_spin_test(unsafe_redirect_error_app::TEST).assert_passes();
}
