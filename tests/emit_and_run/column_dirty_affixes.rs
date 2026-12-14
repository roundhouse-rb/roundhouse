//! The per-column Dirty affixes Rails generates beyond the predicates: the
//! pending pair, the stored value, the last save's pair (also as an `if:`)
//! and the value before it.

use super::column_dirty_affixes_app::{SCRIPT, app};

#[test]
fn the_column_dirty_affixes_answer_as_rails_does() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
