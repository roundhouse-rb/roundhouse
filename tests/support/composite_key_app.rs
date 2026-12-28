//! The app and script `emit_and_run::composite_key` and its Spinel lane share. Every expected answer is Rails 8.1.4's,
//! from the same script run over Active Record on SQLite.

use super::emit_and_run;

pub(crate) const MEMBERSHIP: &str = "class Membership < ApplicationRecord
  self.primary_key = %i[user_id team_id]
  belongs_to :user
  belongs_to :team, touch: true
end
";

pub(crate) fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define do
  create_table "users", force: :cascade do |t|
    t.string "name"
  end
  create_table "teams", force: :cascade do |t|
    t.string "name"
    t.datetime "updated_at"
  end
  create_table "memberships", id: false, force: :cascade do |t|
    t.bigint "user_id", null: false
    t.bigint "team_id", null: false
    t.string "role"
    t.integer "hits", default: 0, null: false
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
    t.index ["user_id", "team_id"], name: "index_memberships", unique: true
  end
  create_table "settings", primary_key: ["scope", "user_id"], force: :cascade do |t|
    t.string "scope", null: false
    t.integer "user_id", null: false
    t.string "value"
  end
end
"#,
        )
        .write(
            "app/models/user.rb",
            "class User < ApplicationRecord\n  has_many :memberships, dependent: :destroy\n  has_many :teams, through: :memberships\nend\n",
        )
        .write("app/models/team.rb", "class Team < ApplicationRecord\n  has_many :memberships\nend\n")
        .write("app/models/membership.rb", MEMBERSHIP)
        .write("app/models/setting.rb", "class Setting < ApplicationRecord\n  self.primary_key = [\"user_id\", \"scope\"].freeze\nend\n")
}

pub(crate) const SCRIPT: &str = r##"def check(what, got, want)
  raise "#{what}: #{got.inspect}, want #{want.inspect}" unless got == want
end
def missing
  yield
  "nothing"
rescue ActiveRecord::RecordNotFound => e
  e.message
end
def fill_roles
  Membership.delete_all
  Membership.create!(user_id: 2, team_id: 1, role: "r")
  Membership.create!(user_id: 1, team_id: 2, role: "q")
  Membership.create!(user_id: 2, team_id: 2, role: "s")
  Membership.create!(user_id: 1, team_id: 1, role: "p")
end
def roles
  Membership.order(:user_id, :team_id).pluck(:role)
end
ann = User.create!(name: "ann")
User.create!(name: "bob")
red = Team.create!(name: "red")
Team.create!(name: "blue")
Team.create!(name: "green")

check "the key", Membership.primary_key, ["user_id", "team_id"]
check "is composite", [Membership.composite_primary_key?, User.composite_primary_key?], [true, false]
made = Membership.create!(user: ann, team: red, role: "x")
check "a created record's id", made.id, [1, 1]
check "to_param", made.to_param, "1_1"
check "to_key", made.to_key, [1, 1]
check "cache_key", made.cache_key, "memberships/[1, 1]"
check "a new record's id", Membership.new.id, [nil, nil]
given = Membership.new(role: "y")
given.id = [2, 3]
given.save!
check "an assigned id", [given.user_id, given.team_id, Membership.count], [2, 3, 2]

fill_roles
check "first and last by the key", [Membership.first.role, Membership.last.role], ["p", "s"]
check "first and last of a scope", [Membership.where(user_id: 2).first.role, Membership.where(user_id: 1).last.role], ["r", "q"]
check "ids", Membership.ids.sort, [[1, 1], [1, 2], [2, 1], [2, 2]]
check "find", Membership.find([1, 2]).role, "q"
check "find with strings", Membership.find(["2", "1"]).role, "r"
check "find of several", Membership.find([[2, 1], [1, 2]]).map { |m| m.role }, ["r", "q"]
check "a missing key", missing { Membership.find([9, 9]) }, "Couldn't find all Memberships with '[\"user_id\", \"team_id\"]': (9, 9) (found 0 results, but was looking for 1)."
check "one missing of two", missing { Membership.find([[1, 2], [9, 9]]) }, "Couldn't find all Memberships with '[\"user_id\", \"team_id\"]': ([1, 2], [9, 9]) (found 1 results, but was looking for 2)."
check "half a key", missing { Membership.find([1]) }, "Couldn't find Membership with '[\"user_id\", \"team_id\"]'=1"
check "find through an owner", ann.memberships.find([1, 2]).role, "q"
check "not another's", missing { ann.memberships.find([2, 1]) } == "nothing", false
check "include?", [Membership.where(user_id: 1).include?(Membership.find([1, 2])), Membership.where(user_id: 2).include?(Membership.find([1, 2]))], [true, false]

row = Membership.find([1, 2])
row.update!(role: "q2")
check "an update writes one row", roles, ["p", "q2", "r", "s"]
row.team_id = 3
row.save!
check "a moved key", [row.id, Membership.ids.sort], [[1, 3], [[1, 1], [1, 3], [2, 1], [2, 2]]]
row.id = [1, 2]
row.save!
check "moved back by its id", Membership.ids.sort, [[1, 1], [1, 2], [2, 1], [2, 2]]
row.update_columns(hits: 4)
row.increment!(:hits)
row.touch
check "the other writes", [row.reload.hits, Membership.order(:user_id, :team_id).pluck(:hits)], [5, [0, 5, 0, 0]]
Membership.update_counters([2, 1], hits: 3)
check "update_counters", Membership.order(:user_id, :team_id).pluck(:hits), [0, 5, 3, 0]
away = Membership.find([2, 2])
away.team_id = 1
away.destroy
check "destroy takes the row it was read from", roles, ["p", "q2", "r"]
check "reload of a destroyed record", missing { Membership.find([1, 1]).tap { |m| Membership.where(user_id: 1, team_id: 1).delete_all }.reload } == "nothing", false

fill_roles
check "a limited delete_all", [Membership.order(role: :desc).limit(2).delete_all, roles], [2, ["p", "q"]]
fill_roles
check "a limited update_all", [Membership.order(role: :desc).limit(1).update_all(hits: 9), Membership.where(hits: 9).pluck(:role)], [1, ["s"]]
check "a joined update_all", [Membership.joins(:team).where(teams: { name: "red" }).update_all(hits: 2), Membership.where(hits: 2).order(:user_id).pluck(:role)], [2, ["p", "r"]]
check "excluding", Membership.excluding(Membership.find([1, 1])).order(:user_id, :team_id).pluck(:role), ["q", "r", "s"]
walked = []
Membership.find_each { |m| walked << m.role }
check "find_each", walked, ["p", "q", "r", "s"]
batches = []
Membership.all.in_batches(of: 3) { |some| batches << some.pluck(:role).sort }
check "in_batches", batches, [["p", "q", "r"], ["s"]]
copy = Membership.find([1, 1]).dup
check "a copy has no key", [copy.id, copy.role], [[nil, nil], "p"]
now = Time.now
Membership.upsert_all([{ user_id: 1, team_id: 1, role: "p2", created_at: now, updated_at: now }, { user_id: 1, team_id: 3, role: "n", created_at: now, updated_at: now }])
check "upsert_all", roles, ["p2", "q", "n", "r", "s"]
check "insert_all", Membership.insert_all([{ user_id: 1, team_id: 1, role: "no", created_at: now, updated_at: now }]).rows.length, 0
check "it changed nothing", roles, ["p2", "q", "n", "r", "s"]
check "through", ann.teams.order(:id).map { |t| t.name }, ["red", "blue", "green"]
check "includes", User.includes(:memberships).order(:id).map { |u| u.memberships.length }, [3, 2]
check "belongs_to", Membership.find([2, 1]).user.name, "bob"
User.find(2).destroy
check "a dependent destroy", roles, ["p2", "q", "n"]

Setting.create!(user_id: 1, scope: "a", value: "one")
Setting.create!(user_id: 1, scope: "b", value: "two")
two = Setting.find([1, "b"])
two.update!(value: "2")
check "a text part", [two.id, Setting.find([1, "a"]).value, Setting.last.value], [[1, "b"], "one", "2"]
two.destroy
check "a text part's destroy", Setting.ids, [[1, "a"]]
"##;
