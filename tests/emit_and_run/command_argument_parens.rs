//! A paren-less command as a hash value, an array element or one of several arguments does not parse
//! (`{ title: raise "boom" }`), so the emitted Ruby keeps the parentheses the source wrote around it.

use super::command_argument_parens_app::*;

#[test]
fn a_command_argument_keeps_its_parentheses() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("parens kept"), "{}", run.stdout);
}
