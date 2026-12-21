//! The Ruby half of `support/time_select_app.rs`.

use super::time_select_app::{app, script};

#[test]
fn a_time_select_renders_as_rails_does() {
    let run = app().run_ruby(&script());
    run.assert_passes();
    assert!(run.stdout.contains("time_select passed"), "{}", run.stdout);
}

/// An option Rails reads at render that the lowering does not model is an error, not dropped markup.
#[test]
fn a_time_select_option_it_does_not_model_is_reported() {
    let (_, errors) = super::emit_and_run::real_blog()
        .edit("db/schema.rb", "    t.string \"title\"\n", "    t.string \"title\"\n    t.time \"starts_at\"\n")
        .write("app/views/articles/_form.html.erb", "<%= form_with(model: article) do |form| %><%= form.time_select :starts_at, minute_step: 15 %><% end %>\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("form.time_select") && e.contains("minute_step")), "{errors:#?}");
}

/// Rails' hidden date fields take the html options' `disabled` too (`build_hidden` merges `@html_options.slice(:disabled)`).
#[test]
fn a_disabled_time_select_disables_its_hidden_date() {
    let run = super::emit_and_run::real_blog()
        .edit("db/schema.rb", "    t.string \"title\"\n", "    t.string \"title\"\n    t.time \"starts_at\"\n")
        .write("app/views/articles/_form.html.erb", "<%= form_with(model: article) do |form| %><%= form.time_select :starts_at, {}, { disabled: true } %><% end %>\n")
        .run_ruby(
            "io = +\"\"\nViews::Articles.form_into(io, Article.new, nil, nil)\nhidden = io.scan(/<input type=\"hidden\" id=\"article_starts_at_[123]i\"[^>]*>/)\nraise \"hidden #{hidden.inspect}\" unless hidden.length == 3 && hidden.all? { |h| h.end_with?('autocomplete=\"off\" disabled=\"disabled\" />') }\nraise \"select #{io}\" unless io.include?('name=\"article[starts_at(4i)]\" disabled=\"disabled\">')\nputs \"disabled passed\"\n",
        );
    run.assert_passes();
    assert!(run.stdout.contains("disabled passed"), "{}", run.stdout);
}

/// A `default:` outside the hour's or minute's options, and an html `id:`, are reported rather than rendered wrong.
#[test]
fn a_time_select_default_out_of_range_or_an_html_id_is_reported() {
    for call in ["form.time_select :starts_at, { default: { hour: 25 } }", "form.time_select :starts_at, {}, { id: \"x\" }"] {
        let (_, errors) = super::emit_and_run::real_blog()
            .edit("db/schema.rb", "    t.string \"title\"\n", "    t.string \"title\"\n    t.time \"starts_at\"\n")
            .write("app/views/articles/_form.html.erb", &format!("<%= form_with(model: article) do |form| %><%= {call} %><% end %>\n"))
            .emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("form.time_select")), "{call}: {errors:#?}");
    }
}

/// `time_separator:` joins the hour and minute selects as written, unescaped, and nil keeps `" : "` (actionview 8.1.4).
#[test]
fn a_time_separator_joins_the_selects_as_rails_does() {
    let run = super::emit_and_run::real_blog()
        .edit("db/schema.rb", "    t.string \"title\"\n", "    t.string \"title\"\n    t.time \"starts_at\"\n")
        .write(
            "app/views/articles/_form.html.erb",
            "<%= form_with(model: article) do |form| %><%= form.time_select :starts_at, { default: { hour: \"00\", minute: \"00\" }, time_separator: \"hours\" } %>|<%= form.time_select :starts_at, time_separator: \"<b>&</b>\" %>|<%= form.time_select :starts_at, time_separator: nil %><% end %>\n",
        )
        .run_ruby(
            "io = +\"\"\nViews::Articles.form_into(io, Article.new, nil, nil)\ngot = io.scan(/<\\/select>\\n([^<|]*(?:<b>&<\\/b>)?)<select/).flatten\nraise \"separators #{got.inspect}\" unless got == [\"hours\", \"<b>&</b>\", \" : \"]\nputs \"separator passed\"\n",
        );
    run.assert_passes();
    assert!(run.stdout.contains("separator passed"), "{}", run.stdout);
}
