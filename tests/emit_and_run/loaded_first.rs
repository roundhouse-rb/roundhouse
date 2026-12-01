//! The Ruby lane of `support/loaded_first.rs`.

use super::loaded_first_contract::{SCRIPT, app};

#[test]
fn first_on_a_loaded_relation_answers_its_own_record() {
    app().run_ruby(SCRIPT).assert_passes();
}
