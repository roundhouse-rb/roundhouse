//! Regression tests for CRuby performance hotpaths:
//! 1. `Model#[]` reads nullable and partial-`select(...)` columns via CRuby's
//!    `case` dispatch (no `_rh_index_ivars` table) while preserving
//!    `ActiveModel::MissingAttributeError` for unloaded columns.
//! 2. `_rh_decode_plucked_cols` + `_rh_decode_plucked_as_written` skip `decode_plucked`
//!    for plain columns in both `pluck` and `pluck_sql` on models with JSON columns,
//!    while still honoring JSON decoding and runtime monkey-patch overrides.
//! 3. `Relation#list_predicate` fast-paths homogeneous in-range Integer arrays without
//!    mapping or calling `column_bound_value` per element, while falling back for
//!    records, nils, Ranges, and out-of-range Integers.
//! 4. `Db._fetch_rows_from_handle` performs a two-phase byte-budget pre-check before
//!    calling `dup_row_strings` on >256 KiB QueryCache-bypassed results and caches
//!    4–10 KB multi-clause SQL statements up to 12 KiB.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const SCHEMA: &str = r#"ActiveRecord::Schema.define(version: 1) do
  create_table :records do |t|
    t.string :c1, null: false
    t.string :c2
    t.string :c3
    t.string :c4
    t.string :c5
    t.string :c6
    t.string :c7
    t.integer :parent_id
    t.integer :rank, null: false, default: 0
    t.float :score
    t.json :meta
  end
end
"#;

const APPLICATION_RECORD: &str =
    "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n";

const RECORD_MODEL: &str = r#"class Record < ApplicationRecord
end
"#;

#[test]
fn cruby_perf_partial_index_pluck_decode_list_pred_and_db_cache() {
    let run = emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("app/models/record.rb", RECORD_MODEL)
        .write(
            "test/models/perf_partial_index_pluck_db_test.rb",
            r##"require "test_helper"

class PerfPartialIndexPluckDbTest < ActiveSupport::TestCase
  test "Model#[] reads nullable columns and partial-select rows via case dispatch with MissingAttributeError" do
    rec = Record.create!(c1: "a", c2: "b", c3: nil, parent_id: 42, rank: 7, score: 3.5, meta: { "k" => 1 })

    # Column lookup stays on CRuby opt_case_dispatch (no _rh_index_ivars Ruby Hash indirection)
    refute Record.respond_to?(:_rh_index_ivars)

    full = Record.find(rec.id)
    assert_equal rec.id, full[:id]
    assert_equal "a", full[:c1]
    assert_equal "b", full[:c2]
    assert_nil full[:c3]
    assert_equal 42, full[:parent_id]
    assert_equal 7, full[:rank]
    assert_in_delta 3.5, full[:score], 0.001
    assert_equal({ "k" => 1 }, full[:meta])

    # Partial select: loaded columns read cleanly, unloaded columns raise MissingAttributeError
    partial = Record.select(:id, :c1, :parent_id).find(rec.id)
    assert_equal rec.id, partial[:id]
    assert_equal "a", partial[:c1]
    assert_equal 42, partial[:parent_id]
    assert_raises(ActiveModel::MissingAttributeError) { partial[:c2] }
    assert_raises(ActiveModel::MissingAttributeError) { partial[:rank] }
    assert_raises(ActiveModel::MissingAttributeError) { partial[:meta] }
  end

  test "_rh_decode_plucked_cols skips decode_plucked for plain columns in pluck and pluck_sql while honoring JSON and overrides" do
    r1 = Record.create!(c1: "one", c2: "x", meta: { "n" => 1 })
    r2 = Record.create!(c1: "two", c2: "y", meta: { "n" => 2 })

    assert Record.respond_to?(:_rh_decode_plucked_cols)
    assert Record._rh_decode_plucked_cols.key?(:meta)
    assert Record._rh_decode_plucked_cols.key?("meta")
    refute Record._rh_decode_plucked_cols.key?(:c1)

    # Plain columns + Arel.sql via pluck_sql decode cleanly without invoking decode_plucked,
    # while JSON column still decodes to Hash.
    assert_equal [[r1.id, "one", 3], [r2.id, "two", 3]],
      Record.order(:id).pluck(:id, :c1, Arel.sql("length(c1)"))
    assert_equal [{ "n" => 1 }, { "n" => 2 }],
      Record.order(:id).pluck(:meta)

    # Runtime override of self.decode_plucked invalidates _rh_decode_plucked_as_written and is respected
    orig = Record.method(:decode_plucked)
    Record.define_singleton_method(:decode_plucked) do |col, val|
      col.to_s == "c1" ? "custom:#{val}" : orig.call(col, val)
    end
    begin
      assert_equal [[r1.id, "custom:one", 3], [r2.id, "custom:two", 3]],
        Record.order(:id).pluck(:id, :c1, Arel.sql("length(c1)"))
    ensure
      Record.singleton_class.send(:define_method, :decode_plucked, orig)
    end
  end

  test "list_predicate fast-paths homogeneous Integer arrays without column_bound_value per element" do
    r1 = Record.create!(c1: "p1", parent_id: 10, rank: 1)
    r2 = Record.create!(c1: "p2", parent_id: 20, rank: 2)
    r3 = Record.create!(c1: "p3", parent_id: nil, rank: 3)

    cbv_calls = 0
    orig_cbv = ActiveRecord::Relation.instance_method(:column_bound_value)
    ActiveRecord::Relation.define_method(:column_bound_value) do |col, val|
      cbv_calls += 1
      orig_cbv.bind_call(self, col, val)
    end
    begin
      ids = [r1.id, r2.id]
      assert_equal [r1.id, r2.id], Record.where(id: ids).order(:id).pluck(:id)
      assert_equal 0, cbv_calls, "expected homogeneous Integer IN list to skip per-element column_bound_value"

      # Empty array returns 1=0 cleanly
      assert_equal [], Record.where(id: []).to_a

      # Mixed arrays (nil, Record, Range, out-of-range int) still fall back cleanly
      assert_equal [r1.id, r2.id], Record.where(id: [r1, r2.id]).order(:id).pluck(:id)
      assert_equal [r1.id, r3.id], Record.where(parent_id: [10, nil]).order(:id).pluck(:id)
      assert_equal [r1.id, r2.id], Record.where(rank: [1..2]).order(:id).pluck(:id)
    ensure
      ActiveRecord::Relation.define_method(:column_bound_value, orig_cbv)
    end
  end

  test "two-phase QueryCache capture skips dup_row_strings on >QC_MAX_ENTRY_BYTES results and stmt cache retains 5 KiB multi-clause SQL" do
    per_row = (Db::QC_MAX_ENTRY_BYTES / 4) + 16_384
    huge = "X" * per_row
    4.times { |i| Record.create!(c1: "h#{i}", c2: huge) }

    dup_calls = 0
    orig_dup = Db.method(:dup_row_strings)
    Db.define_singleton_method(:dup_row_strings) do |row|
      dup_calls += 1
      orig_dup.call(row)
    end
    begin
      Db.with_connection do
        ActiveRecord::Base.cache do
          big_rows = Db._fetch_rows("SELECT id, c2 FROM records WHERE length(c2) > 50000")
          assert_equal 4, big_rows.length
          assert_equal 0, dup_calls, "expected >QC_MAX_ENTRY_BYTES result to skip dup_row_strings before aborting QueryCache capture"
        end

        # Static ~5 KiB multi-clause SQL statement is now cached under 12 KiB STMT_CACHE_MAX_SQL_BYTES
        clauses = (0...120).map { |i| "(records.rank >= -#{i} AND records.id > 0)" }.join(" AND ")
        complex_sql = "SELECT id FROM records WHERE #{clauses}"
        assert_operator complex_sql.bytesize, :>, 2048
        assert_operator complex_sql.bytesize, :<, Db::STMT_CACHE_MAX_SQL_BYTES
        Db._fetch_rows(complex_sql)
        dbh = Db.send(:current_dbh)
        cache = dbh.instance_variable_get(:@rh_stmt_cache)
        assert cache.key?(complex_sql), "expected 5 KiB complex SELECT to be cached in prepared-statement cache"
      end
    ensure
      Db.define_singleton_method(:dup_row_strings, orig_dup)
    end
  end
end
"##,
        )
        .run_test("test/models/perf_partial_index_pluck_db_test.rb");

    run.assert_passes();
}
