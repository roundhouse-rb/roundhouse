//! `own_serializable_hash_app` on CRuby, and what the other targets say of it.

use super::own_serializable_hash_app;

#[test]
fn a_models_own_serializable_hash_is_its_json() {
    let run = own_serializable_hash_app::app().run_ruby(own_serializable_hash_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}

/// There a record's JSON is written from its columns, what the method hides among them.
#[test]
fn a_strict_target_refuses_it() {
    // Not with the probe's date, which Rust refuses before it.
    let (_emitted, errors) = own_serializable_hash_app::app()
        .edit("db/schema.rb", "    t.date \"expires_on\"\n", "")
        .write("app/models/probe.rb", "class Probe\nend\n")
        .emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.iter().any(|e| e.contains("own serializable_hash")), "{errors:?}");
}
