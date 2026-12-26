//! `build_x` and `create_x` on a has_one: the record there before is removed per `dependent:`, and a built one is saved with
//! its owner. A built one was never saved, and the one before stayed. The expected values are Active Record 8.1.4's.

use super::emit_and_run;

const SCHEMA: &str = r##"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "members", force: :cascade do |t|
    t.string "name"
  end
  create_table "badges", force: :cascade do |t|
    t.integer "member_id"
    t.string "code"
  end
  create_table "lockers", force: :cascade do |t|
    t.integer "holder_id"
    t.string "holder_type"
    t.string "code"
  end
  create_table "profiles", force: :cascade do |t|
    t.integer "member_id"
    t.string "bio"
  end
end
"##;

const MEMBER: &str = r##"class Member < ApplicationRecord
  has_one :badge, dependent: :destroy
  has_one :locker, as: :holder
  has_one :profile
  accepts_nested_attributes_for :locker, update_only: true
  before_create :add_profile
  after_create :note

  attr_reader :noted


  def give_badge(code)
    build_badge(code: code)
  end

  def self.built_then_given
    member = new(name: "Bg")
    member.build_locker(code: "first")
    member.locker_attributes = { code: "second" }
    member.save!
    Locker.where(holder_id: member.id).pluck(:code)
  end

  def add_profile
    build_profile(bio: "new #{name}")
  end

  def note
    @noted = Profile.where(member_id: id).count
  end
end
"##;

const BADGE: &str = "class Badge < ApplicationRecord\n  belongs_to :member\n  validates :code, presence: true\nend\n";
const LOCKER: &str = "class Locker < ApplicationRecord\n  belongs_to :holder, polymorphic: true, optional: true\nend\n";
const PROFILE: &str = "class Profile < ApplicationRecord\n  belongs_to :member\nend\n";

pub const SCRIPT: &str = r##"def same(label, got, want)
  raise "#{label}: #{got.inspect}, not #{want.inspect}" unless got == want
end

member = Member.create!(name: "Al")
same "built in a callback", [Profile.count, member.profile.bio, member.noted], [1, "new Al", 1]
member.create_badge!(code: "a")
same "created", Badge.pluck(:code), ["a"]
member.create_badge!(code: "b")
same "created again", Badge.pluck(:code), ["b"]
member = Member.find(member.id)
badge = member.give_badge("c")
same "built", [badge.new_record?, member.badge.code, Badge.count], [true, "c", 0]
member.save!
same "saved with the owner", [badge.new_record?, Badge.pluck(:code, :member_id)], [false, [["c", member.id]]]
member.save!
same "saved once", Badge.count, 1
member.give_badge(nil)
same "an invalid one", [member.save, Badge.count], [true, 0]

retried = Member.create!(name: "Re")
badge = retried.give_badge(nil)
retried.save
badge.code = "late"
retried.save
same "saved once it is valid", Badge.where(member_id: retried.id).pluck(:code), ["late"]

first = member.create_locker!(code: "x")
second = member.create_locker!(code: "y")
same "nullified", [first.reload.holder_id, first.holder_type, second.reload.holder_id], [nil, nil, member.id]
same "read again", Member.find(member.id).locker.code, "y"

kept = second.id
Member.find(member.id).update!(locker_attributes: { code: "z" })
same "update_only updates it", Locker.where(holder_id: member.id).pluck(:id, :code), [[kept, "z"]]
other = Member.create!(name: "Di", locker_attributes: { code: "own" })
same "update_only builds one", Locker.where(holder_id: other.id).pluck(:code), ["own"]
same "update_only assigns to a built one", Member.built_then_given, ["second"]
Profile.delete_all
member = Member.create!(name: "Ed")

refused = begin
  member.create_profile!(bio: "z")
  nil
rescue ActiveRecord::RecordNotSaved => error
  error.message
end
same "one its key is required of", refused, "Failed to remove the existing associated profile. The record failed to save after its foreign key was set to nil."

unsaved = begin
  Member.new(name: "Bo").create_badge(code: "n")
  nil
rescue ActiveRecord::RecordNotSaved => error
  error.message
end
same "an unsaved owner", unsaved, "You cannot call create unless the parent is saved"
owner = Member.new(name: "Cy")
owner.give_badge("with")
owner.save!
same "with a new owner", Badge.where(member_id: owner.id).pluck(:code), ["with"]
puts "has_one replace passed"
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/member.rb", MEMBER)
        .write("app/models/badge.rb", BADGE)
        .write("app/models/locker.rb", LOCKER)
        .write("app/models/profile.rb", PROFILE)
}
