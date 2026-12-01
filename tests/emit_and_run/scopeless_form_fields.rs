//! The Ruby lane of `support/scopeless_form_fields_app.rs`.

use super::scopeless_form_fields_app::{TEST, app};

#[test]
fn a_scopeless_forms_fields_are_rails() {
    app().run_test(TEST).assert_passes();
}
