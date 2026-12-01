//! The Ruby lane of `support/singleton_url_options_app.rs`.

use super::singleton_url_options_app::{TEST, app};

#[test]
fn a_singleton_url_helpers_default_url_options_name_the_host() {
    app().run_test(TEST).assert_passes();
}
