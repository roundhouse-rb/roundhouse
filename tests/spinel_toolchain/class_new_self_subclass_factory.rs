//! The native Spinel twin of `tests/class_new_self_subclass_factory.rs`.

use super::class_new_self_subclass_factory_app::{
    subclass_factory_overlay, SUBCLASS_START_SCRIPT,
};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn class_method_subclass_factory_start_runs_natively_on_spinel() {
    let run = subclass_factory_overlay().run_spinel_slim(
        &["runtime/net_http"],
        SUBCLASS_START_SCRIPT,
    );
    run.assert_passes();
    assert_eq!(run.stdout, "START_OK\n", "stderr:\n{}", run.stderr);
}
