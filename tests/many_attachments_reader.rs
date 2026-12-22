//! Rails' `has_many_attached :<attr>` synthesizes an `<attr>_attachments`
//! association reader (including `ActionText::RichText#embeds_attachments`),
//! supporting `.loaded?`, `.includes(:blob)`, `.preload(:blob)`, `.blobs`,
//! and `Enumerable` reads over both preloaded and lazily queried records.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn many_attachments_reader_and_rich_text_embeds_attachments_work() {
    emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "cards", force: :cascade do |t|
    t.string "title"
  end

  create_table "action_text_rich_texts", force: :cascade do |t|
    t.string "name", null: false
    t.text "body"
    t.string "record_type", null: false
    t.bigint "record_id", null: false
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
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
"#,
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/models/card.rb",
            r#"class Card < ApplicationRecord
  has_rich_text :content
  has_many_attached :uploads

  def embed_filenames
    return [] unless rich_text_content

    attachments = content.embeds_attachments
    attachments = attachments.includes(:blob) unless attachments.loaded?
    attachments.map { |a| a.blob.filename.to_s }
  end
end
"#,
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::API\nend\n",
        )
        .write(
            "app/controllers/cards_controller.rb",
            r#"class CardsController < ApplicationController
  def show
    plain = Card.find(params[:id])
    preloaded = Card.includes(:uploads_attachments, rich_text_content: { embeds_attachments: :blob }).find(params[:id])

    plain_embeds_loaded = plain.content.embeds_attachments.loaded?
    preloaded_embeds_loaded = preloaded.content.embeds_attachments.loaded?
    plain_uploads_loaded = plain.association(:uploads_attachments).loaded?
    preloaded_uploads_loaded = preloaded.association(:uploads_attachments).loaded?

    render json: {
      plain_embeds_loaded: plain_embeds_loaded,
      preloaded_embeds_loaded: preloaded_embeds_loaded,
      plain_uploads_loaded: plain_uploads_loaded,
      preloaded_uploads_loaded: preloaded_uploads_loaded,
      plain_embeds: plain.embed_filenames,
      preloaded_embeds: preloaded.embed_filenames,
      plain_uploads: plain.uploads_attachments.includes(:blob).map { |a| a.blob.filename.to_s },
      preloaded_uploads: preloaded.uploads_attachments.blobs.map { |b| b.filename.to_s },
      any_png: preloaded.content.embeds_attachments.any? { |a| a.blob.filename.to_s.end_with?(".png") },
      count_png: preloaded.content.embeds_attachments.count { |a| a.blob.filename.to_s.end_with?(".png") },
      selected: preloaded.content.embeds_attachments.select { |a| a.blob.filename.to_s.end_with?(".png") }.length
    }
  end
end
"#,
        )
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\n  resources :cards, only: %i[show]\nend\n",
        )
        .run_ruby(
            r##"
card = Card.create!(title: "hello")
rt = ActionText::RichText.create!(name: "content", body: "<p>hi</p>", record_type: "Card", record_id: card.id)
ActiveRecord.adapter.insert("active_storage_blobs", { "key" => "k1", "filename" => "shot.png", "content_type" => "image/png", "metadata" => "{}", "service_name" => "local", "byte_size" => 10, "checksum" => "a", "created_at" => "2026-01-01 00:00:00" })
ActiveRecord.adapter.insert("active_storage_blobs", { "key" => "k2", "filename" => "spec.pdf", "content_type" => "application/pdf", "metadata" => "{}", "service_name" => "local", "byte_size" => 20, "checksum" => "b", "created_at" => "2026-01-01 00:00:00" })
ActiveRecord.adapter.insert("active_storage_attachments", { "name" => "embeds", "record_type" => "ActionText::RichText", "record_id" => rt.id, "blob_id" => 1, "created_at" => "2026-01-01 00:00:00" })
ActiveRecord.adapter.insert("active_storage_attachments", { "name" => "uploads", "record_type" => "Card", "record_id" => card.id, "blob_id" => 2, "created_at" => "2026-01-01 00:00:00" })

# Unsaved record must return empty without failing on nil/0 record_id
unsaved = Card.new(title: "draft")
raise "unsaved uploads not empty" unless unsaved.uploads_attachments.to_a == [] && !unsaved.uploads_attachments.loaded?

status, _headers, body = Main.run_rack(
  "REQUEST_METHOD" => "GET",
  "PATH_INFO" => "/cards/#{card.id}",
  "QUERY_STRING" => "",
  "HTTP_ACCEPT" => "application/json",
  "rack.input" => StringIO.new("")
)
text = +""
body.each { |part| text << part }
want = %({"plain_embeds_loaded":false,"preloaded_embeds_loaded":true,"plain_uploads_loaded":false,"preloaded_uploads_loaded":true,"plain_embeds":["shot.png"],"preloaded_embeds":["shot.png"],"plain_uploads":["spec.pdf"],"preloaded_uploads":["spec.pdf"],"any_png":true,"count_png":1,"selected":1})
raise "status=#{status} got=#{text}" unless status == 200 && text == want
puts "ALL OK"
"##,
        )
        .assert_passes();
}
