//! The Ruby half of `support/dirty_reload.rs`.

use super::dirty_reload_contract as contract;

#[test]
fn reload_drops_the_dirty_state() {
    let run = contract::overlay().run_ruby(contract::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
