//! The native half of `emit_and_run::controller_url_for`.

use super::controller_url_for_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_controllers_url_for_writes_the_routes_url_natively() {
    app().built_apart("its routes answer otherwise beside other apps' controllers").run_spin_test(TEST).assert_passes();
}
