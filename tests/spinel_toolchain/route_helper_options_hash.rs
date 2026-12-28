//! `route_helper_options_hash_app` in the Spinel binary.

use super::route_helper_options_hash_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_route_helpers_trailing_hash_is_url_fors_options() {
    route_helper_options_hash_app::app().run_spin_test("test/article_links_test.rb").assert_passes();
}
