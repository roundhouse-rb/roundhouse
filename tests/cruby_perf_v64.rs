//! Integration tests for CRuby performance v64 (Track A: A1–A7):
//! - A1: `Db::QC_CAPTURE_ROWS = 256` and multi-process-safe cross-request `Db`
//!       read cache (`@rh_xreq_qcache`, `PRAGMA data_version`, `@rh_local_write_gen`,
//!       non-deterministic SQL bypass, over-cap bypass, skip `begin_snapshot` on hit).
//! - A2: Sibling batch auto-preloading (`_rh_batch_peers` weak map, `RH_BATCH_PEERS_MAX = 512`)
//!       across `has_many` -> `belongs_to` -> `has_one`, write invalidation, and
//!       write-gen-safe `has_one` nil caching.
//! - A3: Single-SQL-alias ivars (`@__rh_alias0_key`, `@__rh_alias0_val`, `RH_SINGLE_ALIAS_IVARS = true`),
//!       `Rails::MemoryStore::FAST_PATH_MAX_NODES = 2_000_000`, `ActiveSupport`
//!       `@__rh_utc_alias_tz_count` UTC fast path, `ActiveSupport.clock` zero-add,
//!       and identity-hash `PreloaderBatch` (`unique_roots: true`).
//! - A4: `first_line_of` fusion + anchored `.sub` byte guard, `tag_list_of` fusion,
//!       constant-Regexp prefilter (`_rh_scan_prefiltered`), and per-request
//!       `Fiber[:__rh_pure_memo]` auto-memoization.
//! - A5: Zero-Time DB timestamp ISO-8601/JSON helpers (`_raw_db_time_to_iso8601`,
//!       `_raw_db_time_to_json`) and model `.iso8601` / `&.utc&.iso8601` lowering.
//! - A7: Lazy `Main.restore_session` / clean-session zero-`CookieStore.payload` commit.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const SCHEMA: &str = r#"ActiveRecord::Schema.define(version: 1) do
  create_table :hosts do |t|
    t.string :name, null: false
  end
  create_table :pipelines do |t|
    t.string :title, null: false
  end
  create_table :workers do |t|
    t.integer :host_id, null: false
    t.integer :pipeline_id, null: false
    t.integer :replica, default: 1, null: false
    t.boolean :active, default: true, null: false
  end
  create_table :notes do |t|
    t.integer :pipeline_id, null: false
    t.text :body, null: false
    t.string :tags, default: "", null: false
    t.datetime :archived_at
    t.datetime :created_at, null: false
    t.datetime :updated_at, null: false
  end
end
"#;

const APPLICATION_RECORD: &str =
    "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n";

const HOST_MODEL: &str = r#"class Host < ApplicationRecord
  has_many :workers, inverse_of: :host
end
"#;

const PIPELINE_MODEL: &str = r#"class Pipeline < ApplicationRecord
  has_many :workers, inverse_of: :pipeline, dependent: :destroy
  has_one :primary_worker, -> { where(active: true, replica: 1) }, class_name: "Worker", inverse_of: :pipeline
  has_many :notes, inverse_of: :pipeline
end
"#;

const WORKER_MODEL: &str = r#"class Worker < ApplicationRecord
  belongs_to :host, inverse_of: :workers
  belongs_to :pipeline, inverse_of: :workers
end
"#;

const NOTE_MODEL: &str = r#"class Note < ApplicationRecord
  belongs_to :pipeline, inverse_of: :notes

  def self.first_line_of(text)
    line = text.to_s.each_line.map(&:strip).find(&:present?) || "(empty)"
    line.sub(/\A#+\s*/, "")
  end

  def self.head_decides?(head)
    return false if head.nil?
    head.each_line.find { |l| l.strip.present? }&.end_with?("\n") || false
  end

  def self.normalize_tag(tag)
    return "" unless tag.is_a?(String)
    tag.strip.downcase
  end

  def self.tag_list_of(text)
    text.to_s.split(",").map { |t| normalize_tag(t) }.reject(&:blank?).uniq
  end

  def created_iso
    created_at.iso8601
  end

  def created_utc_ms
    created_at.utc.iso8601(3)
  end

  def archived_iso
    archived_at&.iso8601
  end

  def archived_utc_iso
    archived_at&.utc&.iso8601
  end

  def bad_archived_iso
    archived_at.iso8601
  end
end
"#;

const LINK_EXTRACTOR: &str = r##"class LinkExtractor
  PATTERN = %r{https://example\.com/(?<org>[\w.-]+)/(?<repo>[\w.-]+)/pull/(?<num>\d+)(?!\d)}i.freeze

  Link = Data.define(:url, :org, :repo, :num)

  DECLARATION = %r{^[ \t>*_-]*PR(?:[ \t]+(?:open|ready))?[ \t*_]*:[ \t*_]*<?(?:\[[^\]\n]*\]\()?#{PATTERN.source}}i.freeze

  RULES = [
    [ /\A\/old(?=\/|\z)/, "/new" ],
    [ /\A(\/new\/[^\/]+)\/sub(?=\/|\z)/, "\\1/sub2" ],
    [ /\A(\/(?:alpha|beta)\/[^\/]+)\/(one|two)\z/, ->(m) { "#{m[1]}/#{m[2].upcase}" } ],
  ].freeze

  def self.rewrite_path(path)
    translated = RULES.reduce(path.to_s) do |current, (pattern, replacement)|
      if replacement.respond_to?(:call)
        current.sub(pattern) { replacement.call(Regexp.last_match) }
      else
        current.sub(pattern, replacement)
      end
    end
    translated == path.to_s ? nil : translated
  end

  def self.extract(*texts)
    texts.compact.flat_map { |text| text.to_s.scan(PATTERN) }.filter_map do |(org, repo, num)|
      Link.new(url: "https://example.com/#{org}/#{repo}/pull/#{num}", org: org, repo: repo, num: num.to_i)
    end.uniq { |l| l.url.downcase }
  end

  def self.declared(*texts)
    extract(*texts.compact.flat_map { |text| text.to_s.to_enum(:scan, DECLARATION).map { Regexp.last_match[0] } })
  end
end
"##;

const PING_CONTROLLER: &str = r#"class PingController < ApplicationController
  def index
    note = Note.first
    render json: { ok: true, id: note&.id, created_at: note&.created_at }
  end

  def read_session
    render json: { user: session[:user] }
  end

  def write_session
    session[:user] = params[:u].to_s
    render json: { user: session[:user] }
  end
end
"#;

#[test]
fn cruby_perf_v64_track_a_suite() {
    let run = emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get '/ping', to: 'ping#index'\n  get '/sess/read', to: 'ping#read_session'\n  get '/sess/write', to: 'ping#write_session'\nend\n",
        )
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("app/models/host.rb", HOST_MODEL)
        .write("app/models/pipeline.rb", PIPELINE_MODEL)
        .write("app/models/worker.rb", WORKER_MODEL)
        .write("app/models/note.rb", NOTE_MODEL)
        .write("app/services/link_extractor.rb", LINK_EXTRACTOR)
        .write("app/controllers/ping_controller.rb", PING_CONTROLLER)
        .write(
            "test/models/perf_v64_test.rb",
            r##"require "test_helper"
require "tempfile"
require "stringio"

class PerfV64Test < ActiveSupport::TestCase
  test "A1: QC_CAPTURE_ROWS=256 and cross-request Db read cache with PRAGMA data_version invalidation" do
    assert_equal 256, Db::QC_CAPTURE_ROWS

    tf = Tempfile.new(["rh_v64_xreq", ".sqlite3"])
    db_path = tf.path
    tf.close
    orig_path = Db.database_path
    orig_env = ENV["ROUNDHOUSE_XREQ_QCACHE"]
    was_in_tx = Db.send(:current_dbh).transaction_active?
    begin
      ENV["ROUNDHOUSE_XREQ_QCACHE"] = "1"
      Db.close
      Db.configure(db_path, pool_size: 2)
      Schema.statements.each { |s| Db.exec(s) }
      Db.exec("INSERT INTO hosts (name) VALUES ('vm-1')")
      Db.exec("INSERT INTO hosts (name) VALUES ('vm-2')")

      # Request 1: cold miss populates conn.@rh_xreq_qcache
      events = []
      sub = ActiveSupport::Notifications.subscribe("sql.active_record") { |_n, _s, _f, _id, p| events << p }
      begin
        Db.with_connection do
          Db.query_cache_begin
          Db.read_snapshot_begin
          rows1 = Db._fetch_rows("SELECT id, name FROM hosts ORDER BY id")
          assert_equal [[1, "vm-1"], [2, "vm-2"]], rows1
          # Non-deterministic SQL must not be retained across requests
          Db._fetch_rows("SELECT datetime('now') AS t")
          Db.read_snapshot_end
          Db.query_cache_end
        end

        events.clear
        # Request 2: warm hit replays from @rh_xreq_qcache and opens the read snapshot
        # so any subsequent cache miss in the same request reads a consistent snapshot.
        Db.with_connection do
          conn = Db.send(:current_dbh)
          Db.query_cache_begin
          Db.read_snapshot_begin
          rows2 = Db._fetch_rows("SELECT id, name FROM hosts ORDER BY id")
          assert_equal [[1, "vm-1"], [2, "vm-2"]], rows2
          assert_equal :open, conn.instance_variable_get(:@rh_snapshot), "read snapshot must open before serving a retained cache hit"
          # External commit during an open snapshot must not leak into a later read in the same request
          ext_mid = SQLite3::Database.new(db_path)
          ext_mid.execute("INSERT INTO hosts (name) VALUES ('vm-mid')")
          ext_mid.close
          count_in_snap = Db._fetch_rows("SELECT COUNT(*) FROM hosts")
          assert_equal [[2]], count_in_snap, "later miss in same request must see pre-commit snapshot"
          # Non-deterministic SQL must miss on Request 2
          xreq = conn.instance_variable_get(:@rh_xreq_qcache)
          refute xreq.key?("SELECT datetime('now') AS t"), "non-deterministic SQL must be pruned from xreq qcache"
          Db.read_snapshot_end
          Db.query_cache_end
        end
        assert_equal 1, events.count { |p| p[:cached] == true }

        # Clean up the mid-request row so subsequent assertions see the expected count
        Db.exec("DELETE FROM hosts WHERE name = 'vm-mid'")
        # Re-populate xreq qcache before testing external invalidation
        Db.with_connection do
          Db.query_cache_begin
          Db._fetch_rows("SELECT id, name FROM hosts ORDER BY id")
          Db.query_cache_end
        end

        # External process / second connection writes -> PRAGMA data_version bumps -> Request 3 invalidates!
        ext = SQLite3::Database.new(db_path)
        ext.execute("INSERT INTO hosts (name) VALUES ('vm-3')")
        ext.close

        events.clear
        Db.with_connection do
          Db.query_cache_begin
          rows3 = Db._fetch_rows("SELECT id, name FROM hosts ORDER BY id")
          assert_equal ["vm-1", "vm-2", "vm-3"], rows3.map { |r| r[1] }
          Db.query_cache_end
        end
        assert_equal 0, events.count { |p| p[:cached] == true }, "external commit must invalidate xreq qcache via PRAGMA data_version"

        # In-process write invalidates xreq qcache too
        Db.exec("INSERT INTO hosts (name) VALUES ('vm-4')")
        events.clear
        Db.with_connection do
          Db.query_cache_begin
          rows4 = Db._fetch_rows("SELECT id, name FROM hosts ORDER BY id")
          assert_equal 4, rows4.length
          Db.query_cache_end
        end
        assert_equal 0, events.count { |p| p[:cached] == true }

        # Queries exceeding QC_CAPTURE_ROWS (256) are not retained
        300.times { |i| Db.exec("INSERT INTO pipelines (title) VALUES ('p#{i}')") }
        Db.with_connection do
          Db.query_cache_begin
          big = Db._fetch_rows("SELECT id FROM pipelines ORDER BY id")
          assert_equal 300, big.length
          Db.query_cache_end
          conn = Db.send(:current_dbh)
          refute conn.instance_variable_get(:@rh_xreq_qcache).key?("SELECT id FROM pipelines ORDER BY id")
        end

        # ROUNDHOUSE_XREQ_QCACHE=0 disables cross-request retention
        ENV["ROUNDHOUSE_XREQ_QCACHE"] = "0"
        events.clear
        Db.with_connection do
          Db.query_cache_begin
          Db._fetch_rows("SELECT id, name FROM hosts ORDER BY id")
          Db.query_cache_end
        end
        assert_equal 0, events.count { |p| p[:cached] == true }

        # v65: 0-query request must NOT materialize qcache or call PRAGMA data_version,
        # and write-before-read with :lazy must not raise NoMethodError.
        ENV["ROUNDHOUSE_XREQ_QCACHE"] = "1"
        Db.with_connection do
          conn = Db.send(:current_dbh)
          dv_calls = 0
          orig_fv = conn.method(:fixed_statement_first_value)
          conn.define_singleton_method(:fixed_statement_first_value) do |sql|
            dv_calls += 1 if sql == "PRAGMA data_version"
            orig_fv.call(sql)
          end
          begin
            Db.query_cache_begin
            assert_equal true, Db.query_cache_enabled?
            assert_equal :lazy, Fiber[:rh_qcache][0]
            Db.query_cache_end
            assert_equal 0, dv_calls, "0-query request must execute 0 PRAGMA data_version calls"

            # Implicit-now and volatile-modifier SQLite date functions must not be xreq-cacheable,
            # while deterministic column date/strftime expressions remain xreq-cacheable.
            refute Db.xreq_cacheable_sql?("SELECT id FROM hosts WHERE name = date()")
            refute Db.xreq_cacheable_sql?("SELECT id FROM hosts WHERE name = date(/*comment*/)")
            refute Db.xreq_cacheable_sql?("SELECT datetime /*clock*/ ()")
            refute Db.xreq_cacheable_sql?("SELECT \"datetime\"('now')")
            refute Db.xreq_cacheable_sql?("SELECT datetime('n' || 'ow')")
            refute Db.xreq_cacheable_sql?("SELECT strftime('%s')")
            refute Db.xreq_cacheable_sql?("SELECT strftime(fmt, created_at) FROM hosts")
            refute Db.xreq_cacheable_sql?("SELECT datetime('now')")
            refute Db.xreq_cacheable_sql?("SELECT date(created_at, 'localtime') FROM hosts")
            refute Db.xreq_cacheable_sql?("SELECT strftime('%H', 'now') FROM hosts")
            assert Db.xreq_cacheable_sql?("SELECT date(created_at, '-10800 seconds') FROM hosts")
            assert Db.xreq_cacheable_sql?("SELECT CAST(strftime('%H', created_at, '-10800 seconds') AS INTEGER) FROM hosts")

            # Main.dispatch_core nesting order (`read_snapshot_begin` outside `query_cache_begin`,
            # so `query_cache_end` runs while the read-only snapshot transaction is still `:open`)
            # must retain `xreq` entries across requests rather than wiping them.
            Db.clear_xreq_qcache!
            Db.read_snapshot_begin
            Db.query_cache_begin
            Db._fetch_rows("SELECT id, name FROM hosts ORDER BY id")
            Db.query_cache_end
            Db.read_snapshot_end
            xreq_after = conn.instance_variable_get(:@rh_xreq_qcache)
            assert xreq_after && xreq_after.key?("SELECT id, name FROM hosts ORDER BY id"),
              "query_cache_end inside an open read-only snapshot must retain xreq cache entries"

            # Write before any read while :lazy must safely invalidate without raising
            Db.query_cache_begin
            Db.exec("INSERT INTO hosts (name) VALUES ('vm-lazy')")
            Db.query_cache_end

            # 1st query materializes xreq qcache with only 1 PRAGMA data_version (empty xreq skips 2nd in begin_snapshot)
            Db.clear_xreq_qcache!
            dv_calls = 0
            Db.query_cache_begin
            Db.read_snapshot_begin
            Db._fetch_rows("SELECT id, name FROM hosts ORDER BY id")
            Db.read_snapshot_end
            Db.query_cache_end
            assert_equal 1, dv_calls, "empty xreq snapshot must run PRAGMA data_version only once"
          ensure
            conn.singleton_class.remove_method(:fixed_statement_first_value)
          end
        end

        # v65: XREQ_QC_MAX_TAIL_SQL_BYTES raised to 16_384 for wide IN (...) preloads
        assert_equal 16_384, Db::XREQ_QC_MAX_TAIL_SQL_BYTES
        wide_in = "SELECT id FROM hosts WHERE id IN (" + (1..600).to_a.join(",") + ")"
        assert_operator wide_in.bytesize, :>, 2_048
        assert Db.xreq_cacheable_sql?(wide_in), "wide IN (...) preload up to 16 KiB must be xreq-cacheable"
      ensure
        ActiveSupport::Notifications.unsubscribe(sub)
      end
    ensure
      Db.read_snapshot_end rescue nil
      Db.query_cache_end rescue nil
      ENV["ROUNDHOUSE_XREQ_QCACHE"] = orig_env
      Db.close
      Db.configure(orig_path || ":memory:")
      Schema.statements.each { |s| Db.exec(s) rescue nil }
      Db.exec("BEGIN") if was_in_tx
      File.delete(db_path) if File.exist?(db_path)
      File.delete("#{db_path}-wal") if File.exist?("#{db_path}-wal")
      File.delete("#{db_path}-shm") if File.exist?("#{db_path}-shm")
    end
  end

  test "A2: sibling batch preloading collapses N+1 has_many -> belongs_to -> has_one and caches nil has_one safely" do
    assert_equal 512, ActiveRecord::Base::RH_BATCH_PEERS_MAX
    h1 = Host.create!(name: "h1")
    h2 = Host.create!(name: "h2")
    h3 = Host.create!(name: "h3")
    p1 = Pipeline.create!(title: "p1")
    p2 = Pipeline.create!(title: "p2")
    p3 = Pipeline.create!(title: "p3") # intentionally has NO active replica=1 worker
    Worker.create!(host: h1, pipeline: p1, replica: 1, active: true)
    Worker.create!(host: h2, pipeline: p2, replica: 1, active: true)
    Worker.create!(host: h3, pipeline: p3, replica: 2, active: true)

    hosts = Host.order(:id).to_a
    assert_equal 3, hosts.length
    peers = hosts[0]._rh_batch_peers
    assert_not_nil peers
    assert peers.equal?(hosts[1]._rh_batch_peers)
    assert_equal hosts, peers
    # Peer links stay out of record ivars so Marshal.dump does not serialize peers
    assert_nil hosts[0].instance_variable_get(:@__rh_batch_peers)
    dumped = Marshal.dump(hosts[0])
    assert_operator dumped.bytesize, :<, 512
    # Partially selected owners with loaded primary key remain batch-eligible
    partial_hosts = Host.select(:id).order(:id).to_a
    partial_sqls = ActiveRecord::Base.cache do
      Db.capture_sql do
        partial_hosts.each do |h|
          ws = h.workers
          assert_equal 1, ws.length
        end
      end
    end
    assert_equal 1, partial_sqls.length, "Host.select(:id) must still batch has_many :workers in 1 query"

    # First host's containers triggers 1 batched load inside a request/cache;
    # sibling hosts stay unloaded until accessed!
    sqls = ActiveRecord::Base.cache do
      Db.capture_sql do
        c0 = hosts[0].workers
        assert_equal 1, c0.length
        refute hosts[1].association(:workers).loaded?, "untouched peer must not flip association.loaded?"
        c1 = hosts[1].workers
        c2 = hosts[2].workers
        assert_equal 1, c1.length
        assert_equal 1, c2.length
        # Now walk belongs_to :pipeline on all workers -> 1 batched query across all workers!
        titles = [c0[0].pipeline.title, c1[0].pipeline.title, c2[0].pipeline.title]
        assert_equal %w[p1 p2 p3], titles
        # Now walk scoped has_one :primary_worker on all pipelines (including p3 = nil) -> 1 batched query!
        primaries = [c0[0].pipeline.primary_worker, c1[0].pipeline.primary_worker, c2[0].pipeline.primary_worker]
        assert_not_nil primaries[0]
        assert_not_nil primaries[1]
        assert_nil primaries[2]
        # Re-reading nil primary_worker hits nil cache (0 SQL)
        assert_nil c2[0].pipeline.primary_worker
      end
    end
    assert_equal 3, sqls.length, "expected exactly 3 batched queries (workers, pipelines, primary_workers), got #{sqls.inspect}"

    # Write invalidates both has_one nil cache AND peer batch cache!
    solo_p = Pipeline.find(p3.id)
    solo_sqls = Db.capture_sql do
      assert_nil solo_p.primary_worker
      assert_nil solo_p.primary_worker
    end
    assert_equal 1, solo_sqls.length, "second nil has_one read without writes must hit nil wgen cache"

    w_new = Worker.create!(host_id: h3.id, pipeline_id: solo_p.id, replica: 1, active: true)
    assert_equal w_new.id, solo_p.primary_worker&.id, "direct child INSERT must invalidate nil has_one cache"

    # Shared-parent belongs_to peer batching must isolate unsaved mutations across siblings
    # while still collapsing the query to 1 SQL read.
    shared_p = Pipeline.create!(title: "shared")
    Worker.create!(host: h1, pipeline: shared_p, replica: 10, active: true)
    Worker.create!(host: h2, pipeline: shared_p, replica: 11, active: true)
    shared_sqls = ActiveRecord::Base.cache do
      ws = Worker.where(pipeline_id: shared_p.id).order(:id).to_a
      assert_equal 2, ws.length
      Db.capture_sql do
        assert_equal({}, ws[0].pipeline.changes, "detached copy must preserve clean dirty baseline")
        ws[0].pipeline.title = "mut"
        assert_equal "shared", ws[1].pipeline.title, "unsaved mutation on ws[0].pipeline must not leak to ws[1].pipeline"
        assert_equal({}, ws[1].pipeline.changes, "ws[1].pipeline must remain clean")
        assert_equal "mut", ws[0].pipeline.title
        refute ws[0].pipeline.equal?(ws[1].pipeline)
      end
    end
    assert_equal 1, shared_sqls.length, "shared-parent belongs_to peer batch must still run only 1 SQL query"

    # Detached copy must preserve materialized dirty baseline, Hash defaults, and cyclic ivars without StackError.
    cyclic_p = Pipeline.find(shared_p.id)
    cyclic_p.send(:_dirty_baseline)
    assert_instance_of Hash, cyclic_p.instance_variable_get(:@__last_saved_attributes)
    cyclic_p.instance_variable_set(:@__rh_self_cycle, { record: cyclic_p, list: [cyclic_p], counts: Hash.new(0) })
    detached_p = cyclic_p._rh_peer_detached_copy
    assert_equal({}, detached_p.changes)
    assert_equal cyclic_p.instance_variable_get(:@__last_saved_attributes), detached_p.instance_variable_get(:@__last_saved_attributes)
    refute cyclic_p.instance_variable_get(:@__last_saved_attributes).equal?(detached_p.instance_variable_get(:@__last_saved_attributes))
    assert_equal 0, detached_p.instance_variable_get(:@__rh_self_cycle)[:counts][:missing]
    assert detached_p.instance_variable_get(:@__rh_self_cycle)[:record].equal?(detached_p)
    assert detached_p.instance_variable_get(:@__rh_self_cycle)[:list][0].equal?(detached_p)
    refute detached_p.equal?(cyclic_p)

    # Destroying a peer-batched owner with dependent: :destroy must not retain pre-destroy rows.
    dp1 = Pipeline.create!(title: "dp1")
    dp2 = Pipeline.create!(title: "dp2")
    Worker.create!(host: h1, pipeline: dp1, replica: 20, active: true)
    Worker.create!(host: h2, pipeline: dp1, replica: 21, active: true)
    Worker.create!(host: h1, pipeline: dp2, replica: 22, active: true)
    Worker.create!(host: h2, pipeline: dp2, replica: 23, active: true)
    ActiveRecord::Base.cache do
      ps = Pipeline.where(id: [dp1.id, dp2.id]).order(:id).to_a
      assert_equal 2, ps[0].workers.to_a.size
      ps[1].destroy
      assert_equal 0, ps[1].workers.to_a.size, "destroyed peer must not keep rows the peer batch loaded for it"
      ps[0].destroy
      assert_equal 0, ps[0].workers.to_a.size, "destroyed owner must not keep pre-destroy dependent rows"
    end
  end

  test "A3: single-alias ivars, MemoryStore FAST_PATH_MAX_NODES, UTC alias tz counter, clock, PreloaderBatch" do
    assert_equal true, ActiveRecord::Base::RH_SINGLE_ALIAS_IVARS
    assert_equal 2_000_000, Rails::MemoryStore::FAST_PATH_MAX_NODES

    p1 = Pipeline.create!(title: "Alpha")
    n1 = Note.create!(pipeline: p1, body: "# Heading\nSecond line", tags: "a, b")
    n2 = Note.create!(pipeline: p1, body: "Plain\nLine 2", tags: "c")

    # Single SQL alias -> stored in @__rh_alias0_key / @__rh_alias0_val, @__selected_aliases remains nil
    light = Note.select(:id, :pipeline_id, Arel.sql("substr(body, 1, 20) AS title_head")).order(:id).to_a
    assert_equal 2, light.length
    assert_equal "title_head", light[0].instance_variable_get(:@__rh_alias0_key)
    assert_equal "# Heading\nSecond lin", light[0].instance_variable_get(:@__rh_alias0_val)
    assert_nil light[0].instance_variable_get(:@__selected_aliases)
    assert_equal "# Heading\nSecond lin", light[0][:title_head]
    assert_equal "# Heading\nSecond lin", light[0]["title_head"]
    assert_equal "# Heading\nSecond lin", light[0].public_send(:title_head)
    assert light[0].has_attribute?(:title_head)
    assert light[0].respond_to?(:title_head)
    light[0].reload
    assert_nil light[0].instance_variable_get(:@__rh_alias0_key)

    # Two SQL aliases -> uses @__selected_aliases Hash
    two = Note.select(:id, Arel.sql("1 AS a1"), Arel.sql("2 AS a2")).order(:id).to_a
    assert_equal 1, two[0][:a1]
    assert_equal 2, two[0][:a2]
    assert_instance_of Hash, two[0].instance_variable_get(:@__selected_aliases)

    # UTC alias tz counter stays 0 after non-UTC in_time_zone
    before_cnt = ActiveSupport.instance_variable_get(:@__rh_utc_alias_tz_count)
    sp_time = n1.created_at.in_time_zone("America/Sao_Paulo")
    assert_equal "America/Sao_Paulo", sp_time.time_zone.name
    assert_equal before_cnt, ActiveSupport.instance_variable_get(:@__rh_utc_alias_tz_count)
    utc_time = ActiveSupport.present_db(Time.utc(2026, 6, 15, 12, 0, 0))
    assert utc_time.utc?

    # ActiveSupport.clock fast path with TRAVEL_OFFSET == 0 and travel_to
    t_now = ActiveSupport.clock
    assert_instance_of Time, t_now
    ActiveSupport.travel(3600)
    assert_operator (ActiveSupport.clock - t_now), :>=, 3590
    ActiveSupport.travel(0)

    # PreloaderBatch with unique_roots: true and duplicate roots
    preloaded = Note.includes(pipeline: :workers).order(:id).to_a
    assert_equal 2, preloaded.length
    assert preloaded[0].association(:pipeline).loaded?
    dup_list = [n1, n1]
    ActiveRecord::PreloaderBatch.run(Note, dup_list, [:pipeline])
    assert n1.association(:pipeline).loaded?
  end

  test "A4: loop fusions (first_line_of, tag_list_of), regex prefilter, and Fiber[:__rh_pure_memo]" do
    assert_equal "Heading", Note.first_line_of("\n  \n  ###  Heading  \nSecond line\nThird")
    assert_equal "Plain title", Note.first_line_of("  Plain title  \nRest")
    assert_equal "(empty)", Note.first_line_of("   \n\t\n  ")
    assert_equal "Olá mundo", Note.first_line_of("\n  Olá mundo \n")
    assert_equal true, Note.head_decides?("\nHello\nWorld")
    assert_equal false, Note.head_decides?("Hello without newline")

    assert_equal ["backend", "rails", "bug"], Note.tag_list_of(" Backend , Rails, , backend , bug ")
    assert_equal [], Note.tag_list_of("")
    assert_equal [], Note.tag_list_of(" , , ")

    # Constant-Regexp prefilter + pure-method per-request memoization
    body_no_pr = "Just a regular markdown card\nPR: nothing here\nMore lines..."
    body_with_pr = "Intro\nPR ready: https://example.com/Acme/Core/pull/42\nDone"
    assert_equal [], LinkExtractor.declared(body_no_pr)
    links = LinkExtractor.declared(body_with_pr)
    assert_equal 1, links.length
    assert_equal 42, links[0].num

    # v66: frozen [Regexp, String|Proc] rule-table .reduce fusion
    assert_nil LinkExtractor.rewrite_path("/up")
    assert_equal "/new/x/sub2", LinkExtractor.rewrite_path("/old/x/sub")
    assert_equal "/alpha/item/ONE", LinkExtractor.rewrite_path("/alpha/item/one")
    assert_equal "/beta/item/TWO", LinkExtractor.rewrite_path("/beta/item/two")
    alt_rules = [
      [/\A(\/foo|\/bar)/, "X"].freeze,
      [/\A(\/baz)?qux/, "Y"].freeze,
      [/\A\/a{,2}b/, "Z"].freeze,
    ].freeze
    assert_equal "X", ActiveSupport._rh_sub_rules_reduce("/bar", alt_rules)
    assert_equal "Y", ActiveSupport._rh_sub_rules_reduce("qux", alt_rules)
    assert_equal "Z", ActiveSupport._rh_sub_rules_reduce("/b", alt_rules)

    prev_pm = Fiber[:__rh_pure_memo]
    Fiber[:__rh_pure_memo] = true
    begin
      # Empty multi-arg / large scan result must NOT materialize the Hash
      assert_equal [], LinkExtractor.extract("no links here " * 20, "still none " * 20)
      assert_equal true, Fiber[:__rh_pure_memo], "empty multi-arg scan must leave lazy sentinel untouched"

      mutable = +"PR: https://example.com/Acme/Core/pull/7"
      r1 = LinkExtractor.declared(mutable)
      r2 = LinkExtractor.declared(mutable)
      assert_instance_of Hash, Fiber[:__rh_pure_memo]
      assert_equal [7], r1.map(&:num)
      assert_equal [7], r2.map(&:num)
      refute r1.equal?(r2), "memo hit must return a fresh Array dup"
      # Mutating caller String must not hit stale memo key
      mutable << "\nPR: https://example.com/Acme/Core/pull/8"
      r3 = LinkExtractor.declared(mutable)
      assert_equal [7, 8], r3.map(&:num)
    ensure
      Fiber[:__rh_pure_memo] = prev_pm
    end
  end

  test "A5: zero-Time DB timestamp ISO8601 and JSON formatting" do
    p1 = Pipeline.create!(title: "TS")
    ts_raw = "2026-05-08 10:28:49.595725"
    n = Note.create!(pipeline: p1, body: "hi", created_at: ts_raw, updated_at: ts_raw)
    reloaded = Note.find(n.id)

    assert_equal "2026-05-08T10:28:49Z", reloaded.created_iso
    assert_equal "2026-05-08T10:28:49.595Z", reloaded.created_utc_ms
    assert_equal "2026-05-08T10:28:49.595Z", ActiveSupport._raw_db_time_to_json(ts_raw)
    assert_nil reloaded.archived_iso
    assert_nil reloaded.archived_utc_iso
    assert_raises(NoMethodError) { reloaded.bad_archived_iso }

    # Non-UTC zone honors offset for non-utc iso8601, stays Z for .utc.iso8601
    ActiveSupport.use_zone("America/Sao_Paulo") do
      assert_equal "2026-05-08T07:28:49-03:00", reloaded.created_iso
      assert_equal "2026-05-08T10:28:49.595Z", reloaded.created_utc_ms
      assert_equal "2026-05-08T07:28:49.595-03:00", ActiveSupport._raw_db_time_to_json(ts_raw)
    end
  end

  test "A7: lazy session restore skips decrypt/payload on cookie-less and read-only requests" do
    p1 = Pipeline.create!(title: "HTTP")
    Note.create!(pipeline: p1, body: "hello")

    # Cookie-less GET /ping: neither decrypted_json nor CookieStore.payload should run
    decrypt_calls = 0
    payload_calls = 0
    orig_dec = ActionController::MessageEncryptor.method(:decrypted_json)
    orig_pay = ActionDispatch::CookieStore.method(:payload)
    ActionController::MessageEncryptor.define_singleton_method(:decrypted_json) do |*a|
      decrypt_calls += 1
      orig_dec.call(*a)
    end
    ActionDispatch::CookieStore.define_singleton_method(:payload) do |*a|
      payload_calls += 1
      orig_pay.call(*a)
    end
    begin
      status, headers, body = Rails.application.call({
        "REQUEST_METHOD" => "GET",
        "PATH_INFO" => "/ping",
        "QUERY_STRING" => "",
        "rack.input" => StringIO.new("")
      })
      assert_equal 200, status
      assert_nil headers["set-cookie"]
      assert_equal 0, decrypt_calls, "cookie-less request must not decrypt session"
      assert_equal 0, payload_calls, "untouched session must not run CookieStore.payload"
      assert_nil Fiber[:__rh_pure_memo], "dispatch_core must clear Fiber[:__rh_pure_memo]"

      # Write session -> emits Set-Cookie
      status_w, headers_w, _body_w = Rails.application.call({
        "REQUEST_METHOD" => "GET",
        "PATH_INFO" => "/sess/write",
        "QUERY_STRING" => "u=victor",
        "rack.input" => StringIO.new("")
      })
      assert_equal 200, status_w
      set_cookie = Array(headers_w["set-cookie"]).first.to_s
      refute_empty set_cookie
      cookie_pair = set_cookie.split(";").first

      # Read session -> decrypts ONCE, does NOT re-encode payload or emit Set-Cookie!
      decrypt_calls = 0
      payload_calls = 0
      status_r, headers_r, body_r = Rails.application.call({
        "REQUEST_METHOD" => "GET",
        "PATH_INFO" => "/sess/read",
        "QUERY_STRING" => "",
        "HTTP_COOKIE" => cookie_pair,
        "rack.input" => StringIO.new("")
      })
      assert_equal 200, status_r
      assert_includes body_r.join, '"victor"'
      assert_equal 1, decrypt_calls
      assert_equal 0, payload_calls, "read-only session must skip CookieStore.payload on commit"
      assert_nil headers_r["set-cookie"]

      # Lazy session carrying Hash/Array values (e.g. flash or cart) must not
      # recurse in _rh_note_mutation -> CookieStore.payload -> to_hash, and
      # in-place Array mutation must still persist.
      seed_sess = ActionDispatch::Session.new("flash" => { "flashes" => { "notice" => "hi" } }, "cart" => ["a"])
      raw_val = ActionDispatch::CookieStore.cookie_value(seed_sess, Rails.application.session_cookie_key)
      lazy_sess = ActionDispatch::Session._rh_lazy(raw_val, Rails.application.session_cookie_key)
      assert_equal({ "flashes" => { "notice" => "hi" } }, lazy_sess["flash"])
      assert_equal true, lazy_sess._rh_mutated?
      lazy_sess["cart"] << "b"
      refute_equal lazy_sess._rh_initial_payload, ActionDispatch::CookieStore.payload(lazy_sess)
    ensure
      ActionController::MessageEncryptor.define_singleton_method(:decrypted_json, orig_dec)
      ActionDispatch::CookieStore.define_singleton_method(:payload, orig_pay)
    end
  end
end
"##,
        )
        .run_test("test/models/perf_v64_test.rb");

    run.assert_passes();
    // Verify compiler peepholes actually fired in emitted Ruby!
    let note_rb = std::fs::read_to_string(run.emitted.join("app/models/note.rb"))
        .expect("read emitted note.rb");
    assert!(
        note_rb.contains("_rh_first_present_line"),
        "expected Note.first_line_of to fuse via _rh_first_present_line"
    );
    assert!(
        note_rb.contains("_rh_split_normalized_uniq"),
        "expected Note.tag_list_of to fuse via _rh_split_normalized_uniq"
    );
    assert!(
        note_rb.contains("_rh_iso8601_created_at"),
        "expected Note to synthesize and call _rh_iso8601_created_at"
    );
    assert!(
        note_rb.contains("@__rh_alias0_key"),
        "expected Note#[] to check @__rh_alias0_key"
    );
    let link_rb = std::fs::read_to_string(run.emitted.join("app/models/link_extractor.rb"))
        .expect("read emitted link_extractor.rb");
    assert!(
        link_rb.contains("_rh_scan_prefiltered"),
        "expected LinkExtractor.declared to emit _rh_scan_prefiltered"
    );
    assert!(
        link_rb.contains("__rh_pure_memo"),
        "expected LinkExtractor to auto-memoize pure scan class methods in Fiber[:__rh_pure_memo]"
    );
    assert!(
        link_rb.contains("_rh_sub_rules_reduce"),
        "expected LinkExtractor.rewrite_path to fuse via _rh_sub_rules_reduce"
    );
    let worker_rb = std::fs::read_to_string(run.emitted.join("app/models/worker.rb"))
        .expect("read emitted worker.rb");
    assert!(
        worker_rb.contains("_rh_peer_batch_lookup"),
        "expected Worker#pipeline to wire _rh_peer_batch_lookup"
    );
}
