//! Integration tests for CRuby performance optimizations:
//! 1. Zero-alloc `Relation#strip_select_subqueries` fast-path + byte-slice scanner.
//! 2. Positional direct hydration in `RelationEagerLoadBelongsTo#load_records`.
//! 3. Single `PRAGMA data_version` read-snapshot opening in `Db.materialize_qcache`.
//! 4. Single-row EOF probing (`LIMIT 1` / non-grouped `SELECT COUNT(...)`) in
//!    `Db.finalize` so single-row queries survive cross-request `query_cache_end` pruning.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const SCHEMA: &str = r#"ActiveRecord::Schema.define(version: 1) do
  create_table :hosts do |t|
    t.string :name, null: false
  end
  create_table :workers do |t|
    t.integer :host_id
    t.string :label, null: false
  end
end
"#;

const APPLICATION_RECORD: &str =
    "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n";

const HOST_MODEL: &str = r#"class Host < ApplicationRecord
  has_many :workers, inverse_of: :host
end
"#;

const WORKER_MODEL: &str = r#"class Worker < ApplicationRecord
  belongs_to :host, optional: true, inverse_of: :workers
end
"#;

#[test]
fn cruby_perf_strip_subqueries_eager_xreq_suite() {
    let run = emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("app/models/host.rb", HOST_MODEL)
        .write("app/models/worker.rb", WORKER_MODEL)
        .write(
            "test/models/perf_strip_eager_xreq_test.rb",
            r##"require "test_helper"
require "tempfile"

class PerfStripEagerXreqTest < ActiveSupport::TestCase
  test "strip_select_subqueries fast path, quoted literals, nested subqueries, and encoding" do
    rel = Worker.all

    s1 = %q("workers"."label" = 'alpha')
    assert_same s1, rel.strip_select_subqueries(s1)

    s2 = %q("workers"."host_id" IN (1, 2, 3) AND ("workers"."label" IS NOT NULL))
    assert_same s2, rel.strip_select_subqueries(s2)

    s3 = %q("workers"."label" = 'keep (SELECT "hosts"."id" FROM "hosts") literal')
    assert_equal s3, rel.strip_select_subqueries(s3)

    s4 = %q("workers"."label" = 'café' AND "workers"."host_id" IN (  select "hosts"."id" FROM "hosts" WHERE "hosts"."name" = 'a''b (c)' AND ("hosts"."id" > 0)) AND "workers"."id" > 1)
    expected4 = %q("workers"."label" = 'café' AND "workers"."host_id" IN () AND "workers"."id" > 1)
    r4 = rel.strip_select_subqueries(s4)
    assert_equal expected4, r4
    assert_equal Encoding::UTF_8, r4.encoding

    s5 = "a IN (\n\tSELECT 1) AND b IN (SELECT (2))"
    assert_equal "a IN () AND b IN ()", rel.strip_select_subqueries(s5)

    s6 = "\"workers\".\"label\" = '\xFF' AND id IN (SELECT 1)".dup.force_encoding(Encoding::UTF_8)
    expected6 = "\"workers\".\"label\" = '\xFF' AND id IN ()".dup.force_encoding(Encoding::UTF_8)
    assert_equal expected6, rel.strip_select_subqueries(s6)
  end

  test "RelationEagerLoadBelongsTo uses direct positional hydration with identity map and LEFT OUTER JOIN" do
    h1 = Host.create!(name: "alpha")
    h2 = Host.create!(name: "beta")
    Worker.create!(host: h1, label: "w1")
    Worker.create!(host: h1, label: "w2")
    Worker.create!(host: h2, label: "w3")
    Worker.create!(host: nil, label: "orphan")

    inst_calls = 0
    Host.singleton_class.prepend(Module.new do
      define_method(:instantiate) do |row|
        inst_calls += 1
        super(row)
      end
    end)

    queries = []
    sub = ActiveSupport::Notifications.subscribe("sql.active_record") { |_n, _s, _f, _id, p| queries << p[:sql] unless p[:cached] }
    begin
      rows = Worker.joins(:host).includes(:host).order(:id).to_a
      assert_equal 3, rows.length
      assert rows.all? { |r| r.instance_variable_get(:@host_loaded) }
      assert_same rows[0].host, rows[1].host
      refute_same rows[0].host, rows[2].host
      assert_equal [["w1", "alpha"], ["w2", "alpha"], ["w3", "beta"]], rows.map { |r| [r.label, r.host.name] }
      refute rows.any?(&:changed?)
      refute rows[0].host.changed?
    ensure
      ActiveSupport::Notifications.unsubscribe(sub)
    end
    assert_equal 1, queries.length, "expected 1 SQL query, got #{queries.inspect}"
    assert_equal 0, inst_calls, "expected direct positional hydration to bypass Host.instantiate"

    queries2 = []
    sub2 = ActiveSupport::Notifications.subscribe("sql.active_record") { |_n, _s, _f, _id, p| queries2 << p[:sql] unless p[:cached] }
    begin
      rows = Worker.left_outer_joins(:host).includes(:host).order(:id).to_a
      assert_equal 4, rows.length
      assert_nil rows[3].host
      assert rows[3].instance_variable_get(:@host_loaded)
    ensure
      ActiveSupport::Notifications.unsubscribe(sub2)
    end
    assert_equal 1, queries2.length

    ro = Worker.joins(:host).includes(:host).readonly.order(:id).to_a
    assert ro.all?(&:readonly?)
  end

  test "xreq single PRAGMA data_version on warm GET and single-row EOF retention for COUNT(*) and LIMIT 1" do
    tf = Tempfile.new(["rh_xreq_eof", ".sqlite3"])
    db_path = tf.path
    tf.close
    orig_path = Db.database_path
    orig_env = ENV["ROUNDHOUSE_XREQ_QCACHE"]
    was_in_tx = Db.send(:current_dbh).transaction_active?
    begin
      ENV["ROUNDHOUSE_XREQ_QCACHE"] = "1"
      Db.close
      Db.configure(db_path, pool_size: 1)
      Schema.statements.each { |s| Db.exec(s) }

      h1 = Host.create!(name: "alpha")
      h2 = Host.create!(name: "beta")
      Worker.create!(host: h1, label: "w1")
      Worker.create!(host: h2, label: "w2")

      # Request 1 (cold): COUNT(*), find_by (LIMIT 1), exists? (LIMIT 1), and non-LIMIT-1 partial read.
      Db.with_connection do
        Db.read_snapshot_begin
        Db.query_cache_begin
        begin
          assert_equal 2, Worker.count
          assert_equal h1.id, Host.find_by(name: "alpha")&.id
          assert Worker.where(label: "w2").exists?

          partial_stmt = Db.prepare('SELECT "workers"."id" FROM "workers" ORDER BY "workers"."id" ASC')
          assert Db.step?(partial_stmt)
          Db.finalize(partial_stmt)
        ensure
          Db.query_cache_end
          Db.read_snapshot_end
        end
      end

      conn = Db.send(:current_dbh)
      xreq = conn.instance_variable_get(:@rh_xreq_qcache)
      assert xreq && !xreq.empty?, "expected xreq populated"
      assert xreq.keys.any? { |k| k.start_with?("SELECT COUNT(") }, "expected COUNT(*) retained in xreq: #{xreq.keys.inspect}"
      assert xreq.keys.any? { |k| k.end_with?(" LIMIT 1") }, "expected LIMIT 1 retained in xreq: #{xreq.keys.inspect}"
      refute xreq.key?('SELECT "workers"."id" FROM "workers" ORDER BY "workers"."id" ASC'), "partial non-LIMIT-1 query must be pruned"

      # Request 2 (warm): count PRAGMA data_version calls (must be 1) and verify zero xreq_new.
      dv_calls = 0
      conn.singleton_class.prepend(Module.new do
        define_method(:fixed_statement_first_value) do |sql|
          dv_calls += 1 if sql == "PRAGMA data_version"
          super(sql)
        end
      end)

      Db.with_connection do
        Db.read_snapshot_begin
        Db.query_cache_begin
        begin
          assert_equal 2, Worker.count
          assert_equal h1.id, Host.find_by(name: "alpha")&.id
          assert Worker.where(label: "w2").exists?
          assert_nil Fiber[:rh_qcache_xreq_new], "warm request must not add new xreq entries"
        ensure
          Db.query_cache_end
          Db.read_snapshot_end
        end
      end
      assert_equal 1, dv_calls, "expected exactly 1 PRAGMA data_version on warm GET, got #{dv_calls}"

      # External commit must still invalidate xreq on Request 3.
      ext = SQLite3::Database.new(db_path)
      ext.execute("INSERT INTO workers (host_id, label) VALUES (?, ?)", [h1.id, "w3"])
      ext.close

      Db.with_connection do
        Db.read_snapshot_begin
        Db.query_cache_begin
        begin
          assert_equal 3, Worker.count
        ensure
          Db.query_cache_end
          Db.read_snapshot_end
        end
      end
    ensure
      ENV["ROUNDHOUSE_XREQ_QCACHE"] = orig_env
      Db.close
      Db.configure(orig_path)
      Schema.statements.each { |s| Db.exec(s) } rescue nil
      Db.exec("BEGIN") if was_in_tx && !Db.send(:current_dbh).transaction_active?
      [db_path, "#{db_path}-wal", "#{db_path}-shm"].each { |f| File.delete(f) if File.exist?(f) }
    end
  end
end
"##,
        )
        .run_test("test/models/perf_strip_eager_xreq_test.rb");

    run.assert_passes();
}
