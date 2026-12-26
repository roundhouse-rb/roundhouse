//! The Ruby lane of `support/relation_past_array_app.rs`.

use super::relation_past_array_app::{SCRIPT, WANT, app};

#[test]
fn a_chain_step_after_a_loaded_read_finds_a_relation() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), WANT, "{}", run.stdout);
}
