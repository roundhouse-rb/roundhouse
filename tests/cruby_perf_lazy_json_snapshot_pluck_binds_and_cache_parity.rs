//! Regression tests for CRuby hydration, query, instrumentation, and cache
//! performance fixes:
//! 1. Lazy JSON dirty-tracking baseline: hydrating rows with `t.json`,
//!    `store ..., coder: JSON`, or `serialize` performs 0 `JSON.parse` calls
//!    while preserving full `ActiveModel::Dirty` semantics (including in-place
//!    mutations, `changes`, `saved_changes`, `*_was`, `*_previously_was`, and
//!    `restore_attributes`).
//! 2. Frozen `schema_*_columns` lists and cached `ActiveRecord::Base.column_names`
//!    (0 `PRAGMA table_info` queries per call, invalidated by
//!    `reset_column_information`), plus fast `_note_unloaded` with dynamic
//!    selected aliases.
//! 3. Cached runtime callback resolution (`__resolved_runtime_callbacks_for`)
//!    invalidated on new callback registration.
//! 4. Lazy `sql_binds_for` in `ActiveSupport::Notifications` so subscribers
//!    that only read `payload[:sql]` do not parse `IN (...)` lists, while
//!    reading `payload[:binds]` still computes binds on demand.
//! 5. Hoisted per-column type lookup in `Relation#pluck`, regex-based
//!    `_parse_join_clauses`, and O(N) `ActiveRecord::Preloading.records`.
//! 6. Large transient SQL (`> STMT_CACHE_MAX_SQL_BYTES`) bypassed in the
//!    per-connection prepared-statement cache, and bounded per-shard eviction
//!    in `Rails::MemoryStore`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const SCHEMA: &str = r#"ActiveRecord::Schema.define(version: 1) do
  create_table :authors do |t|
    t.string :name, null: false
  end
  create_table :documents do |t|
    t.string :type
    t.integer :author_id, null: false
    t.string :name, null: false
    t.boolean :active, default: true, null: false
    t.datetime :published_at
    t.json :tags
    t.json :meta
    t.text :settings
  end
end
"#;

const APPLICATION_RECORD: &str =
    "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n";

const AUTHOR_MODEL: &str = r#"class Author < ApplicationRecord
  has_many :documents
end
"#;

const DOCUMENT_MODEL: &str = r#"class Document < ApplicationRecord
  belongs_to :author
  serialize :settings, coder: JSON
end
"#;

#[test]
fn cruby_lazy_json_snapshot_cached_columns_lazy_binds_pluck_joins_and_bounded_caches() {
    let run = emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("app/models/author.rb", AUTHOR_MODEL)
        .write("app/models/document.rb", DOCUMENT_MODEL)
        .write("app/models/draft_document.rb", "class DraftDocument < Document\nend\n")
        .write("app/models/archived_document.rb", "class ArchivedDocument < Document\nend\n")
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "test/models/perf_phase2_test.rb",
            r##"require "test_helper"

class PerfPhase2Test < ActiveSupport::TestCase
  test "hydrating JSON/store models performs zero JSON.parse while preserving full Dirty semantics" do
    author = Author.create!(name: "Ada")
    doc = Document.create!(
      author: author,
      name: "Spec",
      active: true,
      published_at: Time.utc(2026, 6, 1, 12, 0, 0),
      tags: ["alpha", "beta"],
      meta: { "version" => 1 },
      settings: { "theme" => "dark" }
    )
    Document.create!(author: author, name: "Empty", active: false, tags: nil, meta: nil)

    orig_parse = JSON.method(:parse)
    parse_calls = 0
    JSON.define_singleton_method(:parse) do |*args, **kwargs|
      parse_calls += 1
      orig_parse.call(*args, **kwargs)
    end
    begin
      loaded = Document.order(:id).to_a
      assert_equal 2, loaded.length
      assert_equal 0, parse_calls, "expected 0 JSON.parse calls during hydration, got #{parse_calls}"
      assert_equal "Spec", loaded[0].name
      assert_equal 0, parse_calls
    ensure
      JSON.define_singleton_method(:parse, orig_parse)
    end

    # In-place mutation on JSON Array still registers in Dirty, changes, was, restore, and saved_changes
    fresh = Document.find(doc.id)
    fresh.tags << "gamma"
    assert fresh.attribute_changed?("tags")
    assert_equal [["alpha", "beta"], ["alpha", "beta", "gamma"]], fresh.changes_to_save["tags"]
    assert_equal ["alpha", "beta"], fresh.attribute_was("tags")

    fresh.restore_attribute!("tags")
    assert_equal ["alpha", "beta"], fresh.tags
    refute fresh.attribute_changed?("tags")

    # Updating only a scalar column leaves JSON columns unchanged and preserves saved_changes accuracy
    fresh.update!(name: "Spec v2")
    assert_equal ["name"], fresh.saved_changes.keys
    assert_equal ["Spec", "Spec v2"], fresh.saved_changes["name"]
    assert_equal "Spec", fresh.attribute_previously_was(:name)
    assert_equal ["alpha", "beta"], fresh.attribute_previously_was("tags")
    assert_equal ["alpha", "beta"], fresh.attribute_previously_was(:tags)
    assert_kind_of Time, fresh.attribute_previously_was(:published_at)

    # Mutating JSON column in place and saving persists and records saved_changes + previously_was
    fresh.tags << "delta"
    fresh.save!
    assert_equal [["alpha", "beta"], ["alpha", "beta", "delta"]], fresh.saved_changes["tags"]
    assert_equal ["alpha", "beta"], fresh.attribute_previously_was("tags")
    assert_equal ["alpha", "beta", "delta"], Document.find(doc.id).tags

    # Mutating a mutable raw JSON String in place must NOT corrupt RawBaseline
    mutable_raw = +'["alpha","beta"]'
    baseline = RoundhouseJsonColumn.raw_baseline(mutable_raw)
    mutable_raw.replace('["tampered"]')
    assert_equal ["alpha", "beta"], baseline.decode
  end

  test "column_names is cached with zero PRAGMA table_info queries and schema_*_columns are frozen" do
    assert Document.schema_boolean_columns.frozen?
    assert Document.schema_time_columns.frozen?
    assert Document.schema_date_columns.frozen?
    assert Document.schema_decimal_columns.frozen?

    pragmas = []
    sub = ActiveSupport::Notifications.subscribe("sql.active_record") do |ev|
      pragmas << ev.payload[:sql].to_s if ev.payload[:sql].to_s.include?("table_info")
    end
    begin
      c1 = Document.column_names
      c2 = Document.column_names
      sub_c1 = DraftDocument.column_names
      assert c1.frozen?
      assert_same c1, c2
      assert_includes c1, "tags"
      assert_includes sub_c1, "tags"
      assert_equal 0, pragmas.length, "expected 0 PRAGMA table_info queries, got #{pragmas.inspect}"
    ensure
      ActiveSupport::Notifications.unsubscribe(sub)
    end

    # Adding a column and calling Parent.reset_column_information invalidates
    # cached column_names on Parent AND STI descendants (both previously queried
    # DraftDocument and never-queried ArchivedDocument).
    ActiveRecord::Base.connection.execute("ALTER TABLE documents ADD COLUMN notes_extra text")
    Document.reset_column_information
    assert_includes Document.column_names, "notes_extra"
    assert_includes DraftDocument.column_names, "notes_extra"
    assert_includes ArchivedDocument.column_names, "notes_extra"
  end

  test "partial select _note_unloaded tracks missing columns and dynamic selected aliases" do
    author = Author.create!(name: "Grace")
    Document.create!(author: author, name: "Note", tags: ["x"])
    row = Document.select(:id, :name, "40 + 2 AS answer").first
    assert row.has_attribute?(:name)
    refute row.has_attribute?(:tags)
    assert row.has_attribute?(:answer)
    assert_equal 42, row[:answer]
    assert_equal 42, row.public_send(:answer)
  end

  test "runtime callback resolution caches empty chains and invalidates on new registration" do
    author = Author.create!(name: "Linus")
    Document.create!(author: author, name: "Kernel")
    Document.before_validation { nil }
    assert_equal [], Document.__resolved_runtime_callbacks_for(:after_initialize)

    hits = 0
    Document.after_initialize { hits += 1 }
    Document.first
    assert_operator hits, :>=, 1
  end

  test "sql.active_record computes :binds lazily only when a subscriber reads payload[:binds]" do
    author = Author.create!(name: "Alan")
    d1 = Document.create!(author: author, name: "D1")
    d2 = Document.create!(author: author, name: "D2")

    orig_binds = ActiveSupport::Notifications.method(:sql_binds_for)
    bind_calls = 0
    ActiveSupport::Notifications.define_singleton_method(:sql_binds_for) do |sql|
      bind_calls += 1
      orig_binds.call(sql)
    end
    begin
      # Subscriber reading only :sql, key?(:binds), or slice(:sql) must NOT trigger sql_binds_for
      seen_sql = []
      seen_has_binds = []
      sub1 = ActiveSupport::Notifications.subscribe("sql.active_record") do |ev|
        seen_sql << ev.payload[:sql].to_s
        seen_has_binds << ev.payload.key?(:binds)
        ev.payload.slice(:sql)
      end
      begin
        Document.where(id: [d1.id, d2.id]).to_a
      ensure
        ActiveSupport::Notifications.unsubscribe(sub1)
      end
      assert seen_sql.any? { |s| s.include?("documents") }
      assert seen_has_binds.all?, "expected payload.key?(:binds) to stay true"
      assert_equal 0, bind_calls, "expected 0 sql_binds_for calls when :binds value is never read"

      # Full Hash contract (fetch, slice(:sql, :binds), JSON.generate) and frozen-payload safety
      seen_binds = []
      seen_sliced = []
      seen_json = []
      sub_freeze = ActiveSupport::Notifications.subscribe("sql.active_record") do |ev|
        ev.payload.freeze if ev.payload[:sql].to_s.include?("documents")
      end
      sub2 = ActiveSupport::Notifications.subscribe("sql.active_record") do |ev|
        if ev.payload[:sql].to_s.include?("documents")
          seen_binds << ev.payload.fetch(:binds)
          seen_sliced << ev.payload.slice(:sql, :binds)
          seen_json << JSON.generate(ev.payload)
        end
      end
      begin
        Document.where(id: [d1.id, d2.id]).to_a
      ensure
        ActiveSupport::Notifications.unsubscribe(sub_freeze)
        ActiveSupport::Notifications.unsubscribe(sub2)
      end
      assert_operator bind_calls, :>=, 1
      assert_equal [d1.id, d2.id].sort, seen_binds.first.map(&:value).grep(Integer).sort
      assert seen_sliced.first.key?(:binds)
      assert_includes seen_json.first, "\"binds\""
    ensure
      ActiveSupport::Notifications.define_singleton_method(:sql_binds_for, orig_binds)
    end
  end

  test "pluck hoists column type lookup, _parse_join_clauses skips quoted literals, and Preloading.records batches" do
    a1 = Author.create!(name: "A1")
    a2 = Author.create!(name: "A2")
    t = Time.utc(2026, 7, 1, 9, 30, 0)
    5.times { |i| Document.create!(author: i.even? ? a1 : a2, name: "N#{i}", active: i.even?, published_at: t, tags: ["t#{i}"]) }

    rel = Document.order(:id)
    type_lookups = 0
    orig_col_type = rel.method(:_cruby_column_type)
    rel.define_singleton_method(:_cruby_column_type) do |*args|
      type_lookups += 1
      orig_col_type.call(*args)
    end
    rows = rel.pluck(:id, :active, :published_at, :tags)
    assert_equal 5, rows.length
    assert_equal true, rows[0][1]
    assert_equal false, rows[1][1]
    assert_equal ["t0"], rows[0][3]
    assert_equal 4, type_lookups, "expected 1 _cruby_column_type call per column (4), not per cell (20), got #{type_lookups}"

    # _parse_join_clauses ignores quoted JOIN strings and splits real clauses
    clauses = rel.send(
      :_parse_join_clauses,
      "INNER JOIN authors ON authors.id = documents.author_id AND authors.name != 'LEFT JOIN fake ON 1=1' LEFT OUTER JOIN notes n ON n.doc_id = documents.id"
    )
    assert_equal 2, clauses.length
    assert_equal "authors", clauses[0][:table]
    assert_equal "notes", clauses[1][:table]
    assert_equal "n", clauses[1][:alias]

    # O(N) Preloading.records
    authors = Author.order(:id).to_a
    ActiveRecord::Preloading.records(authors, [:documents])
    assert_equal 3, authors[0].documents.length
    assert_equal 2, authors[1].documents.length
  end

  test "large transient SQL skips stmt cache and MemoryStore caps shard growth" do
    author = Author.create!(name: "BigSql")
    Document.create!(author: author, name: "Target")

    # Query exceeding STMT_CACHE_MAX_SQL_BYTES (2048) executes cleanly and is not retained in stmt cache
    wide_ids = (1..600).to_a
    sql = "SELECT id FROM documents WHERE id IN (#{wide_ids.join(',')})"
    assert_operator sql.bytesize, :>, Db::STMT_CACHE_MAX_SQL_BYTES
    Db.with_connection do
      rows = ActiveRecord::Base.connection.select_rows(sql)
      assert_equal 1, rows.length
      dbh = Db.send(:current_dbh)
      cache = dbh.instance_variable_get(:@rh_stmt_cache)
      refute cache&.key?(sql), "expected >2KB SQL statement to bypass prepared-statement cache"
    end

    # MemoryStore caps per-shard entries and sweeps expired entries first
    store = Rails::MemoryStore.new
    cap = Rails::MemoryStore::MAX_ENTRIES_PER_SHARD
    # Force all keys into shard 0 by picking keys whose shard_of(k) == 0
    keys = []
    n = 0
    while keys.length < cap + 50
      k = "k#{n}"
      keys << k if store.send(:shard_of, k) == 0
      n += 1
    end
    keys.each_with_index do |k, idx|
      store.write(k, idx, expires_in: idx < 30 ? 0.0 : 60.0)
    end
    shard0 = store.instance_variable_get(:@shards)[0]
    assert_operator shard0.size, :<=, cap, "expected shard size <= #{cap}, got #{shard0.size}"
    # Most recently written live key must still be readable
    assert_equal keys.length - 1, store.read(keys.last)
  end
end
"##,
        )
        .run_test("test/models/perf_phase2_test.rb");

    run.assert_passes();
}
