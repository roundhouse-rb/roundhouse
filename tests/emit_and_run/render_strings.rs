//! `render_strings_app` on CRuby.

use super::render_strings_app::{ANSWERS, app};

#[test]
fn a_rendered_string_and_a_variants_arm_are_as_rails() {
    let paths: Vec<&str> = ANSWERS.iter().map(|(path, ..)| *path).collect();
    let run = app().run_ruby(&format!(
        r##"
require "stringio"
%w[{}].each do |path|
  at, query = path.split("?")
  status, _, body = Main.run_rack({{ "REQUEST_METHOD" => "GET", "PATH_INFO" => at, "QUERY_STRING" => query.to_s, "HTTP_HOST" => "x", "REMOTE_ADDR" => "1.1.1.1", "HTTP_ACCEPT" => "text/html", "rack.input" => StringIO.new("") }})
  text = +""
  body.each {{ |part| text << part }}
  puts [path, status.to_i, text].inspect
end
"##,
        paths.join(" ")
    ));
    run.assert_passes();
    for (path, status, body) in ANSWERS {
        let line = format!("[{path:?}, {status}, {body:?}]\n");
        assert!(run.stdout.contains(&line), "{line}\n{}", run.stdout);
    }
}

#[test]
fn a_render_option_nothing_reads_is_reported() {
    for (written, named) in [
        ("render :show, variants: [:phone]", "render variants:"),
        ("render :show, **{ variants: [:phone] }", "render variants:"),
        ("render plain: render_to_string(:show, layout: params[:q] == \"1\")", "render_to_string layout:"),
        ("render plain: render_to_string(inline: \"<%= 1 %>\")", "render_to_string inline:"),
        ("render plain: render_to_string(partial: \"row\", collection: Article.all)", "render_to_string collection:"),
    ] {
        let errors = super::emit_and_run::real_blog()
            .edit("app/controllers/articles_controller.rb", "  def index\n", &format!("  def odd\n    {written}\n  end\n\n  def index\n"))
            .check_errors();
        assert!(errors.iter().any(|e| e.contains(named)), "{written}: {errors:?}");
    }
}

/// A subclass has the template the base's action falls back to, which the base's own body cannot name.
#[test]
fn an_arm_that_falls_back_to_a_subclasss_template_is_reported() {
    let (_emitted, errors) = super::emit_and_run::real_blog()
        .write("app/controllers/shown_controller.rb", "class ShownController < ApplicationController\n  def odd\n    respond_to do |format|\n      format.html { |v| v.phone { head :ok } }\n    end\n  end\nend\n")
        .write("app/controllers/pages_controller.rb", "class PagesController < ShownController\nend\n")
        .write("app/views/pages/odd.html.erb", "<p>odd</p>\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("per request variant")), "{errors:?}");
}
