//! The Spinel lane of `emit_and_run::undecided_owner_query`.

use super::undecided_owner_query_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_query_on_an_untyped_owners_association_reads_the_owners_own_rows_on_spinel() {
    app().run_spinel_with_db(SCRIPT).assert_passes();
}
