//! `response_body_writer_app` on CRuby.

use super::response_body_writer_app;

#[test]
fn response_body_writer_replaces_the_rendered_body() {
    response_body_writer_app::app().run_test(response_body_writer_app::FILE).assert_passes();
}
