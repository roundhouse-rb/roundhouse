//! A model's own `serializable_hash` is what every JSON of its records holds, as ActiveRecord 8.1.4 writes them: what it
//! takes out (a token) stays out, whichever way the JSON is asked for.

use super::emit_and_run;

pub const SCRIPT: &str = "Probe.run\nputs \"probe passed\"\n";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write(
            "app/models/application_record.rb",
            r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##,
        )
        .write(
            "app/models/concerns/hides_secret.rb",
            r##"module HidesSecret
  extend ActiveSupport::Concern

  def serializable_hash(options = nil)
    super.except("secret")
  end
end
"##,
        )
        .write(
            "app/models/channel.rb",
            r##"class Channel < ApplicationRecord
  has_many :events

  def serializable_hash(options = nil)
    super.except("token")
  end
end
"##,
        )
        .write(
            "app/models/event.rb",
            r##"class Event < ApplicationRecord
  belongs_to :channel

  def serializable_hash(options = nil)
    options = (options || {}).dup
    options[:except] = Array(options[:except]) + %i[body]
    super
  end
end
"##,
        )
        .write(
            "app/models/member.rb",
            r##"class Member < ApplicationRecord
  def serializable_hash(options = nil)
    super(options).merge(confirmed: confirmed?)
  end

  def confirmed?
    true
  end
end
"##,
        )
        .write(
            "app/models/vault.rb",
            r##"class Vault < ApplicationRecord
  include HidesSecret
end
"##,
        )
        .write(
            "app/models/account.rb",
            r##"class Account < ApplicationRecord
  def serializable_hash(options = nil)
    super.except("token")
  end

  def as_json(options = {})
    super(options || {}).merge("kind" => "account")
  end
end
"##,
        )
        .write(
            "app/models/key.rb",
            r##"class Key < ApplicationRecord
  def serializable_hash(options = nil)
    super.except("token")
  end

  def as_json(_options = {})
    super(only: [:name, :token])
  end
end
"##,
        )
        .write(
            "app/models/gate.rb",
            r##"class Gate < ApplicationRecord
end
"##,
        )
        .write(
            "app/models/locked_gate.rb",
            r##"class LockedGate < Gate
  def serializable_hash(options = nil)
    super.except("code")
  end
end
"##,
        )
        .write(
            "app/models/guarded_record.rb",
            r##"class GuardedRecord < ApplicationRecord
  self.abstract_class = true

  def serializable_hash(options = nil)
    super.except("pin")
  end
end
"##,
        )
        .write(
            "app/models/card.rb",
            r##"class Card < GuardedRecord
end
"##,
        )
        .write(
            "app/models/probe.rb",
            r##"class Probe
  def self.check(label, got, wanted)
    raise "#{label}: #{got.inspect}" unless got == wanted
  end

  def self.run
    c = Channel.create!(name: "wa", token: "s3cret")
    e = Event.create!(title: "t", body: "long", channel: c)
    m = Member.create!(name: "ann")
    v = Vault.create!(secret: "x", name: "v")
    check("as_json", c.as_json, { "id" => c.id, "name" => "wa" })
    check("to_json", c.to_json, "{\"id\":#{c.id},\"name\":\"wa\"}")
    check("serializable_hash", c.serializable_hash, { "id" => c.id, "name" => "wa" })
    check("only", c.as_json(only: [:name, :token]), { "name" => "wa" })
    check("a relation", Channel.all.as_json, [{ "id" => c.id, "name" => "wa" }])
    check("inside a hash", { c: c }.to_json, "{\"c\":{\"id\":#{c.id},\"name\":\"wa\"}}")
    check("options changed before super", e.as_json, { "id" => e.id, "title" => "t", "channel_id" => c.id, "at" => nil })
    check("beside the caller's", e.as_json(except: [:id]), { "title" => "t", "channel_id" => c.id, "at" => nil })
    check("merged", m.as_json, { "id" => m.id, "name" => "ann", "confirmed" => true })
    check("a concern's", v.as_json, { "id" => v.id, "name" => "v" })
    account = Account.create!(name: "a", token: "s3cret")
    check("beside its own as_json", account.as_json, { "id" => account.id, "name" => "a", "kind" => "account" })
    check("and that one's text", account.to_json, "{\"id\":#{account.id},\"name\":\"a\",\"kind\":\"account\"}")
    check("which narrows super", Key.create!(name: "k", token: "s3cret").as_json, { "name" => "k" })
    gate = LockedGate.create!(name: "g", code: "1234")
    check("a subclass's", gate.as_json, { "id" => gate.id, "name" => "g" })
    check("not its parent's", Gate.create!(name: "p", code: "9").as_json(only: [:name, :code]), { "name" => "p", "code" => "9" })
    card = Card.create!(name: "c", pin: "1234", expires_on: Date.new(2027, 1, 2), at: Time.utc(2026, 1, 2))
    check("an abstract parent's, a date and a time", card.as_json,
      { "id" => card.id, "name" => "c", "expires_on" => "2027-01-02", "at" => "2026-01-02T00:00:00.000Z" })
    check("values stay the readers' under options", card.serializable_hash(only: [:expires_on, :at]).map { |k, x| [k, x.respond_to?(:year)] },
      [["expires_on", true], ["at", true]])
    check("a concern's text", v.to_json, "{\"id\":#{v.id},\"name\":\"v\"}")
  end
end
"##,
        )
        .write(
            "db/schema.rb",
            r##"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "channels", force: :cascade do |t|
    t.string "name"
    t.string "token"
  end
  create_table "events", force: :cascade do |t|
    t.string "title"
    t.string "body"
    t.integer "channel_id"
    t.datetime "at"
  end
  create_table "members", force: :cascade do |t|
    t.string "name"
  end
  create_table "accounts", force: :cascade do |t|
    t.string "name"
    t.string "token"
  end
  create_table "keys", force: :cascade do |t|
    t.string "name"
    t.string "token"
  end
  create_table "gates", force: :cascade do |t|
    t.string "type"
    t.string "name"
    t.string "code"
  end
  create_table "cards", force: :cascade do |t|
    t.string "name"
    t.string "pin"
    t.date "expires_on"
    t.datetime "at"
  end
  create_table "vaults", force: :cascade do |t|
    t.string "secret"
    t.string "name"
  end
  create_table "plains", force: :cascade do |t|
    t.string "a"
    t.datetime "at"
  end
end
"##,
        )
}
