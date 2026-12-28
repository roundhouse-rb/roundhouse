//! The native half of `emit_and_run::param_value_ops`.

use super::param_value_ops_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_parameter_answers_as_the_list_number_or_file_it_holds_natively() {
    let run = app().run_spinel(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("param value ops passed"), "{}", run.stdout);
}
