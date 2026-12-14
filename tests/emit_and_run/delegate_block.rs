use super::delegate_block_app::{TEST, app};

#[test]
fn a_delegated_enumerable_method_takes_the_callers_block() {
    app().run_test(TEST).assert_passes();
}
