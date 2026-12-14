use super::route_param_suffix_app::{TEST, app};

#[test]
fn a_param_followed_by_a_literal_binds_the_param_alone() {
    app().run_test(TEST).assert_passes();
}
