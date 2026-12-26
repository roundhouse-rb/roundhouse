//! The Ruby lane of `support/none_and_where_scope_app.rs`.

use super::none_and_where_scope_app::{SCRIPT, WANT, app};

#[test]
fn a_class_method_with_none_and_where_keeps_the_callers_relation() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), WANT, "{}", run.stdout);
}
