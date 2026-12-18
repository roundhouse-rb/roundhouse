//! The native half of `emit_and_run::attributes_writer`, with the emitted RBS sidecars enforced as the shipped Makefile does.

use super::attributes_writer_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_attributes_writer_assigns_natively() {
    let script = format!(
        "Db.configure(\":memory:\")\nSchema.statements.each {{ |sql| Db.exec(sql) }}\nActiveRecord.adapter = SqliteAdapter\n{SCRIPT}"
    );
    let run = app().run_spinel_with_rbs(&script);
    run.assert_passes();
    assert!(run.stdout.contains("attributes writer passed"), "{}", run.stdout);
}
