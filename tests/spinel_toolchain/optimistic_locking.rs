//! The Spinel lane of `emit_and_run::optimistic_locking`.

use super::optimistic_locking_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_stale_record_is_refused_on_spinel() {
    app().run_spinel_with_db(SCRIPT).assert_passes();
}
