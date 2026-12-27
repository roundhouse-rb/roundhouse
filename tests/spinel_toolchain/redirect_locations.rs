//! `redirect_to` and `url_from` in the Spinel binary; the Ruby twin is `tests/emit_and_run/redirect_locations.rs`.

use super::redirect_locations_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_text_from_the_request_redirects_where_rails_sends_it() {
    redirect_locations_app::app().run_spin_test(redirect_locations_app::TEST_PATH).assert_passes();
}
