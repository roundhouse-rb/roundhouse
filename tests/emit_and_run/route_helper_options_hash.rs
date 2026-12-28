//! `route_helper_options_hash_app` on CRuby.

use super::route_helper_options_hash_app;

#[test]
fn a_route_helpers_trailing_hash_is_url_fors_options() {
    route_helper_options_hash_app::app().run_test(route_helper_options_hash_app::FILE).assert_passes();
}
