//! The Ruby half of `support/csv_parse_app.rs`.

use super::csv_parse_app::{app, script};

#[test]
fn csv_is_read_as_ruby_reads_it() {
    let run = app().run_ruby(&script());
    run.assert_passes();
    assert!(run.stdout.contains("csv passed"), "{}", run.stdout);
}
