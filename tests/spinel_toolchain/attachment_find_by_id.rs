//! The native half of `emit_and_run::attachment_find_by_id`.

use super::attachment_find_by_id_app as contract;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_photo_is_found_by_id_and_purged_natively() {
    contract::app().run_spinel_with_db(contract::ASSERTIONS).assert_passes();
}
