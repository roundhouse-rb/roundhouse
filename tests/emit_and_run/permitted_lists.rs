//! `to_h` of a permit that names a list.

use super::permitted_lists_app;

#[test]
fn a_permitted_list_is_in_to_h() {
    permitted_lists_app::app().run_test(permitted_lists_app::TEST).assert_passes();
}
