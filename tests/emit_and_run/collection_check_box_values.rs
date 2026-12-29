use super::collection_check_box_values_app::{TEST, app};

#[test]
fn check_boxes_over_other_values_are_written_as_rails_writes_them() {
    app().run_test(TEST).assert_passes();
}
