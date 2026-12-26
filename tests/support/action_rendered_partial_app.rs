//! Partials an action renders with no view between, each reading an ivar the action set. The answers are Rails 8.1.4's
//! on the same source.

use super::emit_and_run;

const PREVIEWS: &str = r##"class PreviewsController < ApplicationController
  before_action { @count = 41 }

  def whole
    @heading = "whole"
    render partial: "articles/card"
  end

  def string
    @heading = "string"
    html = render_to_string(partial: "articles/card")
    render html: html.html_safe
  end

  def json
    @heading = "json"
    render json: { html: render_to_string(partial: "articles/card") }
  end

  def nested
    @heading = "nested"
    render partial: "shared/nest"
  end

  def helper
    @heading = "helper"
    show_card
  end

  def bare
    @heading = "bare"
    render partial: "card", locals: { n: 2 }
  end

  private

  def show_card = render(partial: "articles/card")
end
"##;

const SPECIALS: &str = r##"class SpecialsController < PreviewsController
  def own
    @heading = "own"
    render partial: "only", locals: { n: 3 }
  end

  def placed
    @heading = "placed"
    render "_only", layout: false, locals: { n: 4 }
  end
end
"##;

const ROUTES: &str = r##"  get "/previews/whole", to: "previews#whole"
  get "/previews/string", to: "previews#string"
  get "/previews/json", to: "previews#json"
  get "/previews/nested", to: "previews#nested"
  get "/previews/helper", to: "previews#helper"
  get "/previews/bare", to: "previews#bare"
  get "/specials/own", to: "specials#own"
  get "/specials/placed", to: "specials#placed"
"##;

pub const PAGES: [(&str, &str); 8] = [
    ("/previews/whole", "<h2>whole</h2>"),
    ("/previews/string", "<h2>string</h2>"),
    ("/previews/json", r#"{"html":"<h2>json</h2>\n"}"#),
    ("/previews/nested", "<b><h2>nested</h2>\n|42</b>"),
    ("/previews/helper", "<h2>helper</h2>"),
    ("/previews/bare", "<u>bare 2</u>"),
    // `only` is in the parent controller's directory.
    ("/specials/own", "<s>own 3</s>"),
    ("/specials/placed", "<s>placed 4</s>"),
];

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("app/controllers/previews_controller.rb", PREVIEWS)
        .write("app/controllers/specials_controller.rb", SPECIALS)
        .write("app/views/articles/_card.html.erb", "<h2><%= @heading %></h2>\n")
        .write("app/views/shared/_nest.html.erb", "<b><%= render \"articles/card\" %>|<%= @count + 1 %></b>\n")
        .write("app/views/previews/_card.html.erb", "<u><%= @heading %> <%= n %></u>\n")
        .write("app/views/previews/_only.html.erb", "<s><%= @heading %> <%= n %></s>\n")
        .edit("config/routes.rb", "Rails.application.routes.draw do\n", &format!("Rails.application.routes.draw do\n{ROUTES}"))
}
