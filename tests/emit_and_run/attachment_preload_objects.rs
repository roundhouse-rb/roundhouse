//! An attachment preload (`with_attached_<attr>`, `includes(<attr>_attachment: :blob)`) installs a
//! proxy on every record of the batch, and a page preloads many: Campfire's room page builds one
//! for each of its 40 messages and their 40 creators. What the proxy is given besides the record's
//! id is the same for the whole batch: the owner's class name, the attachment's name and the
//! `has_one_attached` block's variants. Built per record, that was ten objects for a message (two
//! names, the list, two variants and their four names) where Rails builds the variants once, on the
//! attachment's reflection. So one proxy per record, with the names frozen and the variants built
//! once per batch.

use super::emit_and_run;

const SCHEMA: &str = r#"ActiveRecord::Schema[8.1].define(version: 1) do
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
end
"#;

const WIDGET: &str = r#"class Widget < ApplicationRecord
  has_one_attached :cover do |attachable|
    attachable.variant :thumb, resize_to_limit: [ 1200, 800 ]
    attachable.variant :poster, format: :webp, resize_to_limit: [ 1200, 800 ]
  end
  has_many_attached :photos
end
"#;

#[test]
fn an_attachment_preload_builds_one_proxy_per_record() {
    emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/widget.rb", WIDGET)
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        // An `includes` in the app's own source: the batch loaders are emitted only for an app that has one.
        .write(
            "app/controllers/widgets_controller.rb",
            "class WidgetsController < ApplicationController\n  def index\n    render json: Widget.includes(cover_attachment: :blob, photos_attachments: :blob).map { |w| w.cover.attached? }\n  end\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :widgets, only: %i[index]\nend\n")
        .run_ruby(
            r##"
80.times { |i| Widget.create!(name: "w#{i}") }
ws = Widget.order(:id).to_a
ActiveRecord.adapter.insert("active_storage_blobs", { "key" => "k1", "filename" => "a.jpg", "content_type" => "image/jpeg", "metadata" => "{}", "service_name" => "local", "byte_size" => 1, "checksum" => "x", "created_at" => "2026-01-01 00:00:00" })
ActiveRecord.adapter.insert("active_storage_attachments", { "name" => "cover", "record_type" => "Widget", "record_id" => ws[0].id, "blob_id" => 1, "created_at" => "2026-01-01 00:00:00" })
ActiveRecord.adapter.insert("active_storage_attachments", { "name" => "photos", "record_type" => "Widget", "record_id" => ws[0].id, "blob_id" => 1, "created_at" => "2026-01-01 00:00:00" })

raise "no batch loader was emitted for the cover" unless Widget.respond_to?(:_preload_batch_cover_attachment)
# Objects per record: a batch of 80 against a batch of 40, so what the batch builds once (its
# query, its id list, the variants) cancels out. Each side warmed once.
per_record = lambda do |batch|
  counts = [ws.first(40), ws].map do |records|
    Widget.send(batch, records)
    before = GC.stat(:total_allocated_objects)
    Widget.send(batch, records)
    GC.stat(:total_allocated_objects) - before
  end
  (counts[1] - counts[0]) / 40.0
end
# The proxy alone: an all-Integer id list is written once per batch.
cover = per_record.(:_preload_batch_cover_attachment)
raise "a cover preload allocates #{cover} objects per record, want 1 (the proxy)" if cover > 1.5
# The proxy, its own list of rows, and the empty list a record with no photo is given.
photos = per_record.(:_preload_batch_photos_attachments)
raise "a photos preload allocates #{photos} objects per record, want 3 (the proxy and two lists)" if photos > 3.5

loaded = Widget.where(id: ws.map(&:id)).includes(cover_attachment: :blob, photos_attachments: :blob).to_a.sort_by(&:id)
proxies = loaded.map(&:cover)
raise "the records share a cover proxy" unless proxies.map(&:object_id).uniq.size == loaded.size
raise "a proxy reads for another record" unless proxies.map(&:record_id) == loaded.map(&:id)
raise "the attached cover is not seen" unless proxies[0].attached?
raise "an absent cover is seen" if proxies[1..].any?(&:attached?)
raise "the variants changed: #{proxies[1].variations.map(&:name).inspect}" unless proxies[1].variations.map(&:name) == %w[thumb poster]
raise "the poster's format changed" unless proxies[1].variations.map(&:format) == ["", "webp"]
thumb = proxies[0].variant(:thumb)
raise "no thumb variant on the attached cover" if thumb.nil?
raise "the photos preload lost the attached photo" unless loaded[0].photos.map { |p| p.filename.to_s } == ["a.jpg"]
raise "an absent photo is seen" if loaded[1..].any? { |w| w.photos.attached? }
puts "ok"
"##,
        )
        .assert_passes();
}
