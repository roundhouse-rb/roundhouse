use super::rescue_from_env_guard_app::{TEST, app};

#[test]
fn a_rescue_from_under_a_rails_env_condition_handles_as_the_environment_says() {
    app().run_test(TEST).assert_passes();
}
