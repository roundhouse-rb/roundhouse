//! `photos.find(id)` and `purge` on what it answers: the values are Active Storage 8.1.4's on the same source.

use super::emit_and_run;

const SCHEMA: &str = r##"ActiveRecord::Schema[8.1].define do
  create_table "widgets", force: :cascade do |t|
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
  create_table "active_storage_variant_records", force: :cascade do |t|
    t.bigint "blob_id", null: false
    t.string "variation_digest", null: false
  end
end
"##;

const WIDGET: &str = r##"class Widget < ApplicationRecord
  has_many_attached :photos

  def self.with_photos(names)
    widget = create!(name: names.join)
    names.each { |name| widget.photos.attach(name, "#{name}.png", "image/png") }
    widget
  end

  def photo_name(id) = photos.find(id).blob.filename.to_s

  def photo_named(name)
    found = photos.find { |photo| photo.filename.to_s == name }
    found.nil? ? "none" : found.filename.to_s
  end

  def drop_photo(id)
    photo = photos.find(id)
    photo.purge
  end

  def missing(id)
    photos.find(id)
    "found"
  rescue ActiveRecord::RecordNotFound => e
    e.message.start_with?("Couldn't find ActiveStorage::Attachment with 'id'=") ? "missing" : e.message
  end
end
"##;

pub const ASSERTIONS: &str = r##"widget = Widget.with_photos(["a", "b", "c"])
other = Widget.with_photos(["z"])
ids = widget.photos.attachments.map { |photo| photo.id }
raise "by id" unless widget.photo_name(ids[1]) == "b.png"
raise "by text" unless widget.photo_name(ids[2].to_s) == "c.png"
raise "by slug" unless widget.photo_name("#{ids[0]}-front") == "a.png"
raise "by block" unless widget.photo_named("c.png") == "c.png" && widget.photo_named("q.png") == "none"
raise "another record's" unless widget.missing(other.photos.attachments[0].id) == "missing"
raise "no such row" unless widget.missing(9999) == "missing"
raise "a word" unless widget.missing("front") == "missing"
widget.drop_photo(ids[1])
kept = Widget.find(widget.id)
raise "purged" unless kept.photos.blobs.map { |blob| blob.filename.to_s } == ["a.png", "c.png"]
raise "purged twice" unless kept.missing(ids[1]) == "missing"
rows = ActiveRecord.adapter.select_rows("SELECT filename FROM active_storage_blobs ORDER BY id")
raise rows.inspect unless rows.map { |row| row["filename"].to_s } == ["a.png", "c.png", "z.png"]
shared = kept.photos.attachments[0].blob.id
ActiveRecord.adapter.execute_ddl("INSERT INTO active_storage_attachments (name, record_type, record_id, blob_id, created_at) VALUES ('photos', 'Widget', #{other.id}, #{shared}, '2026-01-01')")
ActiveRecord.adapter.execute_ddl("INSERT INTO active_storage_variant_records (id, blob_id, variation_digest) VALUES (70, #{shared}, 'd')")
thumb = ids[2]
image = ActiveRecord.adapter.select_rows("SELECT blob_id FROM active_storage_attachments WHERE id = #{thumb}")[0]["blob_id"].to_i
ActiveRecord.adapter.execute_ddl("UPDATE active_storage_attachments SET name = 'image', record_type = 'ActiveStorage::VariantRecord', record_id = 70 WHERE id = #{thumb}")
raise "no image" if image == 0
left = lambda { ActiveRecord.adapter.select_rows("SELECT id FROM active_storage_variant_records").length }
kept.drop_photo(kept.photos.attachments[0].id)
raise "a shared blob's variants" unless left.call == 1
again = Widget.find(other.id)
raise "a shared blob" unless again.photos.blobs.map { |blob| blob.filename.to_s } == ["z.png", "a.png"]
again.drop_photo(again.photos.attachments[1].id)
raise "the last one's variants" unless left.call == 0
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("app/models/widget.rb", WIDGET)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
}
