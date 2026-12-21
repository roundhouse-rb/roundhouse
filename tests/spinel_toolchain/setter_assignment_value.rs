//! The Spinel lane of `emit_and_run::setter_assignment_value`.

use super::setter_assignment_value_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_attribute_assignment_answers_its_value_on_spinel() {
    app()
        .without_rbs("only the contract calls `Current.comment=`, so its value stays pending and `@comment` is typed from reset's nil alone: the .rbs declares `comment: () -> nil`")
        .run_spinel_with_db(SCRIPT).assert_passes();
}
