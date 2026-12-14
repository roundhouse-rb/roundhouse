use super::url_options_hash_local_app::{TEST, app};

#[test]
fn an_options_hash_local_keeps_the_anchor_and_the_classes_host() {
    app().run_test(TEST).assert_passes();
}
