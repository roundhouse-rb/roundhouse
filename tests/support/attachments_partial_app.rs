//! `render doc.files.attachments` renders the app's `active_storage/attachments/_attachment` for each (#1732), as an
//! `ActiveStorage::Attachment`'s `to_partial_path` names it in Rails.

use super::emit_and_run;

pub const WANT: &str = "<ul><li class=\"att\">notes v1.txt</li> </ul>";

pub const SCRIPT: &str = r##"doc = Doc.create!(name: "doc")
doc.files.attach("hello", "notes v1.txt", "text/plain")
puts Views::Docs.show(doc).gsub(/\s+/, " ")
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", r##"class ApplicationRecord < ActiveRecord::Base
  primary_abstract_class
end
"##)
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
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
    t.datetime "created_at", null: false
  end
end
"##)
        .write("app/models/doc.rb", r##"class Doc < ApplicationRecord
  has_many_attached :files
end
"##)
        .write("app/controllers/application_controller.rb", r##"class ApplicationController < ActionController::Base
end
"##)
        .write("app/controllers/docs_controller.rb", r##"class DocsController < ApplicationController
  def show
    @doc = Doc.find(params[:id])
  end
end
"##)
        .write("config/routes.rb", r##"Rails.application.routes.draw do
  resources :docs, only: [:show]
end
"##)
        .write("app/views/docs/show.html.erb", r##"<ul><%= render @doc.files.attachments %></ul>
"##)
        .write("app/views/active_storage/attachments/_attachment.html.erb", r##"<li class="att"><%= attachment.filename %></li>
"##)
}
