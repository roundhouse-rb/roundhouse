//! The Spinel half of `support/bang_finders_app.rs`.

use super::bang_finders_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_bang_finder_answers_the_record_or_raises_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("bang finders passed"), "{}", run.stdout);
}
