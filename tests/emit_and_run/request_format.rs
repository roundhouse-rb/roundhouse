//! `request.format`, set and asked.

use super::request_format_app;

#[test]
fn the_request_format_is_what_rails_reads() {
    request_format_app::app().run_test(request_format_app::TEST).assert_passes();
}
