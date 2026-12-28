//! A `has_one ..., autosave: true` with no `validate:` validates the
//! record it holds with its owner, and `validate: false` beside it turns
//! that off, as Rails' AutosaveAssociation reads `reflection.validate?`
//! (`has_one_validate` pins `validate: true`). 
//! The expected values are ActiveRecord 8.1.4's
//! answers.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##)
        .write("app/models/quote.rb", r##"class Quote < ApplicationRecord
  has_one :delivery, autosave: true
  has_one :loose_delivery, class_name: "Delivery", autosave: true, validate: false
  with_options validate: false do |quote|
    quote.has_one :grouped_delivery, class_name: "Delivery", autosave: true
  end
  has_one :nested_delivery, class_name: "Delivery", autosave: true
  accepts_nested_attributes_for :nested_delivery
end
"##)
        .write("app/models/peer.rb", r##"class Peer < ApplicationRecord
  has_one :peer, class_name: "Peer", foreign_key: :peer_id, autosave: true
  validates :name, presence: true
end
"##)
        .write("app/models/delivery.rb", r##"class Delivery < ApplicationRecord
  belongs_to :quote, optional: true
  validates :title, presence: true, length: { maximum: 10 }
end
"##)
        .write("app/models/probe.rb", r##"module Probe
  def self.check(label, ok)
    raise "#{label} differs from Rails" unless ok
  end

  def self.run
    q = Quote.new
    q.build_delivery(title: "")
    check("autosave validates the held record", !q.valid?)
    check("its error", q.errors.full_messages == ["Delivery title can't be blank"])
    q.delivery.title = "a title far too long"
    check("a changed held record is checked again", !q.valid? && q.errors.full_messages == ["Delivery title is too long (maximum is 10 characters)"])
    q.delivery.title = "ground"
    check("a valid one passes", q.valid?)
    loose = Quote.new
    loose.build_loose_delivery(title: "")
    check("validate: false does not check it", loose.valid?)
    left = Peer.new(name: "l")
    right = Peer.new(name: "")
    left.peer = right
    right.peer = left
    check("two that hold each other end", !left.valid? && left.errors.full_messages == ["Peer name can't be blank"])
    grouped = Quote.new
    grouped.build_grouped_delivery(title: "")
    check("nor one with_options gives", grouped.valid?)
    nested = Quote.new
    nested.build_nested_delivery(title: "")
    check("one built beside nested attributes is checked", !nested.valid? && nested.errors.full_messages == ["Nested delivery title can't be blank"])
    given = Quote.new(nested_delivery_attributes: { title: "" })
    check("one they were given, once", !given.valid? && given.errors.full_messages == ["Nested delivery title can't be blank"])
  end
end
"##)
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
  create_table "quotes", force: :cascade do |t|
    t.string "ref"
  end
  create_table "peers", force: :cascade do |t|
    t.integer "peer_id"
    t.string "name"
  end
  create_table "deliveries", force: :cascade do |t|
    t.integer "quote_id"
    t.string "title"
  end
end
"##)
}

pub const SCRIPT: &str = "Probe.run\nputs \"probe passed\"\n";
