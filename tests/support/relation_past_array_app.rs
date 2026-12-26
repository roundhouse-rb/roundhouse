//! A chain step after a read that lowering would otherwise load into an Array (#558): a scope or a dynamic finder on
//! `includes`, a polymorphic `has_many`, a safe-navigated reader, and an action's ivar that its jbuilder template
//! scopes. The answers are Rails 8.1.4's.

use super::emit_and_run;

pub const WANT: &str = "[[\"a\", \"b\"], 1, \"b\", \"b\"]\n[\"b\", \"b\", 1]\n{\"count\":1,\"ids\":[1,2]}";

pub const SCRIPT: &str = r##"require_relative "app/controllers/widgets_controller"
w = Widget.create!(name: "w")
Part.create!(name: "b", widget_id: w.id)
Part.create!(name: "a", widget_id: w.id)
Note.create!(body: "x", notable_type: "Widget", notable_id: w.id)
c = WidgetsController.new
c.process_action(:show)
puts c.body
puts [Widget.one("b").name, Widget.two(1).name, w.hello("x").to_a.size].inspect
c = WidgetsController.new
c.request_format = :json
c.process_action(:index)
puts c.body
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
  create_table "widgets", force: :cascade do |t|
    t.string "name"
  end
  create_table "parts", force: :cascade do |t|
    t.string "name"
    t.bigint "widget_id"
  end
  create_table "notes", force: :cascade do |t|
    t.string "body"
    t.string "notable_type"
    t.bigint "notable_id"
  end
end
"##)
        .write("app/models/application_record.rb", r##"class ApplicationRecord < ActiveRecord::Base
  primary_abstract_class
end
"##)
        .write("app/models/widget.rb", r##"class Widget < ApplicationRecord
  has_many :parts
  has_many :notes, as: :notable

  def self.one(name)
    Part.includes(:widget).named(name).first
  end

  def self.two(id)
    Part.includes(:widget).find_by_id(id)
  end

  def hello(text)
    notes.where(body: text).order(:id)
  end
end
"##)
        .write("app/models/part.rb", r##"class Part < ApplicationRecord
  belongs_to :widget
  scope :named, ->(n) { where(name: n) }
end
"##)
        .write("app/models/note.rb", r##"class Note < ApplicationRecord
  belongs_to :notable, polymorphic: true
end
"##)
        .write("app/controllers/application_controller.rb", r##"class ApplicationController < ActionController::Base
end
"##)
        .write("app/controllers/widgets_controller.rb", r##"class WidgetsController < ApplicationController
  def index
    @parts = Part.all
  end

  def show
    @widget = Widget.find_by(name: "w")
    a = @widget&.parts&.includes(:widget)&.order(:name)
    widget = Widget.find_by(name: "w")
    b = widget.notes.where(body: "x")
    c = Part.includes(:widget).named("b").first
    d = Part.includes(:widget).find_by_id(c.id)
    render plain: [a.map(&:name), b.size, c.name, d.name].inspect
  end
end
"##)
        .write("app/views/widgets/index.json.jbuilder", r##"json.count @parts.named("b").count
json.ids @parts.pluck(:id)
"##)
        .write("config/routes.rb", r##"Rails.application.routes.draw do
  resources :widgets, only: [:index, :show]
end
"##)
}
