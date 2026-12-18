//! The Spinel lane of `emit_and_run::column_dirty_affixes`.

use super::column_dirty_affixes_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn the_column_dirty_affixes_answer_as_rails_does_on_spinel() {
    app().run_spinel_with_db(SCRIPT).assert_passes();
}
