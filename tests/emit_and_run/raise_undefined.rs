//! The Ruby half of `support/raise_undefined_app.rs`.

use super::raise_undefined_app::{app, script};

#[test]
fn a_raise_of_a_class_ruby_does_not_find_there_is_its_name_error() {
    let run = app().run_ruby(&script());
    run.assert_passes();
    assert!(run.stdout.contains("raises as Rails"), "{}", run.stdout);
}
