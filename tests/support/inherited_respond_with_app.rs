//! The app `tests/emit_and_run/inherited_respond_with.rs` and its Spinel twin share: controllers that declare
//! `respond_to` and inherit the action whose `respond_with` answers (#2915).

use super::emit_and_run;

/// As a gem's: it declares no formats, and `Namer` is `Kit::Namer` wherever the action runs.
pub const PARENT: &str = r##"module Kit
  class RecordsController < ApplicationController
    PREFIX = "/kit"

    skip_forgery_protection

    def create
      @article = Article.new(title: Namer.call(params[:name]), body: "a body long enough to pass")
      @article.valid?
      respond_with @article, location: "#{PREFIX}/1"
    end

    def update
      @article = Article.new(title: params[:name], body: "a body long enough to pass")
      respond_with @article, location: "/w"
    end

    def ping
      render plain: "pong"
    end
  end
end
"##;

fn namer(module: &str, prefix: &str) -> String {
    format!("module {module}\n  class Namer\n    def self.call(name)\n      name.nil? ? nil : \"{prefix}-#{{name}}\"\n    end\n  end\nend\n")
}

/// Verb, path, JSON body, `Accept`, and the status, `Location` and a part of the body that Rails 8.1.4 with responders
/// 3.2.1 answers.
pub const CASES: &[(&str, &str, &str, &str, u16, &str, &str)] = &[
    ("POST", "/gadgets", r#"{"name":"x"}"#, "application/json", 201, "/kit/1", r#""title":"kit-x""#),
    ("POST", "/gadgets", "{}", "application/json", 422, "", r#"{"errors":{"title":"#),
    ("POST", "/gadgets", r#"{"name":"x"}"#, "text/html", 406, "", ""),
    ("PUT", "/gadgets", r#"{"name":"x"}"#, "application/json", 204, "/w", ""),
    ("GET", "/gadgets/ping", "", "application/json", 200, "", "pong"),
    ("POST", "/children", r#"{"name":"c"}"#, "application/json", 201, "/kit/1", r#""title":"kit-c""#),
    ("POST", "/pages", r#"{"name":"p"}"#, "text/html", 302, "/kit/1", ""),
];

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  post \"/gadgets\", to: \"gadgets/records#create\"\n  put \"/gadgets\", to: \"gadgets/records#update\"\n  get \"/gadgets/ping\", to: \"gadgets/records#ping\"\n  post \"/children\", to: \"gadgets/children#create\"\n  post \"/pages\", to: \"gadgets/pages#create\"\n",
        )
        .write("app/controllers/kit/records_controller.rb", PARENT)
        .write("app/models/kit/namer.rb", &namer("Kit", "kit"))
        .write("app/models/gadgets/namer.rb", &namer("Gadgets", "app"))
        .write("app/controllers/gadgets/records_controller.rb", "module Gadgets\n  class RecordsController < Kit::RecordsController\n    respond_to :json\n  end\nend\n")
        .write("app/controllers/gadgets/children_controller.rb", "module Gadgets\n  class ChildrenController < RecordsController\n  end\nend\n")
        .write("app/controllers/gadgets/pages_controller.rb", "module Gadgets\n  class PagesController < Kit::RecordsController\n    respond_to :html\n  end\nend\n")
}
