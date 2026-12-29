//! `layout :method` whose method answers by the action. The answers are Rails 8.1.4's.

use super::emit_and_run;

/// path, body
pub const ANSWERS: &[(&str, &str)] = &[
    ("/signs/edit", "<admin><p>edit</p>\n</admin>\n"),
    ("/signs/new_one", "<auth><p>new_one</p>\n</auth>\n"),
    ("/signs/bare", "<p>bare</p>\n"),
    ("/signs/plain", "<main><p>plain</p>\n</main>\n"),
    ("/signs/shown", "<admin><p>edit</p>\n</admin>\n"),
    ("/more/edit", "<admin><p>more edit</p>\n</admin>\n"),
    ("/more/extra", "<auth><p>more extra</p>\n</auth>\n"),
    ("/cases/one", "<admin><p>case one</p>\n</admin>\n"),
    ("/cases/two", "<auth><p>case two</p>\n</auth>\n"),
    ("/cases/three", "<main><p>case three</p>\n</main>\n"),
];

pub fn app() -> emit_and_run::Overlay {
    let mut app = emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write(
            "app/controllers/signs_controller.rb",
            r##"class SignsController < ApplicationController
  layout :determine_layout

  def edit; end

  def new_one; end

  def bare; end

  def plain; end

  def shown
    render :edit_shown
  end

  private

  def determine_layout
    return false if action_name == "bare"
    return nil if action_name == "plain"

    %w(edit shown).include?(action_name) ? "admin" : "auth"
  end
end
"##,
        )
        .write("app/controllers/more_controller.rb", "class MoreController < SignsController\n  def edit; end\n\n  def extra; end\nend\n")
        .write(
            "app/controllers/cases_controller.rb",
            r##"class CasesController < ApplicationController
  layout :chosen

  def one; end

  def two; end

  def three; end

  private

  def chosen
    case action_name
    when "one", "other" then "admin"
    when "two"
      if action_name.in?(%w[two verify]) && controller_name == "cases"
        "auth"
      else
        "admin"
      end
    end
  end
end
"##,
        )
        .write(
            "config/routes.rb",
            r##"Rails.application.routes.draw do
  get "/signs/edit", to: "signs#edit"
  get "/signs/new_one", to: "signs#new_one"
  get "/signs/bare", to: "signs#bare"
  get "/signs/plain", to: "signs#plain"
  get "/signs/shown", to: "signs#shown"
  get "/more/edit", to: "more#edit"
  get "/more/extra", to: "more#extra"
  get "/cases/one", to: "cases#one"
  get "/cases/two", to: "cases#two"
  get "/cases/three", to: "cases#three"
end
"##,
        );
    for (name, tag) in [("application", "main"), ("admin", "admin"), ("auth", "auth")] {
        app = app.write(&format!("app/views/layouts/{name}.html.erb"), &format!("<{tag}><%= yield %></{tag}>\n"));
    }
    for (view, text) in [
        ("signs/edit", "edit"),
        ("signs/edit_shown", "edit"),
        ("signs/new_one", "new_one"),
        ("signs/bare", "bare"),
        ("signs/plain", "plain"),
        ("more/edit", "more edit"),
        ("more/extra", "more extra"),
        ("cases/one", "case one"),
        ("cases/two", "case two"),
        ("cases/three", "case three"),
    ] {
        app = app.write(&format!("app/views/{view}.html.erb"), &format!("<p>{text}</p>\n"));
    }
    app
}
