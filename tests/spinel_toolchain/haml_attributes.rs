//! The native half of `emit_and_run::haml_attributes`.

use super::haml_attributes_app::{SCRIPT, WANT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn haml_attributes_come_by_name_and_an_id_shortcut_joins_a_hash_id_natively() {
    let run = app().run_spinel(SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), WANT, "{}", run.stdout);
}
