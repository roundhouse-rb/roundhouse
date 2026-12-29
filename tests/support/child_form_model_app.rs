//! The fields of a has_many's child form know the child's model: its errors, its names for its attributes, and its columns.
//! Expected values: Rails 8.1.4, but for the `autocomplete` of a hidden input, which follows a setting.

use super::emit_and_run::{Overlay, empty_app};

pub fn app() -> Overlay {
    empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :loans\nend\n")
        .write("config/locales/en.yml", "en:\n  activerecord:\n    attributes:\n      card:\n        tag1: First tag\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/loan.rb", "class Loan < ApplicationRecord\n  has_many :cards\n  accepts_nested_attributes_for :cards\nend\n")
        .write("app/models/card.rb", "class Card < ApplicationRecord\n  belongs_to :loan, optional: true\n  validates :tag1, presence: true\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("app/controllers/loans_controller.rb", CONTROLLER)
        .write("app/views/loans/new.html.erb", PAGE)
        .write(TEST, &REQUESTS.replace("WANT", WANT))
}

pub const TEST: &str = "test/controllers/loans_controller_test.rb";

const SCHEMA: &str = r##"ActiveRecord::Schema.define(version: 1) do
  create_table "loans" do |t|
    t.string "name"
  end

  create_table "cards" do |t|
    t.integer "loan_id"
    t.string "tag1"
    t.string "tag2"
    t.date "due"
  end
end
"##;

const CONTROLLER: &str = r##"class LoansController < ApplicationController
  def new
    @loan = Loan.new
    @loan.cards.build(tag1: "", tag2: "b")
    @loan.cards.build(tag1: "a", due: Date.new(2026, 1, 2))
    @loan.cards.each(&:valid?)
  end
end
"##;

const PAGE: &str = r##"<%= form_with(model: @loan, url: "/loans") do |f| %><%= f.fields_for :cards do |cf| %>
<p><%= cf.label :tag1 %></p>
<p><%= cf.text_field :tag1 %></p>
<% (1..2).each do |i| %><p><%= cf.label "tag#{i}", "Tag" %><%= cf.text_field "tag#{i}", class: "t" %></p>
<p><%= cf.check_box "tag#{i}", { checked: true } %></p>
<p><%= cf.label "tag#{i}" do %><b>B</b><% end %></p>
<% end %><p><%= cf.label :tag1 do %><b>L</b><% end %></p>
<p><%= cf.label "tag1".to_s do %><%= cf.text_field "tag2".to_s %><% end %></p>
<p><%= cf.date_field :due %></p>
<p><%= cf.file_field "tag1".to_s, multiple: true, include_hidden: true %></p>
<p><%= cf.file_field :tag1, multiple: true, include_hidden: true %></p>
<p><%= cf.select "tag1".to_s, ["x"], {}, multiple: true %></p>
<% end %><% extra = @loan.cards.find { |card| card.tag1 == "none" } %><%= f.fields_for :extra, extra do |ef| %>
<p><%= ef.label :tag1 do %>E<% end %></p>
<p><%= ef.label "tag1".to_s do %>E<% end %></p>
<% end %><% end %>
"##;

const REQUESTS: &str = r##"require "test_helper"

class LoansControllerTest < ActionDispatch::IntegrationTest
  def sorted(html) = html.gsub(" autocomplete=\"off\"", "").gsub(/<(\w+) ([^>]*)>/) { "<#{$1} #{$2.scan(/[\w-]+="[^"]*"/).sort.join(" ")}>" }

  test "each child's fields are written for its model" do
    get "/loans/new"
    assert_response :success
    assert_equal sorted(<<~HTML), sorted(response.body.scan(/<p>.*?<\/p>/).join("\n") + "\n")
WANT    HTML
  end
end
"##;

const WANT: &str = r##"      <p><div class="field_with_errors"><label for="loan_cards_attributes_0_tag1">First tag</label></div></p>
      <p><div class="field_with_errors"><input type="text" value="" name="loan[cards_attributes][0][tag1]" id="loan_cards_attributes_0_tag1" /></div></p>
      <p><div class="field_with_errors"><label for="loan_cards_attributes_0_tag1">Tag</label></div><div class="field_with_errors"><input class="t" type="text" value="" name="loan[cards_attributes][0][tag1]" id="loan_cards_attributes_0_tag1" /></div></p>
      <p><input name="loan[cards_attributes][0][tag1]" type="hidden" value="0" autocomplete="off" /><div class="field_with_errors"><input type="checkbox" value="1" checked="checked" name="loan[cards_attributes][0][tag1]" id="loan_cards_attributes_0_tag1" /></div></p>
      <p><div class="field_with_errors"><label for="loan_cards_attributes_0_tag1"><b>B</b></label></div></p>
      <p><label for="loan_cards_attributes_0_tag2">Tag</label><input class="t" type="text" value="b" name="loan[cards_attributes][0][tag2]" id="loan_cards_attributes_0_tag2" /></p>
      <p><input name="loan[cards_attributes][0][tag2]" type="hidden" value="0" autocomplete="off" /><input type="checkbox" value="1" checked="checked" name="loan[cards_attributes][0][tag2]" id="loan_cards_attributes_0_tag2" /></p>
      <p><label for="loan_cards_attributes_0_tag2"><b>B</b></label></p>
      <p><div class="field_with_errors"><label for="loan_cards_attributes_0_tag1"><b>L</b></label></div></p>
      <p><div class="field_with_errors"><label for="loan_cards_attributes_0_tag1"><input type="text" value="b" name="loan[cards_attributes][0][tag2]" id="loan_cards_attributes_0_tag2" /></label></div></p>
      <p><input type="date" name="loan[cards_attributes][0][due]" id="loan_cards_attributes_0_due" /></p>
      <p><input name="loan[cards_attributes][0][tag1][]" type="hidden" value="" autocomplete="off" /><div class="field_with_errors"><input multiple="multiple" type="file" name="loan[cards_attributes][0][tag1][]" id="loan_cards_attributes_0_tag1" /></div></p>
      <p><input name="loan[cards_attributes][0][tag1][]" type="hidden" value="" autocomplete="off" /><div class="field_with_errors"><input multiple="multiple" type="file" name="loan[cards_attributes][0][tag1][]" id="loan_cards_attributes_0_tag1" /></div></p>
      <p><div class="field_with_errors"><input name="loan[cards_attributes][0][tag1][]" type="hidden" value="" autocomplete="off" /></div><div class="field_with_errors"><select multiple="multiple" name="loan[cards_attributes][0][tag1][]" id="loan_cards_attributes_0_tag1"><option value="x">x</option></select></div></p>
      <p><label for="loan_cards_attributes_1_tag1">First tag</label></p>
      <p><input type="text" value="a" name="loan[cards_attributes][1][tag1]" id="loan_cards_attributes_1_tag1" /></p>
      <p><label for="loan_cards_attributes_1_tag1">Tag</label><input class="t" type="text" value="a" name="loan[cards_attributes][1][tag1]" id="loan_cards_attributes_1_tag1" /></p>
      <p><input name="loan[cards_attributes][1][tag1]" type="hidden" value="0" autocomplete="off" /><input type="checkbox" value="1" checked="checked" name="loan[cards_attributes][1][tag1]" id="loan_cards_attributes_1_tag1" /></p>
      <p><label for="loan_cards_attributes_1_tag1"><b>B</b></label></p>
      <p><label for="loan_cards_attributes_1_tag2">Tag</label><input class="t" type="text" name="loan[cards_attributes][1][tag2]" id="loan_cards_attributes_1_tag2" /></p>
      <p><input name="loan[cards_attributes][1][tag2]" type="hidden" value="0" autocomplete="off" /><input type="checkbox" value="1" checked="checked" name="loan[cards_attributes][1][tag2]" id="loan_cards_attributes_1_tag2" /></p>
      <p><label for="loan_cards_attributes_1_tag2"><b>B</b></label></p>
      <p><label for="loan_cards_attributes_1_tag1"><b>L</b></label></p>
      <p><label for="loan_cards_attributes_1_tag1"><input type="text" name="loan[cards_attributes][1][tag2]" id="loan_cards_attributes_1_tag2" /></label></p>
      <p><input value="2026-01-02" type="date" name="loan[cards_attributes][1][due]" id="loan_cards_attributes_1_due" /></p>
      <p><input name="loan[cards_attributes][1][tag1][]" type="hidden" value="" autocomplete="off" /><input multiple="multiple" type="file" name="loan[cards_attributes][1][tag1][]" id="loan_cards_attributes_1_tag1" /></p>
      <p><input name="loan[cards_attributes][1][tag1][]" type="hidden" value="" autocomplete="off" /><input multiple="multiple" type="file" name="loan[cards_attributes][1][tag1][]" id="loan_cards_attributes_1_tag1" /></p>
      <p><input name="loan[cards_attributes][1][tag1][]" type="hidden" value="" autocomplete="off" /><select multiple="multiple" name="loan[cards_attributes][1][tag1][]" id="loan_cards_attributes_1_tag1"><option value="x">x</option></select></p>
      <p><label for="loan_extra_tag1">E</label></p>
      <p><label for="loan_extra_tag1">E</label></p>
"##;
