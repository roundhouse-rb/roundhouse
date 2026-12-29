//! `collection_select` outside a form, over the page's record or none. Expected values: Rails 8.1.4, whose line break
//! between two options and order of a select's attributes the form lowering does not keep.

use super::emit_and_run::{Overlay, real_blog};

pub const PAGE: &str = r##"<p><%= collection_select :search, :shelf_id, shelves, :id, :name %></p>
<p><%= collection_select "search", "shelf_id", shelves, :id, :name, { include_blank: true }, class: "x y" %></p>
<p><%= collection_select :search, :shelf_id, shelves, :id, :name, { selected: 1 } %></p>
<p><%= collection_select :search, :shelf_id, shelves, :id, :name, { prompt: "Pick" }, id: "z" %></p>
<p><%= collection_select :other, :shelf_id, shelves, :id, :name, include_blank: true %></p>
<p><%= collection_select :article, :title, shelves, :name, :id %></p>
"##;

pub const CONTROLLER: &str = r##"class ShelvesController < ApplicationController
  def index
    @search = ShelfSearch.new(params[:shelf])
    @article = Article.new(title: params[:title])
    @article.valid? if params[:title] == ""
  end

  def list
    render partial: "shelves/fields", locals: { shelves: ShelfSearch.shelves }
  end
end
"##;

pub const SEARCH: &str = r##"class ShelfSearch
  Shelf = Struct.new(:id, :name)

  attr_reader :shelf_id

  def initialize(shelf_id)
    @shelf_id = shelf_id
  end

  def self.shelves
    [Shelf.new(1, "a<b"), Shelf.new(2, "c")]
  end
end
"##;

pub fn app() -> Overlay {
    real_blog()
        .write(TEST, REQUESTS)
        .write("app/models/shelf_search.rb", SEARCH)
        .write("app/controllers/shelves_controller.rb", CONTROLLER)
        .write("app/views/shelves/index.html.erb", "<section><%= render \"shelves/fields\", shelves: ShelfSearch.shelves %></section>")
        .write("app/views/shelves/_fields.html.erb", PAGE)
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/shelves\", to: \"shelves#index\"\n  get \"/shelves/list\", to: \"shelves#list\"\n")
}

pub const TEST: &str = "test/controllers/shelves_controller_test.rb";

pub const REQUESTS: &str = r##"require "test_helper"

class ShelvesControllerTest < ActionDispatch::IntegrationTest
  test "a record that names a shelf" do
    get "/shelves?shelf=2&title=c"
    assert_response :success
    assert_equal <<~HTML.strip, response.body[/<p><select.*<\/p>/m]
      <p><select name="search[shelf_id]" id="search_shelf_id"><option value="1">a&lt;b</option><option selected="selected" value="2">c</option></select></p>
      <p><select name="search[shelf_id]" id="search_shelf_id" class="x y"><option value="" label=" "></option><option value="1">a&lt;b</option><option selected="selected" value="2">c</option></select></p>
      <p><select name="search[shelf_id]" id="search_shelf_id"><option selected="selected" value="1">a&lt;b</option><option value="2">c</option></select></p>
      <p><select name="search[shelf_id]" id="z"><option value="1">a&lt;b</option><option selected="selected" value="2">c</option></select></p>
      <p><select name="other[shelf_id]" id="other_shelf_id"><option value="" label=" "></option><option value="1">a&lt;b</option><option value="2">c</option></select></p>
      <p><select name="article[title]" id="article_title"><option value="a&lt;b">1</option><option selected="selected" value="c">2</option></select></p>
    HTML
  end

  test "a record with errors" do
    get "/shelves?title="
    assert_response :success
    assert_equal <<~HTML.strip, response.body[/<p><select.*<\/p>/m]
      <p><select name="search[shelf_id]" id="search_shelf_id"><option value="1">a&lt;b</option><option value="2">c</option></select></p>
      <p><select name="search[shelf_id]" id="search_shelf_id" class="x y"><option value="" label=" "></option><option value="1">a&lt;b</option><option value="2">c</option></select></p>
      <p><select name="search[shelf_id]" id="search_shelf_id"><option selected="selected" value="1">a&lt;b</option><option value="2">c</option></select></p>
      <p><select name="search[shelf_id]" id="z"><option value="">Pick</option><option value="1">a&lt;b</option><option value="2">c</option></select></p>
      <p><select name="other[shelf_id]" id="other_shelf_id"><option value="" label=" "></option><option value="1">a&lt;b</option><option value="2">c</option></select></p>
      <p><div class="field_with_errors"><select name="article[title]" id="article_title"><option value="a&lt;b">1</option><option value="c">2</option></select></div></p>
    HTML
  end

  test "no record" do
    get "/shelves/list"
    assert_response :success
    assert_equal <<~HTML.strip, response.body[/<p><select.*<\/p>/m]
      <p><select name="search[shelf_id]" id="search_shelf_id"><option value="1">a&lt;b</option><option value="2">c</option></select></p>
      <p><select name="search[shelf_id]" id="search_shelf_id" class="x y"><option value="" label=" "></option><option value="1">a&lt;b</option><option value="2">c</option></select></p>
      <p><select name="search[shelf_id]" id="search_shelf_id"><option selected="selected" value="1">a&lt;b</option><option value="2">c</option></select></p>
      <p><select name="search[shelf_id]" id="z"><option value="">Pick</option><option value="1">a&lt;b</option><option value="2">c</option></select></p>
      <p><select name="other[shelf_id]" id="other_shelf_id"><option value="" label=" "></option><option value="1">a&lt;b</option><option value="2">c</option></select></p>
      <p><select name="article[title]" id="article_title"><option value="a&lt;b">1</option><option value="c">2</option></select></p>
    HTML
  end
end
"##;
