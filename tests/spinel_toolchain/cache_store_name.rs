//! The Spinel lane of `emit_and_run::cache_store_name`.

use super::cache_store_name_app::{RAILS_LINE, SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn every_store_of_the_runtime_is_a_cache_store_natively() {
    let run = app().run_spinel(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(RAILS_LINE), "{}", run.stdout);
}
