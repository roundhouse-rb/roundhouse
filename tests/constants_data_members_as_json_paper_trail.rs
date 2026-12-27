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

  def self.indexed_change_json(items)
    items[0].as_json
  end

  def self.event_string_keys
    Event.new(id: 1, kind: "open").to_h { |k, v| [k.to_s, v] }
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

# 3. Custom Data#as_json over untyped collection and indexed access
payload = StatsProbe.entry_payload
raise "bad payload: #{payload.inspect}" unless payload == { id: 7, changes: [{ field: "name", before: "a", after: "b" }] }
indexed = StatsProbe.indexed_change_json([StatsProbe::Change.new(field: "title", before: "x", after: "y")])
raise "bad indexed json: #{indexed.inspect}" unless indexed == { field: "title", before: "x", after: "y" }
str_h = StatsProbe.event_string_keys
raise "bad Data#to_h block: #{str_h.inspect}" unless str_h == { "id" => 1, "kind" => "open" }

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

# PaperTrail.request(enabled: false) { ... } and block form
ran_block = false
PaperTrail.request(enabled: false) do
  ran_block = true
  rec.update!(title: "Silent")
end
raise "PaperTrail.request block did not run" unless ran_block
raise "disabled request should not record version, got #{ConfigVersion.count}" unless ConfigVersion.count == 2
raise "request should re-enable after block" unless PaperTrail.request.enabled?
block_val = PaperTrail.request { :ok }
raise "PaperTrail.request { :ok } returned #{block_val.inspect}" unless block_val == :ok
# Restore title to Beta before destroy check below
PaperTrail.request(enabled: false) { rec.update!(title: "Beta") }

# :legacy, the gem's default, raises where a create's version is not written, and only there
PaperTrail.config.version_error_behavior = :legacy
ConfigVersion.define_singleton_method(:create!) { |*| raise "no version written" }
failed = begin
  AuditedBoardProbe.create!(title: "Gamma")
  nil
rescue RuntimeError => e
  e.message
end
raise "a create's failed version was swallowed" unless failed == "no version written"
rec.update!(title: "Delta")
ConfigVersion.singleton_class.send(:remove_method, :create!)
PaperTrail.request(enabled: false) { rec.update!(title: "Beta") }
PaperTrail.config.version_error_behavior = :exception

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

/// The macro names no constant of the gem's, so a target without the gem has only the call to go by.
#[test]
fn an_audited_model_is_refused_where_the_gem_is_not_shipped() {
    let app = || {
        emit_and_run::real_blog()
            .write("Gemfile.lock", "GEM\n  remote: https://rubygems.org/\n  specs:\n    paper_trail (16.0.0)\n    rails (8.1.0)\n\nPLATFORMS\n  ruby\n\nDEPENDENCIES\n  paper_trail\n  rails\n")
            .edit("app/models/comment.rb", "  belongs_to :article\n", "  belongs_to :article\n  has_paper_trail versions: { class_name: \"Article\" }\n")
    };
    let (_files, diags) = app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(diags.iter().any(|e| e.contains("has_paper_trail")), "{diags:?}");
    let (_files, diags) = app().emit(roundhouse::project::BuildTarget::Ruby);
    assert!(!diags.iter().any(|e| e.contains("has_paper_trail")), "{diags:?}");
}

#[test]
fn loofah_and_sanitizer_version_are_refused_on_spinel() {
    let (_files, diags) = emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define do\nend\n")
        .write(
            "app/models/ver_probe.rb",
            "module VerProbe\n  def self.both\n    [Loofah::VERSION, Rails::HTML::Sanitizer::VERSION]\n  end\nend\n",
        )
        .emit(roundhouse::project::BuildTarget::Spinel);
    assert!(
        diags.iter().any(|e| e.contains("Loofah::VERSION")),
        "expected Loofah::VERSION refusal on Spinel, got: {diags:?}"
    );
    assert!(
        diags.iter().any(|e| e.contains("Rails::HTML::Sanitizer::VERSION")),
        "expected Rails::HTML::Sanitizer::VERSION refusal on Spinel, got: {diags:?}"
    );
}

#[test]
fn paper_trail_create_saved_changes_before_destroy_and_attachable_global_id_locator() {
    let run = emit_and_run::real_blog()
        .write(
            "Gemfile.lock",
            "GEM\n  remote: https://rubygems.org/\n  specs:\n    paper_trail (16.0.0)\n    rails (8.1.0)\n\nPLATFORMS\n  ruby\n\nDEPENDENCIES\n  paper_trail\n  rails\n",
        )
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema[8.1].define(version: 2026_01_01_000001) do
  create_table "articles", force: :cascade do |t|
    t.string "title"
    t.text "body"
    t.boolean "featured", default: false, null: false
    t.timestamps
  end

  create_table "comments", force: :cascade do |t|
    t.integer "article_id", null: false
    t.string "commenter"
    t.text "body"
    t.timestamps
  end

  create_table "audit_versions", force: :cascade do |t|
    t.string "item_type", null: false
    t.integer "item_id", null: false
    t.string "event", null: false
    t.string "whodunnit"
    t.json "object"
    t.json "object_changes"
    t.boolean "existed_at_record", default: false, null: false
    t.datetime "created_at"
  end
end
"#,
        )
        .write(
            "app/models/audit_version.rb",
            r#"class AuditVersion < ApplicationRecord
  include PaperTrail::VersionConcern
end
"#,
        )
        .write(
            "app/models/tracked_article.rb",
            r#"class TrackedArticle < ApplicationRecord
  self.table_name = "articles"

  has_paper_trail versions: { class_name: "AuditVersion" },
    meta: { existed_at_record: ->(r) { TrackedArticle.exists?(r.id) } }
end
"#,
        )
        .run_ruby(
            r#"
# 1. PaperTrail create uses saved_changes so unchanged schema defaults are omitted
#    and changed defaults record [default, new_value].
a1 = TrackedArticle.create!(title: "Default Featured")
v1 = AuditVersion.order(:id).last
raise "expected create version, got #{v1.inspect}" unless v1.event == "create"
raise "unchanged default featured should not be in object_changes: #{v1.object_changes.inspect}" if v1.object_changes.key?("featured")
raise "title missing from create object_changes: #{v1.object_changes.inspect}" unless v1.object_changes["title"] == [nil, "Default Featured"]

a2 = TrackedArticle.create!(title: "Explicit Featured", featured: true)
v2 = AuditVersion.order(:id).last
raise "changed default featured should be [false, true], got #{v2.object_changes.inspect}" unless v2.object_changes["featured"] == [false, true]

# 2. PaperTrail destroy records in before_destroy while row still exists
a2.destroy!
v3 = AuditVersion.order(:id).last
raise "expected destroy version, got #{v3.inspect}" unless v3.event == "destroy"
raise "destroy version should record before row deletion" unless v3.existed_at_record == true
raise "destroy snapshot should capture attributes, got #{v3.object.inspect}" unless v3.object["title"] == "Explicit Featured" && v3.object["featured"] == true

# 3. ActionText::Attachable.from_attachable_sgid consults GlobalID::Locator.use
#    with for: "attachable", respects custom nil / only: / deleted records, and
#    still locates regular records.
sgid = SignedGlobalID.create(a1, for: "attachable").to_s
found = ActionText::Attachable.from_attachable_sgid(sgid)
raise "expected default locator to resolve TrackedArticle, got #{found.inspect}" unless found && found.id == a1.id

# only: filter must not be bypassed
filtered = ActionText::Attachable.from_attachable_sgid(sgid, only: [Comment])
raise "expected only: [Comment] to return nil, got #{filtered.inspect}" unless filtered.nil?

# custom GlobalID::Locator.use with for: "attachable"
seen_opts = nil
GlobalID::Locator.use :custom_attach_app do |gid, options|
  seen_opts = options
  gid.model_id.to_i == 42 ? "custom:#{gid.model_name}:#{gid.model_id}" : nil
end
custom_sgid_hit = SignedGlobalID.new(URI::GID.build(app: "custom_attach_app", model_name: "Widget", model_id: "42"), for: "attachable").to_s
hit = ActionText::Attachable.from_attachable_sgid(custom_sgid_hit)
raise "expected custom locator hit, got #{hit.inspect}" unless hit == "custom:Widget:42"
raise "expected for: attachable option, got #{seen_opts.inspect}" unless seen_opts && seen_opts[:for] == "attachable"

# custom locator returning nil must not fall through to default lookup
custom_sgid_miss = SignedGlobalID.new(URI::GID.build(app: "custom_attach_app", model_name: "TrackedArticle", model_id: a1.id.to_s), for: "attachable").to_s
miss = ActionText::Attachable.from_attachable_sgid(custom_sgid_miss)
raise "expected custom locator nil to stay nil, got #{miss.inspect}" unless miss.nil?

# deleted record returns nil without raising RecordNotFound
deleted_sgid = SignedGlobalID.create(a2, for: "attachable").to_s
deleted = ActionText::Attachable.from_attachable_sgid(deleted_sgid)
raise "expected deleted record sgid to return nil, got #{deleted.inspect}" unless deleted.nil?

# an error inside the finder is the app's own, not an unknown model
GlobalID::Locator.use(:custom_attach_app) { |gid, _options| misspelled_finder(gid) }
begin
  ActionText::Attachable.from_attachable_sgid(custom_sgid_hit)
  raise "the finder's error was hidden"
rescue NameError => e
  raise e unless e.name == :misspelled_finder
end
unknown = SignedGlobalID.new(URI::GID.build(app: GlobalID.app, model_name: "NoSuchModel", model_id: "1"), for: "attachable").to_s
raise "an unknown model" unless ActionText::Attachable.from_attachable_sgid(unknown).nil?

puts "PAPERTRAIL_AND_ATTACHABLE_GID_OK"
"#,
        );

    run.assert_passes();
    assert!(
        run.stdout.contains("PAPERTRAIL_AND_ATTACHABLE_GID_OK"),
        "expected PAPERTRAIL_AND_ATTACHABLE_GID_OK, got:\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
}
