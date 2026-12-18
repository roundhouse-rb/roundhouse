//! An attachment read binds its record id, so one prepared statement serves
//! every record.
//!
//! A record's lazy attachment reads (`has_one_attached`'s row,
//! `has_many_attached`'s rows and the rows a purge detaches) wrote the
//! record id into their SQL, so each record compiled its own statement and
//! missed the prepared-statement
//! cache: on Campfire's `POST /rooms/:id/messages` the new message's read
//! compiled one more statement inside the write transaction. Rails binds
//! the id. The reads now mark it (`Relation.marked_literal`), so
//! `Db.prepare` binds it and the second record's reads reuse the first
//! record's statements, and each record still reads its own rows, also when
//! one request's query cache serves them all.

use super::emit_and_run;

#[test]
fn attachment_reads_prepare_one_statement_for_every_record() {
    emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema[8.1].define(version: 1) do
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
"#,
        )
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write(
            "app/models/widget.rb",
            "class Widget < ApplicationRecord\n  has_one_attached :cover\n  has_many_attached :photos\nend\n",
        )
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write(
            "app/controllers/widgets_controller.rb",
            r#"class WidgetsController < ApplicationController
  def show
    widget = Widget.find(params[:id])
    render json: { cover: widget.cover.attached? ? widget.cover.filename.to_s : nil, photos: widget.photos.map { |p| p.filename.to_s } }
  end

  # Each id loads a fresh record, all inside one request's query cache.
  def index
    render json: params[:ids].to_s.split(",").map { |id| widget = Widget.find(id); { cover: widget.cover.attached? ? widget.cover.filename.to_s : nil, photos: widget.photos.map { |p| p.filename.to_s } } }
  end
end
"#,
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :widgets, only: %i[index show]\nend\n")
        .run_ruby(
            r##"
blob = ->(key, name) { ActiveRecord.adapter.insert("active_storage_blobs", { "key" => key, "filename" => name, "content_type" => "image/png", "metadata" => "{}", "service_name" => "local", "byte_size" => 1, "checksum" => key, "created_at" => "2026-01-01 00:00:00" }) }
attach = ->(name, widget, blob_id) { ActiveRecord.adapter.insert("active_storage_attachments", { "name" => name, "record_type" => "Widget", "record_id" => widget.id, "blob_id" => blob_id, "created_at" => "2026-01-01 00:00:00" }) }
first = Widget.create!(name: "first")
second = Widget.create!(name: "second")
blob.("k1", "first-cover.png"); blob.("k2", "first-photo.png"); blob.("k3", "second-cover.png"); blob.("k4", "second-photo.png")
attach.("cover", first, 1); attach.("photos", first, 2); attach.("cover", second, 3); attach.("photos", second, 4)

# Every statement SQLite compiles while the two records answer, by its SQL.
prepared = []
answers = []
Db.with_connection do
  conn = Db.current_dbh
  original = conn.method(:prepare)
  # The block goes through: `Database#execute` runs its statement inside `prepare(sql) { … }`.
  conn.define_singleton_method(:prepare) do |sql, *rest, **kw, &blk|
    prepared << sql
    original.call(sql, *rest, **kw, &blk)
  end
  [first, second].each do |widget|
    status, _headers, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/widgets/#{widget.id}", "QUERY_STRING" => "", "HTTP_ACCEPT" => "application/json", "rack.input" => StringIO.new(""))
    text = +""
    body.each { |part| text << part }
    answers << [status, text]
  end
  # The first record, the second, then a fresh copy of the first in one GET: the second's bound read must not
  # replay the first's cached rows.
  status, _headers, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/widgets", "QUERY_STRING" => "ids=#{first.id},#{second.id},#{first.id}", "HTTP_ACCEPT" => "application/json", "rack.input" => StringIO.new(""))
  text = +""
  body.each { |part| text << part }
  answers << [status, text]
  # A purge reads the rows it detaches (the cover's, then its blob's preview's).
  [first, second].each { |widget| Widget.find(widget.id).cover.purge }
end
one = %({"cover":"first-cover.png","photos":["first-photo.png"]})
two = %({"cover":"second-cover.png","photos":["second-photo.png"]})
want = [[200, one], [200, two], [200, "[#{one},#{two},#{one}]"]]
raise "answers #{answers.inspect}" unless answers == want
left = ActiveRecord.adapter.select_rows("SELECT name, record_id FROM active_storage_attachments ORDER BY id").map { |r| [r["name"], r["record_id"].to_i] }
raise "attachment rows after the purges: #{left.inspect}" unless left == [["photos", first.id], ["photos", second.id]]
reads = prepared.select { |sql| sql.include?("FROM active_storage_attachments a JOIN active_storage_blobs b") }
# The cover's row, the photos' rows, the purged cover's rows and its blob's preview rows: one statement each,
# compiled for the first record and reused for the second.
raise "attachment reads compiled #{reads.length} statements, want 4:\n#{reads.join("\n")}" unless reads.length == 4
raise "attachment reads do not bind the record id:\n#{reads.join("\n")}" unless reads.all? { |sql| sql.include?("a.record_id = ?") }
puts "ALL OK"
"##,
        )
        .assert_passes();
}
