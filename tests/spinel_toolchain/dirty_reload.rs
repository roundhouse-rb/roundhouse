//! The native half of `support/dirty_reload.rs`.

use super::dirty_reload_contract as contract;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn reload_drops_the_dirty_state_natively() {
    let run = contract::overlay().run_spinel_with_db(contract::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
