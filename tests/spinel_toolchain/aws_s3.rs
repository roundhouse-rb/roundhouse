//! The Spinel lane of `emit_and_run::aws_s3`.

use super::aws_s3_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_apps_s3_calls_answer_on_spinel() {
    app().run_spinel_with_db(SCRIPT).assert_passes();
}
