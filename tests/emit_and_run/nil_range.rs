//! The Ruby half of `support/nil_range_app.rs`.

use super::nil_range_app::{app, script};

#[test]
fn a_range_with_a_nil_end_asks_as_rails() {
    let run = app().run_ruby(&script());
    run.assert_passes();
    assert!(run.stdout.contains("nil ranges passed"), "{}", run.stdout);
}
