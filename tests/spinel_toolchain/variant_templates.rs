//! `tests/emit_and_run/variant_templates.rs` in the Spinel binary.

use super::variant_templates_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_request_variant_picks_the_template() {
    variant_templates_app::app().run_spin_test(variant_templates_app::TEST).assert_passes();
}
