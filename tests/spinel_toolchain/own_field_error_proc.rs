//! #1590, native, over `support/own_field_error_proc_app.rs`.

use super::own_field_error_proc_app::{app, SCRIPT};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_field_with_errors_goes_through_the_app_s_own_proc_natively() {
    app().run_spinel_with_db(SCRIPT).assert_passes();
}
