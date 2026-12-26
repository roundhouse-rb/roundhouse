//! #944, native, over `support/lone_plural_form_app.rs`.

use super::lone_plural_form_app::{app, SCRIPT};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_counted_entry_with_one_form_answers_natively() {
    app().run_spinel_with_db(SCRIPT).assert_passes();
}
