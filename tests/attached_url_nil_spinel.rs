//! `record.image.url` on a `has_one_attached` reader with nothing
//! attached. Rails' `Attached::One` delegates `url` to its attachment
//! with `allow_nil: true`, so it answers nil, and a jbuilder
//! `json.image record.image&.url` renders `"image":null` (the proxy is
//! never nil, so `&.` does not change that). The runtime answered "".
//!
//! A URL position (`image_tag(record.image)`) still takes a String: it
//! is lowered to the proxy's `route_url`, which answers the blob's
//! route as before.
//!
//! The expected values are Rails 8.1.4's for the same app. The native
//! run needs a Spinel compiler, so it is `#[ignore]`d like its sibling
//! suites; CI's `spinel-framework` job runs it with `--ignored`
//! (`scripts/ci-plan.py`'s `SPINEL_TESTS`).

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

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

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/widget.rb", r#"class Widget < ApplicationRecord
  has_one_attached :image

  def image_url
    image&.url
  end

  def plain_image_url
    image.url
  end

  def shown_url
    "[#{image.url}]"
  end
end
"#)
        .write("app/controllers/widgets_controller.rb", "class WidgetsController < ApplicationController\n  def show\n    @widget = Widget.find(params[:id])\n  end\nend\n")
        .write("app/views/widgets/show.json.jbuilder", "json.name @widget.name\njson.image @widget.image&.url\n")
        .write("app/views/widgets/_card.html.erb", "<%= image_tag(widget.image) %>\n")
        .write("app/models/widget_card.rb", r#"class WidgetCard
  def initialize(widget)
    @widget = widget
  end

  def image
    @widget.image.blob
  end
end
"#)
        .write("app/views/widget_cards/_widget_card.html.erb", "<%= image_tag(widget_card.image) %>\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :widgets, only: [:show]\nend\n")
}

/// Rails 8.1.4 for a bare widget: `[false, nil, nil]`, `"[]"`, and
/// `{"name":"bare","image":null}`. With a file attached, `url` and the
/// `image_tag` source are both the blob's redirect route.
const SCRIPT: &str = r#"
bare = Widget.create!(name: "bare")
raise "attached? on a bare widget" if bare.image.attached?
raise "image&.url: #{bare.image_url.inspect}" unless bare.image_url.nil?
raise "image.url: #{bare.plain_image_url.inspect}" unless bare.plain_image_url.nil?
raise "interpolated: #{bare.shown_url}" unless bare.shown_url == "[]"
got = Views::Widgets.show_json(bare)
raise "json: #{got}" unless got == "{\"name\":\"bare\",\"image\":null}"

full = Widget.create!(name: "full")
full.image.attach("png-bytes", "a.png", "image/png")
route = "/rails/active_storage/blobs/redirect/" + full.image.blob.signed_id + "/a.png"
raise "url: #{full.plain_image_url.inspect}" unless full.plain_image_url == route
raise "&.url: #{full.image_url.inspect}" unless full.image_url == route
got = Views::Widgets.show_json(full)
raise "json: #{got}" unless got == "{\"name\":\"full\",\"image\":\"" + route + "\"}"
card = Views::Widgets.card(full)
raise "card: #{card}" unless card.include?("src=\"" + route + "\"")
puts "attached url passed"
"#;

/// `image_tag(widget_card.image)`: `image` is a `has_one_attached`
/// reader's name, but here it is a presenter method that answers the
/// Blob. The URL-position lowering picks the reader by name, so the
/// Blob answers `route_url` too. Rails 8.1.4 renders the blob's redirect
/// route, as for the attachment itself.
const BLOB_SCRIPT: &str = r#"
full = Widget.create!(name: "full")
full.image.attach("png-bytes", "a.png", "image/png")
route = "/rails/active_storage/blobs/redirect/" + full.image.blob.signed_id + "/a.png"
card = Views::WidgetCards.widget_card(WidgetCard.new(full))
raise "blob card: #{card}" unless card.include?("src=\"" + route + "\"")
puts "blob by reader name passed"
"#;

#[test]
fn a_blob_under_a_reader_name_in_image_tag_is_its_route_on_cruby() {
    app()
        .run_ruby(&format!("require_relative \"app/models/widget\"\nrequire_relative \"app/models/widget_card\"\n{BLOB_SCRIPT}"))
        .assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_blob_under_a_reader_name_in_image_tag_is_its_route_on_spinel() {
    app()
        .run_spinel_with_rbs(&format!(
            "Db.configure(\":memory:\")\nSchema.statements.each {{ |sql| Db.exec(sql) }}\nActiveRecord.adapter = SqliteAdapter\n{BLOB_SCRIPT}"
        ))
        .assert_passes();
}

#[test]
fn attached_url_is_nil_when_nothing_is_attached_on_cruby() {
    app()
        .run_ruby(&format!("require_relative \"app/models/widget\"\n{SCRIPT}"))
        .assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn attached_url_is_nil_when_nothing_is_attached_on_spinel() {
    app()
        .run_spinel_with_rbs(&format!(
            "Db.configure(\":memory:\")\nSchema.statements.each {{ |sql| Db.exec(sql) }}\nActiveRecord.adapter = SqliteAdapter\n{SCRIPT}"
        ))
        .assert_passes();
}
