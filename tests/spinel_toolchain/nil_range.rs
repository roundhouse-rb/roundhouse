//! The native half of `support/nil_range_app.rs`.

use super::nil_range_app::{app, script};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_range_with_a_nil_end_asks_as_rails_natively() {
    let run = app().run_spinel_with_db(&script());
    run.assert_passes();
    assert!(run.stdout.contains("nil ranges passed"), "{}", run.stdout);
}
