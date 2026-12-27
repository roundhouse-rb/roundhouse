//! The native half of `emit_and_run::params_merge_wins`.

use super::params_merge_wins_app::{READS, reads};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_merged_key_is_read_over_the_requests_natively() {
    reads().run_spin_test(READS).assert_passes();
}
