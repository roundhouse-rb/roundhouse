//! The Spinel lane of `emit_and_run::scopeless_form_fields`.

use super::scopeless_form_fields_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_scopeless_forms_fields_are_rails_on_spinel() {
    app().run_spin_test(TEST).assert_passes();
}
