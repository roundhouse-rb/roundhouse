//! The Spinel lane of `emit_and_run::command_argument_parens`.

use super::command_argument_parens_app::*;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_command_argument_keeps_its_parentheses_on_spinel() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("parens kept"), "{}", run.stdout);
}
