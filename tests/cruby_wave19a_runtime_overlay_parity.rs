//! Regression tests for Wave 19a CRuby runtime overlay & test harness parity:
//! 1. `ActiveRecord::Base.sanitize_sql` named `:key` Hash binds, `''` quote escaping, `::` casts, Array binds, UTF-8.
//! 2. New-record dirty tracking baseline (`changes_to_save` / `attribute_was` compares against column defaults).
//! 3. `Relation#pluck` with `Arel::Nodes::NamedFunction` and `Arel::Attribute`.
//! 4. `Relation#where` polymorphic (`item: record`) & `belongs_to` (`article: record`) expansion + named Hash binds.
//! 5. `Relation#find_by` / `Base.find_by` multi-arg SQL, `first_or_initialize`, `extending`, `Base.cache`.
//! 6. `Connection#select_values`, `#quoted_true`, `#quoted_false`, `Result#length`, `RecordInvalid.new`, `ErrorMessages#attribute_names`.
//! 7. `ActiveRecord::Base#to_global_id` / `#to_gid` / `#to_sgid`.
//! 8. `ActionDispatch::Request#media_type` and `#content_mime_type`.
//! 9. `ActiveStorage::Blob#update` / `#update!` and `ActionText::Attachable.from_attachable_sgid` / `.from_node`.
//! 10. `String#parameterize` transliteration of accented Latin text, `Array.wrap`, `Object#in?`, `Numeric#to_fs`, `Rails.logger=`, `Rails::AppPath#each_filename`, `RouteSet.routes`.
//! 11. `ActiveSupport::Cache::FileStore` (`unless_exist:` + `Time.now` expiry), `Rails.cache=`, `MemoryStore.copy_within` for arbitrary objects.
//! 12. Integration test harness: `env:` preserves non-String Rack keys (`rack.response_finished`), `request.path_parameters`, JSON array `body_params` stringification, `response.ok?`/`successful?`, `refute_match`, `Minitest::Assertion`, `follow_redirect!` options, path-backed `Rack::Test::UploadedFile`, `ActiveJob` `enqueued_jobs` unwrapping nested `work` bindings.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const WAVE19A_CONTROLLER: &str = r##"class Wave19aController < ApplicationController
  def probe
    callbacks = request.env["rack.response_finished"]
    callbacks << "recorded" if callbacks.is_a?(Array)
    mt = request.media_type
    cmt = request.content_mime_type&.to_s
    pid = request.path_parameters[:id]
    render plain: "#{mt}|#{cmt}|#{pid}|#{callbacks.inspect}"
  end

  def json_items
    items = request.request_parameters["items"]
    first_name = items.is_a?(Array) && items[0].is_a?(Hash) ? items[0]["name"] : "missing"
    render json: { first: first_name }
  end

  def bounce
    redirect_to "/wave19a/99"
  end
end
"##;

const WAVE19A_JOB: &str = r##"class Wave19aJob < ApplicationJob
  def perform(id, extra = nil)
    [id, extra]
  end
end
"##;

const WAVE19A_TEST: &str = r##"require "test_helper"
require "tempfile"

class Wave19aControllerTest < ActionDispatch::IntegrationTest
  test "env preserves rack.response_finished, path_parameters, ok?, refute_match, follow_redirect!, UploadedFile, and ActiveJob enqueued_jobs" do
    callbacks = []
    get "/wave19a/42", headers: { "Content-Type" => "application/json; charset=utf-8" }, env: { "rack.response_finished" => callbacks }
    assert response.ok?
    assert response.successful?
    assert_equal ["recorded"], callbacks
    assert_equal 'application/json|application/json|42|["recorded"]', response.body
    refute_match(/unexpected/, response.body)
    assert defined?(Minitest::Assertion)

    post "/wave19a/json_items", params: { items: [{ name: "alpha" }] }, as: :json
    assert response.ok?
    assert_equal "alpha", response.parsed_body["first"]

    get "/wave19a/bounce"
    follow_redirect!(headers: { "Content-Type" => "text/plain" })
    assert response.ok?
    assert_equal "text/plain|text/plain|99|nil", response.body

    tmp = Tempfile.new(["upload", ".txt"])
    tmp.write("hello upload")
    tmp.flush
    uf = Rack::Test::UploadedFile.new(tmp.path, "text/plain")
    assert_equal "hello upload", uf.read
    assert_equal File.basename(tmp.path), uf.original_filename
    tmp.close!

    # Verify nested work closure unwrapping + trailing nil opt trimming + ActiveJob::Arguments serialization + ISO-8601 scheduled_at
    clear_enqueued_jobs
    Wave19aJob.set(wait: 30).perform_later(77)
    jobs = enqueued_jobs
    assert_equal 1, jobs.length
    assert_equal [77], jobs[0]["arguments"]
    assert_equal [77], ActiveJob::Arguments.deserialize(jobs[0]["arguments"])
    assert jobs[0]["scheduled_at"].is_a?(String)
    assert jobs[0]["scheduled_at"].include?("T")
    wrapped = ->(work) { -> { work.call } }.call(ActiveJob::HELD[0])
    assert_equal [77], ActiveJob.__rh_extract_held_args(Wave19aJob, wrapped)
  end
end
"##;

#[test]
fn cruby_wave19a_runtime_and_overlay_parity() {
    let run = emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "t.string \"title\"\n",
            "t.string \"title\"\n    t.string \"tag\"\n    t.boolean \"featured\", default: false, null: false\n",
        )
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  after_initialize :seed_tag\n  def self.init_hook_count\n    @init_hook_count ||= 0\n  end\n  def self.bump_init_hook_count!\n    @init_hook_count = init_hook_count + 1\n  end\n  def seed_tag\n    self.class.bump_init_hook_count!\n    self.tag = \"init\" if tag.nil?\n  end\n",
        )
        .write("app/controllers/wave19a_controller.rb", WAVE19A_CONTROLLER)
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"/wave19a/bounce\", to: \"wave19a#bounce\"\n  post \"/wave19a/json_items\", to: \"wave19a#json_items\"\n  get \"/wave19a/:id\", to: \"wave19a#probe\"\n",
        )
        .run_ruby(
            r##"
require "tmpdir"
require "fileutils"

# 1. sanitize_sql named :key Hash binds, '' quotes, :: casts, Array binds, UTF-8
sql1 = ActiveRecord::Base.sanitize_sql(["email = :email AND tag = 'don''t :skip' AND id IN (:ids) AND note::text = :note", { email: "ana@corp.example", ids: [1, 2], note: "ação" }])
raise "sanitize_sql named failed: #{sql1.inspect}" unless sql1 == "email = 'ana@corp.example' AND tag = 'don''t :skip' AND id IN (1, 2) AND note::text = 'ação'"

sql2 = ActiveRecord::Base.sanitize_sql(["title = ? AND note = 'it''s ? literal'", "café"])
raise "sanitize_sql positional UTF-8 failed: #{sql2.inspect}" unless sql2 == "title = 'café' AND note = 'it''s ? literal'"

quoted_rel_sql = Article.where("title = ':title' OR title = :title", title: "Hello").to_sql
raise "quote-aware Relation named bind failed: #{quoted_rel_sql.inspect}" unless quoted_rel_sql.include?("':title'") && quoted_rel_sql.include?("'Hello'")

# 2. New-record dirty tracking compares against schema defaults without running after_initialize on phantom baseline
before_count = Article.init_hook_count
fresh = Article.new
raise "after_initialize should run once for Article.new: #{Article.init_hook_count - before_count}" unless Article.init_hook_count - before_count == 1
raise "new record featured_changed? should be false: #{fresh.changes_to_save.inspect}" if fresh.changes_to_save.key?("featured")
raise "after_initialize did not stay single-run on first dirty read: #{Article.init_hook_count - before_count}" unless Article.init_hook_count - before_count == 1
raise "after_initialize assignment to nil-default column must appear in changes_to_save: #{fresh.changes_to_save.inspect}" unless fresh.changes_to_save["tag"] == [nil, "init"]
changed = Article.new(title: "Hello", featured: true)
raise "assigned featured should be changed from false to true: #{changed.changes_to_save.inspect}" unless changed.changes_to_save["featured"] == [false, true]
raise "attribute_was(:featured) failed" unless changed.attribute_was(:featured) == false

# 3. Relation#pluck with Arel::Nodes::NamedFunction
a1 = Article.create!(title: "Alpha", body: "body text long enough")
a2 = Article.create!(title: "Beta", body: "body text long enough")
fn = Arel::Nodes::NamedFunction.new("LOWER", [Article.arel_table[:title]])
lowered = Article.order(:id).pluck(fn)
raise "Arel NamedFunction pluck failed: #{lowered.inspect}" unless lowered == ["alpha", "beta"]

# 4. Relation#where belongs_to expansion & multi-arg find_by & first_or_initialize & extending & Base.cache
c1 = Comment.create!(article: a1, commenter: "Vic", body: "nice")
found_comments = Comment.where(article: a1).pluck(:id)
raise "belongs_to where expansion failed: #{found_comments.inspect}" unless found_comments == [c1.id]
found_by_sql = Article.find_by("LOWER(title) = ?", "beta")
raise "Base.find_by multi-arg failed: #{found_by_sql.inspect}" unless found_by_sql&.id == a2.id
found_by_named = Article.where("LOWER(title) = :t", t: "alpha").first
raise "Relation.where named bind failed: #{found_by_named.inspect}" unless found_by_named&.id == a1.id
init_rec = Article.where(title: "Gamma").first_or_initialize(body: "init body text")
raise "first_or_initialize failed" unless init_rec.new_record? && init_rec.title == "Gamma" && init_rec.body == "init body text"
ext_mod = Module.new { def custom_marker; :ext_ok; end }
raise "Relation#extending failed" unless Article.all.extending(ext_mod).custom_marker == :ext_ok
raise "Base.cache failed" unless Article.cache { 123 } == 123

# 5. Connection#select_values, quoted_true/false, Result#length, RecordInvalid.new, ErrorMessages#attribute_names, to_global_id
vals = ActiveRecord::Base.connection.select_values("SELECT title FROM articles ORDER BY id")
raise "select_values failed: #{vals.inspect}" unless vals == ["Alpha", "Beta"]
raise "quoted_true/false failed" unless ActiveRecord::Base.connection.quoted_true == "1" && ActiveRecord::Base.connection.quoted_false == "0"
res = ActiveRecord::Base.connection.select_all("SELECT id FROM articles")
raise "Result#length failed: #{res.length}" unless res.length == 2
raise "RecordInvalid 0-arg failed" unless ActiveRecord::RecordInvalid.new.message == "Validation failed"
inv = Article.new
inv.valid?
raise "ErrorMessages#attribute_names failed: #{inv.errors.attribute_names.inspect}" unless inv.errors.attribute_names.include?(:title)
gid = a1.to_global_id
raise "to_global_id failed: #{gid}" unless gid.to_s.end_with?("/Article/#{a1.id}") && gid.model_id == a1.id.to_s

# 6. ActiveStorage::Blob#update! and ActionText::Attachable.from_attachable_sgid / from_node
ActiveRecord::Base.connection.execute(<<~SQL)
  CREATE TABLE IF NOT EXISTS active_storage_blobs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    key TEXT NOT NULL,
    filename TEXT NOT NULL,
    content_type TEXT,
    metadata TEXT,
    service_name TEXT NOT NULL,
    byte_size INTEGER NOT NULL,
    checksum TEXT,
    created_at TEXT NOT NULL
  )
SQL
blob = ActiveStorage::Blob.create_and_upload!("abc", "a.txt", "text/plain")
blob.update!(filename: "b.txt", content_type: "text/markdown", metadata: { "analyzed" => true })
raise "Blob#update! should preserve BlobMetadata object: #{blob.metadata.class}" unless blob.metadata.is_a?(ActiveStorage::BlobMetadata) && blob.metadata["analyzed"] == true
reloaded_blob = ActiveStorage::Blob.find_by(id: blob.id)
raise "Blob#update! failed: #{reloaded_blob.filename} #{reloaded_blob.content_type}" unless reloaded_blob.filename.to_s == "b.txt" && reloaded_blob.content_type == "text/markdown"
sgid = blob.attachable_sgid
resolved = ActionText::Attachable.from_attachable_sgid(sgid)
raise "from_attachable_sgid failed: #{resolved.inspect}" unless resolved.is_a?(ActiveStorage::Blob) && resolved.id == blob.id
fake_node = { "sgid" => sgid }
resolved_node = ActionText::Attachable.from_node(fake_node)
raise "from_node failed: #{resolved_node.inspect}" unless resolved_node.is_a?(ActiveStorage::Blob) && resolved_node.id == blob.id

# 7. parameterize transliteration, Array.wrap, Object#in?, Numeric#to_fs, Rails.logger=, AppPath#each_filename, RouteSet.routes
raise "parameterize transliteration failed: #{"Visões & Ações".parameterize.inspect}" unless "Visões & Ações".parameterize == "visoes-acoes"
raise "Array.wrap failed" unless Array.wrap(nil) == [] && Array.wrap(5) == [5] && Array.wrap([1, 2]) == [1, 2]
raise "Object#in? failed" unless "a".in?(%w[a b]) && !"c".in?(%w[a b])
raise "Numeric#to_fs failed" unless 1234567.to_fs(:delimited) == "1,234,567" && 42.to_fs == "42"
orig_logger = Rails.logger
Rails.logger = orig_logger
raise "AppPath#each_filename failed" unless Rails.root.join("app/models/article.rb").each_filename.to_a.last(3) == ["app", "models", "article.rb"]
routes = Rails.application.routes.routes
raise "RouteSet.routes failed" unless routes.any? { |r| r.path.spec.to_s.include?("/wave19a/:id") && r.defaults[:controller] == "wave19a" && r.defaults[:action] == "probe" }

# 8. FileStore (unless_exist: + expiry), Rails.cache=, MemoryStore.copy_within for Time/Struct
dir = Dir.mktmpdir("wave19a-filestore")
begin
  fs = ActiveSupport::Cache::FileStore.new(dir)
  prev_cache = Rails.cache
  Rails.cache = fs
  raise "FileStore write failed" unless Rails.cache.write("k1", true, unless_exist: true, expires_in: 0.01)
  sleep 0.03
  raise "FileStore unless_exist before read should stay blocked" if Rails.cache.write("k1", true, unless_exist: true, expires_in: 60)
  raise "FileStore expired read should return nil" unless Rails.cache.read("k1").nil?
  raise "FileStore write after expired read should succeed" unless Rails.cache.write("k1", "ok", unless_exist: true, expires_in: 60)
  raise "FileStore read failed" unless Rails.cache.read("k1") == "ok"
  # FileStore#increment and #increment_str preserve an existing live counter's original expiry
  raise "FileStore increment create failed" unless Rails.cache.increment("rate:1", 1, expires_in: 0.08) == 1
  sleep 0.04
  raise "FileStore increment update failed" unless Rails.cache.increment("rate:1", 1, expires_in: 60) == 2
  raise "FileStore increment_str update failed" unless Rails.cache.increment_str("rate:1", 1, 60) == 3
  sleep 0.06
  raise "FileStore increment should preserve original expiry, not extend it: #{Rails.cache.read('rate:1').inspect}" unless Rails.cache.read("rate:1").nil?
  Rails.cache = prev_cache
ensure
  FileUtils.remove_entry(dir)
end

mem = ActiveSupport::Cache::MemoryStore.new
ts = Time.utc(2026, 12, 20, 12, 0, 0)
mem.write("ts", { at: ts })
raise "MemoryStore Time copy failed" unless mem.read("ts")[:at] == ts

puts "wave19a_runtime_ok"
"##,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "wave19a_runtime_ok\n");
}

#[test]
fn cruby_wave19a_test_harness_parity() {
    emit_and_run::real_blog()
        .write("app/jobs/wave19a_job.rb", WAVE19A_JOB)
        .write("app/controllers/wave19a_controller.rb", WAVE19A_CONTROLLER)
        .write("test/controllers/wave19a_controller_test.rb", WAVE19A_TEST)
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"/wave19a/bounce\", to: \"wave19a#bounce\"\n  post \"/wave19a/json_items\", to: \"wave19a#json_items\"\n  get \"/wave19a/:id\", to: \"wave19a#probe\"\n",
        )
        .run_test("test/controllers/wave19a_controller_test.rb")
        .assert_passes();
}
