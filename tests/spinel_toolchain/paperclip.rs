//! The Spinel lane of `emit_and_run::paperclip`.

use super::paperclip_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_attachment_is_read_on_spinel() {
    app().run_spinel_with_db(SCRIPT).assert_runs_reporting("storing its file under `storage:` is not modeled");
}
