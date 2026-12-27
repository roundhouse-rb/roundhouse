//! The errors of `redirect_to` as an app rescues them.

use super::unsafe_redirect_error_app;

#[test]
fn a_refused_redirect_raises_what_rails_raises() {
    unsafe_redirect_error_app::app().run_test(unsafe_redirect_error_app::TEST).assert_passes();
}
