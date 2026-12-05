//! The Spinel lane of `emit_and_run::built_predicate_send`: Spinel dispatches a computed name over the
//! receiver's methods itself, so the emit no longer refuses it.

use super::built_predicate_send_app::{app, SCRIPT};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_built_predicate_name_calls_the_models_method_on_spinel() {
    let run = app().run_spinel(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("built predicate passed"), "{}", run.stdout);
}
