//! `errors.to_json` writes the messages by attribute, as Rails does, not the list of full messages; and a nil password clears
//! the digest, where the one before still let its owner in. The expected values are Rails 8.1.4's.

use super::emit_and_run;

const SCHEMA: &str = r##"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "accounts", force: :cascade do |t|
    t.string "name"
    t.string "email"
    t.string "password_digest"
  end
  create_table "keyrings", force: :cascade do |t|
    t.string "password_digest"
    t.string "recovery_digest"
  end
end
"##;

const ACCOUNT: &str = r##"class Account < ApplicationRecord
  has_secure_password
  validates :name, presence: true, length: { maximum: 5 }
  validates :email, format: { with: /@/ }

  def self.written(name, email)
    account = new(name: name, email: email, password: "x")
    account.valid?
    [account.errors.to_json, account.errors.messages.to_json, account.errors.full_messages.to_json]
  end

  def self.nothing_given
    account = new
    account.valid?
    account.errors.full_messages
  end

  def forget_password
    self.password = nil
    [password_digest, valid?, authenticate("secret")]
  end

  def blank_password
    self.password = ""
    password_digest.nil?
  end
end
"##;

const KEYRING: &str = r##"class Keyring < ApplicationRecord
  has_secure_password validations: false
  has_secure_password :recovery

  def self.held
    ring = new
    ring.valid?
    [ring.errors.full_messages, [OwnErrors.new.errors.to_json, OwnErrors.new.written]]
  end
end
"##;

const OWN_ERRORS: &str = r##"class OwnErrors
  def errors = { mine: true }

  def written = errors.to_json
end
"##;

/// No password, as the Spinel lane has no bcrypt.
const LISTED: &str = r##"class Account < ApplicationRecord
  validates :name, presence: true, length: { maximum: 5 }
  validates :email, format: { with: /@/ }

  def self.written(name, email)
    account = new(name: name, email: email)
    account.valid?
    [account.errors.to_json, account.errors.messages.to_json, account.errors.full_messages.to_json]
  end
end
"##;

const SIGNUP: &str = r##"class Signup
  include ActiveModel::Model
  attr_accessor :name
  validates :name, presence: true

  def self.written
    signup = new
    signup.valid?
    signup.errors.to_json
  end

  def self.errors_json = "the class's own"

  def self.nested
    signup = new
    signup.valid?
    [{ ok: false, errors: signup.errors }.to_json, [signup.errors].to_json]
  end
end
"##;

pub const LISTED_SCRIPT: &str = r##"got = Account.written("toolong", "no")
by_attribute = "{\"name\":[\"is too long (maximum is 5 characters)\"],\"email\":[\"is invalid\"]}"
raise got.inspect unless got == [by_attribute, by_attribute, "[\"Name is too long (maximum is 5 characters)\",\"Email is invalid\"]"]
raise Signup.written unless Signup.written == "{\"name\":[\"can't be blank\"]}"
raise Signup.nested.inspect unless Signup.nested == ["{\"ok\":false,\"errors\":{\"name\":[\"can't be blank\"]}}", "[{\"name\":[\"can't be blank\"]}]"]
puts "account passed"
"##;

pub const SCRIPT: &str = r##"def same(label, got, want)
  raise "#{label}: #{got.inspect}, not #{want.inspect}" unless got == want
end

same "errors as JSON", Account.written("toolong", "no"), [
  "{\"name\":[\"is too long (maximum is 5 characters)\"],\"email\":[\"is invalid\"]}",
  "{\"name\":[\"is too long (maximum is 5 characters)\"],\"email\":[\"is invalid\"]}",
  "[\"Name is too long (maximum is 5 characters)\",\"Email is invalid\"]",
]
same "no errors as JSON", Account.written("ok", "a@b"), ["{}", "{}", "[]"]
same "in the order declared", Account.nothing_given, ["Password can't be blank", "Name can't be blank", "Email is invalid"]
account = Account.create!(name: "Al", email: "a@b", password: "secret")
same "a blank password", account.blank_password, false
same "a nil password", account.forget_password, [nil, false, false]
same "one unvalidated, one not", Keyring.held, [["Recovery can't be blank"], ["{\"mine\":true}", "{\"mine\":true}"]]
raise Signup.written unless Signup.written == "{\"name\":[\"can't be blank\"]}"
raise Signup.nested.inspect unless Signup.nested == ["{\"ok\":false,\"errors\":{\"name\":[\"can't be blank\"]}}", "[{\"name\":[\"can't be blank\"]}]"]
puts "account passed"
"##;

pub fn app() -> emit_and_run::Overlay {
    listed_app()
        .write("app/models/account.rb", ACCOUNT)
        .write("app/models/keyring.rb", KEYRING)
        .write("app/models/own_errors.rb", OWN_ERRORS)
}

pub fn listed_app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/account.rb", LISTED)
        .write("app/models/signup.rb", SIGNUP)
}
