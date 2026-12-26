//! A class method that answers a bare `none` or a bare `where`, called on a relation (#670): each keeps the caller's
//! conditions, as does a `where` on the model's own constant. The answers are Rails 8.1.4's.

use super::emit_and_run;

pub const WANT: &str = "[1, 1, 1, 1, 1, 1, 2, 0, 0]";

pub const SCRIPT: &str = r##"Widget.create!(tag: "a", active: true)
Widget.create!(tag: "a", active: false)
puts [Widget.active.a(["a"]), Widget.active.b(["a"]), Widget.active.c(["a"]), Widget.active.d(["a"]), Widget.active.e(["a"]), Widget.active.f(["a"]), Widget.a(["a"]), Widget.active.a([]), Widget.d([])].map { |r| r.to_a.size }.inspect
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
  create_table "widgets", force: :cascade do |t|
    t.string "tag"
    t.boolean "active", null: false, default: false
  end
end
"##)
        .write("app/models/application_record.rb", r##"class ApplicationRecord < ActiveRecord::Base
  primary_abstract_class
end
"##)
        .write("app/models/widget.rb", r##"class Widget < ApplicationRecord
  scope :active, -> { where(active: true) }

  def self.a(tags)
    if tags.empty?
      none
    else
      where(tag: tags)
    end
  end

  def self.b(tags)
    if tags.any?
      where(tag: tags)
    else
      none
    end
  end

  def self.c(tags)
    tags.empty? ? none : where(tag: tags)
  end

  def self.d(tags)
    return none if tags.empty?

    where(tag: tags)
  end

  def self.e(tags)
    return none if tags.empty?

    where(tag: tags).order(:id).limit(5)
  end

  def self.f(tags)
    tags.empty? ? none : Widget.where(tag: tags)
  end
end
"##)
}
