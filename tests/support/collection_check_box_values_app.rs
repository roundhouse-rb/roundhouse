//! `form.collection_check_boxes` over values other than an id, with `checked:` and attributes. Expected values: Rails 8.1.4,
//! whose `autocomplete="off"` on a hidden input follows a setting of the app.

use super::emit_and_run::{Overlay, empty_app};

pub fn app() -> Overlay {
    empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :loans\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/loan.rb", "class Loan < ApplicationRecord\nend\n")
        .write("app/models/shelf.rb", "Shelf = Struct.new(:id, :code, :name)\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("app/controllers/loans_controller.rb", CONTROLLER)
        .write("app/views/loans/new.html.erb", PAGE)
        .write(TEST, &REQUESTS.replace("WANT", WANT))
}

pub const TEST: &str = "test/controllers/loans_controller_test.rb";

const SCHEMA: &str = r##"ActiveRecord::Schema.define(version: 1) do
  create_table "loans" do |t|
    t.text "note"
    t.integer "desk"
  end
end
"##;

const CONTROLLER: &str = r##"class LoansController < ApplicationController
  def new
    @loan = Loan.new(note: "a:B c", desk: 3)
    @shelves = [Shelf.new(1, "a:B c", "x<y"), Shelf.new(2, "é/1", "e"), Shelf.new(3, "3", "three"), Shelf.new(4, "A.b-c_d", "z"), Shelf.new(5, nil, "n")]
    @picked = ["A.b-c_d", "x"]
    @nobody = params[:nobody]
  end
end
"##;

const PAGE: &str = r##"<%= form_with(model: @loan, url: "/loans") do |form| %>
<p><%= form.collection_check_boxes :note, @shelves, :code, :name %></p>
<p><%= form.collection_check_boxes :note, @shelves, :code, :name, checked: ["é/1", "3"] %></p>
<p><%= form.collection_check_boxes :note, @shelves, :code, :name, checked: @picked, include_hidden: false %></p>
<p><%= form.collection_check_boxes :note, @shelves, :code, :name, checked: 3, include_hidden: false %></p>
<p><%= form.collection_check_boxes :note, @shelves, :code, :name, checked: @nobody, include_hidden: false %></p>
<p><%= form.collection_check_boxes :desk, @shelves, :id, :name, include_hidden: false %></p>
<p><%= form.collection_check_boxes :note, @shelves, :code, :name, checked: @picked do |c| %><i><%= c.check_box do |c| %><%= c.check_box + c.text %><% end %><%= c.label { c.text } %></i><% end %></p>
<p><%= form.collection_check_boxes :note, @shelves, :code, :name, include_hidden: false do |c| %><%= c.check_box name: "n[]", class: "k", required: true, data: { group: "q" } %><%= c.label class: "w" %><% end %></p>
<p><%= form.collection_check_boxes :note, @shelves, :code, :name, include_hidden: false do |c| %><%= c.check_box id: "z#{c.object.id}" %><%= c.label(for: "z#{c.object.id}") { c.text } %><% end %></p>
<% end %>
"##;

const REQUESTS: &str = r##"require "test_helper"

class LoansControllerTest < ActionDispatch::IntegrationTest
  def sorted(html) = html.gsub(" autocomplete=\"off\"", "").gsub(/<(\w+) ([^>]*)>/) { "<#{$1} #{$2.scan(/[\w-]+="[^"]*"/).sort.join(" ")}>" }

  test "each box is written as Rails writes it" do
    get "/loans/new"
    assert_response :success
    got = response.body.scan(/<p>.*?<\/p>/)
    want = <<~HTML.lines(chomp: true)
WANT    HTML
    assert_equal want.size, got.size
    want.zip(got) { |w, g| assert_equal sorted(w), sorted(g) }
  end
end
"##;

const WANT: &str = r##"      <p><input type="hidden" name="loan[note][]" value="" autocomplete="off" /><input type="checkbox" value="a:B c" checked="checked" name="loan[note][]" id="loan_note_ab_c" /><label for="loan_note_ab_c">x&lt;y</label><input type="checkbox" value="é/1" name="loan[note][]" id="loan_note_é1" /><label for="loan_note_é1">e</label><input type="checkbox" value="3" name="loan[note][]" id="loan_note_3" /><label for="loan_note_3">three</label><input type="checkbox" value="A.b-c_d" name="loan[note][]" id="loan_note_a_b-c_d" /><label for="loan_note_a_b-c_d">z</label><input type="checkbox" name="loan[note][]" id="loan_note" /><label for="loan_note">n</label></p>
      <p><input type="hidden" name="loan[note][]" value="" autocomplete="off" /><input type="checkbox" value="a:B c" name="loan[note][]" id="loan_note_ab_c" /><label for="loan_note_ab_c">x&lt;y</label><input type="checkbox" value="é/1" checked="checked" name="loan[note][]" id="loan_note_é1" /><label for="loan_note_é1">e</label><input type="checkbox" value="3" checked="checked" name="loan[note][]" id="loan_note_3" /><label for="loan_note_3">three</label><input type="checkbox" value="A.b-c_d" name="loan[note][]" id="loan_note_a_b-c_d" /><label for="loan_note_a_b-c_d">z</label><input type="checkbox" name="loan[note][]" id="loan_note" /><label for="loan_note">n</label></p>
      <p><input type="checkbox" value="a:B c" name="loan[note][]" id="loan_note_ab_c" /><label for="loan_note_ab_c">x&lt;y</label><input type="checkbox" value="é/1" name="loan[note][]" id="loan_note_é1" /><label for="loan_note_é1">e</label><input type="checkbox" value="3" name="loan[note][]" id="loan_note_3" /><label for="loan_note_3">three</label><input type="checkbox" value="A.b-c_d" checked="checked" name="loan[note][]" id="loan_note_a_b-c_d" /><label for="loan_note_a_b-c_d">z</label><input type="checkbox" name="loan[note][]" id="loan_note" /><label for="loan_note">n</label></p>
      <p><input type="checkbox" value="a:B c" name="loan[note][]" id="loan_note_ab_c" /><label for="loan_note_ab_c">x&lt;y</label><input type="checkbox" value="é/1" name="loan[note][]" id="loan_note_é1" /><label for="loan_note_é1">e</label><input type="checkbox" value="3" checked="checked" name="loan[note][]" id="loan_note_3" /><label for="loan_note_3">three</label><input type="checkbox" value="A.b-c_d" name="loan[note][]" id="loan_note_a_b-c_d" /><label for="loan_note_a_b-c_d">z</label><input type="checkbox" name="loan[note][]" id="loan_note" /><label for="loan_note">n</label></p>
      <p><input type="checkbox" value="a:B c" checked="checked" name="loan[note][]" id="loan_note_ab_c" /><label for="loan_note_ab_c">x&lt;y</label><input type="checkbox" value="é/1" name="loan[note][]" id="loan_note_é1" /><label for="loan_note_é1">e</label><input type="checkbox" value="3" name="loan[note][]" id="loan_note_3" /><label for="loan_note_3">three</label><input type="checkbox" value="A.b-c_d" name="loan[note][]" id="loan_note_a_b-c_d" /><label for="loan_note_a_b-c_d">z</label><input type="checkbox" name="loan[note][]" id="loan_note" /><label for="loan_note">n</label></p>
      <p><input type="checkbox" value="1" name="loan[desk][]" id="loan_desk_1" /><label for="loan_desk_1">x&lt;y</label><input type="checkbox" value="2" name="loan[desk][]" id="loan_desk_2" /><label for="loan_desk_2">e</label><input type="checkbox" value="3" checked="checked" name="loan[desk][]" id="loan_desk_3" /><label for="loan_desk_3">three</label><input type="checkbox" value="4" name="loan[desk][]" id="loan_desk_4" /><label for="loan_desk_4">z</label><input type="checkbox" value="5" name="loan[desk][]" id="loan_desk_5" /><label for="loan_desk_5">n</label></p>
      <p><input type="hidden" name="loan[note][]" value="" autocomplete="off" /><i><input type="checkbox" value="a:B c" name="loan[note][]" id="loan_note_ab_c" /><label for="loan_note_ab_c">x&lt;y</label></i><i><input type="checkbox" value="é/1" name="loan[note][]" id="loan_note_é1" /><label for="loan_note_é1">e</label></i><i><input type="checkbox" value="3" name="loan[note][]" id="loan_note_3" /><label for="loan_note_3">three</label></i><i><input type="checkbox" value="A.b-c_d" checked="checked" name="loan[note][]" id="loan_note_a_b-c_d" /><label for="loan_note_a_b-c_d">z</label></i><i><input type="checkbox" name="loan[note][]" id="loan_note" /><label for="loan_note">n</label></i></p>
      <p><input name="n[]" class="k" required="required" data-group="q" type="checkbox" value="a:B c" checked="checked" id="loan_note_ab_c" /><label class="w" for="loan_note_ab_c">x&lt;y</label><input name="n[]" class="k" required="required" data-group="q" type="checkbox" value="é/1" id="loan_note_é1" /><label class="w" for="loan_note_é1">e</label><input name="n[]" class="k" required="required" data-group="q" type="checkbox" value="3" id="loan_note_3" /><label class="w" for="loan_note_3">three</label><input name="n[]" class="k" required="required" data-group="q" type="checkbox" value="A.b-c_d" id="loan_note_a_b-c_d" /><label class="w" for="loan_note_a_b-c_d">z</label><input name="n[]" class="k" required="required" data-group="q" type="checkbox" id="loan_note" /><label class="w" for="loan_note">n</label></p>
      <p><input id="z1" type="checkbox" value="a:B c" checked="checked" name="loan[note][]" /><label for="z1">x&lt;y</label><input id="z2" type="checkbox" value="é/1" name="loan[note][]" /><label for="z2">e</label><input id="z3" type="checkbox" value="3" name="loan[note][]" /><label for="z3">three</label><input id="z4" type="checkbox" value="A.b-c_d" name="loan[note][]" /><label for="z4">z</label><input id="z5" type="checkbox" name="loan[note][]" /><label for="z5">n</label></p>
"##;
