//! The native half of `emit_and_run::field_named_at_render`.

use super::field_named_at_render_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_field_named_in_a_loop_is_the_column_it_works_out_to_natively() {
    app().run_spin_test(TEST).assert_passes();
}
