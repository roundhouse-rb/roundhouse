//! Regression coverage for CRuby ActiveRecord / Request / ActiveStorage /
//! ActionText runtime parity and `Model.sole` lowering:
//!   1. `ActiveRecord::Relation#where` / `#find_by` / `#where.not` resolving
//!      `belongs_to` association keys (single record, nil, Array, polymorphic)
//!      at runtime on CRuby.
//!   2. `ActiveRecord::Base#transaction` instance delegate, `.polymorphic_name`,
//!      and `.suppressing_turbo_broadcasts`.
//!   3. `ActionDispatch::Request#content_length`.
//!   4. `ActiveStorage::Blob` CRuby queries/builders (`.where`, `.exists?`,
//!      `.pluck`, `.transaction`, `.build_after_unfurling` + `#save!`,
//!      keyword `.create_and_upload!`) and `ActionText::Attachment.from_attachable`
//!      + `#to_html`.
//!   5. `Model.sole` preserved as `ActiveRecord::FinderMethods#sole` rather than
//!      rewritten to `ActiveSupport.sole(Model)`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn ar_cruby_where_belongs_to_and_runtime_parity_runs() {
    let schema = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "users", force: :cascade do |t|
    t.string "email", null: false
  end

  create_table "cards", force: :cascade do |t|
    t.string "title", null: false
    t.integer "user_id"
  end

  create_table "notices", force: :cascade do |t|
    t.integer "subject_id"
    t.string "subject_type"
    t.string "body"
  end

  create_table "active_storage_blobs", force: :cascade do |t|
    t.string "key", null: false
    t.string "filename", null: false
    t.string "content_type"
    t.text "metadata"
    t.string "service_name", null: false
    t.bigint "byte_size", null: false
    t.string "checksum"
    t.datetime "created_at", null: false
  end
end
"#;

    let routes = r#"Rails.application.routes.draw do
  post "/measure", to: "measures#create"
end
"#;

    let app_record = "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n";
    let app_controller = "class ApplicationController < ActionController::Base\nend\n";

    let user_rb = "class User < ApplicationRecord\n  has_many :cards\nend\n";
    let card_rb = r#"class Card < ApplicationRecord
  belongs_to :user, optional: true

  def self.dynamic_filter(hash)
    where(hash)
  end

  def self.only_one
    Card.sole
  end
end
"#;
    let notice_rb = "class Notice < ApplicationRecord\n  belongs_to :subject, polymorphic: true, optional: true\nend\n";

    let measures_controller_rb = r#"class MeasuresController < ApplicationController
  skip_forgery_protection

  def create
    render plain: "len=#{request.content_length}"
  end
end
"#;

    let assertions = r##"
Rails.secret_key_base = "test-secret"

# 1. belongs_to resolution in where / where.not / polymorphic / find_by at runtime
u1 = User.create!(email: "a@example.com")
u2 = User.create!(email: "b@example.com")
c1 = Card.create!(title: "One", user_id: u1.id)
c2 = Card.create!(title: "Two", user_id: u2.id)
c3 = Card.create!(title: "Orphan", user_id: nil)

raise "dynamic where(user: u1)" unless Card.dynamic_filter({ user: u1 }).pluck(:id) == [c1.id]
raise "dynamic where(user: [u1, u2])" unless Card.dynamic_filter({ user: [u1, u2] }).order(:id).pluck(:id) == [c1.id, c2.id]
raise "dynamic where(user: nil)" unless Card.dynamic_filter({ user: nil }).pluck(:id) == [c3.id]
raise "where.not(user: u1)" unless Card.where.not({ user: u1 }).pluck(:id) == [c2.id]
raise "find_by(user: u1)" unless Card.find_by({ user: u1 })&.id == c1.id
raise "find_or_initialize_by(user: u1)" unless Card.find_or_initialize_by({ user: u1 }).id == c1.id
raise "exists?(user: u1)" unless Card.exists?({ user: u1 })

n1 = Notice.create!(subject_type: "Card", subject_id: c1.id, body: "for card")
n2 = Notice.create!(subject_type: "User", subject_id: u1.id, body: "for user")
raise "polymorphic where(subject: c1)" unless Notice.where({ subject: c1 }).pluck(:id) == [n1.id]
raise "polymorphic where(subject: u1)" unless Notice.where({ subject: u1 }).pluck(:id) == [n2.id]
raise "polymorphic find_by(subject: c1)" unless Notice.find_by({ subject: c1 })&.id == n1.id

# 2. Instance #transaction, .polymorphic_name, .suppressing_turbo_broadcasts
res = u1.transaction { Card.polymorphic_name }
raise "instance transaction / polymorphic_name: #{res.inspect}" unless res == "Card"
inside = nil
Card.suppressing_turbo_broadcasts { inside = Card.suppressing_turbo_broadcasts? }
raise "suppressing_turbo_broadcasts inside" unless inside == true
raise "suppressing_turbo_broadcasts restored" unless Card.suppressing_turbo_broadcasts? == false

# 3. Model.sole (must call ActiveRecord::FinderMethods#sole, not ActiveSupport.sole)
c2.destroy
c3.destroy
raise "Card.sole failed" unless Card.only_one.id == c1.id

# 4. ActionDispatch::Request#content_length
req1 = ActionDispatch::TestRequest.create({ "CONTENT_LENGTH" => "42" })
raise "content_length header" unless req1.content_length == 42
req2 = ActionDispatch::TestRequest.create({ "RAW_POST_DATA" => "hello!" })
raise "content_length raw_post" unless req2.content_length == 6

# 5. ActiveStorage::Blob CRuby queries/builders + ActionText::Attachment.from_attachable
require "stringio"
b1 = ActiveStorage::Blob.create_and_upload!(io: StringIO.new("hello"), filename: "hello.txt", content_type: "text/plain")
b2 = ActiveStorage::Blob.build_after_unfurling(io: StringIO.new("world!"), filename: "world.txt", content_type: "text/plain", identify: false)
raise "build_after_unfurling unsaved" if b2.persisted?
ActiveStorage::Blob.transaction { b2.save! }
raise "build_after_unfurling saved" unless b2.persisted?
b_rb = ActiveStorage::Blob.build_after_unfurling(io: StringIO.new("rollback"), filename: "rb.txt", content_type: "text/plain", identify: false)
ActiveStorage::Blob.transaction do
  b_rb.save!
  raise ActiveRecord::Rollback
end
raise "rolled back blob still persisted" if b_rb.persisted?
b_rb.save!
raise "retry save! after rollback failed" unless b_rb.persisted? && ActiveStorage::Blob.exists?(b_rb.id)
raise "Blob.exists?(id)" unless ActiveStorage::Blob.exists?(b1.id)
raise "Blob.exists?(missing)" if ActiveStorage::Blob.exists?(999_999)
raise "Blob.pluck(:filename)" unless ActiveStorage::Blob.pluck(:filename).sort == ["hello.txt", "rb.txt", "world.txt"]
by_id = ActiveStorage::Blob.where(id: [b1.id, b2.id]).index_by(&:id)
raise "Blob.where.index_by" unless by_id[b1.id].filename.to_s == "hello.txt" && by_id[b2.id].filename.to_s == "world.txt"
unsaved = ActiveStorage::Blob.new(filename: "preview.png")
raise "Blob.new(filename:)" unless unsaved.filename.to_s == "preview.png" && !unsaved.persisted?

html = ActionText::Attachment.from_attachable(b1).to_html
raise "Attachment.from_attachable.to_html: #{html}" unless html.include?("<action-text-attachment") && html.include?("sgid=") && html.include?("filename=\"hello.txt\"") && html.include?("content-type=\"text/plain\"")

puts "PASS ar_cruby_where_belongs_to_and_runtime_parity"
"##;

    let run = emit_and_run::empty_app()
        .write("db/schema.rb", schema)
        .write("config/routes.rb", routes)
        .write("app/models/application_record.rb", app_record)
        .write("app/controllers/application_controller.rb", app_controller)
        .write("app/models/user.rb", user_rb)
        .write("app/models/card.rb", card_rb)
        .write("app/models/notice.rb", notice_rb)
        .write("app/controllers/measures_controller.rb", measures_controller_rb)
        .run_ruby(assertions);

    run.assert_passes();
    assert!(
        run.stdout.contains("PASS ar_cruby_where_belongs_to_and_runtime_parity"),
        "unexpected stdout:\n{}",
        run.stdout
    );
}
