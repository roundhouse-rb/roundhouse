//! A record's broadcasts asked for outside its model, compiled natively. The CRuby twin is `emit_and_run/turbo_broadcastable.rs`.

use super::turbo_sender_contract as contract;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_service_broadcasts_for_a_record_natively() {
    contract::overlay().run_spin_test(contract::TEST).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_controller_broadcasts_for_its_record_natively() {
    contract::overlay().run_spin_test(contract::CONTROLLER_TEST).assert_passes();
}
