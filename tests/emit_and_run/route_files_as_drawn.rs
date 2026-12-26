//! The Ruby lane of `support/route_files_as_drawn_app.rs` (#2438), and the route files Rails refuses to draw.

use roundhouse::project::BuildTarget;

use super::{emit_and_run, route_files_as_drawn_app};

#[test]
fn a_route_file_is_drawn_as_rails_draws_it() {
    let run = route_files_as_drawn_app::app().run_ruby(route_files_as_drawn_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("routes as drawn passed"), "{}", run.stdout);
}

/// A request reaches the action, whose format is the extension the path carries.
#[test]
fn an_unregistered_extension_reaches_the_action() {
    const TEST: &str = "test/controllers/pages_controller_test.rb";
    route_files_as_drawn_app::app()
        .write("test/controllers/articles_controller_test.rb", "")
        .write(
            TEST,
            r#"require "test_helper"

class PagesControllerTest < ActionDispatch::IntegrationTest
  test "each path answers from the route Rails takes" do
    { "/first.xlsx" => "seen", "/feed.json" => "show", "/feed.xml" => "seen", "/posts/7/preview" => "show", "/docs//status" => "seen" }.each do |path, body|
      get path
      assert_response :success
      assert_equal body, response.body
    end
  end
end
"#,
        )
        .run_test(TEST)
        .assert_passes();
}

fn refusals(routes: &str) -> Vec<String> {
    let (_tree, errors) = emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", &format!("  root \"articles#index\"\n{routes}\n"))
        .write("app/controllers/pages_controller.rb", "class PagesController < ApplicationController\n  def show\n    head :ok\n  end\nend\n")
        .emit(BuildTarget::Ruby);
    errors.into_iter().filter(|e| e.contains("Rails does not draw this route")).collect()
}

/// Rails 8.1.4 raises `ArgumentError: Invalid route name, already in use: 'health'` as it draws each of these.
#[test]
fn a_name_an_earlier_route_has_is_refused() {
    for (routes, name) in [
        ("  get :health, to: \"pages#show\"\n  get \"other\", to: \"pages#show\", as: :health", "health"),
        ("  resources :racks, only: :index\n  get \"x\", to: \"pages#show\", as: :racks", "racks"),
        ("  root to: \"pages#show\"", "root"),
        ("  %w[a b].each { |x| get x, to: \"pages#show\", as: :same }", "same"),
        ("  resources(:racks, only: []) { get :peek, on: :member, to: \"pages#show\" }\n  get \"y\", to: \"pages#show\", as: :peek_rack", "peek_rack"),
    ] {
        let found = refusals(routes);
        assert!(found.len() == 1 && found[0].contains(&format!("already in use: '{name}'")), "{routes}: {found:#?}");
    }
}

/// Rails draws each of these: a name it derives gives way to one in use, one `match` is one route, and `as: nil` names none.
#[test]
fn a_name_that_is_not_given_twice_is_drawn() {
    for routes in [
        "  get \"other\", to: \"pages#show\", as: :health\n  get :health, to: \"pages#show\"",
        "  match \"m\", to: \"pages#show\", via: [:get, :post], as: :m",
        "  get \"o(/:a(/:b))\", to: \"pages#show\", as: :o",
        "  get \"m\", to: \"pages#show\", as: :m\n  namespace(:admin) { get \"m\", to: \"/pages#show\", as: :m }",
        "  get \"n\", to: \"pages#show\", as: nil\n  get \"n2\", to: \"pages#show\", as: nil",
        "  scope(\"admin\") { get \"h/:controller_name\", to: \"pages#show\" }",
        // One arm is drawn. The conditional is reported for itself.
        "  if ENV[\"API_ONLY\"]\n    get \"a\", to: \"pages#show\", as: :home\n  else\n    get \"b\", to: \"pages#show\", as: :home\n  end",
    ] {
        assert_eq!(refusals(routes), Vec::<String>::new(), "{routes}");
    }
}

/// Rails 8.1.4 raises `ArgumentError: :controller segment is not allowed within a namespace block`.
#[test]
fn a_controller_segment_under_a_module_is_refused() {
    for routes in [
        "  namespace :admin do\n    get \"health/:controller/:action\", to: \"pages#show\"\n  end",
        "  scope(module: \"admin\") { get \"h(/:controller)\", to: \"pages#show\" }",
    ] {
        let found = refusals(routes);
        assert!(found.len() == 1 && found[0].contains(":controller segment is not allowed within a namespace block"), "{routes}: {found:#?}");
    }
}

/// `shallow_path:` moves the shallow routes, which the table does not follow; where no route is shallow it changes nothing.
#[test]
fn a_shallow_path_is_refused_only_beside_a_shallow_route() {
    let errors = |resources: &str| {
        let (_tree, errors) = emit_and_run::real_blog()
            .edit("config/routes.rb", "  root \"articles#index\"\n", &format!("  root \"articles#index\"\n  scope shallow_path: \"s\" do\n    {resources}\n  end\n"))
            .emit(BuildTarget::Ruby);
        errors
    };
    assert_eq!(errors("resources(:racks, only: [], shallow: true) { resources :bins, only: :show }").iter().filter(|e| e.contains("shallow_path")).count(), 1);
    assert_eq!(errors("resources(:racks, only: []) { resources :bins, only: :show }").iter().filter(|e| e.contains("shallow_path")).count(), 0);
}
