//! The Spinel half of `support/audited_app.rs`.

use super::audited_app::{app, script};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_audited_model_writes_the_gem_s_rows_natively() {
    let run = app().run_spinel_with_db(&script());
    run.assert_passes();
    assert!(run.stdout.contains("audited passed"), "{}", run.stdout);
}
