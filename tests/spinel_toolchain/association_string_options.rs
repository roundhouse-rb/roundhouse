//! The native half of `emit_and_run::association_string_options`.

use super::association_string_options_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_association_s_options_may_be_strings_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("association string options passed"), "{}", run.stdout);
}
