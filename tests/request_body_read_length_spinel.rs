//! `request.body.read(length)` on the native binary: the runtime's
//! `ActionDispatch::RequestBody` compiled by Spinel answers the reads
//! `StringIO` answers (`tests/support/request_body_read_length.rs`),
//! with its cursor counting bytes through `byteslice`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;
#[path = "support/request_body_read_length.rs"]
mod contract;

#[test]
#[ignore = "requires the Spinel toolchain"]
fn request_body_reads_a_length_natively() {
    let run = emit_and_run::real_blog()
        .write("app/models/request_body_read_probe.rb", contract::SOURCE)
        .run_spinel_slim(
            &["runtime/action_dispatch/request"],
            &contract::assertions("ActionDispatch::RequestBody.new"),
        );
    run.assert_passes();
    assert!(run.stdout.contains("request body read contract passed"));
}
