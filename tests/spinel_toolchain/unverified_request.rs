//! A request that fails the forgery check.

use super::unverified_request_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_unverified_request_gets_what_the_controller_says() {
    unverified_request_app::app().run_spin_test(unverified_request_app::TEST).assert_passes();
}
