use super::{application_message_verifier, emit_and_run};

#[test]
fn an_application_message_verifier_reads_and_writes_rails_tokens() {
    let run = emit_and_run::real_blog()
        .write("app/models/invitation.rb", application_message_verifier::SOURCE)
        .run_ruby(application_message_verifier::ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("message_verifier passed"), "{}", run.stdout);
}
