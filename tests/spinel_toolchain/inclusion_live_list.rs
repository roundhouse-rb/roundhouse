//! The native half of `support/inclusion_live_list.rs`.

use super::inclusion_live_list_contract as shared;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn another_owners_changing_list_is_asked_natively() {
    let run = shared::app().built_apart("its computed `send` is refused beside other apps' methods").run_spinel_with_db(shared::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("live in: passed"), "{}", run.stdout);
}
