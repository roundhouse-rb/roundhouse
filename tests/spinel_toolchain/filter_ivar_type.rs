//! The Spinel lane of `emit_and_run::filter_ivar_type`.

use super::filter_ivar_type_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_filters_guarded_ivar_keeps_its_association_query_on_spinel() {
    app().run_spin_test(TEST).assert_passes();
}
