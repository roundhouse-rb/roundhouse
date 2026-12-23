//! The Spinel lane of `emit_and_run::paperclip_store`.

use super::paperclip_store_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_file_is_kept_on_spinel() {
    app().run_spinel_with_db(SCRIPT).assert_passes();
}
