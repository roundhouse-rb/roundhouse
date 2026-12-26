//! #2661, over `support/render_to_string_html_app.rs`.

use super::emit_and_run;
use super::render_to_string_html_app::{app, ANSWERS};

#[test]
fn render_to_string_html_answers_its_string() {
    let run = app().run_ruby(&format!(
        r##"{ANSWERS}.each do |action, status, text|
  got = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/gadgets/#{{action}}", "QUERY_STRING" => "", "HTTP_HOST" => "localhost", "rack.input" => StringIO.new(""))
  raise "#{{action}}: #{{got.inspect}}" unless got[0] == status && got[2].join == text
end
puts "render_to_string html passed"
"##
    ));
    run.assert_passes();
    assert!(run.stdout.contains("render_to_string html passed"), "{}", run.stdout);
}

/// Where the html-safe mark could tell, or the value may carry one no type says, the call stays an error.
#[test]
fn render_to_string_html_is_refused_where_its_mark_could_tell() {
    for body in [
        "@held = render_to_string(html: \"<\")\n    render plain: @held",
        "held = render_to_string(html: \"<\")\n    render plain: held + \"<\"",
        "held = render_to_string(html: \"<\")\n    held = \"<\" if params[:q]\n    render html: held",
        "held = render_to_string(html: helpers.tag.b(\"x\"))\n    render plain: held",
        "held = render_to_string(html: \"<\", status: 418)\n    render plain: held",
        // Written again inside another rendered value, or by a pattern.
        "held = render_to_string(html: \"<\")\n    other = render_to_string(html: \"#{held = params[:q]}\")\n    render html: held",
        "held = render_to_string(html: \"<\")\n    params[:q] => held\n    render html: held",
        "held = render_to_string(html: \"<\")\n    case params[:q]\n    in String => held\n    end\n    render html: held",
    ] {
        let (_emitted, errors) = emit_and_run::real_blog()
            .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/gadgets/one\" => \"gadgets#one\"\n")
            .write("app/controllers/gadgets_controller.rb", &format!("class GadgetsController < ApplicationController\n  def one\n    {body}\n  end\nend\n"))
            .emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("render_to_string html:")), "{body}: {errors:?}");
    }
}

/// So does a `rescue_from` handler's exception.
#[test]
fn an_exception_a_branch_may_render_over_is_escaped() {
    let (emitted, errors) = emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/gadgets/one\" => \"gadgets#one\"\n")
        .write(
            "app/controllers/gadgets_controller.rb",
            "class GadgetsController < ApplicationController\n  rescue_from ArgumentError do |error|\n    error = render_to_string(html: \"<\") if params[:replace]\n    render html: error\n  end\n\n  def one\n    raise ArgumentError, params[:q].to_s\n  end\nend\n",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    let body = std::fs::read_to_string(emitted.join("app/controllers/gadgets_controller.rb")).unwrap_or_default();
    assert!(!errors.is_empty() || !body.contains("html_safe") && body.contains("html_escape("), "{errors:?}\n{body}");
}

/// `gsub!` leaves a buffer Rails escapes. A test of the text leaves it marked.
#[test]
fn rendered_markup_that_is_changed_in_place_is_escaped() {
    for (body, escaped) in [
        ("held = render_to_string(partial: \"articles/form\")\n    held.gsub!(\"x\", params[:q].to_s)\n    render html: held", true),
        ("held = render_to_string(partial: \"articles/form\")\n    render html: held if held.present?", false),
    ] {
        let (emitted, errors) = emit_and_run::real_blog()
            .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/gadgets/one\" => \"gadgets#one\"\n")
            .write("app/controllers/gadgets_controller.rb", &format!("class GadgetsController < ApplicationController\n  def one\n    {body}\n  end\nend\n"))
            .emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.is_empty(), "{errors:?}");
        let text = std::fs::read_to_string(emitted.join("app/controllers/gadgets_controller.rb")).unwrap();
        assert_eq!(text.contains("html_escape(held)"), escaped, "{text}");
    }
}

/// A parameter holds what its caller gave where the render that would replace it did not run: Rails escapes that.
#[test]
fn a_parameter_a_branch_may_render_over_is_escaped() {
    let (emitted, errors) = emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/gadgets/one\" => \"gadgets#one\"\n")
        .write(
            "app/controllers/gadgets_controller.rb",
            "class GadgetsController < ApplicationController\n  def one\n    deliver(params[:q].to_s)\n  end\n\n  private\n\n  def deliver(held)\n    held = render_to_string(html: \"<\") if params[:replace]\n    render html: held\n  end\nend\n",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    let body = std::fs::read_to_string(emitted.join("app/controllers/gadgets_controller.rb")).unwrap_or_default();
    assert!(!errors.is_empty() || !body.contains("html_safe") && body.contains("html_escape(held)"), "{errors:?}\n{body}");
}
