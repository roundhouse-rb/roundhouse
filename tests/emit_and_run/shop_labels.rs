//! The Ruby half of `support/shop_labels_app.rs`.

use super::shop_labels_app::{app, script};

#[test]
fn an_enum_of_an_enum_and_an_inherited_has_one_answer_as_rails() {
    let run = app().run_ruby(&script());
    run.assert_passes();
    assert!(run.stdout.contains("shop labels passed"), "{}", run.stdout);
}
