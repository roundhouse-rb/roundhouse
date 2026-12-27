//! The native lane of `support/argument_packets_spinel.rs` (#2641).

use super::argument_packets_spinel::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn forwarded_packets_bind_as_ruby_binds_them_natively() {
    let run = app().run_spinel_slim(&[], SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("argument packets passed"), "{}", run.stdout);
}
