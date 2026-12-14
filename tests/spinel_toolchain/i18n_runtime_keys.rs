//! The native half of `emit_and_run::i18n_runtime_keys`.

use super::i18n_runtime_keys_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_runtime_key_interpolates_an_array_reads_the_stored_locale_and_refuses_what_it_cannot_hold_natively() {
    let run = app().run_spinel(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("runtime keys passed"), "{}", run.stdout);
}
