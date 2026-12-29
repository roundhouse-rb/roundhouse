//! Form fields whose name is worked out in a loop, of a column or of none. Expected values: Rails 8.1.4, but for the line break between two
//! options, which the form lowering does not write, and `autocomplete="off"` on a hidden input, which follows a setting.

use super::emit_and_run::{Overlay, empty_app};

pub fn app() -> Overlay {
    empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :loans\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/loan.rb", "class Loan < ApplicationRecord\nend\n")
        .write("app/models/card.rb", "class Card < ApplicationRecord\nend\n")
        .write("app/models/shelf.rb", "Shelf = Struct.new(:id, :name)\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("app/controllers/loans_controller.rb", CONTROLLER)
        .write("app/views/loans/new.html.erb", PAGE)
        .write(TEST, &REQUESTS.replace("WANT", WANT))
}

pub const TEST: &str = "test/controllers/loans_controller_test.rb";

const SCHEMA: &str = r##"ActiveRecord::Schema.define(version: 1) do
  create_table "loans" do |t|
    t.integer "reader1_id"
    t.integer "reader2_id"
    t.boolean "reader1_late"
    t.boolean "reader2_late"
    t.string "desk"
  end

  create_table "cards" do |t|
    t.string "tag1"
    t.string "tag2"
    t.string "tag3"
    t.string "tag4"
    t.string "tag5"
    t.string "tag6"
    t.string "tag7"
    t.string "tag8"
    t.string "tag9"
    t.string "tag10"
    t.string "tag11"
    t.string "tag12"
    t.string "tag13"
    t.string "tag14"
    t.string "tag15"
    t.string "tag16"
    t.string "tag17"
    t.string "tag18"
    t.string "tag19"
    t.string "tag20"
    t.string "tag21"
    t.string "tag22"
    t.string "tag23"
    t.string "tag24"
    t.string "tag25"
    t.string "tag26"
    t.string "tag27"
    t.string "tag28"
    t.string "tag29"
    t.string "tag30"
  end
end
"##;

const CONTROLLER: &str = r##"class LoansController < ApplicationController
  def new
    @loan = Loan.new(reader1_id: 2, reader2_late: true)
    @card = Card.new(tag1: "x", tag30: "a&b")
    @shelves = [Shelf.new(1, "a<b"), Shelf.new(2, "c")]
  end
end
"##;

pub const PAGE: &str = r##"<%= form_with(model: @loan, url: "/loans") do |form| %>
<% (1..2).each do |i| %>
<p><%= form.label "reader#{i}_id", "Reader #{i}" %></p>
<p><%= form.collection_select "reader#{i}_id", @shelves, :id, :name, { selected: @loan["reader#{i}_id"], include_blank: true }, class: "pick" %></p>
<p><%= form.collection_select "reader#{i}_id", @shelves, :id, :name %></p>
<p><%= form.check_box "reader#{i}_late" %></p>
<p><%= form.text_field "reader#{i}_id", class: "wide" %></p>
<p><%= form.label "reader#{i}_late" do %><b>Late</b><% end %></p>
<% end %>
<% ["desk", "a&b"].each do |part| %>
<p><%= form.label part.to_sym, "Part", class: "c" %></p>
<p><%= form.label "tier[#{part}]", part %></p>
<p><%= form.check_box part.to_sym, { checked: part == "desk", class: "k" }, "y", "n" %></p>
<p><%= form.number_field "tier[#{part}]", value: 3 %></p>
<p><%= form.text_field part, value: part %></p>
<p><%= form.password_field part %></p>
<p><%= form.radio_button part, "v", checked: true %></p>
<% end %>
<p><%= form.check_box nil, name: "q[r]", checked: true %></p>
<% named = "reader1_id" %>
<p><%= form.collection_select named, @shelves, :id, :name %></p>
<p><%= form.text_field "late?".to_s, value: "v" %></p>
<p><%= form.label :desk, nil %></p>
<p><%= form.label named, nil %></p>
<% end %>
<%= form_with(model: @card, url: "/cards") do |form| %>
<% [1, 30].each do |i| %>
<p><%= form.text_field "tag#{i}", class: "t" %></p>
<p><%= form.text_area "tag#{i}" %></p>
<p><%= form.hidden_field "tag#{i}" %></p>
<p><%= form.select "tag#{i}", ["x", "a&b"] %></p>
<% end %>
<% end %>
"##;

const REQUESTS: &str = r##"require "test_helper"

class LoansControllerTest < ActionDispatch::IntegrationTest
  def sorted(html) = html.gsub(" autocomplete=\"off\"", "").gsub(/<(\w+) ([^>]*)>/) { "<#{$1} #{$2.scan(/[\w-]+="[^"]*"/).sort.join(" ")}>" }

  test "each field is the column its name works out to" do
    get "/loans/new"
    assert_response :success
    assert_equal sorted(<<~HTML), sorted(response.body.scan(/<p>.*?<\/p>/m).join("\n") + "\n")
WANT    HTML
  end
end
"##;

const WANT: &str = r##"      <p><label for="loan_reader1_id">Reader 1</label></p>
      <p><select class="pick" name="loan[reader1_id]" id="loan_reader1_id"><option value="" label=" "></option><option value="1">a&lt;b</option><option selected="selected" value="2">c</option></select></p>
      <p><select name="loan[reader1_id]" id="loan_reader1_id"><option value="1">a&lt;b</option><option selected="selected" value="2">c</option></select></p>
      <p><input name="loan[reader1_late]" type="hidden" value="0" autocomplete="off" /><input type="checkbox" value="1" name="loan[reader1_late]" id="loan_reader1_late" /></p>
      <p><input class="wide" type="text" value="2" name="loan[reader1_id]" id="loan_reader1_id" /></p>
      <p><label for="loan_reader1_late"><b>Late</b></label></p>
      <p><label for="loan_reader2_id">Reader 2</label></p>
      <p><select class="pick" name="loan[reader2_id]" id="loan_reader2_id"><option value="" label=" "></option><option value="1">a&lt;b</option><option value="2">c</option></select></p>
      <p><select name="loan[reader2_id]" id="loan_reader2_id"><option value="1">a&lt;b</option><option value="2">c</option></select></p>
      <p><input name="loan[reader2_late]" type="hidden" value="0" autocomplete="off" /><input type="checkbox" value="1" checked="checked" name="loan[reader2_late]" id="loan_reader2_late" /></p>
      <p><input class="wide" type="text" name="loan[reader2_id]" id="loan_reader2_id" /></p>
      <p><label for="loan_reader2_late"><b>Late</b></label></p>
      <p><label class="c" for="loan_desk">Part</label></p>
      <p><label for="loan_tier[desk]">desk</label></p>
      <p><input name="loan[desk]" type="hidden" value="n" autocomplete="off" /><input class="k" type="checkbox" value="y" checked="checked" name="loan[desk]" id="loan_desk" /></p>
      <p><input value="3" type="number" name="loan[tier[desk]]" id="loan_tier[desk]" /></p>
      <p><input value="desk" type="text" name="loan[desk]" id="loan_desk" /></p>
      <p><input type="password" name="loan[desk]" id="loan_desk" /></p>
      <p><input type="radio" value="v" checked="checked" name="loan[desk]" id="loan_desk_v" /></p>
      <p><label class="c" for="loan_a&amp;b">Part</label></p>
      <p><label for="loan_tier[a&amp;b]">a&amp;b</label></p>
      <p><input name="loan[a&amp;b]" type="hidden" value="n" autocomplete="off" /><input class="k" type="checkbox" value="y" name="loan[a&amp;b]" id="loan_a&amp;b" /></p>
      <p><input value="3" type="number" name="loan[tier[a&amp;b]]" id="loan_tier[a&amp;b]" /></p>
      <p><input value="a&amp;b" type="text" name="loan[a&amp;b]" id="loan_a&amp;b" /></p>
      <p><input type="password" name="loan[a&amp;b]" id="loan_a&amp;b" /></p>
      <p><input type="radio" value="v" checked="checked" name="loan[a&amp;b]" id="loan_a&amp;b_v" /></p>
      <p><input name="q[r]" type="hidden" value="0" autocomplete="off" /><input name="q[r]" type="checkbox" value="1" checked="checked" id="loan_" /></p>
      <p><select name="loan[reader1_id]" id="loan_reader1_id"><option value="1">a&lt;b</option><option selected="selected" value="2">c</option></select></p>
      <p><input value="v" type="text" name="loan[late]" id="loan_late" /></p>
      <p><label for="loan_desk">Desk</label></p>
      <p><label for="loan_reader1_id">Reader1</label></p>
      <p><input class="t" type="text" value="x" name="card[tag1]" id="card_tag1" /></p>
      <p><textarea name="card[tag1]" id="card_tag1">
      x</textarea></p>
      <p><input autocomplete="off" type="hidden" value="x" name="card[tag1]" id="card_tag1" /></p>
      <p><select name="card[tag1]" id="card_tag1"><option selected="selected" value="x">x</option><option value="a&amp;b">a&amp;b</option></select></p>
      <p><input class="t" type="text" value="a&amp;b" name="card[tag30]" id="card_tag30" /></p>
      <p><textarea name="card[tag30]" id="card_tag30">
      a&amp;b</textarea></p>
      <p><input autocomplete="off" type="hidden" value="a&amp;b" name="card[tag30]" id="card_tag30" /></p>
      <p><select name="card[tag30]" id="card_tag30"><option value="x">x</option><option selected="selected" value="a&amp;b">a&amp;b</option></select></p>
"##;
