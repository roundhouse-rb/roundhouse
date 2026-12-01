//! The Spinel lane of `emit_and_run::route_redirect_location`.

use super::route_redirect_location_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_routing_redirects_location_is_absolute_on_spinel() {
    app().run_spin_test(TEST).assert_passes();
}
