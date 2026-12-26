use super::json_nullable_strings_app::{TEST, app};

#[test]
fn an_array_of_strings_or_nil_is_written_as_rails_writes_it() {
    app().run_test(TEST).assert_passes();
}
