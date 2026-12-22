//! The native half of `support/format_js_app.rs`.

use super::format_js_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn format_js_renders_the_template_and_refuses_a_cross_origin_get_natively() {
    app().run_spin_test(TEST).assert_passes();
}
