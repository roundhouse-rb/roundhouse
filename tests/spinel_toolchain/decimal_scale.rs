//! The native half of `emit_and_run::decimal_scale`.

use super::decimal_scale_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_decimal_is_written_and_found_at_its_scale_natively() {
    let script = format!(
        "Db.configure(\":memory:\")\nSchema.statements.each {{ |sql| Db.exec(sql) }}\nActiveRecord.adapter = SqliteAdapter\n{SCRIPT}"
    );
    let run = app().run_spinel_with_rbs(&script);
    run.assert_passes();
    assert!(run.stdout.contains("decimals keep their scale"), "{}", run.stdout);
}
