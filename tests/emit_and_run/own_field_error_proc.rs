//! #1590, over `support/own_field_error_proc_app.rs`.

use super::emit_and_run;
use super::own_field_error_proc_app::{app, SCRIPT};
use roundhouse::project::BuildTarget;

#[test]
fn a_field_with_errors_goes_through_the_app_s_own_proc() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("field_error_proc passed"), "{}", run.stdout);
}

fn with_proc(path: &str, source: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog().write(path, source)
}

/// `config.action_view` in `config/application.rb`, a lambda, an early `next` and a tag kept under another name.
#[test]
fn a_proc_set_in_the_configuration_runs_as_written() {
    let script = r##"wrong = Article.new(title: "", body: "")
wrong.valid?
page = Views::Articles.form(wrong)
raise page unless page.include?("    <label for=\"article_title\">Title</label>\n    <span class=\"bad\"><input class=\"")
puts "configured proc passed"
"##;
    let value = "->(html_tag, instance) {\n      next html_tag if html_tag.start_with?(\"<label\")\n      kept = html_tag\n      \"<span class=\\\"bad\\\">#{kept}</span>\".html_safe\n    }";
    let configured = emit_and_run::real_blog().edit(
        "config/application.rb",
        "    # config.time_zone",
        &format!("    config.action_view.field_error_proc = {value}\n    # config.time_zone"),
    );
    configured.run_ruby(script).assert_passes();
    with_proc("config/initializers/forms.rb", &format!("Rails.application.configure do\n  config.action_view.field_error_proc = {value}\nend\n"))
        .run_ruby(script)
        .assert_passes();
    with_proc("config/initializers/forms.rb", &format!("ActiveSupport.on_load(:action_view) do\n  self.field_error_proc = {value}\nend\n"))
        .run_ruby(script)
        .assert_passes();
}

/// A non-FormBuilder class with a type argument (e.g. an ActiveRecord::Relation) calling `.select`
/// must not be flagged as a `field_with_errors` form helper under a custom `field_error_proc`.
#[test]
fn non_form_builder_select_is_not_flagged_under_custom_field_error_proc() {
    let (_emitted, errors) = emit_and_run::real_blog()
        .write(
            "config/initializers/field_error_proc.rb",
            "ActiveSupport.on_load(:action_view) do\n  self.field_error_proc = proc { |html_tag, instance| instance.object ? html_tag : html_tag }\nend\n",
        )
        .write(
            "app/models/article_finder.rb",
            "class ArticleFinder\n  def self.titles\n    Article.all.select(:title)\n  end\nend\n",
        )
        .emit(BuildTarget::Ruby);
    assert!(
        !errors.iter().any(|e| e.contains("article_finder.rb") && e.contains("field_error_proc")),
        "unexpected field_error_proc diagnostic on non-FormBuilder .select: {errors:?}"
    );
}

/// A local each branch assigns has a value whichever runs.
#[test]
fn a_local_both_branches_assign_is_known() {
    let body = "if html_tag.start_with?(\"<label\")\n    kept = html_tag\n  else\n    kept = \"<b>#{html_tag}</b>\".html_safe\n  end\n  kept";
    let source = format!("ActionView::Base.field_error_proc = Proc.new do |html_tag, instance|\n  {body}\nend\n");
    let errors = with_proc("config/initializers/field_error_proc.rb", &source).check_errors();
    assert!(errors.is_empty(), "{errors:?}");
}

/// A collection's check boxes are fields of the attribute too.
#[test]
fn a_collection_s_check_box_goes_through_the_proc() {
    app()
        .edit("app/views/articles/_form.html.erb", "<%= form.submit \"Save\" %>", "<%= form.collection_check_boxes :comment_ids, Comment.all, :id, :body %>")
        .edit("app/models/article.rb", "  validates :title, presence: true\n", "  validates :title, presence: true\n  validate { errors.add(:comment_ids, \"bad\") if title.blank? }\n")
        .run_ruby(
            r##"kept = Article.create!(title: "t", body: "long enough body")
comment = Comment.create!(article_id: kept.id, commenter: "c", body: "hi")
wrong = Article.new(title: "", body: "")
wrong.valid?
page = Views::Articles.form(wrong)
raise page unless page.include?("<input aria-invalid=\"true\" type=\"checkbox\" value=\"#{comment.id}\" name=\"article[comment_ids][]\"")
raise page unless page.include?("<input type=\"hidden\" name=\"article[comment_ids][]\" value=\"\" />")
"##,
        )
        .assert_passes();
}

/// A proc whose answer could differ from Rails' keeps its fields as errors.
#[test]
fn a_proc_that_reads_more_than_the_tag_stays_an_error() {
    for body in [
        // Reads the field.
        "\"#{html_tag}#{instance.error_message}\".html_safe",
        // Not html-safe: Rails escapes it.
        "\"<span>#{html_tag}</span>\"",
        "html_tag = html_tag.sub(\"<\", \"<\")\n  html_tag",
        // An html-safe buffer escapes what is added to it.
        "html_tag.insert(5, \" class='bad'\").html_safe",
        "(kept = html_tag).insert(0, \"<br>\").html_safe",
        "(html_tag + \"<br>\").html_safe",
        "html_tag.match(/.*/).string.dup.insert(0, \"<br>\").html_safe",
        // nil where the branch does not run.
        "kept = html_tag if html_tag.include?(\"textarea\")\n  kept",
        // Rails writes nothing for nil.
        "html_tag.html_safe if html_tag.include?(\"input\")",
        "[html_tag].map { |tag| tag + \"<br>\" }.join.html_safe",
        // The view the proc runs on.
        "content_tag(:div, html_tag)",
    ] {
        let source = format!("ActionView::Base.field_error_proc = Proc.new do |html_tag, instance|\n  {body}\nend\n");
        let (_emitted, errors) = with_proc("config/initializers/field_error_proc.rb", &source).emit(BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("field_error_proc")), "{body}: {errors:?}");
    }
    let twice = "ActionView::Base.field_error_proc = proc { |tag, _| tag }; if Rails.env.production?; ActionView::Base.field_error_proc = proc { |tag, _| \"<b>#{tag}</b>\".html_safe }; end\n";
    let (_emitted, errors) = with_proc("config/initializers/field_error_proc.rb", twice).emit(BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("field_error_proc")), "two writes on a line: {errors:?}");
    let environment = "Rails.application.configure do\n  config.action_view.field_error_proc = Proc.new { |html_tag, _| html_tag }\nend\n";
    let (_emitted, errors) = with_proc("config/environments/test.rb", environment).emit(BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("field_error_proc")), "{errors:?}");
    let (_emitted, errors) = app().write("config/initializers/other_forms.rb", environment).emit(BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("field_error_proc")), "{errors:?}");
    let guarded = "if Rails.env.production?\n  ActionView::Base.field_error_proc = Proc.new { |html_tag, _| html_tag }\nend\n";
    let (_emitted, errors) = with_proc("config/initializers/field_error_proc.rb", guarded).emit(BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("field_error_proc")), "{errors:?}");
}

/// A label's block is written in pieces, which the proc is not given.
#[test]
fn a_label_block_under_an_own_proc_stays_an_error() {
    let (_emitted, errors) = app()
        .edit("app/views/articles/_form.html.erb", "<%= form.label :title %>", "<%= form.label :title do %>T<% end %>")
        .emit(BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("field_error_proc") && e.contains("`label`")), "{errors:?}");
}

#[test]
fn a_strict_target_refuses_an_own_proc() {
    let (_emitted, errors) = app().emit(BuildTarget::Rust);
    assert!(errors.iter().any(|e| e.contains("field_error_proc")), "{errors:?}");
}
