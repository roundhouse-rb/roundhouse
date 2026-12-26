//! `message: I18n.t("…")` in a validation. The rule ran with its default message. The expected values are Rails 8.1.4's.

use super::emit_and_run;

const SCHEMA: &str = r##"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "labels", force: :cascade do |t|
    t.string "title"
    t.string "code"
    t.string "kind"
  end
end
"##;

const LABEL: &str = r##"class Label < ApplicationRecord
  validates :title,
            presence: { message: I18n.t("errors.validations.presence") },
            length: { maximum: 5, message: I18n.t("errors.validations.long") }
  validates :code, format: { with: /\A[a-z]+\z/, message: I18n.t(:letters) }, uniqueness: { message: I18n.translate("errors.validations.used") }
  validates :kind, inclusion: { in: %w[a b], message: I18n.t("errors.validations.none") }, allow_nil: true

  def self.messages(attributes)
    label = new(attributes)
    label.valid?
    label.errors.full_messages
  end
end
"##;

const LOCALE: &str = r##"en:
  letters: "takes letters, not %{value}"
  errors:
    validations:
      presence: must be there
      long: is over the limit
      used: "%{attribute} is in use"
"##;

pub const SCRIPT: &str = r##"def same(label, got, want)
  raise "#{label}: #{got.inspect}, not #{want.inspect}" unless got == want
end

same "presence", Label.messages(code: "a"), ["Title must be there"]
same "length", Label.messages(title: "longer", code: "a"), ["Title is over the limit"]
same "a value", Label.messages(title: "t", code: "7"), ["Code takes letters, not 7"]
same "no translation", Label.messages(title: "t", code: "a", kind: "z"), ["Kind Translation missing: en.errors.validations.none"]
Label.create!(title: "t", code: "a")
same "uniqueness", Label.messages(title: "t", code: "a"), ["Code Code is in use"]
puts "messages passed"
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("config/locales/en.yml", LOCALE)
        .write("db/schema.rb", SCHEMA)
        .write("app/models/label.rb", LABEL)
}
