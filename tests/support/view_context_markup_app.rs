//! Markup asked of the view outside a template: through a `view_context` and through a controller's `helpers`.
#![allow(dead_code)]

use super::emit_and_run::Overlay;

pub const TEST: &str = "test/controllers/shelves_controller_test.rb";

pub const ANSWERS: &str = r##"require "test_helper"

class ShelvesControllerTest < ActionDispatch::IntegrationTest
  test "markup a view context answers stands in the page as it is" do
    get "/shelves"
    assert_response :success
    assert_select "p.link a[href='/shelves']", "a<b"
    assert_select "p.mail a[href='mailto:desk@example.com']", "a<b"
    assert_select "p.image img[alt='a<b']"
    assert_select "p.field input[name=shelf][value='a<b']"
    assert_includes response.body, %(<p class="cut">a&lt;b…</p>)
    assert_includes response.body, %(<p class="raw"><i>a</i></p>)
    assert_includes response.body, %(<p class="plain">a&lt;b</p>)
  end

  test "an object that renders itself links with the view it is given" do
    get "/shelves"
    assert_select "p.card a.card[href='/shelves']", "a<b"
  end

  test "a controller's helpers answer markup too" do
    get "/shelves"
    assert_select "p.proxy a[href='/shelves']", "a<b"
    assert_select "p.read a[href='/shelves']", "a<b"
    assert_includes response.body, "a&lt;b</form>"
    assert_select "div.asked form[action='/shelves']", "a<b"
    assert_select "div.set fieldset legend", "a<b"
    assert_select "div.boxed section.box", "a<b"
    assert_select "div.pressed form[action='/shelves'] button.go", "a<b"
    assert_select "div.mailed a.to[href='mailto:a@example.com']", "a<b"
    assert_select "div.plain", "a<b"
    assert_select "div.labelled label.l[for='shelf_name']", "a<b"
    assert_select "div.nested form a[href='/shelves']", "a<b"
    assert_select "p.kept a[href='/shelves']", "a<b"
    assert_select "div.list img[src='/shelf.png']", 1
    assert_select "div.list p", 1
    assert_select "div.button form[action='/shelves'] [type=submit]", 1
  end
end
"##;

const CONTROLLER: &str = r##"class ShelvesController < ApplicationController
  def index
    name = "a<b"
    @link = view_context.link_to(name, "/shelves")
    @mail = view_context.mail_to("desk@example.com", name)
    @image = view_context.image_tag("/shelf.png", alt: name)
    @field = view_context.text_field_tag(:shelf, name)
    @cut = view_context.truncate("a<b and more", length: 4, omission: "…")
    @raw = view_context.truncate("<i>a</i>", escape: false)
    @plain = name
    @card = Card.new(name)
    @proxy = helpers.link_to(name, "/shelves")
    @button = helpers.button_to(name, "/shelves")
    @kept = @card.link
    @form = view_context.form_tag("/shelves", method: :get) { name }
    @asked = helpers.form_tag("/shelves", method: :get) { name }
    @set = helpers.field_set_tag(name) { name }
    @boxed = view_context.content_tag(:section, class: "box") { name }
    @pressed = helpers.button_to("/shelves", class: "go") { name }
    @mailed = helpers.mail_to("a@example.com", class: "to") { name }
    @plain = helpers.link_to_if(false, "no", "/shelves") { name }
    @labelled = view_context.label_tag("shelf[name]", class: "l") { name }
    @nested = view_context.form_tag("/shelves", method: :get) { view_context.link_to(name, "/shelves") }
    @list = [@card.image, view_context.simple_format(name)]
  end
end
"##;

const PAGE: &str = r##"<p class="link"><%= @link %></p>
<p class="mail"><%= @mail %></p>
<p class="image"><%= @image %></p>
<p class="field"><%= @field %></p>
<p class="cut"><%= @cut %></p>
<p class="raw"><%= @raw %></p>
<p class="plain"><%= @plain %></p>
<p class="card"><%= render @card %></p>
<p class="proxy"><%= @proxy %></p>
<div class="button"><%= @button %></div>
<p class="read"><%= @card.link %></p>
<div class="form"><%= @form %></div>
<div class="asked"><%= @asked %></div>
<div class="set"><%= @set %></div>
<div class="boxed"><%= @boxed %></div>
<div class="pressed"><%= @pressed %></div>
<div class="mailed"><%= @mailed %></div>
<div class="plain"><%= @plain %></div>
<div class="labelled"><%= @labelled %></div>
<div class="nested"><%= @nested %></div>
<p class="kept"><%= @kept %></p>
<div class="list"><% @list.each do |one| %><%= one %><% end %></div>
"##;

pub fn app() -> Overlay {
    super::emit_and_run::real_blog()
        .edit("config/routes.rb", "resources :articles", "get \"/shelves\", to: \"shelves#index\"\n  resources :articles")
        .write("app/models/card.rb", "class Card\n  def initialize(name)\n    @name = name\n  end\n\n  def link\n    ActionController::Base.helpers.link_to(@name, \"/shelves\")\n  end\n\n  def image\n    ActionController::Base.helpers.image_tag(\"/shelf.png\")\n  end\n\n  def render_in(view_context)\n    view_context.link_to(@name, \"/shelves\", class: \"card\")\n  end\nend\n")
        .write("app/controllers/shelves_controller.rb", CONTROLLER)
        .write("app/views/shelves/index.html.erb", PAGE)
        .write(TEST, ANSWERS)
}
