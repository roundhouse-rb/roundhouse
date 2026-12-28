//! `url_for` of a Hash the run makes.

use super::url_for_hash_app;

#[test]
fn a_hash_of_the_run_is_a_url() {
    url_for_hash_app::app().run_test(url_for_hash_app::TEST).assert_passes();
}
