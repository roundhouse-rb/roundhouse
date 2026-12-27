//! `redirect_to` and `url_from` with a text from the request; the Spinel twin is `tests/spinel_toolchain/redirect_locations.rs`.

use super::redirect_locations_app;

#[test]
fn a_text_from_the_request_redirects_where_rails_sends_it() {
    redirect_locations_app::app().run_test(redirect_locations_app::TEST_PATH).assert_passes();
}
