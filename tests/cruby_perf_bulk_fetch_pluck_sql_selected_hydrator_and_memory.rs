//! Regression tests for CRuby bulk row fetching (`Db._fetch_rows` / `StmtHandle`),
//! direct positional `pluck_sql` / aggregates (`count_rows`, `probe_existence`,
//! `sum`, `group_count`, `grouped_extreme`), compiled monomorphic partial-SELECT
//! hydrators, and bounded SQLite statement / QueryCache memory accounting.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const SCHEMA: &str = r#"ActiveRecord::Schema.define(version: 1) do
  create_table :groups do |t|
    t.string :name, null: false
    t.boolean :active, default: true, null: false
  end
  create_table :items do |t|
    t.integer :group_id, null: false
    t.string :title, null: false
    t.text :body
    t.integer :points, default: 0, null: false
    t.boolean :pinned, default: false, null: false
    t.datetime :published_at
  end
end
"#;

const APPLICATION_RECORD: &str =
    "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n";

const GROUP_MODEL: &str = r#"class Group < ApplicationRecord
  has_many :items
end
"#;

const ITEM_MODEL: &str = r#"class Item < ApplicationRecord
  belongs_to :group
end
"#;

#[test]
fn cruby_perf_bulk_fetch_pluck_sql_selected_hydrator_and_memory() {
    let run = emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("app/models/group.rb", GROUP_MODEL)
        .write("app/models/item.rb", ITEM_MODEL)
        .write(
            "test/models/perf_bulk_fetch_test.rb",
            r##"require "test_helper"

class PerfBulkFetchTest < ActiveSupport::TestCase
  test "bulk _hydrate_all and compiled partial-SELECT hydrators preserve attributes, aliases, dirty tracking, and SQL timing" do
    g1 = Group.create!(name: "Core", active: true)
    g2 = Group.create!(name: "Archived", active: false)
    t1 = Time.utc(2026, 6, 15, 12, 0, 0)
    t2 = Time.utc(2026, 6, 16, 14, 30, 0)
    i1 = Item.create!(group: g1, title: "Alpha", body: "Long body one", points: 10, pinned: true, published_at: t1)
    i2 = Item.create!(group: g1, title: "Beta", body: "Long body two", points: 25, pinned: false, published_at: t2)
    i3 = Item.create!(group: g2, title: "Gamma", body: "Long body three", points: 5, pinned: true, published_at: t2)

    sql_events = []
    inst_events = []
    sql_sub = ActiveSupport::Notifications.subscribe("sql.active_record") { |_n, s, f, _id, p| sql_events << [p[:sql], f - s] }
    inst_sub = ActiveSupport::Notifications.subscribe("instantiation.active_record") { |_n, _s, _f, _id, p| inst_events << p }
    begin
      # 1. Full bulk _hydrate_all path
      all_items = Item.order(:id).to_a
      assert_equal [i1.id, i2.id, i3.id], all_items.map(&:id)
      assert_equal [true, false, true], all_items.map(&:pinned)
      assert_equal 3, inst_events.last[:record_count]
      assert_equal "Item", inst_events.last[:class_name]
      assert_operator sql_events.length, :>=, 1
      assert_operator sql_events.last[1], :>=, 0.0

      # 2. Compiled monomorphic partial-SELECT hydrator (with SQL alias + unloaded columns + lazy dirty)
      selected = Item.select(:id, :title, :pinned, Arel.sql("points * 2 AS doubled_points")).order(:id).to_a
      assert_equal ["Alpha", "Beta", "Gamma"], selected.map(&:title)
      assert_equal [true, false, true], selected.map(&:pinned)
      assert_equal [20, 50, 10], selected.map { |r| r[:doubled_points] }
      assert_raises(ActiveModel::MissingAttributeError) { selected[0].body }
      refute selected[0].changed?
      selected[0].title = "Alpha-edited"
      assert selected[0].changed?
      assert_equal ["Alpha", "Alpha-edited"], selected[0].changes["title"]

      # Verify compiled batch method was installed on Item
      assert_operator Item.instance_variable_get(:@_rh_sel_compiled_count).to_i, :>=, 1
    ensure
      ActiveSupport::Notifications.unsubscribe(sql_sub)
      ActiveSupport::Notifications.unsubscribe(inst_sub)
    end
  end

  test "positional pluck_sql, count_rows, probe_existence, sum, and grouped aggregates bypass select_rows" do
    g1 = Group.create!(name: "Ops", active: true)
    g2 = Group.create!(name: "Lab", active: false)
    t1 = Time.utc(2026, 7, 1, 9, 0, 0)
    t2 = Time.utc(2026, 7, 2, 10, 0, 0)
    i1 = Item.create!(group: g1, title: "One", body: "abcdef", points: 10, pinned: true, published_at: t1)
    i2 = Item.create!(group: g1, title: "Two", body: "ghijkl", points: 20, pinned: false, published_at: t2)
    i3 = Item.create!(group: g2, title: "Three", body: "mnopqr", points: 7, pinned: true, published_at: t1)

    select_rows_calls = 0
    orig_select_rows = SqliteAdapter.method(:select_rows)
    SqliteAdapter.define_singleton_method(:select_rows) do |sql|
      select_rows_calls += 1
      orig_select_rows.call(sql)
    end
    begin
      # pluck_sql with joined boolean column + Arel.sql expressions
      rows = Item.joins(:group).order(:id).pluck(
        :id,
        "groups.active",
        :pinned,
        Arel.sql("substr(items.body, 1, 3)"),
        Arel.sql("length(items.body)")
      )
      assert_equal [
        [i1.id, true, true, "abc", 6],
        [i2.id, true, false, "ghi", 6],
        [i3.id, false, true, "mno", 6]
      ], rows

      # Duplicate column names in Arel.sql still raise ArgumentError
      assert_raises(ArgumentError) do
        Item.joins(:group).pluck(Arel.sql("items.id, groups.id"))
      end

      # count, exists?, many?, one?, sum, sum_integer, group_count, group_sum, grouped_extreme
      assert_equal 3, Item.count
      assert Item.where(group_id: g1.id).exists?
      refute Item.where(group_id: 999_999).exists?
      assert Item.where(group_id: g1.id).many?
      assert Item.where(group_id: g2.id).one?
      assert_equal 37, Item.sum(:points)
      assert_equal({ g1.id => 2, g2.id => 1 }, Item.group(:group_id).count)
      assert_equal({ g1.id => 30, g2.id => 7 }, Item.group(:group_id).sum(:points))
      assert_equal({ g1.id => t2, g2.id => t1 }, Item.group(:group_id).maximum(:published_at))
      assert_equal({ true => 2, false => 1 }, Item.group(:pinned).count)

      assert_equal 0, select_rows_calls, "expected positional SQLite fast paths to bypass SqliteAdapter.select_rows"
    ensure
      SqliteAdapter.define_singleton_method(:select_rows, orig_select_rows)
    end
  end

  test "SQLite statement cache meters memused, skips multi-literal IN lists, and QueryCache enforces byte cap" do
    g = Group.create!(name: "Mem", active: true)
    i1 = Item.create!(group: g, title: "A", body: "x" * 100, points: 1)
    i2 = Item.create!(group: g, title: "B", body: "y" * 100, points: 2)

    # Short preload IN (...) lists remain cacheable while huge (>12 KiB post-FROM) lists bypass statement cache.
    assert Db.stmt_cacheable_sql?("SELECT id FROM items WHERE id IN (1, 2, 3)")
    assert Db.stmt_cacheable_sql?("SELECT id FROM items WHERE id IN (?, ?, ?)")
    refute Db.stmt_cacheable_sql?("SELECT id FROM items WHERE id IN (#{(1..3000).to_a.join(', ')})")

    # Wide integer rows account for per-column array slot storage
    assert_operator Db.row_approx_bytes(Array.new(120, 1)), :>=, 960

    # Duplicate aggregate alias preserves last-column-wins Hash precedence
    assert_equal({ g.id => 2 }, Item.select("SUM(points) AS count_all").group(:group_id).group_count)

    Db.with_connection do
      # Default cache_size is -16384 (16 MiB) unless overridden via env
      unless ENV["ROUNDHOUSE_SQLITE_CACHE_SIZE"]
        assert_equal(-16384, ActiveRecord::Base.connection.select_value("PRAGMA cache_size").to_i)
      end

      # Oversized single query (> QC_MAX_ENTRY_BYTES) does not pin huge rows in per-request QueryCache
      huge_body = "Z" * 1_100_000
      4.times { |k| Item.create!(group: g, title: "Huge#{k}", body: huge_body, points: k) }
      ActiveRecord::Base.cache do
        # Small query IS cached
        small_sql = "SELECT id FROM items WHERE id = #{i1.id}"
        assert_equal [[i1.id]], Db._fetch_rows(small_sql)
        assert Fiber[:rh_qcache].key?(small_sql)

        # Oversized query (> 4 MiB) executes cleanly and skips pinning in QueryCache
        big_sql = "SELECT id, body FROM items WHERE length(body) > 500000"
        big_rows = Db._fetch_rows(big_sql)
        assert_equal 4, big_rows.length
        refute Fiber[:rh_qcache].key?(big_sql), "expected >4 MiB result to skip QueryCache retention"

        # Numeric-only cached rows must return independent row Arrays on both capture and replay
        raw_num = [1]
        copied_num = Db.dup_row_strings(raw_num)
        refute_same raw_num, copied_num
        copied_num[0] = 9
        assert_equal [1], raw_num

        num_sql = "SELECT 1"
        r1 = Db._fetch_rows(num_sql)
        r2 = Db._fetch_rows(num_sql)
        refute_same r1[0], r2[0]
        r2[0][0] = 7
        assert_equal [[1]], Db._fetch_rows(num_sql)
      end

      # Custom decode_plucked that leaves Strings unchanged but transforms Integers
      # must remain active for pluck_sql (no single-String probe bypass).
      orig_decode = Item.method(:decode_plucked)
      Item.singleton_class.define_method(:decode_plucked) do |col, val|
        col.to_s == "points" && val.is_a?(Integer) ? val * 2 : orig_decode.call(col, val)
      end
      begin
        doubled = Item.where(id: [i1.id, i2.id]).order(:id).pluck(Arel.sql("points"))
        assert_equal [2, 4], doubled
      ensure
        Item.singleton_class.define_method(:decode_plucked, orig_decode)
      end

      # Concurrent selected-hydrator compilation reserves distinct IDs under mutex
      shapes = [
        ["id", "title"],
        ["id", "points"],
        ["id", "active"],
        ["id", "title", "points"],
        ["id", "title", "active"],
        ["id", "points", "active"]
      ]
      threads = shapes.map do |cols|
        Thread.new { Item.send(:_rh_selected_plan, cols, nil) }
      end
      plans = threads.map(&:value)
      batch_names = plans.map { |p| p[5] }.compact
      assert_equal shapes.length, batch_names.length
      assert_equal batch_names.uniq.length, batch_names.length, "compiled batch names must not collide across threads"
    end
  end
end
"##,
        )
        .run_test("test/models/perf_bulk_fetch_test.rb");

    run.assert_passes();
}
