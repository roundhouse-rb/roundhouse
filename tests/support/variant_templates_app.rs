//! `request.variant` and the templates it picks (`show.html+plain.erb`), as Rails 8.1.4 answers.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/portals_controller_test.rb";

const FILES: &[(&str, &str)] = &[
    (
        "app/controllers/portals_controller.rb",
        r##"class PortalsController < ApplicationController
  before_action :pick
  layout "portal"

  def show
    @who = "ann"
  end

  def named
    @who = "bob"
    render :show, layout: false
  end

  def asks
    render plain: [request.variant.map(&:to_s).join("+"), request.variant.plain?.to_s, request.variant.any?.to_s].join(",")
  end

  private

  def pick
    request.variant = if params[:v] == "plain"
                        :plain
                      elsif params[:v] == "docs"
                        :docs
                      elsif params[:v] == "two"
                        [:docs, :plain]
                      end
  end
end
"##,
    ),
    ("app/views/layouts/portal.html.erb", "<main><%= yield %></main>"),
    ("app/views/layouts/portal.html+plain.erb", "<section><%= yield %></section>"),
    ("app/views/portals/show.html.erb", "<p><%= @who %></p><%= render \"row\", n: 1 %>"),
    ("app/views/portals/show.html+plain.erb", "<i><%= @who %></i><%= render \"row\", n: 2 %>"),
    ("app/views/portals/show.html+docs.erb", "<b><%= @who %></b>"),
    ("app/views/portals/_row.html.erb", "<u><%= n %></u>"),
    ("app/views/portals/_row.html+plain.erb", "<em><%= n %></em>"),
    (
        TEST,
        r##"require "test_helper"

class PortalsControllerTest < ActionDispatch::IntegrationTest
  test "a page, its layout and its partial" do
    get "/portals/show"
    assert_equal "<main><p>ann</p><u>1</u></main>", response.body
    get "/portals/show?v=plain"
    assert_equal "<section><i>ann</i><em>2</em></section>", response.body
  end

  test "a variant only some templates have" do
    get "/portals/show?v=docs"
    assert_equal "<main><b>ann</b></main>", response.body
  end

  test "several variants" do
    get "/portals/show?v=two"
    assert_equal "<section><b>ann</b></section>", response.body
  end

  test "a named template" do
    get "/portals/named?v=plain"
    assert_equal "<i>bob</i><em>2</em>", response.body
  end

  test "the variant itself" do
    get "/portals/asks"
    assert_equal ",false,false", response.body
    get "/portals/asks?v=plain"
    assert_equal "plain,true,true", response.body
    get "/portals/asks?v=two"
    assert_equal "docs+plain,true,true", response.body
  end
end
"##,
    ),
];

pub fn app() -> emit_and_run::Overlay {
    let app = emit_and_run::real_blog().edit(
        "config/routes.rb",
        "  root \"articles#index\"\n",
        "  root \"articles#index\"\n  get \"/portals/show\", to: \"portals#show\"\n  get \"/portals/named\", to: \"portals#named\"\n  get \"/portals/asks\", to: \"portals#asks\"\n",
    );
    FILES.iter().fold(app, |app, (path, text)| app.write(path, text))
}
