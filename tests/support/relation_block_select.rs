//! A method that only block-`select`s its parameter takes loaded records, shared by the Ruby lane and the Spinel
//! lane: `select` with a block filters the loaded rows (Rails' `QueryMethods#select` calls `super()`), so the
//! parameter is no relation and has_many reads, a parameter passed on, and the Array `reject` answers all reach it as
//! they are. The expected values are ActiveRecord 8.1.4's answers.

pub fn overlay() -> super::emit_and_run::Overlay {
    super::emit_and_run::empty_app()
        .write("app/models/application_record.rb", r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##)
        .write("app/models/window.rb", r##"class Window < ApplicationRecord
  belongs_to :account
end
"##)
        .write("app/models/window_review.rb", r##"class WindowReview
  def self.full(windows)
    windows.select { |window| window.used >= 100 }
  end

  def self.open(windows)
    (windows - full(windows)).select { |window| window.used > 0 }
  end
end
"##)
        .write("app/models/account.rb", r##"class Account < ApplicationRecord
  has_many :windows

  def full_labels = WindowReview.full(windows).map(&:label).join(",")

  def open_labels = WindowReview.open(windows).map(&:label).join(",")

  def full_after_reject
    current = windows
    current = current.reject { |window| window.label == "old" }
    WindowReview.full(current).map(&:label).join(",")
  end
end
"##)
        .write("app/models/relation_block_select_probe.rb", r##"module RelationBlockSelectProbe
  def self.check(label, got, want)
    raise "#{label}: #{got.inspect}" unless got == want
  end

  def self.run
    account = Account.create!(name: "a")
    Window.create!(account: account, label: "five", used: 100)
    Window.create!(account: account, label: "six", used: 50)
    Window.create!(account: account, label: "seven", used: 0)
    Window.create!(account: account, label: "old", used: 100)
    account = Account.find(account.id)
    check("a has_many read", account.full_labels, "five,old")
    check("a parameter passed on", account.open_labels, "six")
    check("the records reject answers", account.full_after_reject, "five")
  end
end
"##)
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
  create_table "accounts", force: :cascade do |t|
    t.string "name", null: false
  end
  create_table "windows", force: :cascade do |t|
    t.integer "account_id", null: false
    t.string "label", null: false
    t.integer "used", null: false
  end
end
"##)
}

pub const SCRIPT: &str = "RelationBlockSelectProbe.run\nputs \"relation block select passed\"\n";
