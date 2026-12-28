use super::params_write_values_app::{SCRIPT, app};

#[test]
fn a_write_into_permitted_params_stores_any_value() {
    let run = app().run_ruby(&format!("require_relative \"app/controllers/loans_controller\"\n{SCRIPT}"));
    run.assert_passes();
    assert!(run.stdout.contains("params write values passed"), "{}", run.stdout);
}
