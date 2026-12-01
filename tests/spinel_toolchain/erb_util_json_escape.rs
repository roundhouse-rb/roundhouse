use super::{emit_and_run, erb_util_json_escape};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn erb_util_json_escape_escapes_a_json_document_as_active_support_does_natively() {
    let run = emit_and_run::real_blog()
        .write("app/models/script_data.rb", erb_util_json_escape::SOURCE)
        .run_spinel(erb_util_json_escape::ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("json_escape passed"), "{}", run.stdout);
}
