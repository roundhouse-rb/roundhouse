use super::source_gem_forms_app::{app, assert_answers, assertions};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn gems_compiled_from_source_answer_as_they_do_on_ruby() {
    let Some(app) = app() else { return };
    let run = app.run_spinel(&assertions());
    run.assert_passes();
    assert_answers(&run.stdout);
}
