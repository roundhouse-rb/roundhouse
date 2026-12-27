use super::send_data_type_app::{TEST, app};

#[test]
fn sent_data_and_files_are_typed_and_named_as_rails_does() {
    app().run_test(TEST).assert_passes();
}
