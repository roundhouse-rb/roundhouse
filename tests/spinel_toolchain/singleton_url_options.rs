//! The Spinel lane of `emit_and_run::singleton_url_options`.

use super::singleton_url_options_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_singleton_url_helpers_default_url_options_name_the_host_on_spinel() {
    app().run_spin_test(TEST).assert_passes();
}
