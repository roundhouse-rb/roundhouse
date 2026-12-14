use super::as_json_only_list_app::{TEST, app};

#[test]
fn an_as_json_listing_its_only_names_in_place_renders_that_object() {
    app().run_test(TEST).assert_passes();
}
