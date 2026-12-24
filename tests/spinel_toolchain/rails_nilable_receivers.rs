//! The native half of `support/rails_nilable_receivers_app.rs`.

use super::rails_nilable_receivers_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_nilable_value_answers_as_rails_does_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("nilable receivers passed"), "{}", run.stdout);
}
