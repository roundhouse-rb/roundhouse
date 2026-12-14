use super::count_column_app::{TEST, app};

#[test]
fn count_with_a_column_counts_it_in_sql() {
    app().run_test(TEST).assert_passes();
}
