//! The readers of the request and of the cookie jar.

use super::request_readers_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn the_request_answers_what_rails_answers() {
    request_readers_app::app().run_spin_test(request_readers_app::TEST).assert_passes();
}
