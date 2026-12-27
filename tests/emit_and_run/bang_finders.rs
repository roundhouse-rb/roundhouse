//! The Ruby half of `support/bang_finders_app.rs`.

use super::bang_finders_app::{SCRIPT, app};

#[test]
fn a_bang_finder_answers_the_record_or_raises() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("bang finders passed"), "{}", run.stdout);
}
