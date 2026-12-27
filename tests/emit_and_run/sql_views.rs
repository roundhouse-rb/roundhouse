//! The Ruby half of `support/sql_views_app.rs`.

#[path = "../support/prerequisite.rs"]
mod prerequisite;

use super::sql_views_app::{app, script};

#[test]
fn a_model_on_a_view_reads_its_query_s_rows() {
    let run = app().run_ruby(&script());
    run.assert_passes();
    assert!(run.stdout.contains("views passed"), "{}", run.stdout);
}

/// The expected lines are what the installed Rails answers now.
#[test]
fn rails_answers_the_expected_lines() {
    let oracle = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/sql_views/oracle.rb");
    let out = super::emit_and_run::ruby().args(["-W0", oracle, "--check"]).output().expect("ruby runs");
    if out.status.code() == Some(77) {
        prerequisite::missing(String::from_utf8_lossy(&out.stdout).trim());
        return;
    }
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}

/// Not an empty table without a word: SQLite has no `DISTINCT ON`.
#[test]
fn a_view_sqlite_cannot_read_is_reported() {
    let (_emitted, errors) = app()
        .edit("db/schema.rb", "SELECT visits.id AS visit_id,", "SELECT DISTINCT ON (visits.shop_id) visits.id AS visit_id,")
        .emit(roundhouse::project::BuildTarget::Ruby);
    let reports: Vec<&String> = errors.iter().filter(|e| e.contains("`shop_visits` is written in SQL that SQLite reads otherwise")).collect();
    assert_eq!(reports.len(), 1, "{errors:#?}");
}
