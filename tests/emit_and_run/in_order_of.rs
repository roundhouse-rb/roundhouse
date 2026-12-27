use super::in_order_of_app::{app, SCRIPT};

#[test]
fn rows_come_in_the_order_of_the_values() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("order passed"), "{}", run.stdout);
}
