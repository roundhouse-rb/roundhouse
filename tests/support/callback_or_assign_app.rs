//! `self.code ||= value` in a callback fills a new record's NOT NULL string column, which starts nil, and keeps an
//! assigned `""`, in the method form and the block form alike (roundhouse#2684). Expected values are activerecord
//! 8.1.4's. Shared by `emit_and_run::callback_or_assign` (ruby) and `spinel_toolchain::callback_or_assign`.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write(
            "app/models/room.rb",
            r##"class Room < ApplicationRecord
  before_validation :fill_code

  def fill_code
    self.code ||= "R#{Room.count + 1}"
  end
end
"##,
        )
        .write(
            "app/models/badge.rb",
            r##"class Badge < ApplicationRecord
  before_validation do
    self.code ||= "FILLED"
    self.note ||= "NOTED"
    self.nick ||= "NICK"
  end
end
"##,
        )
        .write(
            "db/schema.rb",
            r##"ActiveRecord::Schema.define do
  create_table "rooms", force: :cascade do |t|
    t.string "name", null: false
    t.string "code", null: false
    t.index ["code"], unique: true
  end
  create_table "badges", force: :cascade do |t|
    t.string "code", null: false
    t.string "note", default: "", null: false
    t.string "nick"
  end
end
"##,
        )
}

pub const SCRIPT: &str = r##"
def check(label, got, want)
  raise "#{label}: #{got.inspect} (want #{want.inspect})" unless got == want
end
check("new", Room.new.name, nil)
check("first", Room.create!(name: "a").code, "R1")
check("second", Room.create!(name: "b").code, "R2")
check("given", Room.create!(name: "c", code: "").code, "")

badge = Badge.create!
check("block", [badge.code, badge.note, badge.nick], ["FILLED", "", "NICK"])
badge.code = ""
badge.nick = ""
badge.save!
stored = Badge.find(badge.id)
check("stored blank", [stored.code, stored.nick], ["", ""])
stored.save!
check("resaved blank", Badge.find(badge.id).code, "")
puts "callback or-assign passed"
"##;
