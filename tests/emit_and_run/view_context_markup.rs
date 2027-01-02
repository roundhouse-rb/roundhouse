//! `support/view_context_markup_app.rs` on the Ruby target.

use super::view_context_markup_app::{TEST, app};

#[test]
fn a_view_context_answers_markup_a_page_does_not_escape() {
    app().run_test(TEST).assert_passes();
}
