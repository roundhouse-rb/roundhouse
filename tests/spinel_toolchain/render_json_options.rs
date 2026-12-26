//! The native half of `emit_and_run::render_json_options`.

use super::render_json_options_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_render_json_writes_the_columns_its_options_choose_natively() {
    app().run_spin_test(TEST).assert_passes();
}
