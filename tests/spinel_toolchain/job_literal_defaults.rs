//! The native half of `support/job_literal_defaults_app.rs`.

use super::job_literal_defaults_app::{LINES, SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_keyword_default_of_literals_gets_a_wrapper_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    for line in LINES {
        assert!(run.stdout.contains(line), "missing `{line}`:\n{}", run.stdout);
    }
}
