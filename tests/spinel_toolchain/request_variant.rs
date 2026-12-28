//! `tests/emit_and_run/request_variant.rs` in the Spinel binary.

use super::request_variant_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn request_variant_is_an_array_inquirer() {
    request_variant_app::app().run_spin_test(request_variant_app::TEST).assert_passes();
}
