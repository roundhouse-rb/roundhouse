//! The Spinel lane of `emit_and_run::button_to_get`.

use super::button_to_get_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_get_button_to_is_a_get_form_without_the_token_on_spinel() {
    app().run_spin_test(TEST).assert_passes();
}
