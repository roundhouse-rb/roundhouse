use super::params_merge_wins_app::{PERMITS, READS, permits, reads};

#[test]
fn a_merged_key_is_read_over_the_requests() {
    reads().run_test(READS).assert_passes();
}

#[test]
fn a_merged_key_is_permitted_over_the_requests() {
    permits().run_test(PERMITS).assert_passes();
}
