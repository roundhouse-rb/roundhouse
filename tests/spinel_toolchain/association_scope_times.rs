//! The Spinel lane of `emit_and_run::association_scope_times`.

use super::association_scope_times_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_association_scope_reads_the_clock_on_spinel() {
    app().run_spin_test(TEST).assert_passes();
}
