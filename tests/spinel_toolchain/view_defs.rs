//! The native half of `support/view_defs_app.rs`.

use super::view_defs_app::{TEST, tested};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_template_calls_the_methods_it_defines_natively() {
    tested().run_spin_test(TEST).assert_passes();
}
