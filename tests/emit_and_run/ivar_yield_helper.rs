use super::ivar_yield_helper_app::{TEST, app};

#[test]
fn a_helper_that_sets_an_ivar_around_yield_is_seen_by_the_block() {
    app().run_test(TEST).assert_passes();
}
