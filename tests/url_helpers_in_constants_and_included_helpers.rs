//! `Rails.application.routes.url_helpers` inside constant initializers
//! (`Class.new { include Rails.application.routes.url_helpers; include SomeHelper }.new`),
//! including promoted `app/helpers` modules into Ruby classes, and dynamic
//! `public_send(route)` in helper modules.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const ROUTES_RB: &str = r#"Rails.application.routes.draw do
  root to: "home#index"
  resources :projects, only: [:index, :show]
end
"#;

const NAV_HELPER_RB: &str = r#"module NavHelper
  def nav_path(key)
    route = key == :projects ? :projects_path : :root_path
    public_send(route)
  end

  private

  def secret_nav
    "hidden"
  end
end
"#;

const SEARCH_HELPER_RB: &str = r#"module SearchHelper
  def search_target(kind, key)
    case kind
    when :place then nav_path(key)
    when :project then project_path(key)
    else root_path
    end
  end
end
"#;

const TOOL_RB: &str = r#"module Tools
  class Lookup
    PATHS = Class.new do
      include Rails.application.routes.url_helpers
      include NavHelper
      include SearchHelper
    end.new

    def path_for(kind, key)
      PATHS.search_target(kind, key)
    end

    def direct_projects_path
      PATHS.projects_path
    end
  end
end
"#;

#[test]
fn class_new_constant_with_url_helpers_and_included_helpers_runs() {
    emit_and_run::empty_app()
        .write("config/routes.rb", ROUTES_RB)
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("app/controllers/home_controller.rb", "class HomeController < ApplicationController\n  def index\n    render plain: 'ok'\n  end\nend\n")
        .write("app/controllers/projects_controller.rb", "class ProjectsController < ApplicationController\n  def index\n    render plain: 'list'\n  end\n  def show\n    render plain: params[:id].to_s\n  end\nend\n")
        .write("app/helpers/nav_helper.rb", NAV_HELPER_RB)
        .write("app/helpers/search_helper.rb", SEARCH_HELPER_RB)
        .write("app/services/tools/lookup.rb", TOOL_RB)
        .run_ruby(
            r#"
tool = Tools::Lookup.new
raise "place=#{tool.path_for(:place, :projects).inspect}" unless tool.path_for(:place, :projects) == "/projects"
raise "home=#{tool.path_for(:place, :home).inspect}" unless tool.path_for(:place, :home) == "/"
raise "project=#{tool.path_for(:project, 42).inspect}" unless tool.path_for(:project, 42) == "/projects/42"
raise "direct=#{tool.direct_projects_path.inspect}" unless tool.direct_projects_path == "/projects"
raise "helper direct=#{NavHelper.nav_path(:projects).inspect}" unless NavHelper.nav_path(:projects) == "/projects"
raise "private helper must not leak" if Tools::Lookup::PATHS.respond_to?(:secret_nav)
puts "ok"
"#,
        );
}

#[test]
fn unknown_constant_inside_include_argument_is_still_refused() {
    let (_tree, errors) = emit_and_run::empty_app()
        .write("config/routes.rb", ROUTES_RB)
        .write(
            "app/services/broken_include.rb",
            "class BrokenInclude\n  OBJ = Class.new do\n    include MissingNamespace.helpers\n  end.new\nend\n",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(
        errors.iter().any(|e| e.contains("MissingNamespace")),
        "expected MissingNamespace constant error, got: {errors:?}"
    );
}
