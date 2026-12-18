//! A controller's own `before_action` whose target is its own private method is spliced into the actions it
//! applies to (`inline_before_filters`), so the body typer sees the ivars it sets. The splice sits outside the
//! filter chain, so it may only happen where it answers as the chain does: not for a filter a
//! `skip_before_action` names (#2687), and not in a controller another controller inherits from (#2688), whose
//! actions the subclass runs with its own chain and its own filter targets. Answers are Rails 8.1.4.1's.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const PRIVATE_LOADER: &str = "  private\n\n  def load_label\n    @label = \"loaded\"\n  end\n";

/// `GET path` on the emitted app answers `want` as plain text.
fn answers(controllers: &[(&str, &str)], routes: &[(&str, &str)], gets: &[(&str, &str)]) {
    let mut app = emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n");
    for (file, source) in controllers {
        app = app.write(&format!("app/controllers/{file}.rb"), source);
    }
    let routes: String = routes.iter().map(|(path, to)| format!("  get \"{path}\" => \"{to}\"\n")).collect();
    app = app.write("config/routes.rb", &format!("Rails.application.routes.draw do\n{routes}end\n"));
    let checks: String = gets
        .iter()
        .map(|(path, want)| {
            let (path, query) = path.split_once('?').unwrap_or((path, ""));
            format!(
                "check.({path:?}, {query:?}, {want:?})\n"
            )
        })
        .collect();
    let script = format!(
        r##"check = lambda do |path, query, want|
  status, _headers, body = begin
    Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => query, "rack.input" => StringIO.new(""))
  rescue StandardError, NotImplementedError => e
    [e.class.name, {{}}, [e.message[0, 100]]]
  end
  text = +""
  body.each {{ |part| text << part }}
  got = [status, text]
  raise "#{{path}}?#{{query}}: got #{{got.inspect}}, want #{{[200, want].inspect}}" unless got == [200, want]
end
{checks}puts "filter chain passed"
"##
    );
    let run = app.run_ruby(&script);
    run.assert_passes();
    assert!(run.stdout.contains("filter chain passed"), "{}", run.stdout);
}

fn labels(skip: &str) -> String {
    format!(
        "class LabelsController < ApplicationController\n  before_action :load_label\n  {skip}\n\n  def index\n    render plain: \"index:#{{@label}}\"\n  end\n\n  def show\n    render plain: \"show:#{{@label}}\"\n  end\n\n{PRIVATE_LOADER}\n  def skip_it?\n    params[:skip] == \"1\"\n  end\nend\n"
    )
}

const LABEL_ROUTES: &[(&str, &str)] = &[("/labels", "labels#index"), ("/labels/show", "labels#show")];

/// `skip_before_action :load_label, only: [:index]` in the controller that declares it: `index` runs without it
/// (#2687).
#[test]
fn an_own_skip_with_only_skips_the_filter_for_those_actions() {
    let source = labels("skip_before_action :load_label, only: [:index]");
    answers(&[("labels_controller", &source)], LABEL_ROUTES, &[("/labels", "index:"), ("/labels/show", "show:loaded")]);
}

/// The same with `except: [:show]` (#2687).
#[test]
fn an_own_skip_with_except_skips_the_filter_for_the_other_actions() {
    let source = labels("skip_before_action :load_label, except: [:show]");
    answers(&[("labels_controller", &source)], LABEL_ROUTES, &[("/labels", "index:"), ("/labels/show", "show:loaded")]);
}

/// An unscoped own skip: the filter runs nowhere (#2687).
#[test]
fn an_unscoped_own_skip_skips_the_filter_everywhere() {
    let source = labels("skip_before_action :load_label");
    answers(&[("labels_controller", &source)], LABEL_ROUTES, &[("/labels", "index:"), ("/labels/show", "show:")]);
}

/// `skip_before_action :load_label, if: :skip_it?`: the filter runs only when `skip_it?` is false (#2687).
#[test]
fn an_own_skip_with_if_skips_the_filter_when_its_condition_holds() {
    let source = labels("skip_before_action :load_label, if: :skip_it?");
    answers(&[("labels_controller", &source)], LABEL_ROUTES, &[("/labels?skip=1", "index:"), ("/labels", "index:loaded")]);
}

const COUNTS: &str = "class CountsController < ApplicationController\n  before_action :bump\n\n  def index\n    render plain: \"index:#{@n}\"\n  end\n\n  private\n\n  def bump\n    @n = @n.to_i + 1\n  end\nend\n";

/// A subclass that inherits `index` runs the parent's filter once, as the parent does (#2688).
#[test]
fn an_inherited_filter_runs_once_in_a_subclass() {
    answers(
        &[("counts_controller", COUNTS), ("counts_child_controller", "class CountsChildController < CountsController\nend\n")],
        &[("/counts", "counts#index"), ("/counts_child", "counts_child#index")],
        &[("/counts", "index:1"), ("/counts_child", "index:1")],
    );
}

/// A subclass's skip of the inherited filter removes it from the inherited action (#2688).
#[test]
fn a_subclass_skip_removes_an_inherited_filter_from_an_inherited_action() {
    answers(
        &[
            ("counts_controller", COUNTS),
            ("skip_child_controller", "class SkipChildController < CountsController\n  skip_before_action :bump\nend\n"),
        ],
        &[("/counts", "counts#index"), ("/skip_child", "skip_child#index")],
        &[("/counts", "index:1"), ("/skip_child", "index:")],
    );
}

/// A subclass that overrides the filter's target runs its own target for the inherited action (#2688).
#[test]
fn a_subclass_override_of_the_filter_target_runs_for_an_inherited_action() {
    answers(
        &[
            (
                "base_resource_controller",
                "class BaseResourceController < ApplicationController\n  before_action :set_resource\n\n  def show\n    render plain: \"show:#{@resource}\"\n  end\n\n  private\n\n  def set_resource\n    raise NotImplementedError\n  end\nend\n",
            ),
            (
                "child_resource_controller",
                "class ChildResourceController < BaseResourceController\n  private\n\n  def set_resource\n    @resource = \"child\"\n  end\nend\n",
            ),
        ],
        &[("/child_resource", "child_resource#show")],
        &[("/child_resource", "show:child")],
    );
}

/// `skip_around_action :wrap_label, if: -> { params[:skip] == "1" }` of an inherited around filter: the filter
/// still wraps the action when the condition is false. The skip's guard used to be dropped, which removed the
/// filter for every request (#2687).
#[test]
fn a_guarded_skip_of_an_inherited_around_filter_skips_it_only_when_its_condition_holds() {
    let mut app = emit_and_run::empty_app().write(
        "app/controllers/application_controller.rb",
        "class ApplicationController < ActionController::API\n  around_action :wrap_label\n\n  private\n\n  def wrap_label\n    @label = \"wrapped\"\n    yield\n  end\nend\n",
    );
    app = app
        .write(
            "app/controllers/around_labels_controller.rb",
            "class AroundLabelsController < ApplicationController\n  skip_around_action :wrap_label, if: -> { params[:skip] == \"1\" }\n\n  def index\n    render plain: \"index:#{@label}\"\n  end\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\n  get \"/around_labels\" => \"around_labels#index\"\nend\n");
    let run = app.run_ruby(
        r##"[["skip=1", "index:"], ["", "index:wrapped"]].each do |query, want|
  _status, _headers, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/around_labels", "QUERY_STRING" => query, "rack.input" => StringIO.new(""))
  text = +""
  body.each { |part| text << part }
  raise "?#{query}: got #{text.inspect}, want #{want.inspect}" unless text == want
end
puts "around skip passed"
"##,
    );
    run.assert_passes();
    assert!(run.stdout.contains("around skip passed"), "{}", run.stdout);
}

/// `before_action :load_label`, `skip_before_action :load_label`, then `before_action :load_label` again: the skip
/// removes only the registration before it, so the filter runs once (#2687).
#[test]
fn a_filter_registered_again_after_its_skip_runs() {
    let source = "class LabelsController < ApplicationController\n  before_action :load_label\n  skip_before_action :load_label\n  before_action :load_label\n\n  def index\n    render plain: \"index:#{@label}\"\n  end\n\n  private\n\n  def load_label\n    @label = \"#{@label}loaded\"\n  end\nend\n";
    answers(&[("labels_controller", source)], &[("/labels", "labels#index")], &[("/labels", "index:loaded")]);
}

/// Two guarded skips of one filter (`if: :a?`, `if: :b?`): the filter runs only while neither condition holds
/// (#2687).
#[test]
fn two_guarded_skips_of_a_filter_skip_it_when_either_condition_holds() {
    let source = "class LabelsController < ApplicationController\n  before_action :load_label\n  skip_before_action :load_label, if: :a?\n  skip_before_action :load_label, if: :b?\n\n  def index\n    render plain: \"index:#{@label}\"\n  end\n\n  private\n\n  def a?\n    params[:a] == \"1\"\n  end\n\n  def b?\n    params[:b] == \"1\"\n  end\n\n  def load_label\n    @label = \"loaded\"\n  end\nend\n";
    answers(
        &[("labels_controller", source)],
        &[("/labels", "labels#index")],
        &[("/labels", "index:loaded"), ("/labels?a=1", "index:"), ("/labels?b=1", "index:"), ("/labels?a=1&b=1", "index:")],
    );
}
