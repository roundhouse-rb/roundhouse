//! The Spinel lane of `emit_and_run::activerecord_import`.

use super::activerecord_import_app::{CONFLICTS, RECORDS, ROWS, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn imports_answer_as_the_gem_does_on_spinel() {
    // One binary, not three: each script's own database rows are cleared for the next.
    let script = [RECORDS, CONFLICTS, ROWS]
        .iter()
        .enumerate()
        .map(|(i, s)| if i == 0 { s.to_string() } else { format!("Tag.delete_all\nTeam.delete_all\n{}", s.split_once("\nend\n").unwrap().1) })
        .collect::<String>();
    app().run_spinel_with_db(&script).assert_passes();
}
