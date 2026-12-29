//! The native half of `emit_and_run::attribute_defaults`.

use super::attribute_defaults_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_attribute_s_default_is_a_new_record_s_value_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("attribute defaults passed"), "{}", run.stdout);
}
