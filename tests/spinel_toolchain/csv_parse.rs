//! The native half of `support/csv_parse_app.rs`.

use super::csv_parse_app::{app, script};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn csv_is_read_as_ruby_reads_it_natively() {
    let run = app().run_spinel(&script());
    run.assert_passes();
    assert!(run.stdout.contains("csv passed"), "{}", run.stdout);
}
