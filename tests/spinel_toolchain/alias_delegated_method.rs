//! The Spinel lane of `emit_and_run::alias_delegated_method`.

use super::alias_delegated_method_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_alias_of_a_delegated_method_forwards_natively() {
    app().run_spinel_with_db(SCRIPT).assert_passes();
}
