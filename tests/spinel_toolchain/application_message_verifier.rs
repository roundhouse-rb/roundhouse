use super::{application_message_verifier, emit_and_run};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_application_message_verifier_reads_and_writes_rails_tokens_natively() {
    let run = emit_and_run::real_blog()
        .write("app/models/invitation.rb", application_message_verifier::SOURCE)
        .run_spinel(application_message_verifier::ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("message_verifier passed"), "{}", run.stdout);
}
