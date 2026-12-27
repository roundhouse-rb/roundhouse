//! `first!`, `last!` and `take!` on a model and on a relation: the record, or RecordNotFound with Rails 8.1.4's message.

use super::emit_and_run::empty_app;

pub const SCRIPT: &str = r##"def told
  yield
rescue ActiveRecord::RecordNotFound => e
  e.message
end
got = [told { Page.first! }, told { Page.last! }, told { Page.take! }, told { Page.where(title: "x").last! }.sub(/ with.*/, "")]
raise got.inspect unless got == ["Couldn't find Page"] * 4
Page.create!(title: "a")
Page.create!(title: "b")
got = Finds.titles
raise got.inspect unless got == ["a", "b", "a", "b", "a"]
puts "bang finders passed"
"##;

pub fn app() -> super::emit_and_run::Overlay {
    empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define(version: 1) do\n  create_table \"pages\" do |t|\n    t.string \"title\"\n  end\nend\n")
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/page.rb", "class Page < ApplicationRecord\n  def label = title.upcase\nend\n")
        .write(
            "app/models/finds.rb",
            "class Finds\n  def self.titles = [Page.first!.label.downcase, Page.last!.title, Page.take!.title, Page.where(title: \"b\").last!.title, Page.order(:id).first!.title]\nend\n",
        )
}
