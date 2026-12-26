//! The Ruby half of `support/belongs_to_builders_app.rs`.

use super::belongs_to_builders_app::{app, script};

#[test]
fn a_belongs_to_builds_and_reloads_as_rails_does() {
    let run = app().run_ruby(&script());
    run.assert_passes();
    assert!(run.stdout.contains("builders passed"), "{}", run.stdout);
}
