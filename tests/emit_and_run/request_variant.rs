//! `request.variant` as `request_variant_app` reads it.

use super::request_variant_app;

#[test]
fn request_variant_is_an_array_inquirer() {
    request_variant_app::app().run_test(request_variant_app::TEST).assert_passes();
}
