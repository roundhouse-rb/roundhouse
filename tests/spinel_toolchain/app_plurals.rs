//! #1793, native, over `support/app_plurals_app.rs`.

use super::app_plurals_app::{app, SCRIPT};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_word_takes_the_app_s_own_plural_natively() {
    app().run_spinel_with_db(SCRIPT).assert_passes();
}
