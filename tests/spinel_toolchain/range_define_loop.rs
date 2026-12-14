//! The Spinel lane of `emit_and_run::range_define_loop`.

use super::range_define_loop_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_integer_range_loop_defines_one_method_per_element_on_spinel() {
    app().run_spinel_with_db(SCRIPT).assert_passes();
}
