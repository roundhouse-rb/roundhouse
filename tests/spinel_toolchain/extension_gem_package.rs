//! The Spinel lane of `emit_and_run::extension_gem_package`.

use super::extension_gem_package_app::*;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_c_extension_gem_runs_on_spinel() {
    app("dicer_native.c", C).run_spin_test("test/dicer_test.rb").assert_passes();
}
