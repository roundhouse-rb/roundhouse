//! The Ruby lane of `support/haml_attributes_app.rs`.

use super::haml_attributes_app::{SCRIPT, WANT, app};

#[test]
fn haml_attributes_come_by_name_and_an_id_shortcut_joins_a_hash_id() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), WANT, "{}", run.stdout);
}
