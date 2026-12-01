//! The Ruby lane of `support/route_redirect_location_app.rs`.

use super::route_redirect_location_app::{TEST, app};

#[test]
fn a_routing_redirects_location_is_absolute() {
    app().run_test(TEST).assert_passes();
}
