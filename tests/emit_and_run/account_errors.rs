use super::account_errors_app::{app, SCRIPT};

#[test]
fn errors_are_written_and_a_password_cleared_as_rails_does() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("account passed"), "{}", run.stdout);
}
