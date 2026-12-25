//! The native half of `support/shop_labels_app.rs`.

use super::shop_labels_app::{app, script};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_enum_of_an_enum_and_an_inherited_has_one_answer_as_rails_natively() {
    let run = app().run_spinel_with_db(&script());
    run.assert_passes();
    assert!(run.stdout.contains("shop labels passed"), "{}", run.stdout);
}
