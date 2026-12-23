//! Regression tests for:
//! 1. CRuby `ErrorMessages` Enumerable parity (`each`, `map`, `select`, `first`,
//!    `find`, `any?`, `count`, `to_a`, `full_messages`) on untyped `errors`.
//! 2. CRuby `ActiveStorage::Blob#upload_without_unfurling(io)`.
//! 3. CRuby `Rails::AppPath` `Pathname` methods (`mtime`, `size`, `basename`,
//!    `dirname`, `extname`, `write`, `binread`, `binwrite`, `delete`, etc.).
//! 4. CRuby `ActiveRecord::Connection#clear_query_cache` and `#uncached`.
//! 5. CRuby `ActiveJob::TestHelper#enqueued_jobs` / `#performed_jobs` /
//!    `#clear_performed_jobs` (symbol and string keys + captured arguments).
//! 6. `ParamsSources` preserving params local provenance across `MultiAssign`
//!    and `OpAssign` so subsequent `attrs.key?(:field)` generates `key?`.
//! 7. `ActiveRecord::Relation#load_records` using `SELECT table.*` (or `*`)
//!    with `instantiate` when `@from` is set so subquery projections omitting
//!    unrelated schema columns do not fail with `no such column`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const ARTICLE_EXTRA: &str = r##"class Article < ApplicationRecord
  def self.ranked_titles
    # Subquery intentionally omits `body` and `created_at`/`updated_at` while
    # selecting a computed alias `rank_num`.
    Article.from("(SELECT id, title, 7 AS rank_num FROM articles) AS articles")
      .where("articles.rank_num > ?", 0)
      .order(:id)
      .to_a
  end

  def self.ranked_alias_only
    Article.from("(SELECT id, title FROM articles) AS sub")
      .order(:id)
      .to_a
  end

  def self.ranked_with_eager_join
    Comment.from("(SELECT id, article_id FROM comments) AS sub")
      .includes(:article)
      .references(:article)
      .to_a
  end

  def trimmed_full_messages
    errors.full_messages.map { |m| m.delete_suffix(".") }
  end
"##;

const PING_JOB: &str = r##"class PingJob < ApplicationJob
  def perform(action, label = nil)
    # no-op in test
  end
end
"##;

const MULTI_ASSIGN_CONTROLLER: &str = r##"class DraftsController < ApplicationController
  def create
    attrs = params.expect(article: [:title, :body])
    label, flag = unpack_label(attrs)
    x = nil
    x ||= label
    has_title = attrs.key?(:title)
    render plain: "#{label}:#{flag}:#{has_title}:#{attrs[:title]}:#{x}"
  end

  private
    def unpack_label(attrs)
      [attrs.key?(:body) ? "with_body" : "no_body", true]
    end
end
"##;

const JOB_HELPER_TEST: &str = r##"require "test_helper"

class PingJobHelperTest < ActiveSupport::TestCase
  test "enqueued_jobs and performed_jobs expose job class and arguments" do
    clear_enqueued_jobs
    clear_performed_jobs
    PingJob.perform_later("notify", "card-1")
    assert_equal 1, enqueued_jobs.length
    entry = enqueued_jobs.first
    assert_equal PingJob, entry[:job]
    assert_equal "PingJob", entry["job_class"]
    assert_equal ["notify", "card-1"], entry[:args]
    assert_equal ["notify", "card-1"], entry["arguments"]

    perform_enqueued_jobs
    assert_equal 0, enqueued_jobs.length
    assert_equal 1, performed_jobs.length
    assert_equal "PingJob", performed_jobs.first["job_class"]
    assert_equal ["notify", "card-1"], performed_jobs.first[:args]

    clear_performed_jobs
    assert_equal 0, performed_jobs.length
  end
end
"##;

#[test]
fn cruby_errors_each_blob_upload_path_mtime_from_subquery_and_params_key() {
    let run = emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            ARTICLE_EXTRA,
        )
        .write("app/controllers/drafts_controller.rb", MULTI_ASSIGN_CONTROLLER)
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  post \"/drafts\", to: \"drafts#create\"\n",
        )
        .run_ruby(
            r##"
require "stringio"

# 1. ErrorMessages#each / Enumerable on untyped rescued e.record.errors
seen = []
begin
  Article.create!(title: "", body: "short")
rescue ActiveRecord::RecordInvalid => e
  e.record.errors.each { |err| seen << [err.attribute, err.type, err.message, err.full_message] }
  raise "expected Symbol attributes: #{seen.inspect}" unless seen.any? { |a, _, _, _| a == :title }
  raise "expected map(&:attribute)" unless e.record.errors.map(&:attribute).include?(:title)
  raise "expected first.attribute" unless e.record.errors.first.attribute.is_a?(Symbol)
  raise "expected to_a strings: #{e.record.errors.to_a.inspect}" unless e.record.errors.to_a.all? { |s| s.is_a?(String) }
  raise "expected full_messages strings" unless e.record.errors.full_messages == e.record.errors.to_a
  raise "expected full_messages.map strings" unless e.record.errors.full_messages.map { |m| m.delete_suffix(".") }.all? { |s| s.is_a?(String) }
  raise "expected lowered full_messages.map strings" unless e.record.trimmed_full_messages.all? { |s| s.is_a?(String) } && !e.record.trimmed_full_messages.empty?
  raise "expected any? with block" unless e.record.errors.any? { |err| err.attribute == :title }
  raise "expected count with block" unless e.record.errors.count { |err| err.attribute == :title } >= 1
  title_err = e.record.errors.find { |err| err.attribute == :title }
  raise "expected match?(:title)" unless title_err.match?(:title)
  raise "expected match?(:title, type)" unless title_err.match?(:title, title_err.type)
  raise "expected !match?(:body)" if title_err.match?(:body)
  raise "expected !match?(:title, :nonexistent_type)" if title_err.match?(:title, :nonexistent_type)
  raise "expected match?(Regexp)" unless title_err.match?(/title/i)
  raise "expected !match?(Regexp, high_pos)" if title_err.match?(/title/i, 999)
end
raise "expected RecordInvalid to be rescued" if seen.empty?

# 2. ActiveStorage::Blob#upload_without_unfurling
payload = "hello direct upload bytes"
blob = ActiveStorage::Blob.new(
  1, "direct-upload-key-1234", "note.txt", "text/plain",
  payload.bytesize, ActiveStorage::BlobMetadata.new(0, 0), Digest::MD5.base64digest(payload)
)
io = StringIO.new(payload)
io.read # leave at EOF to verify rewind
blob.upload_without_unfurling(io)
raise "expected uploaded bytes, got #{blob.download.inspect}" unless blob.download == payload

# 2b. Regression: blank key collision fallback + IO object passed to Blob.service.upload
orig_service_method = ActiveStorage::Blob.method(:service)
seen_uploads = []
fake_store = {}
fake_service = Object.new
fake_service.define_singleton_method(:exist?) { |k| fake_store.key?(k) }
fake_service.define_singleton_method(:upload) do |k, upload_io, **|
  raise "expected IO responding to #read, got #{upload_io.class}" unless upload_io.respond_to?(:read)
  seen_uploads << [k, upload_io.class]
  fake_store[k] = upload_io.read
end
fake_service.define_singleton_method(:download) { |k| fake_store.fetch(k) }
ActiveStorage::Blob.define_singleton_method(:service) { fake_service }
begin
  fixed_key = ActiveStorage::Blob.generate_key("dup.txt", 4)
  fake_store[fixed_key] = "existing"
  orig_gen = ActiveStorage::Blob.method(:generate_key)
  ActiveStorage::Blob.define_singleton_method(:generate_key) { |_fn, _sz| fixed_key }
  begin
    b_blank = ActiveStorage::Blob.new(
      2, "", "dup.txt", "text/plain", 4, ActiveStorage::BlobMetadata.new(0, 0), Digest::MD5.base64digest("new!")
    )
    b_blank.upload_without_unfurling("new!")
    raise "expected non-colliding key, got #{b_blank.key.inspect}" if b_blank.key == fixed_key || b_blank.key.empty?
    raise "expected existing key preserved" unless fake_store[fixed_key] == "existing"
    raise "expected new bytes stored" unless fake_store[b_blank.key] == "new!"
    raise "expected IO passed to service.upload" unless seen_uploads.length == 1
  ensure
    ActiveStorage::Blob.define_singleton_method(:generate_key, orig_gen)
  end
ensure
  ActiveStorage::Blob.define_singleton_method(:service, orig_service_method)
end

# 3. Rails::AppPath Pathname methods
p = Rails.root.join("tmp", "app_path_test_file.txt")
p.dirname.mkpath
p.write("abc123")
raise "expected mtime Time" unless p.mtime.is_a?(Time)
raise "expected size 6" unless p.size == 6
raise "expected basename" unless p.basename.to_s == "app_path_test_file.txt"
raise "expected extname" unless p.extname == ".txt"
raise "expected binread" unless p.binread == "abc123"
raise "expected relative_path_from" unless p.relative_path_from(Rails.root).to_s == "tmp/app_path_test_file.txt"
raise "expected equality with AppPath" unless p == Rails.root.join("tmp/app_path_test_file.txt")
p.delete
raise "expected deleted" if p.exist?

# 4. ActiveRecord::Connection#clear_query_cache and #uncached
raise "expected clear_query_cache nil" unless ActiveRecord::Base.connection.clear_query_cache.nil?
uncached_val = ActiveRecord::Base.connection.uncached { 42 }
raise "expected uncached yield 42" unless uncached_val == 42

# 5. Relation#from subquery omitting schema columns + selected alias
Article.create!(title: "SubOne", body: "a valid body string")
Article.create!(title: "SubTwo", body: "another valid body string")
ranked = Article.ranked_titles
raise "expected 2 ranked titles, got #{ranked.map(&:title).inspect}" unless ranked.map(&:title) == ["SubOne", "SubTwo"]
sub_only = Article.ranked_alias_only
raise "expected 2 alias-only rows, got #{sub_only.map(&:title).inspect}" unless sub_only.map(&:title) == ["SubOne", "SubTwo"]
begin
  Article.from("(SELECT id, title FROM articles) AS sub").joins(:comments).to_a
  raise "expected wildcard FROM with joins to raise ArgumentError"
rescue ArgumentError
  # expected
end
begin
  Article.ranked_with_eager_join
  raise "expected wildcard FROM with eager-load joins to raise ArgumentError"
rescue ArgumentError
  # expected
end

# 6. ParamsSources across MultiAssign + OpAssign generates DraftsArticleParams#key?
require_relative "app/controllers/drafts_controller"
ctrl = DraftsController.new
ctrl.params = { "article" => { "title" => "Hello", "body" => "World text" } }
ctrl.create
raise "unexpected controller body: #{ctrl.response_body.inspect}" unless ctrl.response_body == "with_body:true:true:Hello:with_body"

puts "all_pr42_checks_ok"
"##,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "all_pr42_checks_ok\n");
}

#[test]
fn cruby_active_job_test_helper_enqueued_and_performed_jobs() {
    let run = emit_and_run::real_blog()
        .write("app/jobs/ping_job.rb", PING_JOB)
        .write("test/models/ping_job_helper_test.rb", JOB_HELPER_TEST)
        .run_test("test/models/ping_job_helper_test.rb");
    run.assert_passes();
}
