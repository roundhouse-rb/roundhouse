use super::to_json_escapes_app::{app, SCRIPT};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn to_json_can_sit_inside_a_script_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("to_json escapes passed"), "{}", run.stdout);
}
