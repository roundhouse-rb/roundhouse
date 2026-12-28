//! The native half of `support/view_defs_app.rs`.

use super::view_defs_app::{TEST, tested};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_template_calls_the_methods_it_defines_natively() {
    tested().built_apart("its page is not the one Rails renders beside another app's views").run_spin_test(TEST).assert_passes();
}
