//! An unsaved record's `id` is `nil`, so `id.present?` is false and
//! `id.blank?` true until it saves, as Rails answers for its nil key.
//! 
//! The expected values are
//! ActiveRecord 8.1.4's answers.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##)
        .write("app/models/note.rb", r##"class Note < ApplicationRecord
  def stored?
    id.present?
  end
end
"##)
        .write("app/models/probe.rb", r##"module Probe
  def self.check(label, ok)
    raise "#{label} differs from Rails" unless ok
  end

  def self.run
    n = Note.new(body: "draft")
    # Rails: false, true, false, nil
    check("unsaved id.present?", !n.id.present?)
    check("unsaved id.blank?", n.id.blank?)
    check("unsaved stored?", !n.stored?)
    check("unsaved id.presence", n.id.presence.nil?)
    n.save!
    # Rails: true, true
    check("saved id.present?", n.id.present? && n.stored?)
  end
end
"##)
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
  create_table "notes", force: :cascade do |t|
    t.string "body"
  end
end
"##)
}

pub const SCRIPT: &str = "Probe.run\nputs \"probe passed\"\n";
