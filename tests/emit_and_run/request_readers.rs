//! The readers of the request and of the cookie jar.

use super::request_readers_app;

#[test]
fn the_request_answers_what_rails_answers() {
    request_readers_app::app().run_test(request_readers_app::TEST).assert_passes();
}

/// Only the Ruby family's request has them.
#[test]
fn a_reader_a_strict_target_lacks_is_reported() {
    let (_emitted, errors) = request_readers_app::app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.iter().any(|e| e.contains("ActionDispatch::Request reader")), "{errors:?}");
}
