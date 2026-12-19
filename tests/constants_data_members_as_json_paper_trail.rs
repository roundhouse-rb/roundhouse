//! End-to-end tests for:
//! - `Nokogiri::VERSION`, `Loofah::VERSION`, `Rails::HTML::Sanitizer::VERSION`
//! - `Data.define(...).members` constant folding & typing (`EVENT_FIELDS = Event.members`)
//! - custom `def as_json` mapped over untyped collections (`items.map(&:as_json)`)
//! - `Arel::Nodes::Grouping`
//! - pure-Ruby `runtime/gems/paper_trail` package (`has_paper_trail`, `PaperTrail.config`,
//!   `PaperTrail.request`, `PaperTrail::VersionConcern`, create/update/destroy recording)

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn gem_versions_data_members_custom_as_json_arel_grouping_and_paper_trail_run_on_ruby() {
    let lock = "\
GEM
  remote: https://rubygems.org/
  specs:
    nokogiri (1.18.0)
    loofah (2.24.0)
    rails-html-sanitizer (1.6.2)
    paper_trail (16.0.0)
    rails (8.1.0)

PLATFORMS
  ruby

DEPENDENCIES
  nokogiri
  loofah
  rails-html-sanitizer
  paper_trail
  rails
";

    let run = emit_and_run::real_blog()
        .write("Gemfile.lock", lock)
        .write(
            "config/initializers/paper_trail.rb",
            r#"PaperTrail.config.version_error_behavior = :exception
PaperTrail.config.has_paper_trail_defaults = { on: %i[create update destroy] }
"#,
        )
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema[8.1].define(version: 2026_12_18_000001) do
  create_table "articles", force: :cascade do |t|
    t.string "title"
    t.text "body"
    t.boolean "published", default: false
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end

  create_table "comments", force: :cascade do |t|
    t.integer "article_id", null: false
    t.string "author"
    t.text "body"
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end

  create_table "versions", force: :cascade do |t|
    t.string "item_type", null: false
    t.integer "item_id", null: false
    t.string "event", null: false
    t.string "whodunnit"
    t.json "object"
    t.json "object_changes"
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end
end
"#,
        )
        .write(
            "app/models/config_version.rb",
            r#"class ConfigVersion < ApplicationRecord
  include PaperTrail::VersionConcern

  self.table_name = "versions"
end
"#,
        )
        .write(
            "app/models/audited_board_probe.rb",
            r#"class AuditedBoardProbe < ApplicationRecord
  self.table_name = "articles"

  has_paper_trail only: %w[title],
    versions: { class_name: "ConfigVersion" },
    meta: { whodunnit: ->(_) { "alice@example.com" } }
end
"#,
        )
        .write(
            "app/models/stats_probe.rb",
            r#"module StatsProbe
  Event = Data.define(:id, :kind)
  EVENT_FIELDS = Event.members

  Change = Data.define(:field, :before, :after) do
    def as_json(*)
      { field: field, before: before, after: after }
    end
  end

  Entry = Data.define(:id, :changes) do
    def as_json(*)
      { id: id, changes: changes.map(&:as_json) }
    end
  end

  def self.versions_summary
    [Nokogiri::VERSION, Loofah::VERSION, Rails::HTML::Sanitizer::VERSION].map { |v| !v.to_s.empty? }
  end

  def self.event_fields
    EVENT_FIELDS
  end

  def self.entry_payload
    entry = Entry.new(id: 7, changes: [Change.new(field: "name", before: "a", after: "b")])
    entry.as_json
  end

  def self.grouped_sql
    pred = Article.arel_table[:title].matches("%ruby%").or(Article.arel_table[:title].matches("%rails%"))
    Arel::Nodes::Grouping.new(pred).to_s
  end
end
"#,
        )
        .run_ruby(
            r#"
require "rails-html-sanitizer"

# 1. Gem VERSION constants
vers = StatsProbe.versions_summary
raise "expected non-empty gem versions, got #{vers.inspect}" unless vers == [true, true, true]

# 2. Data.define.members in constant
fields = StatsProbe.event_fields
raise "expected [:id, :kind], got #{fields.inspect}" unless fields == [:id, :kind]

# 3. Custom Data#as_json over untyped collection
payload = StatsProbe.entry_payload
raise "bad payload: #{payload.inspect}" unless payload == { id: 7, changes: [{ field: "name", before: "a", after: "b" }] }

# 4. Arel::Nodes::Grouping
sql = StatsProbe.grouped_sql
raise "bad grouping sql: #{sql.inspect}" unless sql.start_with?("((") && sql.include?(" OR ") && sql.end_with?("))")

# 5. PaperTrail initializer settings + create/update/destroy recording
raise "expected :exception, got #{PaperTrail.config.version_error_behavior.inspect}" unless PaperTrail.config.version_error_behavior == :exception
raise "expected defaults, got #{PaperTrail.config.has_paper_trail_defaults.inspect}" unless PaperTrail.config.has_paper_trail_defaults == { on: %i[create update destroy] }
raise "expected PaperTrail.enabled?" unless PaperTrail.enabled? && PaperTrail.request.enabled?

rec = AuditedBoardProbe.create!(title: "Alpha", body: "initial")
raise "expected 1 version after create, got #{ConfigVersion.count}" unless ConfigVersion.count == 1
v1 = ConfigVersion.order(:id).last
raise "bad create version: #{v1.attributes.inspect}" unless v1.event == "create" && v1.whodunnit == "alice@example.com" && v1.item_type == "AuditedBoardProbe"

# Updating untracked column should NOT record a version
rec.update!(body: "changed body only")
raise "untracked update should not record version, got #{ConfigVersion.count}" unless ConfigVersion.count == 1

# Updating tracked column SHOULD record a version with before-snapshot and changes
rec.update!(title: "Beta")
raise "expected 2 versions after tracked update, got #{ConfigVersion.count}" unless ConfigVersion.count == 2
v2 = ConfigVersion.order(:id).last
raise "bad update event/object: #{v2.event.inspect} / #{v2.object.inspect}" unless v2.event == "update" && v2.object["title"] == "Alpha"
raise "bad update changes: #{v2.object_changes.inspect}" unless v2.object_changes == { "title" => ["Alpha", "Beta"] }

# Destroying SHOULD record a destroy version
rec.destroy!
raise "expected 3 versions after destroy, got #{ConfigVersion.count}" unless ConfigVersion.count == 3
v3 = ConfigVersion.order(:id).last
raise "bad destroy event: #{v3.event.inspect}" unless v3.event == "destroy" && v3.object["title"] == "Beta"

puts "ALL_PR12_OK"
"#,
        );

    assert!(
        run.stdout.contains("ALL_PR12_OK"),
        "expected ALL_PR12_OK, got:\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
}
