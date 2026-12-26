//! The native half of `emit_and_run::none_and_where_scope`.

use super::none_and_where_scope_app::{SCRIPT, WANT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_class_method_with_none_and_where_keeps_the_callers_relation_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), WANT, "{}", run.stdout);
}
