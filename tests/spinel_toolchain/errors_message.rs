//! The Spinel lane of `emit_and_run::errors_message`.

use super::errors_message_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_message_beside_a_type_replaces_its_text_on_spinel() {
    app().run_spinel_with_db(SCRIPT).assert_passes();
}
