//! The native half of `emit_and_run::relation_argument_forms`.

use super::relation_argument_forms_app::{TEST, spinel_app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_branch_or_a_scoped_association_is_handed_over_as_its_relation_natively() {
    spinel_app().run_spin_test(TEST).assert_passes();
}
