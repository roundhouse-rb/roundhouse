use super::has_many_push_answer_app::{SCRIPT, app};

#[test]
fn a_has_many_push_answers_the_association() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("push answer passed"), "{}", run.stdout);
}

#[test]
fn a_has_many_push_is_declared_to_answer_the_association() {
    let (emitted, errors) = app().emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let rbs = std::fs::read_to_string(emitted.join("app/models/article.rbs")).expect("article.rbs");
    let line = rbs.lines().find(|l| l.contains("def __push_comments:")).expect("__push_comments in the sidecar");
    assert!(line.trim_end().ends_with("-> Array[Comment]?"), "{line}");
}
