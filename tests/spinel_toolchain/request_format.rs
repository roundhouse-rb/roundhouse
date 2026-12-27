//! `request.format`, set and asked.

use super::request_format_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn the_request_format_is_what_rails_reads() {
    request_format_app::app().run_spin_test(request_format_app::TEST).assert_passes();
}
