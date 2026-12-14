//! The Spinel lane of `emit_and_run::as_json_only_list`.

use super::as_json_only_list_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_as_json_listing_its_only_names_in_place_renders_that_object_on_spinel() {
    app().run_spin_test(TEST).assert_passes();
}
