//! `has_many_attached`, `ActiveStorage::Attachment` finders, and
//! `GlobalID::Locator.locate_signed` — abstract overlays (Invariant 6).

use super::emit_and_run;

fn storage_schema() -> &'static str {
    r#"ActiveRecord::Schema.define do
  create_table "docs", force: :cascade do |t|
    t.string "name"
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
  create_table "active_storage_attachments", force: :cascade do |t|
    t.string "name", null: false
    t.string "record_type", null: false
    t.bigint "record_id", null: false
    t.bigint "blob_id", null: false
    t.string "slug"
    t.datetime "created_at", null: false
  end
end
"#
}

fn many_app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n",
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write("db/schema.rb", storage_schema())
        .write(
            "app/models/doc.rb",
            r#"class Doc < ApplicationRecord
  has_many_attached :uploads

  def self.attach_two
    doc = create!(name: "many")
    doc.uploads.attach("one-bytes", "a.png", "image/png")
    doc.uploads.attach("two-bytes", "b.png", "image/png")
    doc
  end

  def self.attach_literal_array
    doc = create!(name: "arr")
    File.write("u1.bin", "hello-bytes")
    File.open("u1.bin", "rb") do |file|
      doc.uploads.attach([{ io: file, filename: "u1.bin" }])
    end
    doc
  end
end
"#,
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
}

#[test]
fn has_many_attached_array_and_attachments_last_run() {
    many_app()
        .run_ruby(
            r##"
doc = Doc.attach_two
raise "not attached" unless doc.uploads.attached?
atts = doc.uploads.attachments
raise "expected 2 attachments, got #{atts.length}" unless atts.length == 2
last = atts.last
raise "missing last" if last.nil?
raise "last filename #{last.filename}" unless last.filename.to_s == "b.png"
raise "last url blank" if last.url.to_s.empty?

one = Doc.attach_literal_array
raise "literal array not attached" unless one.uploads.attached?
raise "literal last missing" if one.uploads.attachments.last.nil?
raise "literal filename #{one.uploads.attachments.last.filename}" unless one.uploads.attachments.last.filename.to_s == "u1.bin"

puts "has_many_attached passed"
"##
        )
        .assert_passes();
}

#[test]
fn attachment_find_by_and_find_run() {
    emit_and_run::empty_app()
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n",
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write("db/schema.rb", storage_schema())
        .write(
            "app/models/doc.rb",
            "class Doc < ApplicationRecord\n  has_one_attached :file\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .run_ruby(
            r##"
doc = Doc.create!(name: "findable")
doc.file.attach("hello-bytes", "cover.png", "image/png")
row = doc.file
raise "missing attachment row" unless row.attached?
# The join row is what Attachment finds.
att = ActiveStorage::Attachment.where(record_type: "Doc", record_id: doc.id, name: "file").first
raise "Attachment.where missed" if att.nil?
found = ActiveStorage::Attachment.find(att.id)
raise "Attachment.find missed" if found.nil?
raise "find id mismatch" unless found.id == att.id
by_name = ActiveStorage::Attachment.find_by(name: "file", record_id: doc.id)
raise "find_by missed" if by_name.nil?
raise "filename via model #{found.filename}" unless found.filename.to_s == "cover.png"
raise "url blank" if found.url.to_s.empty?
puts "Attachment finders passed"
"##
        )
        .assert_passes();
}

#[test]
fn locate_signed_mint_and_find_run() {
    emit_and_run::empty_app()
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n",
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define do
  create_table "docs", force: :cascade do |t|
    t.string "name"
  end
end
"#,
        )
        .write("app/models/doc.rb", "class Doc < ApplicationRecord\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .run_ruby(
            r##"
doc = Doc.create!(name: "signed")
sgid = GlobalID.signed("Doc", doc.id, :uploads)
found = GlobalID::Locator.locate_signed(sgid, only: Doc, for: :uploads)
raise "locate_signed missed" if found.nil?
raise "wrong id #{found.id}" unless found.id == doc.id
raise "wrong name #{found.name}" unless found.name == "signed"
bad = GlobalID::Locator.locate_signed(sgid, only: Doc, for: :other)
raise "wrong purpose must be nil" unless bad.nil?
puts "locate_signed passed"
"##
        )
        .assert_passes();
}

/// A list held in a value, or splatted, attaches each of its elements:
/// `from_attachable` takes one attachable, so the first attached nothing
/// and the second raised for any number but one. The proxy is read once,
/// however long the list is, and what only may be a list is one as well,
/// a list of lists too. A list whose own block attaches something keeps its
/// record, and a blob attached already stays attached once: the index is
/// the one of Rails' own migration. Whether it is takes one query for a
/// blob, which reads none of the others.
#[test]
fn a_list_held_in_a_value_attaches_each_element() {
    many_app()
        .edit(
            "db/schema.rb",
            "    t.string \"slug\"\n    t.datetime \"created_at\", null: false\n",
            "    t.string \"slug\"\n    t.datetime \"created_at\", null: false\n    t.index [\"record_type\", \"record_id\", \"name\", \"blob_id\"], name: \"attached_once\", unique: true\n",
        )
        .edit(
            "app/models/doc.rb",
            "  has_many_attached :uploads\n",
            r#"  has_one_attached :cover
  has_many_attached :uploads
  has_many_attached :copies

  def copy_all
    copies.attach(uploads.map(&:blob))
  end

  def put_all(blobs)
    copies.attach(*blobs)
  end

  def put(attachable)
    copies.attach(attachable)
  end

  def put_written_out(blobs)
    copies.attach([ blobs.first, *blobs.drop(1) ])
  end

  def self.gather(docs)
    all = create!(name: "all")
    all.copies.attach(docs.map { |doc| doc.uploads.map(&:blob) })
    all
  end

  def put_and_cover(blobs)
    copies.attach(blobs.map do |blob|
      Doc.create!(name: "page").cover.attach(blob)
      blob
    end)
  end

  def copied = copies.map { |copy| copy.filename.to_s }

  def self.copy_of(doc)
    create!(name: "copy").copies.attach(doc.uploads.map(&:blob))
    Doc.find(order(:id).last.id)
  end
"#,
        )
        .run_ruby(
            r##"
doc = Doc.attach_two
doc.copy_all
names = Doc.find(doc.id).copied
raise "copied #{names.inspect}" unless names == ["a.png", "b.png"]

blobs = doc.uploads.map(&:blob)
got = { [blobs] => 2, [blobs.first] => 1, [nil] => 0, [[]] => 0 }.map do |given, count|
  splat = Doc.create!(name: "splat")
  splat.put_all(given.first)
  value = Doc.create!(name: "value")
  value.put(given.first)
  [ Doc.find(splat.id).copied, Doc.find(value.id).copied ] == [ %w[a.png b.png].first(count) ] * 2
end
raise "splat, value: #{got.inspect}" unless got.all?

before = Doc.count
raise "one copy" unless Doc.copy_of(doc).copied == ["a.png", "b.png"] && Doc.count == before + 1
raise "a copy of none" unless Doc.copy_of(Doc.create!(name: "bare")).copied == [] && Doc.count == before + 3

doc.copy_all
raise "copied twice #{Doc.find(doc.id).copied}" unless Doc.find(doc.id).copied == ["a.png", "b.png"]
asked = []
ActiveSupport::Notifications.subscribed(->(*event) { asked << event.last[:sql] }, "sql.active_record") { doc.put_all(blobs) }
raise "asked #{asked}" unless asked.length == 2 && asked.none? { |sql| sql.include?("active_storage_blobs") }
written = Doc.create!(name: "written")
written.put_written_out(blobs)
raise "written out #{Doc.find(written.id).copied}" unless Doc.find(written.id).copied == ["a.png", "b.png"]
raise "gathered #{Doc.gather([doc]).copied}" unless Doc.gather([doc]).copied == ["a.png", "b.png"]
covered = Doc.create!(name: "covered")
covered.put_and_cover(blobs)
pages = Doc.where(name: "page").order(:id).map { |page| page.cover.filename.to_s }
raise "covered #{Doc.find(covered.id).copied} #{pages}" unless [Doc.find(covered.id).copied, pages] == [["a.png", "b.png"]] * 2

puts "lists attached"
"##,
        )
        .assert_passes();
}

/// The files of a form's own field and of one below a record's name, which
/// is where `form_with` puts them.
#[test]
fn uploads_read_from_params_attach_each_file() {
    emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"comments\"",
            r#"  create_table "albums", force: :cascade do |t|
    t.string "name"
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
  create_table "active_storage_attachments", force: :cascade do |t|
    t.string "name", null: false
    t.string "record_type", null: false
    t.bigint "record_id", null: false
    t.bigint "blob_id", null: false
    t.datetime "created_at", null: false
  end
  create_table "comments""#,
        )
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  post \"/albums/:field\", to: \"albums#create\"\n",
        )
        .write("app/models/album.rb", "class Album < ApplicationRecord\n  has_many_attached :pictures\nend\n")
        .write(
            "app/controllers/albums_controller.rb",
            r#"class AlbumsController < ApplicationController
  def create
    album = Album.create!(name: "Summer")
    case params[:field]
    when "own" then album.pictures.attach(params[:pictures])
    when "below" then album.pictures.attach(params[:album][:pictures])
    when "required" then album.pictures.attach(params.require(:album)[:pictures])
    when "held"
      pictures = params[:album][:pictures]
      album.pictures.attach(pictures)
    end
    render plain: Album.find(album.id).pictures.map { |picture| picture.filename.to_s }.join(" ")
  end
end
"#,
        )
        .write("test/fixtures/files/sea.txt", "sea\n")
        .write("test/fixtures/files/hill.txt", "hill\n")
        .write(
            "test/controllers/albums_controller_test.rb",
            r#"require "test_helper"

class AlbumsControllerTest < ActionDispatch::IntegrationTest
  test "every file of the field" do
    post "/albums/own", params: { pictures: files }
    assert_equal "sea.txt hill.txt", response.body
    %w[below required held].each do |field|
      post "/albums/#{field}", params: { album: { name: "n", pictures: files } }
      assert_equal "sea.txt hill.txt", response.body, field
    end
  end

  private

  def files = [ fixture_file_upload("sea.txt", "text/plain"), fixture_file_upload("hill.txt", "text/plain") ]
end
"#,
        )
        .run_test("test/controllers/albums_controller_test.rb")
        .assert_passes();
}
