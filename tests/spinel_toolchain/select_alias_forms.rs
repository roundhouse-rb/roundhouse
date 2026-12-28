//! The native half of `emit_and_run::select_alias_forms`.

use super::select_alias_forms_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_select_s_aliases_are_read_from_a_list_and_through_an_association_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("select alias forms passed"), "{}", run.stdout);
}
