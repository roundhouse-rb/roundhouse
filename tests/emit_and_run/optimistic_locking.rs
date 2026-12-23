//! A `lock_version` column (`runtime/ruby/active_record/locking.rb`): a write of a record read before another write
//! raises `StaleObjectError` where it used to overwrite that write in silence.

use super::optimistic_locking_app::{SCRIPT, app};

#[test]
fn a_stale_record_is_refused_as_rails_refuses_it() {
    app().run_ruby(SCRIPT).assert_passes();
}

/// The blog has no such column, so its models' writes are as they were.
#[test]
fn a_model_without_the_column_is_written_as_before() {
    let (emitted, _) = super::emit_and_run::real_blog().emit(roundhouse::project::BuildTarget::Ruby);
    let article = std::fs::read_to_string(emitted.join("app/models/article.rb")).unwrap();
    assert!(article.contains("def _adapter_update\n") && !article.contains("_lock"), "{article}");
}

#[test]
fn a_strict_target_reports_the_model() {
    let (_, errors) = app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.iter().any(|e| e.contains("optimistic locking")), "{errors:#?}");
}
