//! A concern's `included do` `alias_method` over a reader or writer of the includer that one of its own aliases took
//! first: the hook's method stands and the alias keeps the accessor. Expected values are Rails 8.1.4's. Shared by the
//! two lanes of `hook_alias_over_reader` (roundhouse#2659) and `hook_alias_over_writer` (roundhouse#2666).

use super::emit_and_run;

/// One controller, `included` its concern's source and `body` its own, whose `show` renders `read`.
pub fn app(concern: &str, body: &str, read: &str) -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write("app/controllers/concerns/hooked.rb", concern)
        .write("app/controllers/single_controller.rb", &format!("class SingleController < ApplicationController\n{body}\n  def show\n    render json: {{ got: {read} }}\n  end\nend\n"))
        .write("config/routes.rb", "Rails.application.routes.draw do\n  get \"/single\" => \"single#show\"\nend\n")
}

/// A script that asks for `/single` and raises unless it renders `want`.
pub fn script(want: &str) -> String {
    format!(
        r##"_status, _headers, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/single", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
text = +""
body.each {{ |part| text << part }}
raise "got #{{text}}" unless text == {:?}
"##,
        format!("{{\"got\":{want}}}")
    )
}
