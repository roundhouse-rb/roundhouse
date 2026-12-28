//! `has_many_before_after_add_app` on CRuby.

use super::{emit_and_run, has_many_before_after_add_app};
use roundhouse::project::BuildTarget;

#[test]
fn the_callbacks_run_around_each_add() {
    let run = has_many_before_after_add_app::app().run_ruby(has_many_before_after_add_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(has_many_before_after_add_app::EXPECTED), "{}", run.stdout);
}

#[test]
fn a_list_and_a_scoped_add_are_as_rails() {
    let run = has_many_before_after_add_app::ruby_only_app().run_ruby(has_many_before_after_add_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(has_many_before_after_add_app::RUBY_ONLY_EXPECTED), "{}", run.stdout);
}

#[test]
fn a_list_beside_a_record_is_added_record_by_record() {
    let run = has_many_before_after_add_app::pushed_app().run_ruby(has_many_before_after_add_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(has_many_before_after_add_app::PUSHED_EXPECTED), "{}", run.stdout);
}

#[test]
fn a_controllers_add_runs_them_too() {
    for create in [
        "@comment = @article.comments.build(comment_params)\n    if @comment.save",
        "@comment = @article.comments.create(comment_params)\n    if @comment.persisted?",
        "@comment = @article.comments.create!(comment_params)\n    if @comment.persisted?",
        "comment = @article.comments.build(comment_params)\n    if comment.save",
        "@article.comments.create!(comment_params)\n    if true",
        "@comment = @article.comments.build(commenter: \"ann\", body: \"hi\")\n    if @comment.save",
        "attributes = { commenter: \"ann\", body: \"hi\" }\n    @comment = @article.comments.build(attributes)\n    if @comment.save",
        "@comment = @article.comments.new\n    @comment.commenter = \"ann\"\n    @comment.commenter = \"signed ann false\"\n    @comment.body = \"hi\"\n    if @comment.save",
    ] {
        let run = has_many_before_after_add_app::controller_app(create).run_ruby(has_many_before_after_add_app::POST);
        run.assert_passes();
        assert!(run.stdout.contains("signed"), "{create}: {}", run.stdout);
    }
}

fn with_callbacks(handler: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog().edit(
        "app/models/article.rb",
        "has_many :comments, dependent: :destroy",
        &format!("has_many :comments, dependent: :destroy, before_add: :stop, after_remove: :stop\n\n  def stop(_comment)\n    {handler}\n  end"),
    )
}

fn named(warnings: Vec<String>) -> Vec<&'static str> {
    ["before_add:", "after_remove:"].into_iter().filter(|option| warnings.iter().any(|w| w.contains(&format!("has_many :comments, {option}")))).collect()
}

#[test]
fn the_forms_no_target_runs_are_reported_by_check() {
    assert_eq!(named(with_callbacks("throw :abort").ingest_warnings()), ["before_add:", "after_remove:"]);
    assert_eq!(named(with_callbacks("nil").ingest_warnings()), ["after_remove:"]);
}

/// What a method of the owner's cannot hold, or would stop the add from further down.
#[test]
fn a_handler_it_cannot_carry_is_reported() {
    let written = |options: &str| {
        named(
            emit_and_run::real_blog()
                .edit("app/models/article.rb", "has_many :comments, dependent: :destroy", &format!("prefix = \"x\"\n  has_many :comments, dependent: :destroy, {options}\n\n  def stop(_comment)\n    halt\n  end\n\n  def halt\n    throw :abort\n  end"))
                .ingest_warnings(),
        )
    };
    assert!(written("before_add: ->(owner, comment) { comment.body = owner.title }").is_empty());
    for handler in [
        ":stop",
        "->(_owner, comment) { comment.body = prefix }",
        "->(_owner, comment, **options) { comment.body = options.to_s }",
        "->(_owner, comment) { @last = comment }",
        "->(_owner, comment) { prefix = comment.body }",
        "->(_owner, comment) { next if comment.body.nil?; comment.body = \"x\" }",
        "->(_owner, comment) { break if comment.body.nil?; comment.body = \"x\" }",
    ] {
        assert_eq!(written(&format!("before_add: {handler}")), ["before_add:"], "{handler}");
    }
}

#[test]
fn a_target_with_no_callbacks_reports_them() {
    let of = |target| named(with_callbacks("nil").lowering_warnings(target).into_iter().map(|w| w.message).collect());
    assert_eq!(of(BuildTarget::Rust), ["before_add:"]);
    assert!(of(BuildTarget::Spinel).is_empty());
}

#[test]
fn the_adds_beside_them_are_as_rails() {
    let run = has_many_before_after_add_app::near_app().run_ruby(has_many_before_after_add_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(has_many_before_after_add_app::NEAR_EXPECTED), "{}", run.stdout);
}

#[test]
fn the_adds_of_a_relation_that_finds_none_run_them() {
    let run = has_many_before_after_add_app::found_app().run_ruby(has_many_before_after_add_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(has_many_before_after_add_app::FOUND_EXPECTED), "{}", run.stdout);
}
