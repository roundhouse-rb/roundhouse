//! The native half of `emit_and_run::nested_hidden_id`.

use super::nested_hidden_id_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_nested_record_s_hidden_id_is_added_as_rails_does_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("hidden id passed"), "{}", run.stdout);
}
