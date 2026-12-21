//! The app behind the auction-rails runtime contract: model-level behaviour
//! auction-rails relies on, each answer ActiveRecord 8.1's for the same
//! models and schema. Shared by the Ruby lane (emit_and_run).
//!
//! - `attribute :placed_at, :datetime, default: -> { Time.current }` over a
//!   NOT NULL datetime column: a new record starts at the clock, a given
//!   value wins, a loaded row keeps what it holds.
//! - `enum :visibility, {...}, validate: true` (Rails 7.1): an unknown value
//!   makes the record invalid instead of raising ArgumentError.
//! - The same over an Integer mapping (`enum :stage, { draft: 0, listed: 1 }`).
//! - `update_all(["credits = credits - ?", n])`, the Array form, with
//!   positional and named (`:n` from a Hash) binds.
//! - A model's own `update!(winner: w)` over a belongs_to, w nil or a record,
//!   a local or a method call (bound once).
//! - `validate: true` over a mapping whose stored values are not its labels.
//! - `Rails.logger.level` read, set by name, and restored.
//! - `ActiveSupport::TimeZone#iso8601`: a DST gap (one hour and two),
//!   a repeated hour (the daylight period), an ordinal date.

use super::emit_and_run;

pub const SCRIPT: &str = "Probe.run\nputs \"probe passed\"\n";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/user.rb", "class User < ApplicationRecord\nend\n")
        .write("app/models/lot.rb", r##"class Lot < ApplicationRecord
  belongs_to :winner, class_name: "User", optional: true
  attribute :placed_at, :datetime, default: -> { Time.current }
  enum :visibility, { public: "public", private: "private" }, prefix: true, default: :public, validate: true
  enum :grade, { high: "H", low: "L" }, validate: true
  enum :stage, { draft: 0, listed: 1 }, validate: true
  enum :tier, { basic: 0, gold: 1 }, validate: true

  def close(user)
    update!(state: "closed", winner: user)
  end

  def close_to_best
    update!(state: "closed", winner: best_bidder)
  end

  def best_bidder
    User.where("credits > ?", 1000).first
  end
end
"##)
        .write("app/models/probe.rb", r##"module Probe
  def self.check(label, ok)
    raise "#{label} differs from Rails" unless ok
  end

  def self.run
    before = Time.current
    lot = Lot.new
    check("temporal default", !lot.placed_at.nil? && lot.placed_at >= before - 1)
    given = Time.utc(2020, 1, 2, 3, 4, 5)
    check("given wins", Lot.new(placed_at: given).placed_at.to_i == given.to_i)
    saved = Lot.create!(placed_at: given)
    check("read back keeps the row", Lot.find(saved.id).placed_at.to_i == given.to_i)

    check("enum known value valid", Lot.new(visibility: "private").valid?)
    bad = Lot.new(visibility: "secret")
    check("enum unknown value invalid", !bad.valid? && bad.errors[:visibility].include?("is not included in the list"))

    check("enum stored value valid", Lot.new(grade: "high").valid? && Lot.new(grade: "high").grade == "high")
    check("enum unknown beside stored values", !Lot.new(grade: "medium").valid?)

    check("integer enum known value valid", Lot.new(stage: "listed").valid? && Lot.new(stage: "listed").stage == "listed")
    check("integer enum stored value valid", Lot.new(stage: 1).valid? && Lot.new(stage: 1).stage == "listed")
    odd = Lot.new(stage: "bogus")
    check("integer enum unknown label invalid", !odd.valid? && odd.errors[:stage].include?("is not included in the list"))
    check("integer enum unknown value invalid", !Lot.new(stage: 9).valid?)
    check("integer enum symbol valid", Lot.new(stage: :listed).valid? && Lot.new(stage: :listed).listed?)
    check("integer enum blank invalid", !Lot.new(stage: "").valid?)
    staged = Lot.create!(stage: :listed)
    check("integer enum round trip", Lot.find(staged.id).stage == "listed" && Lot.find(staged.id).listed?)
    check("integer enum update unknown refused", !staged.update(stage: "bogus") && Lot.find(staged.id).stage == "listed")
    check("integer enum unknown predicate false", !Lot.new(stage: "bogus").listed?)
    check("nullable integer enum known", Lot.new(tier: :gold).valid? && Lot.new(tier: 1).valid?)
    check("nullable integer enum unknown", !Lot.new(tier: "bogus").valid? && !Lot.new(tier: "").valid?)
    check("integer enum update known", staged.update(stage: :draft) && Lot.find(staged.id).draft?)

    alice = User.create!(credits: 50)
    User.where(id: alice.id).update_all(["credits = credits - ?", 20])
    check("update_all array form", User.find(alice.id).credits == 30)
    User.where(id: alice.id).update_all(["credits = credits + :n", { n: 5 }])
    check("update_all named binds", User.find(alice.id).credits == 35)
    User.where(id: alice.id).update_all(["credits = ? + ?", 1, 2])
    check("update_all positional binds", User.find(alice.id).credits == 3)
    User.where(id: alice.id).update_all(["credits = COALESCE(:xs, 7)", { xs: [] }])
    check("update_all empty named list is NULL", User.find(alice.id).credits == 7)
    User.where(id: alice.id).update_all(["credits = 40"])
    check("update_all bare array", User.find(alice.id).credits == 40)

    unsold = Lot.create!
    unsold.close(nil)
    check("update! nil belongs_to", Lot.find(unsold.id).winner_id.nil? && Lot.find(unsold.id).state == "closed")
    sold = Lot.create!
    sold.close(alice)
    check("update! belongs_to record", Lot.find(sold.id).winner_id == alice.id)

    nobody = Lot.create!
    nobody.close_to_best
    check("update! nil from a method call", Lot.find(nobody.id).winner_id.nil?)
    rich = User.create!(credits: 5000)
    best = Lot.create!
    best.close_to_best
    check("update! record from a method call", Lot.find(best.id).winner_id == rich.id)

    ny = ActiveSupport::TimeZone.lookup("America/New_York")
    check("iso8601 gap moves forward", ny.iso8601("2024-03-10T02:30:00").utc == Time.utc(2024, 3, 10, 7, 30))
    check("iso8601 ordinal date", ny.iso8601("2024-060").utc == Time.utc(2024, 2, 29, 5))
    berlin = ActiveSupport::TimeZone.lookup("Europe/Berlin")
    check("iso8601 repeated hour reads daylight", berlin.iso8601("2024-10-27T02:30:00").utc == Time.utc(2024, 10, 27, 0, 30))
    troll = ActiveSupport::TimeZone.lookup("Antarctica/Troll")
    check("iso8601 two-hour gap", troll.iso8601("2024-03-31T01:30:00").utc == Time.utc(2024, 3, 31, 1, 30))

    level = Rails.logger.level
    Rails.logger.level = :warn
    check("logger level by name", Rails.logger.level == 2)
    Rails.logger.level = level
    check("logger level restored", Rails.logger.level == level)
  end
end
"##)
        .write("db/schema.rb", r#"ActiveRecord::Schema.define do
  create_table "users", force: :cascade do |t|
    t.integer "credits", default: 0, null: false
  end

  create_table "lots", force: :cascade do |t|
    t.integer "winner_id"
    t.string "state", default: "open", null: false
    t.string "visibility", default: "public", null: false
    t.string "grade", default: "H", null: false
    t.integer "stage", default: 0, null: false
    t.integer "tier", default: 0
    t.datetime "placed_at", null: false
  end
end
"#)
}
