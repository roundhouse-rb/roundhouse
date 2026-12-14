use super::filter_ivar_type_app::{TEST, app};

#[test]
fn a_filters_guarded_ivar_keeps_its_association_query() {
    app().run_test(TEST).assert_passes();
}
