# frozen_string_literal: true
# Primitive Db surface — the layer that per-model adapter code sits on
# top of. The contract is database-agnostic; this file is the SQLite-via-
# the-cruby-`sqlite3`-gem implementation. Other backends (sqlite via
# spinel FFI, postgres via libpq, etc.) implement the same `module Db`
# in sibling files; a future dispatcher picks one at require time. See
# project_level_3_adapter_emit.md.
#
# API (the contract every Db shim must satisfy):
#
#   Db.configure(path)         — open a database (":memory:" for tests)
#   Db.close                   — close the database
#   Db.exec(sql)               — run DDL / INSERT / UPDATE / DELETE
#   Db.prepare(sql)            — prepare a SELECT, returns stmt handle
#   Db.step?(stmt)             — advance, returns true if a row arrived
#   Db.column_int(stmt, i)     — read int column at zero-based index
#   Db.column_text(stmt, i)    — read text column at zero-based index
#   Db.column_count(stmt)      — number of columns in the prepared row
#   Db.column_name(stmt, i)    — name of column at zero-based index
#   Db.finalize(stmt)          — release the prepared stmt
#   Db.bind_int/bind_text/bind_bool(stmt, i, v) — bind `?` param i (1-based)
#   Db.last_insert_rowid       — id of the last INSERTed row
#   Db.changes                 — affected-row count of the last statement
#
# Stmt handles are opaque — under spinel FFI they're real `:ptr` values;
# under this CRuby shim each is a per-call Hash carrying the statement and
# its most recently stepped row (so column_int / column_text can pick
# fields by index, mirroring the FFI column accessors). Callers only ever
# hand it back to `Db.*`. It used to be an Integer indexing a process-wide
# table with a shared counter, which only CRuby's GVL made safe: Puma's
# worker threads run in parallel under JRuby and TruffleRuby, two of them
# drew the same id, and one request read the other's (finalized, nil)
# row. Like db_jruby.rb, there is now no shared mutable handle state.
#
# Per-database SQL dialect differences (placeholder syntax, RETURNING vs
# last_insert_rowid, etc.) live inside each shim or in a separate dialect
# helper consulted by the lowerer at SQL-composition time.
#
# The Db primitive surface backs the lowerer-emitted Level-3 per-model
# `_adapter_*` methods. This file is the CRuby (gem-backed) variant;
# `db.rb` in the same directory is the FFI variant the Spinel-AOT
# target compiles against.

require "sqlite3"
require "json"
require "fileutils"
require "timeout"

module Db
  @pool    = nil
  @slots = nil
  @default_shard = :default
  @route_pools = {}
  @replica_pools = {}.compare_by_identity
  @routed = false
  # WHAT PROCESS THIS POOL BELONGS TO, and what it would take to build
  # another one. Both exist for `fork`: see `adopt_after_fork`.
  @owner_pid = nil
  @path      = nil
  @pool_size = 0
  @mutex   = nil
  @cv      = nil
  # THE WRITE PERMIT: one writer at a time per process, handed out here
  # instead of by SQLite's busy handler. See `acquire_permit`.
  @permit_lock  = Mutex.new
  @permit_cv    = ConditionVariable.new
  @permit_owner = nil
  WRITE_PERMIT_TIMEOUT = 5.0
  @write_permit_timeout = WRITE_PERMIT_TIMEOUT
  # Told how long a writer waited, when it had to: `call(stage, since)`
  # with stage "db_permit" (behind this process's writers) or "db_flock"
  # (behind another process's). For profiling; nil costs one check.
  @wait_observer = nil
  # The permit's cross-process half: a flock beside the database, taken
  # by the permit's holder. See `acquire_writer_lock`.
  @writer_lock_file = nil
  @writer_lock_pid  = nil
  @writer_lock_held = false
  # Background WAL checkpointing: asked for by the server boot
  # (`checkpoint_in_background!`), started per process on the first
  # lease. See `start_checkpointer`.
  @checkpoint_wanted = false
  @checkpointer_pid  = nil
  # True when a process of the server's own runs the checkpoints
  # (`checkpoint_in_own_process!`): serving processes then start no
  # checkpoint thread at all.
  @checkpoint_external = false
  # The process-shared flock File while this process holds it. Retained
  # so `adopt_after_fork` can close the child's inherited copy without
  # LOCK_UN (parent keeps the lock). Cleared on release.
  @checkpoint_lock_file = nil
  # Failed resources stay reachable, but never re-enter the free list.
  @quarantined = []
  @missing_connections = 0
  # Per-connection prepared-statement cache bound (roundhouse#12). The
  # cache is LRU (hits re-insert; at cap the oldest entry is closed and
  # evicted), so a working set larger than the cap degrades gracefully
  # instead of pinning the first N statements forever and re-parsing
  # everything else — profiling the lobsters bench showed the old
  # first-come-stays policy spending 13% of wall time in
  # sqlite3_prepare/close because inlined id literals key per-id. The
  # cap covers the lobsters sequence's per-iteration distinct-SQL
  # working set with room; a prepared stmt is ~KBs, so worst case is a
  # few MB per connection.
  _rh_stmt_cap_env = ENV["ROUNDHOUSE_STMT_CACHE_CAP"].to_i
  STMT_CACHE_CAP = _rh_stmt_cap_env > 0 ? _rh_stmt_cap_env : 1024
  # Skip caching SQL strings with very large post-FROM tails (e.g., wide transient
  # `IN (...)` lists) or non-SELECT statements past this byte threshold so one-off
  # multi-kilobyte statements do not bloat per-connection C memory. Wide-table
  # `SELECT` projections remain cacheable up to `STMT_CACHE_MAX_TOTAL_SQL_BYTES`
  # while the post-`FROM` tail stays within `STMT_CACHE_MAX_SQL_BYTES`, and total
  # retained SQLite C statement memory (`stmt.memused`) per connection is bounded
  # by `STMT_CACHE_MAX_TOTAL_BYTES` via LRU eviction.
  _rh_stmt_sql_env = ENV["ROUNDHOUSE_STMT_CACHE_MAX_SQL_BYTES"].to_i
  STMT_CACHE_MAX_SQL_BYTES = _rh_stmt_sql_env > 0 ? _rh_stmt_sql_env : 12_288
  STMT_CACHE_MAX_TOTAL_SQL_BYTES = STMT_CACHE_MAX_SQL_BYTES > 32_768 ? STMT_CACHE_MAX_SQL_BYTES : 32_768
  _rh_stmt_max_env = ENV["ROUNDHOUSE_STMT_CACHE_MAX_BYTES"].to_i
  STMT_CACHE_MAX_TOTAL_BYTES = _rh_stmt_max_env > 0 ? _rh_stmt_max_env : (32 * 1024 * 1024)
  STMT_CACHE_SELECT_RE = /\A\s*SELECT\b/i.freeze

  class StmtHandle
    attr_accessor :stmt, :row, :cached, :capture, :open, :sql, :sql_spent,
                  :replay, :pos, :stepped, :stale, :live, :promoted,
                  :read_ahead, :done, :closed, :step_t0, :sec_connection,
                  :exec_dbh, :write_meta_recorded

    def initialize(stmt, cached, open, sql, replay = nil, pos = 0)
      @stmt = stmt
      @row = nil
      @cached = cached
      @capture = nil
      @open = open
      @sql = sql
      @sql_spent = nil
      @replay = replay
      @pos = pos
      @stepped = false
      @stale = false
      @live = nil
      @promoted = false
      @read_ahead = false
      @done = false
      @closed = false
      @step_t0 = nil
    end

    def [](key)
      case key
      when :stmt then @stmt
      when :row then @row
      when :cached then @cached
      when :capture then @capture
      when :open then @open
      when :sql then @sql
      when :sql_spent then @sql_spent
      when :replay then @replay
      when :pos then @pos
      when :stepped then @stepped
      when :stale then @stale
      when :live then @live
      when :promoted then @promoted
      when :read_ahead then @read_ahead
      when :done then @done
      when :closed then @closed
      else nil
      end
    end
  end

  def self.stmt_cacheable_sql?(sql)
    sz = sql.bytesize
    return true if sz <= STMT_CACHE_MAX_SQL_BYTES
    return false if sz > STMT_CACHE_MAX_TOTAL_SQL_BYTES
    return false unless sql.start_with?("SELECT ") || STMT_CACHE_SELECT_RE.match?(sql.b)
    from_idx = sql.byteindex(" FROM ")
    return false if from_idx.nil?
    (sz - from_idx) <= STMT_CACHE_MAX_SQL_BYTES
  end

  def self.row_approx_bytes(row)
    n = row.length
    bytes = 64 + n * 8
    i = 0
    while i < n
      v = row[i]
      bytes += 40 + v.bytesize if v.instance_of?(::String)
      i += 1
    end
    bytes
  end

  def self.dup_row_strings(row)
    out = row.dup
    i = 0
    n = out.length
    while i < n
      v = out[i]
      out[i] = v.dup if v.instance_of?(::String) && !v.frozen?
      i += 1
    end
    out
  end
  # Query-log capture (issue #27). `nil` ⇒ not capturing; an Array ⇒
  # accumulate the SQL each prepare/exec issues. The funnel hook
  # `record_query` is near-free (one nil check) when not capturing, so
  # this stays out of the way on the production path.
  @query_log = nil
  @secondary_pools = []
  @secondary_table_pools = {}
  @secondary_table_map = {}
  @primary_table_names = {}
  @secondary_mutex = Mutex.new
  SECONDARY_TABLE_RE = /(?:FROM|INTO|UPDATE|TABLE|JOIN|ON)\s+(?:"([^"]+)"|`([^`]+)`|([a-zA-Z_][a-zA-Z0-9_]*))/i

  def self.has_secondary_pools?
    !@secondary_pools.empty?
  end

  def self.with_primary_db
    return yield if @secondary_pools.empty?
    prev = Fiber[:rh_active_db_pool]
    self.active_db_pool = :primary
    begin
      yield
    ensure
      Fiber[:rh_active_db_pool] = prev
    end
  end

  def self._recompute_secondary_table_route(key)
    pools = @secondary_table_pools[key]
    if pools.nil? || pools.empty?
      @secondary_table_map.delete(key)
    elsif pools.length > 1 || @primary_table_names[key]
      @secondary_table_map[key] = :ambiguous
    else
      @secondary_table_map[key] = pools[0]
    end
  end

  def self.register_primary_table(table)
    key = table.to_s.downcase
    return nil if key.empty?
    @secondary_mutex.synchronize do
      @primary_table_names[key] = true
      _recompute_secondary_table_route(key) if @secondary_table_pools.key?(key)
    end
    nil
  end

  def self.register_secondary_pool(pool, tables = [])
    @secondary_mutex.synchronize do
      @secondary_pools << pool unless @secondary_pools.include?(pool)
      tables.each do |t|
        key = t.to_s.downcase
        next if key.empty?
        list = (@secondary_table_pools[key] ||= [])
        list << pool unless list.include?(pool)
        _recompute_secondary_table_route(key)
      end
    end
    ActiveRecord._install_secondary_pool_wrappers! if defined?(ActiveRecord) && ActiveRecord.respond_to?(:_install_secondary_pool_wrappers!)
    nil
  end

  def self.register_secondary_table(table, pool)
    key = table.to_s.downcase
    return nil if key.empty?
    @secondary_mutex.synchronize do
      list = (@secondary_table_pools[key] ||= [])
      list << pool unless list.include?(pool)
      _recompute_secondary_table_route(key)
    end
    nil
  end

  def self.unregister_secondary_pool(pool)
    @secondary_mutex.synchronize do
      @secondary_pools.delete(pool)
      @secondary_table_pools.each do |key, list|
        list.delete_if { |p| p.equal?(pool) }
        _recompute_secondary_table_route(key)
      end
      @secondary_table_pools.delete_if { |_k, list| list.empty? }
    end
    nil
  end

  def self._active_secondary_pool(sql = nil)
    return nil if @secondary_pools.empty?
    explicit = active_db_pool
    return nil if explicit == :primary
    return explicit if explicit && (!explicit.respond_to?(:closed?) || !explicit.closed?)
    if sql.is_a?(String) && !@secondary_table_map.empty?
      # Not over a value's text: a body that says "from events" names no table.
      sql.gsub(/'(?:[^']|'')*'/, "''").scan(SECONDARY_TABLE_RE) do |dq, bt, bare|
        name = (dq || bt || bare).to_s.downcase
        pool = @secondary_table_map[name]
        next if pool.nil? || pool == :ambiguous
        return pool if !pool.respond_to?(:closed?) || !pool.closed?
      end
    end
    nil
  end

  def self.record_query_for_connection(sql, spent, conn_obj)
    prev = Fiber[:rh_last_sql_connection]
    Fiber[:rh_last_sql_connection] = conn_obj
    begin
      record_query(sql, spent)
    ensure
      Fiber[:rh_last_sql_connection] = prev
    end
  end

  # The app's own pool size for this environment, config/database.yml's
  # `max_connections:` (or `pool:`) when a literal there, else `fallback`
  # (generated: `project::apply_database_pool_sizes`). Rails sizes its
  # pool from that key; a test that runs its own threads states one.
  def self.configured_pool_size(fallback)
    size = fallback
    # >>> generated: database-pool-size
    # <<< generated: database-pool-size
    size
  end

  # Pool size defaults to the Puma thread count (RAILS_MAX_THREADS) so
  # every concurrently-serving thread can hold its own handle without
  # contending, unless the app's database.yml names one for this
  # environment. Override explicitly for tests.
  def self.configure(path, pool_size: configured_pool_size(ENV.fetch("RAILS_MAX_THREADS", "3").to_i))
    @path      = path
    @pool_size = pool_size
    @xreq_qcache_enabled = nil
    @mutex     = Mutex.new
    @cv        = ConditionVariable.new
    @quarantined = []
    @missing_connections = 0
    # Puma `before_worker_boot` re-configure sets @owner_pid to the child
    # and therefore skips `adopt_after_fork`. Drop any inherited
    # checkpoint-lock FD without LOCK_UN (same rule as adopt) and forget
    # the parent's checkpointer pid so the child's first lease starts a
    # fresh loop. Normal master boot never holds the flock; this closes
    # the gap if it ever did.
    inherited = @checkpoint_lock_file
    if inherited && !inherited.closed?
      begin
        inherited.close
      rescue StandardError
      end
    end
    @checkpoint_lock_file = nil
    @checkpointer_pid = nil
    @checkpoint_warn_at = nil
    @pool      = open_pool
    @owner_pid = Process.pid
    reset_and_clear_routed_pools!
    n = @pool_size
    # >>> generated: database-routes
  end

  # Register a routed shard/role SQLite pool (emitted from `connects_to` by
  # `project.rs::apply_database_routes`). Empty `path` maps to `:primary`.
  def self.route(shard, role, path, replica, schema, _n)
    shard_sym = shard.to_sym
    role_sym = role.to_sym
    if path.nil? || path.empty?
      @route_pools[[shard_sym, role_sym]] = :primary
    else
      in_memory = @path == ":memory:" || @path.to_s.start_with?("file::memory:")
      is_test = defined?(Rails) && Rails.respond_to?(:env_name) && Rails.env_name.to_s == "test"
      effective_path = if in_memory
        ":memory:"
      elsif is_test
        require "tmpdir"
        tmp = File.join(Dir.tmpdir, "roundhouse_test_shard_#{shard_sym}_#{Process.pid}_#{object_id}.sqlite3")
        at_exit do
          [tmp, "#{tmp}-wal", "#{tmp}-shm"].each { |f| File.delete(f) if File.exist?(f) }
        end
        tmp
      else
        path.to_s
      end
      if !in_memory && schema && !replica
        dir = File.dirname(effective_path)
        FileUtils.mkdir_p(dir) unless dir.empty? || Dir.exist?(dir)
      end
      pool = ActiveRecord::ConnectionAdapters::SecondaryDbPool.new(effective_path)
      if schema && !replica && defined?(::Schema) && ::Schema.respond_to?(:statements)
        ::Schema.statements.each do |sql|
          begin
            pool.exec(ActiveRecord::Relation.inline_sql(sql))
          rescue ActiveRecord::StatementInvalid => e
            raise unless e.message.include?("already exists")
          end
        end
      end
      register_secondary_pool(pool, [])
      @route_pools[[shard_sym, role_sym]] = pool
      @replica_pools[pool] = true if replica
    end
    @routed = true
    nil
  end

  def self.reset_and_clear_routed_pools!
    return if @route_pools.nil? || @route_pools.empty?
    @route_pools.values.uniq.each do |pool|
      next if pool == :primary || !pool.respond_to?(:disconnect!)
      unregister_secondary_pool(pool)
      pool.disconnect!
    end
    @route_pools.clear
    @replica_pools.clear
    @routed = false
    nil
  end

  def self.reset_routed_pools!
    return if @route_pools.nil? || @route_pools.empty?
    @route_pools.values.uniq.each do |pool|
      next if pool == :primary || !pool.respond_to?(:thread_handle) || pool.closed?
      dbh = pool.thread_handle
      dbh.execute("PRAGMA foreign_keys = OFF")
      begin
        tables = dbh.execute("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'").map { |r| r[0].to_s }
        tables.each do |tbl|
          next if tbl == "schema_migrations" || tbl == "ar_internal_metadata"
          dbh.execute("DELETE FROM \"#{tbl.gsub('"', '""')}\"")
        end
        has_seq = !dbh.execute("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'sqlite_sequence'").empty?
        dbh.execute("DELETE FROM sqlite_sequence") if has_seq
      ensure
        dbh.execute("PRAGMA foreign_keys = ON")
      end
    end
    nil
  end

  def self.default_shard
    @default_shard || :default
  end

  def self.routed?
    @routed == true
  end

  def self.active_shard_tag
    return nil unless @routed == true
    s = scope_shard(false)
    s.nil? ? nil : s.to_s
  end

  NO_SCOPES = [].freeze

  # Not `Thread.current[…]`, which an Enumerator's fiber does not see, nor `Fiber[…]` alone, which a new thread inherits:
  # Rails' connected_to reaches the first and not the second.
  def self.scopes
    held = Fiber[:db_scopes]
    held && held[0].equal?(Thread.current) ? held[1] : NO_SCOPES
  end

  def self.active_db_pool
    held = Fiber[:rh_active_db_pool]
    return held[1] if held && held[0].equal?(Thread.current)
    # The models' own default, which need not be the primary: `connects_to shards: { left: …, right: … }`.
    @routed ? @route_pools[[default_shard, :writing]] : nil
  end

  def self.active_db_pool=(pool)
    Fiber[:rh_active_db_pool] = pool.nil? ? nil : [Thread.current, pool].freeze
  end

  def self.check_writable!(sql)
    # Nor on a replica, whose own configuration refuses it where the scope does not.
    if (scope_prevent(false) || (@routed && @replica_pools.key?(active_db_pool))) && write_sql?(sql) && txn_word(sql).nil?
      raise ActiveRecord::ReadOnlyError, "Write query attempted while in readonly mode: #{sql}"
    end
    nil
  end

  def self.scope_role(base)
    stack = scopes
    i = stack.length - 1
    while i >= 0
      frame = stack[i]
      return frame[1] if !frame[1].nil? && (frame[0] || !base)
      i -= 1
    end
    :writing
  end

  def self.scope_shard(base)
    stack = scopes
    i = stack.length - 1
    while i >= 0
      frame = stack[i]
      return frame[2] if !frame[2].nil? && (frame[0] || !base)
      i -= 1
    end
    base ? :default : default_shard
  end

  def self.scope_prevent(base)
    stack = scopes
    i = stack.length - 1
    while i >= 0
      frame = stack[i]
      return frame[3] if frame[0] || !base
      i -= 1
    end
    false
  end

  # Asked for at the first query, as in Rails: a block that runs none may name a shard no pool has.
  class UndefinedPool < BasicObject
    def initialize(message)
      @message = message
    end

    def nil? = false
    def equal?(other) = __id__ == other.__id__
    def closed? = false
    def owner_class = nil
    def is_a?(klass) = klass == ::ActiveRecord::ConnectionAdapters::SecondaryDbPool
    def respond_to?(_name, _private = false) = true

    def method_missing(*)
      ::Kernel.raise ::ActiveRecord::ConnectionNotDefined, @message
    end
  end

  def self.connected_to(global, role, shard, prevent)
    raise ArgumentError, "must provide a `shard` and/or `role`." if role.nil? && shard.nil?
    role_sym = role.nil? ? nil : role.to_sym
    shard_sym = shard.nil? ? nil : shard.to_sym
    frame = [global, role_sym, shard_sym, prevent || role_sym == :reading]
    outer = Fiber[:db_scopes]
    # A new Array each time: a child fiber holds the one it started with.
    Fiber[:db_scopes] = [Thread.current, (scopes + [frame]).freeze].freeze
    # The slot itself, not what it resolves to: put back as a choice, the default would outlive its routes.
    outer_pool = Fiber[:rh_active_db_pool]
    if @routed
      eff_shard = scope_shard(false)
      eff_role = scope_role(false)
      target_pool = @route_pools[[eff_shard, eff_role]]
      if target_pool.nil?
        parts = []
        parts << "'#{eff_shard}' shard" if eff_shard != :default
        parts << "'#{eff_role}' role" if eff_role != :writing
        message = ("No database connection defined#{parts.empty? ? "" : " for #{parts.join(" and ")}"}.")
        # At once where no other pool is open: a query then goes to the primary without asking which is selected.
        if @secondary_pools.empty?
          Fiber[:db_scopes] = outer
          raise ActiveRecord::ConnectionNotDefined, message
        end
        target_pool = UndefinedPool.new(message)
      end
      self.active_db_pool = target_pool
    end
    begin
      yield
    ensure
      Fiber[:rh_active_db_pool] = outer_pool
      Fiber[:db_scopes] = outer
    end
  end

  # The pool construction, in one place because two callers need it: the
  # boot-time `configure` above and `adopt_after_fork` below.
  def self.open_pool
    ActiveRecord::ConnectionAdapters::ConnectionPool.new(@pool_size) { open_connection }
  end

  def self.open_connection
    path = @path
    # A `file:` URI (the test harness's shared-cache `file::memory:?
    # cache=shared`) needs the gem told to read it as one; a plain path
    # takes the gem's defaults, which are the same flags minus URI.
    flags = SQLite3::Constants::Open::READWRITE | SQLite3::Constants::Open::CREATE
    flags |= SQLite3::Constants::Open::URI if path.start_with?("file:")
    # Opt-in `NOMUTEX` (`ROUNDHOUSE_SQLITE_NOMUTEX=1`) avoids per-step/column/reset
    # SQLite mutex locking (`pthread_mutex_lock`) when pooled connections are leased
    # exclusively per thread (`Fiber[:db_owner] == Thread.current`). Default stays
    # `FULLMUTEX` so helper threads sharing a handle inside a transaction remain safe.
    if defined?(SQLite3::Constants::Open::NOMUTEX)
      nomutex_env = ENV["ROUNDHOUSE_SQLITE_NOMUTEX"]
      use_nomutex = if nomutex_env && !nomutex_env.empty?
        v = nomutex_env.strip.downcase
        v != "0" && v != "false" && v != "off"
      else
        false
      end
      flags |= SQLite3::Constants::Open::NOMUTEX if use_nomutex
    end
    db = SQLite3::Database.new(path, flags: flags)
    db.results_as_hash = false
    # PINNED, not inherited. This lane reads `synchronous = NORMAL`
    # today without asking for it, because the sqlite3 gem's bundled
    # SQLite defaults WAL that way — while the binary's own SQLite
    # defaults to FULL, which cost the spinel lane 5.5s on a
    # 1,000-socket connect storm (one fsync per presence write; see
    # runtime/spinel/db.rb's PRAGMAS). Three lanes agreeing by
    # compile-time accident is not agreement, so each states it.
    db.execute("PRAGMA journal_mode=WAL")
    db.execute("PRAGMA synchronous=NORMAL")
    # Page cache + mmap — same measured knobs as runtime/spinel/db.rb
    # (roundhouse#17 CRuby half). SQLite's default cache is 2 MB; a
    # long-lived serving process re-reads the working set from the OS
    # on every visit. Spinel measured ~400 pread64s per /top visit at
    # the default vs a large cache; tip CRuby still opened at
    # cache_size=-2000 / mmap_size=0. Negative cache_size is a KiB
    # budget (-65536 = 64 MiB); mmap_size maps the file so hits skip
    # the read() copy. Harmless on :memory: (pages are already heap).
    cache_kb = ENV["ROUNDHOUSE_SQLITE_CACHE_SIZE"]
    mmap_bytes = ENV["ROUNDHOUSE_SQLITE_MMAP_SIZE"]
    temp_store = ENV["ROUNDHOUSE_SQLITE_TEMP_STORE"]
    db.execute("PRAGMA cache_size=#{cache_kb && !cache_kb.empty? ? cache_kb.to_i : -16384}")
    db.execute("PRAGMA mmap_size=#{mmap_bytes && !mmap_bytes.empty? ? mmap_bytes.to_i : 268435456}")
    temp_store_val = case temp_store&.strip&.upcase
                     when "DEFAULT", "0" then "DEFAULT"
                     when "FILE", "1" then "FILE"
                     else "MEMORY"
                     end
    db.execute("PRAGMA temp_store=#{temp_store_val}")
    # Not SQLite's default (off): Rails' DEFAULT_PRAGMAS turn it on, as db.rb's PRAGMAS do.
    db.execute("PRAGMA foreign_keys=ON")
    # The gem's default is 0: a second writer fails at once with
    # SQLITE_BUSY. Rails' database.yml says `timeout: 5000`, and so do
    # the binary's PRAGMAS — the harness's file database (see
    # test/test_helper.rb) relies on writers waiting.
    #
    # The GVL-RELEASING handler, as Rails 8's adapter uses, not
    # `busy_timeout`: SQLite's own handler sleeps in C holding the GVL,
    # so a waiting writer stalls every other thread in the process —
    # including the one holding the lock it waits for. Writers inside
    # one process queue on the write permit (`exec`) and never reach
    # this; it is for a writer in ANOTHER process (a clustered Puma
    # sibling, a console, a migration).
    busy_timeout = 5000
    # >>> generated: database-timeout
    # <<< generated: database-timeout
    db.busy_handler_timeout = busy_timeout
    # The app's SQL functions (`create_function` / `create_aggregate`
    # in an initializer), per connection as Rails' adapter registers
    # them. Defined only when the app has some (runtime/sql_functions.rb
    # is generated for it).
    # The app's own `pragmas:` from config/database.yml, after the pins
    # above so its value wins, as Rails merges them over DEFAULT_PRAGMAS
    # (generated: `project::apply_database_pragmas`).
    # >>> generated: database-pragmas
    # <<< generated: database-pragmas
    SqlFunctions.install(db) if defined?(SqlFunctions)
    db
  end

  # A FORKED CHILD DOES NOT INHERIT A USABLE POOL, and the failure is
  # silent in the worst way.
  #
  # A clustered Puma boots the app in the master and then forks a worker
  # per `WEB_CONCURRENCY`, so every handle this pool opened belongs to
  # the parent. The sqlite3 gem notices — "Writable sqlite database
  # connection(s) were inherited from a forked process ... being closed
        # to prevent possible data corruption" — and discards them. It does
  # not tell the pool, which goes on handing the discarded handles out,
  # and a discarded handle does not raise: it answers every query
  # against an EMPTY SCHEMA. campfire's sign-in came back
  # `SQLite3::SQLException: no such table: bans` from a database whose
  # `bans` table is right there on disk.
  #
  # One Puma worker never forks, which is the only reason this survived
  # every benchmark run this tree has ever been in.
  #
  # The check is a pid comparison once per REQUEST (`with_connection`),
  # not once per query — `current_dbh` is the hot path and pays nothing
  # while a lease is held.
  def self.adopt_after_fork
    return if @pool.nil? || @owner_pid == Process.pid
    @mutex.synchronize do
      # Re-checked under the lock: every worker thread in a fresh child
      # reaches this together on the first request.
      if @owner_pid != Process.pid
        # Drop the inherited checkpoint-lock FD without LOCK_UN. The
        # parent may still hold the flock via its own descriptor; if we
        # unlocked here we would release the parent's hold. Closing the
        # child copy lets a surviving worker acquire after the parent
        # exits (Puma preload / clustered fork after checkpointer start).
        inherited = @checkpoint_lock_file
        if inherited && !inherited.closed?
          begin
            inherited.close
          rescue StandardError
          end
        end
        @checkpoint_lock_file = nil
        @checkpointer_pid = nil
        @checkpoint_warn_at = nil
        # The parent's handles are simply dropped. They are already
        # discarded by the gem's fork safety, and closing a descriptor
        # this process shares with its parent is not ours to do.
        @pool      = open_pool
        @quarantined = []
        @missing_connections = 0
        @owner_pid = Process.pid
      end
    end
  end

  # The SQLite3::Database this thread should read/write through. Set by
  # `with_connection` (request scope) when wired; falls back to the
  # pool's first free handle for single-thread test/dev modes.
  # `Fiber[:k]` is fiber-storage — under Puma's thread-per-request it is
  # effectively thread-local (each worker thread's root fiber).
  def self.current_dbh
    h = Fiber[:db_handle]
    return h if lease_visible?
    # Only the UNLEASED path pays the fork check — boot, tests, and
    # single-threaded dev. Under a lease the line above has already
    # returned, so the per-query cost of all this is zero.
    adopt_after_fork
    @pool.free[0]
  end

  # `ActiveRecord::Base.transaction`'s per-thread nesting depth
  # (connection.rb) — see the contract note in runtime/ruby/db.rbs.
  # `Fiber[:k]` for the same reason `current_dbh` above uses it.
  def self._explicit_secondary_txn_pool
    return nil if @secondary_pools.empty?
    pool = active_db_pool
    return nil if pool.nil? || pool == :primary
    pool.respond_to?(:_txn_records) ? pool : nil
  end

  def self._txn_depth
    if (pool = _explicit_secondary_txn_pool)
      return pool._txn_depth
    end
    own_txn_state
    d = Fiber[:ar_txn_depth]
    d.nil? ? 0 : d
  end

  def self._txn_depth=(value)
    if (pool = _explicit_secondary_txn_pool)
      return pool._txn_depth = value
    end
    own_txn_state
    Fiber[:ar_txn_depth] = value
  end

  # The transaction state above and below belongs to the thread that
  # wrote it, as a lease does (`lease_visible?`). Fiber storage is
  # copied into a thread started from this one, so a thread started
  # inside a transaction read its depth while leasing a connection of
  # its own with nothing open on it: a `transaction` block there sent
  # no BEGIN, and its writes were enlisted in the other thread's list.
  # One started after the transaction still shared the two lists,
  # which stay in the storage once they exist. The job drain thread,
  # which the first enqueue of the process starts, was one or the
  # other for as long as the process lived. Such a thread starts from
  # depth 0 with lists of its own, as in Rails, where the transaction
  # is the connection's.
  #
  # The owner is the thread, not the fiber the query cache is kept by
  # (`own_qcache`): a fiber of the same thread works on the same
  # connection, so it is inside the same transaction. So is a thread
  # started inside a pinned transaction (`reserve_txn_connection`),
  # which reads and writes that transaction's connection. The pin does
  # not stand in for the owner: it ends with the COMMIT, and the commit
  # callbacks read these lists after it, so the thread that pins takes
  # the state as its own first.
  def self.own_txn_state
    return nil if Fiber[:ar_txn_owner] == Thread.current || Fiber[:db_txn_pin] == true
    Fiber[:ar_txn_owner] = Thread.current
    Fiber[:ar_txn_depth] = nil
    Fiber[:ar_txn_joinable_bits] = nil
    Fiber[:ar_txn_records] = nil
    Fiber[:ar_txn_callbacks] = nil
    nil
  end

  # Bit `depth - 1` of this integer is whether that frame can be joined.
  # Same fiber slot as the depth. See runtime/ruby/db.rbs.
  def self._txn_joinable_bits
    if (pool = _explicit_secondary_txn_pool)
      return pool._txn_joinable_bits
    end
    own_txn_state
    bits = Fiber[:ar_txn_joinable_bits]
    bits.nil? ? 0 : bits
  end

  def self._txn_joinable_bits=(value)
    if (pool = _explicit_secondary_txn_pool)
      return pool._txn_joinable_bits = value
    end
    own_txn_state
    Fiber[:ar_txn_joinable_bits] = value
  end

  # The open transaction's enlisted writes (connection.rb), held in the
  # same per-thread storage as the depth.
  def self._txn_records
    if (pool = _explicit_secondary_txn_pool)
      return pool._txn_records
    end
    own_txn_state
    records = Fiber[:ar_txn_records]
    if records.nil?
      records = []
      Fiber[:ar_txn_records] = records
    end
    records
  end

  # The work `current_transaction.after_commit` holds for the COMMIT
  # (ActiveRecord::Base._after_commit), beside the records above.
  def self._txn_callbacks
    if (pool = _explicit_secondary_txn_pool)
      return pool._txn_callbacks
    end
    own_txn_state
    work = Fiber[:ar_txn_callbacks]
    if work.nil?
      work = []
      Fiber[:ar_txn_callbacks] = work
    end
    work
  end

  # The tables whose model is inside `Model.unscoped { … }` on this
  # thread (relation.rb's `Relation.unscoped_tables`). `Thread.current`,
  # not `Fiber[]` as the transaction state: fiber storage is copied into
  # a thread started from this one, and the copy would share this Array,
  # so a block on one thread would lift the scope on the other.
  def self._unscoped_tables
    tables = Thread.current[:ar_unscoped_tables]
    if tables.nil?
      tables = []
      Thread.current[:ar_unscoped_tables] = tables
    end
    tables
  end

  # Track live `scoping { }` / `unscoped { }` frames across all threads so
  # `Db._current_scopes` avoids a `Thread.current` hash lookup when no scope
  # block is active (the common case on every Relation initialization).
  class ScopeStack < Array
    def pop(*args)
      before = length
      val = super
      dropped = before - length
      Db._dec_scope_depth!(dropped) if dropped > 0
      val
    end

    def clear
      before = length
      super
      Db._dec_scope_depth!(before) if before > 0
      self
    end
  end

  @active_scope_depth = 0

  def self._dec_scope_depth!(n = 1)
    d = @active_scope_depth - n
    @active_scope_depth = d > 0 ? d : 0
    nil
  end

  # The relations whose `scoping { }` block runs on this thread,
  # innermost last (relation.rb's `Relation.current_scope_for`), in
  # `Thread.current` for the reason the unscoped tables are. Nil until
  # the first push, which seeds the list with its element.
  def self._current_scopes
    return nil if @active_scope_depth == 0
    Thread.current[:ar_current_scopes]
  end

  def self._push_current_scope(scope)
    scopes = Thread.current[:ar_current_scopes]
    if scopes.nil?
      scopes = ScopeStack.new
      Thread.current[:ar_current_scopes] = scopes
    end
    @active_scope_depth += 1
    scopes << scope
    scopes
  end

  # Request-scoped connection lease. Checks out a handle, binds it to
  # this thread's fiber-storage so `current_dbh` resolves to it for the
  # block's duration, and returns it on completion (even on raise).
  #
  # Thread-safe for the CRuby/Puma target where N worker threads share
  # one pool: the pool's free list (not itself thread-safe) is mutated
  # only under @mutex, and a thread parks on @cv when the pool is
  # momentarily exhausted (size < live requests) rather than raising.
  # With pool_size == thread count, the wait loop never trips.
  # Whether this thread is inside a `with_connection` lease. What
  # `Rails::Executor#wrap` asks before taking one: Rails' executor is
  # re-entrant, and a second lease on a thread that holds one would
  # rebind the connection and, on release, unbind the outer lease's.
  def self.in_lease?
    lease_visible?
  end

  # A child thread copies fiber storage. An ordinary lease belongs to
  # the thread that checked it out, so the child takes a connection of
  # its own (a snapshot stays isolated, and a writer blocked on its
  # parent's transaction hears SQLITE_BUSY). A fixture BEGIN is
  # different: the pin is the example's transaction, and threads the
  # example starts have to read and write that same connection.
  def self.lease_visible?
    return false if Fiber[:db_handle].nil?
    return true if Fiber[:db_owner] == Thread.current
    Fiber[:db_txn_pin] == true
  end

  # `ActiveRecord::Base.connection_db_config` answers from these
  # (runtime/spinel/active_record_db_config.rb): the database this
  # process configured, the adapter name Rails would report for it, and
  # whether the holder is inside a transaction of its own — the request
  # read snapshot is the shim's, not the app's, so it does not count.
  def self.database_path
    @path
  end

  def self.adapter_name
    "sqlite3"
  end

  # One database: a connection handle is the shared one (db.rbs).
  def self.connection_slot(_base)
    -1
  end

  # Whether this thread is being killed: its `ensure` clauses run with
  # status "aborting". Rails' `within_new_transaction` rolls back then,
  # rather than committing a block that never finished.
  def self.thread_aborting?
    Thread.current.status == "aborting"
  end

  def self.transaction_open?
    if !@secondary_pools.empty? && (sec = _active_secondary_pool)
      return sec.transaction_open?
    end
    conn = current_dbh
    return false unless conn && !conn.closed?
    conn.transaction_active? && conn.instance_variable_get(:@rh_snapshot) != :open
  end

  # ResponseCache watches `PRAGMA data_version` on a second, read-only
  # connection. SQLite bumps that only when a transaction commits, so a
  # fixture example's INSERT leaves the cached page in place and the
  # next GET renders the rows from before the write. This counter moves
  # on every real write; `SQLite3::Database#get_first_value` adds it to
  # the pragma so the page is dropped. Transaction control does not
  # count: the fixture BEGIN and its savepoints run before the example
  # reads, and counting them would not change the answer between two
  # GETs that write nothing.
  def self.write_generation
    @write_generation.nil? ? 0 : @write_generation
  end

  def self.note_data_write(sql)
    return nil if sql.nil?
    return nil unless txn_word(sql).nil?
    @write_generation = write_generation + 1
    Fiber[:__rh_peer_batches] = nil
    Fiber[:__rh_peer_shared_batches] = nil
    nil
  end

  # A request run on a connection this process did not open: the host
  # Rails app's own, lent by `--target futamura`'s whole-route bridge
  # (src/emit/futamura/routes.rb). No pool is configured in that mode.
  #
  # Why the connection and not the database file: the bridge runs this
  # runtime inside a Ruby::Box, and a box loads its own copy of every
  # native extension, sqlite3's included. Two SQLite libraries opening
  # one file in one process can release each other's POSIX locks
  # (sqlite.org/howtocorrupt.html, "multiple copies of SQLite"). Calling
  # through the host's connection object runs the host's copy, so one
  # library touches the file, and this request sees the host's open
  # transaction (a test's fixtures) instead of a second view of the file.
  #
  # Cleanup is `with_connection`'s minus everything that would touch
  # the host's state: the read snapshot is ended only if this request
  # opened one, and a transaction is rolled back only if this fiber
  # began it (it holds the write permit), never the host's.
  def self.with_lent_connection(conn)
    outer = Fiber[:db_handle]
    outer_owner = Fiber[:db_owner]
    as_hash = conn.results_as_hash
    conn.results_as_hash = false
    unless conn.instance_variable_get(:@rh_sql_functions)
      SqlFunctions.install(conn) if defined?(SqlFunctions)
      conn.instance_variable_set(:@rh_sql_functions, true)
    end
    Fiber[:db_handle] = conn
    Fiber[:db_owner] = Thread.current
    request_failed = false
    begin
      yield
    rescue Exception
      request_failed = true
      raise
    ensure
      cleanup_error = nil
      begin
        if conn.instance_variable_get(:@rh_snapshot_depth).to_i > 0
          conn.instance_variable_set(:@rh_snapshot_depth, 1)
          read_snapshot_end
        end
      rescue StandardError => e
        cleanup_error = e
      end
      begin
        if permit_owned?
          begin
            conn.execute("ROLLBACK") if conn.transaction_active?
          ensure
            release_permit
          end
        end
      rescue StandardError => e
        cleanup_error ||= e
      end
      begin
        release_open_statements(conn)
      rescue StandardError => e
        cleanup_error ||= e
      ensure
        Fiber[:db_handle] = outer
        Fiber[:db_owner] = outer_owner
        conn.results_as_hash = as_hash
      end
      raise cleanup_error if cleanup_error && !request_failed
    end
  end

  # Rails' SQLite `disable_referential_integrity`: fixtures load and tables empty in any order. Not foreign_keys=OFF alone: that pragma is a no-op inside a transaction, where defer_foreign_keys moves the check to COMMIT instead.
  def self.without_foreign_keys(&block)
    on_lease { foreign_keys_off(&block) }
  end

  def self.foreign_keys_off
    Db.exec("PRAGMA defer_foreign_keys = ON")
    Db.exec("PRAGMA foreign_keys = OFF")
    result = nil
    begin
      result = yield
    ensure
      Db.exec("PRAGMA defer_foreign_keys = OFF")
      Db.exec("PRAGMA foreign_keys = ON")
    end
    result
  end

  # Not a lease of its own when the caller holds one: with a pool of one handle, the second checkout waits for the first forever.
  def self.on_lease(&block)
    in_lease? ? yield : Db.with_connection(&block)
  end

  # Rails' `check_all_foreign_keys_valid!`, which its fixture loader runs after a load (`verify_foreign_keys_for_fixtures`).
  def self.check_foreign_keys!
    tables = []
    on_lease do
      st = Db.prepare("PRAGMA foreign_key_check")
      while Db.step?(st)
        table = Db.column_text(st, 0)
        tables << table unless tables.include?(table)
      end
      Db.finalize(st)
    end
    raise ActiveRecord::StatementInvalid, "Foreign key violations found: " + tables.join(", ") unless tables.empty?
    nil
  end

  # Check out a raw SQLite3::Database handle from the configured pool for
  # `ActiveRecord::ConnectionAdapters::DbPool#checkout`, avoiding opening a
  # separate `:memory:` database. If the current fiber already holds a lease
  # and the pool has no spare handles (e.g. `pool_size: 1`), borrows the
  # active lease handle so checking out cannot self-deadlock.
  def self.checkout_raw_handle
    adopt_after_fork
    h = nil
    lease_pool = nil
    @mutex.synchronize do
      if in_lease? && @pool.available_count == 0 && @missing_connections == 0
        return [Fiber[:db_handle], :borrowed_lease]
      end
      while @pool.available_count == 0
        if @missing_connections > 0
          replace_connection
        else
          @cv.wait(@mutex)
        end
      end
      lease_pool = @pool
      h = @pool.checkout
    end
    [h, lease_pool]
  end

  def self.checkin_raw_handle(h, lease_pool)
    return nil if h.nil? || lease_pool == :borrowed_lease
    same_pool = !lease_pool.nil? && !@pool.nil? && @pool.equal?(lease_pool)
    return nil unless same_pool
    healthy = begin
      !h.closed? && !h.transaction_active?
    rescue StandardError
      false
    end
    if healthy
      @mutex.synchronize do
        if !h.closed? && !@pool.nil? && @pool.equal?(lease_pool)
          @pool.checkin(h)
          @cv.signal
          return nil
        end
      end
      return nil if @pool.nil? || !@pool.equal?(lease_pool)
    end
    quarantine_connection(h)
    nil
  end

  def self.with_connection
    # Re-entrant, as db.rb and Rails' executor are. A BEGIN outside a
    # lease pins its connection (`reserve_txn_connection`); a second
    # checkout would write on another handle and, on the way out,
    # `release_abandoned_write` would roll the open transaction back.
    if in_lease?
      result = yield
      return result
    end
    h = nil
    lease_pool = nil
    adopt_after_fork
    @mutex.synchronize do
      while @pool.available_count == 0
        if @missing_connections > 0
          replace_connection
        else
          @cv.wait(@mutex)
        end
      end
      lease_pool = @pool
      h = @pool.checkout
    end
    Fiber[:db_handle] = h
    Fiber[:db_owner] = Thread.current
    # A thread spawned inside a pinned transaction copies `db_txn_pin`.
    # This checkout is its own lease, not that pin.
    Fiber[:db_txn_pin] = false
    request_failed = false
    begin
      prepare_for_checkpointer(h) if @checkpoint_wanted
      yield
    rescue Exception
      request_failed = true
      raise
    ensure
      cleanup_error = nil
      open = h.instance_variable_get(:@rh_open)
      # `transaction_active?` on a handle `Db.close` already closed raises
      # "cannot use a closed database" and turns a finished task into a
      # cleanup failure. Still drop a write permit this fiber owns.
      closed = h.closed?
      begin
        if closed
          release_permit if permit_owned?
        elsif h.instance_variable_get(:@rh_snapshot_depth).to_i > 0
          h.instance_variable_set(:@rh_snapshot_depth, 1)
          read_snapshot_end
        end
      rescue StandardError => e
        cleanup_error = e
      end
      begin
        release_abandoned_write(h) unless closed
      rescue StandardError => e
        cleanup_error ||= e
      end
      begin
        release_open_statements(h) unless open.nil? || open.empty?
      rescue StandardError => e
        cleanup_error ||= e
      ensure
        Fiber[:db_handle] = nil
        Fiber[:db_owner] = nil
        Fiber[:__rh_peer_batches] = nil
        Fiber[:__rh_peer_shared_batches] = nil
        Fiber[:__rh_peer_map] = nil
        begin
          # `Db.close` inside the lease nils `@pool` and closes `h`.
          # Checking that handle into a pool `configure` opened afterwards
          # would put a closed connection on the new pool. Quarantine
          # also uses `@pool`, so skip it when the pool is no longer the
          # one that issued this lease.
          same_pool = !h.nil? && !h.closed? && !lease_pool.nil? && !@pool.nil? && @pool.equal?(lease_pool)
          if same_pool && (open.nil? || open.empty?) && !h.transaction_active?
            @mutex.synchronize do
              if !h.closed? && !@pool.nil? && @pool.equal?(lease_pool)
                @pool.checkin(h)
                @cv.signal
              end
            end
          elsif same_pool
            quarantine_connection(h)
          end
        rescue StandardError => e
          cleanup_error ||= e
        end
      end
      raise cleanup_error if cleanup_error && !request_failed
    end
  end

  def self.quarantine_connection(conn)
    @mutex.synchronize do
      @quarantined << conn
      @missing_connections += 1
      begin
        # Open first so a shared in-memory database survives replacement.
        replace_connection
      ensure
        # Even a failed opener must wake waiters: they can retry or raise
        # its error, rather than wait forever for an impossible check-in.
        @cv.broadcast
      end
    end
    close_connection(conn)
  end

  # Called under @mutex. A failed open leaves the missing slot available
  # for the next exhausted checkout to retry, without touching healthy leases.
  def self.replace_connection
    replacement = open_connection
    @pool.checkin(replacement)
    @missing_connections -= 1
  end

  # Disposal is best-effort for every resource, retaining failed closes
  # for the next shutdown attempt. Return the first error to the caller.
  def self.close_connection(conn)
    error = nil
    begin
      release_open_statements(conn)
    rescue StandardError => e
      error = e
    end
    cache = conn.instance_variable_get(:@rh_stmt_cache)
    cache.each_value do |stmt|
      begin
        stmt.close unless stmt.closed?
      rescue StandardError => e
        error ||= e
      end
    end if cache
    begin
      conn.close unless conn.closed?
    rescue StandardError => e
      error ||= e
    end
    error
  end

  def self.close
    # This shim's live handle is the fiber lease, not Thread[:db_conn].
    # Schema switch closes that checkout too: leaving it set makes the
    # next statement keep writing the file we just replaced.
    @xreq_qcache_enabled = nil
    leased = Fiber[:db_handle]
    Fiber[:db_handle] = nil
    Fiber[:db_owner] = nil
    Fiber[:db_txn_pin] = false
    return if @pool.nil? && @quarantined.empty? && (leased.nil? || leased.closed?)
    conns = @quarantined.dup
    conns.concat(@pool.free) unless @pool.nil?
    if !leased.nil? && !leased.closed? && !conns.include?(leased)
      conns << leased
    end
    error = nil
    conns.each do |conn|
      close_error = close_connection(conn)
      error ||= close_error
    end
    # A closed connection can still own idle statements whose close failed.
    @quarantined = conns.reject do |conn|
      cache = conn.instance_variable_get(:@rh_stmt_cache)
      conn.closed? && open_statements(conn).empty? &&
        (cache.nil? || cache.each_value.all?(&:closed?))
    end
    @pool = nil
    @owner_pid = nil
    raise error if error
  end

  DDL_STARTS = %w[CREATE ALTER DROP create alter drop].freeze

  # Not left to SQLite, which prepares a `SELECT *` again by itself: the gem's statement keeps the column names it read first.
  def self.forget_statements(conn)
    cache = conn.instance_variable_get(:@rh_stmt_cache)
    return if cache.nil? || cache.empty?
    open = open_statements(conn)
    sizes = conn.instance_variable_get(:@rh_stmt_sizes)
    recent = conn.instance_variable_get(:@rh_stmt_recent)
    bytes = conn.instance_variable_get(:@rh_stmt_bytes).to_i
    cache.delete_if do |_sql, stmt|
      next false if open.key?(stmt)
      recent&.delete(stmt)
      bytes -= sizes&.delete(stmt).to_i
      stmt.close unless stmt.closed?
      true
    end
    conn.instance_variable_set(:@rh_stmt_bytes, bytes < 0 ? 0 : bytes)
  end

  def self.exec(sql)
    if !@secondary_pools.empty? && (sec = _active_secondary_pool(sql))
      return sec.exec(sql)
    end
    t0 = sql_instrumenting? ? Process.clock_gettime(Process::CLOCK_MONOTONIC) : nil
    exec_conn = nil
    rowid = nil
    changed = nil
    begin
      write(sql) do |conn, s|
        run_exec(conn, s)
        exec_conn = conn
        rowid = conn.last_insert_row_id
        changed = conn.changes
        forget_statements(conn) if sql.start_with?(*DDL_STARTS)
      end
    ensure
      spent = t0 ? Process.clock_gettime(Process::CLOCK_MONOTONIC) - t0 : 0.0
      begin
        record_query(sql, spent)
      rescue Exception => notify_err
        if exec_conn && opens_write_txn?(sql)
          begin
            write("ROLLBACK") { |c, s| run_exec(c, s) }
          rescue StandardError
          end
          raise notify_err
        elsif exec_conn && sql == "COMMIT" && Fiber[:rh_capture_commit_notify_error]
          Fiber[:rh_commit_notify_error] = notify_err
        else
          raise notify_err
        end
      ensure
        if exec_conn
          Fiber[:rh_exec_rowid] = [exec_conn, rowid]
          Fiber[:rh_exec_changes] = [exec_conn, changed]
        end
      end
    end
  end

  # A write that returns rows (`INSERT … RETURNING`, roundhouse#91). It
  # runs under exec's discipline (query cache cleared, snapshot ended,
  # write permit), reads every row before the permit goes back, and
  # answers a replay handle over them: step/column_*/finalize as for a
  # read. `changes` is the write's row count.
  def self.exec_returning(sql)
    if !@secondary_pools.empty? && (sec = _active_secondary_pool(sql))
      return sec.exec_returning(sql)
    end
    v = loaded_sqlite_version
    if !returning_supported?(v)
      raise "Db.exec_returning: RETURNING needs SQLite 3.35 or newer; this process loads " + v.to_s
    end
    t0 = sql_instrumenting? ? Process.clock_gettime(Process::CLOCK_MONOTONIC) : nil
    rows = nil
    names = nil
    types = nil
    exec_conn = nil
    rowid = nil
    changed = nil
    begin
      write(sql) do |conn, s|
        stmt = conn.prepare(s)
        begin
          names = stmt.columns
          types = stmt.respond_to?(:types) ? stmt.types : nil
          rows = stmt.execute.to_a
          exec_conn = conn
          rowid = conn.last_insert_row_id
          changed = conn.changes
        rescue SQLite3::Exception => e
          Db.raise_statement_error(e.message, e.is_a?(SQLite3::BusyException))
        ensure
          stmt.close
        end
      end
    ensure
      begin
        record_query(sql, t0 ? Process.clock_gettime(Process::CLOCK_MONOTONIC) - t0 : 0.0)
      ensure
        if exec_conn
          Fiber[:rh_exec_rowid] = [exec_conn, rowid]
          Fiber[:rh_exec_changes] = [exec_conn, changed]
        end
      end
    end
    hit = { rows: rows, names: names, types: types, eof: true, sql: sql, bytes: 0 }
    StmtHandle.new(nil, false, nil, sql, hit, 0)
  end

  # Test-only hook, matching the Spinel SQLite shim's (db.rb) accessor of
  # the same name: always 0 here, since an exec_returning handle is a
  # plain Ruby Hash — there is no persistent array of outstanding
  # captures to leak.
  def self.qc_cursor_count
    0
  end

  # RETURNING arrived in SQLite 3.35.0 (3035000). An older library gets
  # a clear error rather than a syntax error, as #91 agreed.
  def self.returning_supported?(version_number)
    version_number >= 3035000
  end

  # The library the gem loaded (not the one it was compiled against), as
  # 3035000 for 3.35.0.
  def self.loaded_sqlite_version
    text = defined?(SQLite3::SQLITE_LOADED_VERSION) ? SQLite3::SQLITE_LOADED_VERSION : SQLite3::SQLITE_VERSION
    major, minor, patch = text.split(".").map(&:to_i)
    major * 1_000_000 + minor.to_i * 1000 + patch.to_i
  end

  # A BEGIN outside a lease binds its connection to this fiber until
  # the transaction ends, as db.rb's `pin_transaction` does. Without
  # it a request inside the test's fixture transaction
  # (`joinable: false`) checked out another pooled handle: its reads
  # missed the uncommitted rows, and when it drew the transaction's
  # own handle `release_abandoned_write` rolled that transaction back
  # (`cannot commit - no transaction is active`).
  def self.reserve_txn_connection
    conn = nil
    adopt_after_fork
    @mutex.synchronize do
      while @pool.available_count == 0
        if @missing_connections > 0
          replace_connection
        else
          @cv.wait(@mutex)
        end
      end
      conn = @pool.checkout
    end
    # Before the pin, which `own_txn_state` trusts: the state a thread
    # copied from the one that started it is not this transaction's,
    # and this thread still owns its own once the COMMIT ends the pin.
    own_txn_state
    Fiber[:db_handle] = conn
    Fiber[:db_owner] = Thread.current
    Fiber[:db_txn_pin] = true
    conn
  end

  def self.release_txn_pin_if_idle(conn)
    return nil unless Fiber[:db_txn_pin] == true && Fiber[:db_owner] == Thread.current
    return nil if conn.transaction_active?
    Fiber[:db_handle] = nil
    Fiber[:db_owner] = nil
    Fiber[:db_txn_pin] = false
    @mutex.synchronize do
      # Unleased work uses `free[0]`. Commit callbacks run after
      # `exec("COMMIT")` returns, so this handle has to be that slot
      # or they prepare against a different connection (an empty
      # `:memory:` one has no tables).
      @pool.free.unshift(conn)
      @cv.signal
    end
    nil
  end

  # exec's write path; the block runs the statement on the connection.
  def self.write(sql)
    check_writable!(sql)
    Fiber[:rh_exec_rowid] = nil
    Fiber[:rh_exec_changes] = nil
    note_data_write(sql)
    # Any exec is (per the Db contract) DDL or a write — Rails
    # invalidates the whole query cache on write; so do we.
    complete_before_write(sql)
    empty_query_cache
    opens = opens_write_txn?(sql)
    conn = opens && !in_lease? ? reserve_txn_connection : current_dbh
    # A write can't run inside the request's read snapshot: if another
    # connection committed since the snapshot began, SQLite refuses the
    # upgrade at once with SQLITE_BUSY (no busy handler is consulted).
    # End the snapshot first; the next read opens a fresh one that sees
    # this write.
    end_snapshot(conn)
    begin
      if permit_owned?
        # Inside this fiber's own transaction: the permit is already held.
        inside = conn.transaction_active?
        begin
          yield(conn, sql)
        ensure
          # Not at a COMMIT or ROLLBACK alone: `INSERT OR ROLLBACK` ends the transaction as well.
          release_permit if txn_word(sql) == "ROLLBACK" || (inside && !conn.transaction_active?)
        end
      elsif conn.transaction_active?
        # Inside a transaction that began WITHOUT the permit (its wait
        # timed out — see `acquire_permit`): SQLite's lock is already
        # held, so there is nothing to queue for.
        yield(conn, sql)
      elsif opens
        # IMMEDIATE, as Rails 8's SQLite adapter begins: the write lock is
        # taken at BEGIN, not at the first write, so a transaction never
        # fails part way through upgrading a stale read.
        got = acquire_permit
        begin
          yield(conn, sql == "BEGIN" ? "BEGIN IMMEDIATE" : sql)
        rescue Exception
          release_permit if got
          raise
        end
      else
        got = acquire_permit
        begin
          yield(conn, sql)
        ensure
          release_permit if got
        end
      end
    ensure
      # Again: another thread sharing the cache can read the old rows while the write runs.
      empty_query_cache
      release_txn_pin_if_idle(conn)
    end
  end

  # Not `BEGIN` alone: `raw_connection.transaction(:immediate)` writes its mode out, and let go of the permit with SQLite's
  # lock in hand. `flock` gives up the GVL, so a thread that waits in SQLite's own C handler then kept it from committing.
  def self.opens_write_txn?(sql)
    # Bytes, and the first alone: a write may hold invalid UTF-8, and be long.
    sql == "BEGIN" || sql.byteslice(0, 64).b.match?(/\A\s*BEGIN\s+(?:IMMEDIATE|EXCLUSIVE)\b/i)
  end

  # For SQL that went past `write`: a COMMIT the app hands to `raw_connection.execute`.
  def self.release_ended_txn(conn)
    return if conn.closed? || conn.transaction_active?
    release_permit if permit_owned?
    release_txn_pin_if_idle(conn)
  end

  ATTACH_SQL_RE = /\A(?:[ \t\r\n\f\v]|--[^\n]*\n|\/\*.*?\*\/)*ATTACH\b/imn

  def self.run_exec(conn, sql)
    conn.execute(sql)
    b0 = sql.getbyte(0)
    if b0 && (b0 <= 32 || b0 == 65 || b0 == 97 || b0 == 45 || b0 == 47) && ATTACH_SQL_RE.match?(sql.b)
      conn.instance_variable_set(:@rh_has_attached_db, true)
      xreq = conn.instance_variable_get(:@rh_xreq_qcache)
      xreq.clear if xreq
    end
  rescue SQLite3::Exception => e
    Db.raise_statement_error(e.message, e.is_a?(SQLite3::BusyException))
  end

  # ── The write permit ──
  #
  # SQLite allows one writer at a time. Left to itself, a second writer
  # gets SQLITE_BUSY and the busy handler retries on a timer, so writers
  # race: whoever retries at the right moment wins, and an unlucky one
  # loses again and again (the post-message tail). `exec` instead takes
  # the permit — for one statement in autocommit, or from BEGIN to
  # COMMIT/ROLLBACK — so writers in this process queue and go in turn.
  # The SQL still runs on the caller's own pooled connection; only the
  # permission is shared. A writer in another process still meets
  # SQLite's lock, and waits in `busy_handler_timeout`.
  #
  # The owner is a FIBER: BEGIN and COMMIT run on the same fiber, and a
  # different request on the same thread (Falcon) is a different fiber.
  #
  # THE WAIT IS BOUNDED. A transaction that starts a thread which writes
  # and then joins it would otherwise wait on itself forever. Before the
  # permit existed that case waited out SQLite's busy timeout and raised
  # SQLITE_BUSY; a hang is worse than that error. So after
  # `@write_permit_timeout` seconds a writer stops queueing and goes
  # straight to SQLite, which is exactly the old behaviour: it waits in
  # the busy handler and, if the lock never frees, raises BUSY.
  # Tests shorten the bound to exercise the timeout path quickly.
  def self.write_permit_timeout=(seconds)
    @write_permit_timeout = seconds
  end

  def self.wait_observer=(observer)
    @wait_observer = observer
  end

  def self.acquire_permit
    fiber = Fiber.current
    deadline = Process.clock_gettime(Process::CLOCK_MONOTONIC) + @write_permit_timeout
    waited = nil
    @permit_lock.synchronize do
      # A dead owner (a killed thread) never releases; a Mutex would
      # have been freed with it, so this permit treats it as free too.
      until @permit_owner.nil? || !@permit_owner.alive?
        remaining = deadline - Process.clock_gettime(Process::CLOCK_MONOTONIC)
        return false if remaining <= 0
        waited ||= Process.clock_gettime(Process::CLOCK_MONOTONIC)
        @permit_cv.wait(@permit_lock, remaining)
      end
      @permit_owner = fiber
    end
    @wait_observer&.call("db_permit", waited) if waited
    acquire_writer_lock(deadline)
    true
  end

  # ── The permit across processes ──
  #
  # The permit queues this process's writers; the processes beside it
  # (Puma's forked workers, a job runner) still met at SQLite's lock,
  # where a writer that finds it held waits in the gem's
  # `busy_handler_timeout`: a fixed `sleep(0.001)` between retries. Once
  # every save held the lock for its whole transaction (Rails'), each
  # hand-off between processes cost up to that millisecond, against a
  # transaction of half of one. Campfire's message POST on the ruby
  # lane, 11 workers: 1,197 req/s, and 1,427 with the same handler
  # polling at 0.1 ms.
  #
  # So the permit's holder also takes an exclusive flock on a file beside
  # the database. A writer in another process waits for it in the
  # kernel, which wakes it when the lock is let go: no polling, and the
  # GVL is released while it waits. The order is always permit, then
  # flock, then SQLite's lock, so writers that follow it cannot deadlock;
  # one that does not (a permit wait that timed out, another program)
  # still meets SQLite's lock and its busy handler, as before.
  #
  # BOUNDED like the permit: the wait ends at the permit's deadline, and
  # the write then goes on to SQLite without the flock, the behaviour
  # before it existed. An uncontended lock is one non-blocking flock.
  #
  # The file is opened by the process that uses it. A descriptor
  # inherited across fork shares its open file with the parent, and a
  # flock is held per open file, so the two would count as one holder;
  # a child drops it (without LOCK_UN, which would let go of the
  # parent's hold) and opens its own. An in-memory database has no file
  # and no other process to share it with, so it takes none.
  def self.writer_lock_path(path)
    File.join(File.dirname(path), ".#{File.basename(path)}.writer.lock")
  end

  def self.writer_lock_file
    if !@writer_lock_file.nil? && @writer_lock_pid != Process.pid
      begin
        @writer_lock_file.close
      rescue StandardError
      end
      @writer_lock_file = nil
      @writer_lock_held = false
    end
    return @writer_lock_file unless @writer_lock_file.nil?
    path = @path
    return nil if path.nil? || path == ":memory:" || path.start_with?("file:")
    lock_path = writer_lock_path(path)
    FileUtils.mkdir_p(File.dirname(lock_path))
    @writer_lock_file = File.open(lock_path, File::RDWR | File::CREAT, 0644)
    @writer_lock_pid = Process.pid
    @writer_lock_file
  rescue StandardError
    # A lock that cannot be opened leaves the hand-off to SQLite's own
    # lock, as before.
    nil
  end

  def self.acquire_writer_lock(deadline)
    file = writer_lock_file
    return false if file.nil?
    unless file.flock(File::LOCK_EX | File::LOCK_NB)
      waited = Process.clock_gettime(Process::CLOCK_MONOTONIC)
      remaining = deadline - waited
      return false if remaining <= 0
      begin
        Timeout.timeout(remaining) { file.flock(File::LOCK_EX) }
      rescue Timeout::Error
        return false
      ensure
        @wait_observer&.call("db_flock", waited)
      end
    end
    @writer_lock_held = true
    true
  rescue StandardError
    false
  end

  def self.release_writer_lock
    return unless @writer_lock_held
    @writer_lock_held = false
    # Held by the PARENT when this process was forked from it: the
    # descriptor is the parent's open file, and LOCK_UN would let go of
    # the parent's hold.
    return unless @writer_lock_pid == Process.pid
    @writer_lock_file.flock(File::LOCK_UN)
  rescue StandardError
    nil
  end

  def self.release_permit
    release_writer_lock
    @permit_lock.synchronize do
      @permit_owner = nil
      @permit_cv.signal
    end
  end

  # Read without the lock: only the owning fiber ever sets the owner to
  # itself or clears it, so the answer for the CURRENT fiber is exact.
  def self.permit_owned?
    @permit_owner.equal?(Fiber.current)
  end

  def self.release_abandoned_write(conn)
    owned = permit_owned?
    return unless owned || conn.transaction_active?
    begin
      conn.execute("ROLLBACK") if conn.transaction_active?
    ensure
      release_permit if owned
    end
  end

  # ── The request read snapshot ──
  #
  # Outside a transaction every SELECT is its own transaction, and each
  # one sets up a WAL snapshot (shared lock on the WAL index, header
  # check). Inside an open transaction the same point query skips that:
  # measured 0.93 -> 0.36 us through this gem on an M-series Mac, and
  # the once-campfire Ruby port measured 4.5 -> 0.2 us on Linux. It also
  # gives the request one consistent view of the database, which
  # autocommit does not.
  #
  # The dispatcher brackets a GET/HEAD with `read_snapshot_begin` /
  # `read_snapshot_end`. Nothing happens until the first `prepare`
  # opens a deferred BEGIN; the first `exec` (any write) ends it, and the
  # read after that opens a new one. The app is never asked to promise
  # its GET handlers don't write. A request in a transaction of its own
  # is left alone: `prepare` opens a snapshot only when the connection
  # is in autocommit.
  #
  # States: nil (off), :wanted (on, not open), :open (BEGIN issued by
  # us). Brackets nest — a test that dispatches from inside a lease, a
  # job drained inside a request — and only the outermost end closes
  # the snapshot.
  #
  # The state lives ON THE CONNECTION, not in fiber storage. A snapshot
  # is a property of one SQLite connection, and a connection is leased
  # to one holder at a time. Fiber storage is copied into every Thread
  # created inside the request, so a thread spawned during a GET would
  # inherit `:open` and COMMIT a transaction its own connection never
  # began.
  def self.read_snapshot_begin
    conn  = current_dbh
    depth = conn.instance_variable_get(:@rh_snapshot_depth).to_i
    conn.instance_variable_set(:@rh_snapshot, :wanted) if depth == 0
    conn.instance_variable_set(:@rh_snapshot_depth, depth + 1)
  end

  def self.read_snapshot_end
    conn  = current_dbh
    depth = conn.instance_variable_get(:@rh_snapshot_depth).to_i - 1
    conn.instance_variable_set(:@rh_snapshot_depth, depth)
    return if depth > 0
    state = conn.instance_variable_get(:@rh_snapshot)
    conn.instance_variable_set(:@rh_snapshot, nil)
    conn.instance_variable_set(:@rh_snapshot_tok, nil)
    conn.execute("COMMIT") if state == :open
  end

  def self.begin_snapshot(conn)
    return unless conn.instance_variable_get(:@rh_snapshot) == :wanted
    return if conn.transaction_active?
    conn.execute("BEGIN")
    conn.instance_variable_set(:@rh_snapshot, :open)
    tok = (@rh_snapshot_seq = (@rh_snapshot_seq || 0) + 1)
    conn.instance_variable_set(:@rh_snapshot_tok, tok)
    if conn.equal?(Fiber[:rh_qcache_xreq_conn])
      xreq = conn.instance_variable_get(:@rh_xreq_qcache)
      if !xreq.nil? && !xreq.empty?
        # SQLite `BEGIN` is deferred and does not acquire a WAL read snapshot
        # until the first read statement executes (`PRAGMA data_version` alone
        # does not start a read transaction). Pin the snapshot here so retained
        # cache hits and later misses in this request see the exact same state.
        conn.fixed_statement_first_value("SELECT 1 FROM sqlite_master LIMIT 1")
        dv = conn.fixed_statement_first_value("PRAGMA data_version")
        wgen = write_generation
        lwgen = conn.instance_variable_get(:@rh_local_write_gen).to_i
        if conn.instance_variable_get(:@rh_xreq_dv) != dv ||
           conn.instance_variable_get(:@rh_xreq_wgen) != wgen ||
           conn.instance_variable_get(:@rh_xreq_local_wgen) != lwgen
          xreq.clear
          xrows = conn.instance_variable_get(:@rh_xreq_rows)
          xrows[0] = 0 unless xrows.nil?
          xbytes = conn.instance_variable_get(:@rh_xreq_bytes)
          xbytes[0] = 0 unless xbytes.nil?
          conn.instance_variable_set(:@rh_xreq_dv, dv)
          conn.instance_variable_set(:@rh_xreq_wgen, wgen)
          conn.instance_variable_set(:@rh_xreq_local_wgen, lwgen)
          holder = Fiber[:rh_qcache]
          holder[1] = Object.new unless holder.nil?
          @qc_write_epoch = Object.new
          Fiber[:rh_qcache_xreq_new] = nil
          Fiber[:rh_qcache_xreq_seen] = nil
        end
      end
    end
  end

  def self.end_snapshot(conn)
    return unless conn.instance_variable_get(:@rh_snapshot) == :open
    conn.execute("COMMIT")
    conn.instance_variable_set(:@rh_snapshot, :wanted)
    conn.instance_variable_set(:@rh_snapshot_tok, nil)
  end

  # ── Checkpoints off the request path ──
  #
  # In WAL mode a write appends to the -wal file, and a checkpoint copies
  # it back into the database. SQLite's default runs one inside whichever
  # COMMIT pushes the log past 1,000 pages: that request pays for the
  # copy and an fsync (10-20 ms in the once-campfire port's measurements,
  # on about every 30th post — the p99). Under steady writes the log can
  # also never empty, because a checkpoint can only copy frames no reader
  # still needs.
  #
  # The server boot calls `checkpoint_in_background!`. Each serving
  # process then turns automatic checkpoints off on its pooled
  # connections and runs one thread with its own connection: PASSIVE
  # (copy what it can, wait on nobody) every CHECKPOINT_INTERVAL, and
  # RESTART once the log passes CHECKPOINT_RESTART_FRAMES, which makes
  # the next writer start the log from the beginning so the file stops
  # growing. RESTART holds the write permit, so in-process writers queue
  # behind it rather than meeting SQLITE_BUSY.
  #
  # Started from the first lease, not from boot, because a clustered
  # Puma boots the app in a master that forks and never serves: a thread
  # does not survive `fork`, and the master has no writes to checkpoint.
  # Tests, scripts and the console never ask, and keep SQLite's default.
  CHECKPOINT_INTERVAL = 0.25
  CHECKPOINT_RESTART_FRAMES = 8192 # ~32 MB of 4 KB pages
  # Cap failure noise: the loop keeps its 250 ms cadence (no Campfire-style
  # backoff that slows copying), but a stuck disk / permission / corruption
  # path must not stay completely silent either. One warn per interval.
  CHECKPOINT_WARN_INTERVAL = 30.0

  def self.checkpoint_in_background!
    @checkpoint_wanted = true
  end

  # CHECKPOINTS IN A PROCESS THAT SERVES NOTHING, for a server that can
  # run one (falcon.rb). A checkpoint runs inside SQLite holding the GVL,
  # so the thread above freezes its whole process while it copies the
  # WAL and syncs, and its RESTART holds that process's write permit.
  # Under Falcon a process is one event loop with all of its requests on
  # it: the worker that won the checkpoint lock had half of the POST
  # cell's stalls on the bench box (2026-10-15), and with no checkpointer
  # at all the POST p99 fell to Puma's. Serving processes call this
  # instead: their connections still leave checkpoints to someone else
  # (wal_autocheckpoint=0), and no thread starts. The server runs
  # `run_checkpointer` in a process of its own and restarts it if it dies.
  def self.checkpoint_in_own_process!
    @checkpoint_wanted = true
    @checkpoint_external = true
  end

  # The checkpoint loop on the calling thread; it does not return. Takes
  # the same flock as the per-worker thread, so it is still the only
  # checkpointer. Nothing to do for a database with no file.
  def self.run_checkpointer
    path = @path
    return if path.nil? || path == ":memory:" || path.start_with?("file:")
    checkpoint_loop(path)
  end

  # Rate-limited visibility for checkpoint_loop failures. Resets the
  # suppress window only by time, not by success — a later success simply
  # stops calling this. Private: the loop is the only production caller;
  # tests reach it via `send`.
  def self.warn_checkpoint_failure(error)
    now = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    last = @checkpoint_warn_at
    return if last && (now - last) < CHECKPOINT_WARN_INTERVAL
    @checkpoint_warn_at = now
    begin
      warn "[db] WAL checkpoint failed: #{error.class}: #{error.message}"
    rescue StandardError
      # A failing warning sink must not kill the checkpointer thread —
      # wal_autocheckpoint is already 0 on serving connections.
      nil
    end
  end
  private_class_method :warn_checkpoint_failure

  def self.prepare_for_checkpointer(conn)
    if @checkpoint_external
      path = @path
      return if path.nil? || path == ":memory:" || path.start_with?("file:")
    else
      start_checkpointer if @checkpointer_pid != Process.pid
      return if @checkpointer_pid != Process.pid
    end
    return if conn.instance_variable_get(:@rh_manual_checkpoint)
    conn.execute("PRAGMA wal_autocheckpoint=0")
    conn.instance_variable_set(:@rh_manual_checkpoint, true)
  end

  def self.start_checkpointer
    @mutex.synchronize do
      return if @checkpointer_pid == Process.pid
      # Only a database file has a WAL to checkpoint.
      path = @path
      return if path.nil? || path == ":memory:" || path.start_with?("file:")
      @checkpointer_pid = Process.pid
      Thread.new { checkpoint_loop(path) }
    end
  end

  # One checkpointer across WEB_CONCURRENCY / Resque siblings (the bit
  # Campfire once-campfire#319 adds on top of the same PASSIVE loop).
  # Without a flock every forked worker runs its own 250ms PASSIVE and
  # they contend on the WAL; with it, losers skip the tick. Lock file
  # sits next to the database so each file-backed DB has its own.
  def self.checkpoint_lock_path(path)
    File.join(File.dirname(path), ".#{File.basename(path)}.wal_checkpoint.lock")
  end

  # File on acquire, `:busy` when another process holds the flock, `nil`
  # when the lock file cannot be used (mkdir/open/flock error). Callers
  # skip only on `:busy`; `nil` still checkpoints so a broken lock path
  # cannot disable WAL copy after `wal_autocheckpoint=0`.
  def self.try_checkpoint_lock(lock_path)
    file = nil
    FileUtils.mkdir_p(File.dirname(lock_path))
    file = File.open(lock_path, File::RDWR | File::CREAT, 0644)
    if file.flock(File::LOCK_EX | File::LOCK_NB)
      @checkpoint_lock_file = file
      return file
    end
    file.close
    :busy
  rescue StandardError
    begin
      file.close if file && !file.closed?
    rescue StandardError
    end
    nil
  end

  def self.release_checkpoint_lock(file)
    return if file.nil? || !file.is_a?(File)
    begin
      file.flock(File::LOCK_UN)
    ensure
      file.close
      @checkpoint_lock_file = nil if @checkpoint_lock_file.equal?(file)
    end
  rescue StandardError
  end

  def self.checkpoint_loop(path)
    lock_path = checkpoint_lock_path(path)
    # Open can fail (permissions, missing file mid-deploy). Do not let
    # the thread die after prepare_for_checkpointer already set
    # wal_autocheckpoint=0 — warn and retry on the same cadence.
    conn = nil
    until conn
      begin
        conn = SQLite3::Database.new(path)
        conn.busy_handler_timeout = 100
      rescue StandardError => error
        warn_checkpoint_failure(error)
        sleep CHECKPOINT_INTERVAL
      end
    end
    loop do
      # Hold the flock for the whole inner loop (Campfire #319), not
      # per tick: releasing every 250ms lets a sibling overlap a
      # PASSIVE with ours. Losers sleep and retry; a dead winner
      # drops the flock so another worker takes over.
      lock = try_checkpoint_lock(lock_path)
      if lock == :busy
        sleep CHECKPOINT_INTERVAL
        next
      end
      held_error = nil
      begin
        loop do
          sleep CHECKPOINT_INTERVAL
          row = conn.execute("PRAGMA wal_checkpoint(PASSIVE)")[0]
          log_frames = row.nil? ? 0 : row[1].to_i
          if log_frames >= CHECKPOINT_RESTART_FRAMES
            if acquire_permit
              begin
                conn.execute("PRAGMA wal_checkpoint(RESTART)")
              ensure
                release_permit
              end
            end
          end
        end
      rescue StandardError => error
        held_error = error
      ensure
        # Release before warn so a blocked $stderr cannot extend the
        # exclusive flock and delay sibling takeover.
        release_checkpoint_lock(lock)
      end
      # Retry on the next outer pass (same 250 ms cadence). Warn at
      # most once per CHECKPOINT_WARN_INTERVAL so a persistent failure
      # is visible without a multi-contender log storm.
      warn_checkpoint_failure(held_error) if held_error
    end
  end

  # A UNIQUE-index violation is `ActiveRecord::RecordNotUnique`, not
  # whatever this driver raises. Rails' contract is what apps write
  # against — campfire's sign-up rescues it to turn a lost race into a
  # redirect to the login screen, and its first-run screen does the same
  # for two people opening a brand-new install at once. Without the
  # mapping the rescue never matched and the raw driver error reached
  # the dispatcher as a 500.
  #
  # THE TEST IS SQLITE'S OWN MESSAGE, not the driver's exception class,
  # and that is deliberate: "UNIQUE constraint failed: users.
  # email_address" comes out of the engine, so the same string appears
  # in the cruby gem's ConstraintException, in the JDBC SQLException and
  # in `sqlite3_errmsg` under spinel. One rule, three drivers, no
  # per-driver class table to keep in step. (The strict targets carry
  # their own `Db` and their own mapping; this is the ruby-family half.)
  def self.unique_violation?(message)
    message.to_s.include?("UNIQUE constraint failed")
  end

  # Not the driver's own exception: Rails translates every statement error into ActiveRecord's hierarchy (sqlite3_adapter `translate_exception`), keyed on SQLite's own message as `unique_violation?` is.
  def self.raise_statement_error(message, busy)
    raise ActiveRecord::RecordNotUnique, message if unique_violation?(message)
    raise ActiveRecord::NotNullViolation, message if message.include?("NOT NULL constraint failed")
    raise ActiveRecord::InvalidForeignKey, message if message.include?("FOREIGN KEY constraint failed")
    raise ActiveRecord::CheckViolation, message if message.include?("CHECK constraint failed")
    raise ActiveRecord::StatementTimeout, message if busy
    raise ActiveRecord::StatementInvalid, message
  end

  # Prepared-statement cache (roundhouse#12). A SQLite3::Statement is bound
  # to the connection it was prepared on, so the cache lives ON the
  # connection object — and since `with_connection` leases a connection to
  # exactly one thread at a time, the per-connection cache needs no extra
  # lock. A cache hit rewinds the stmt (`reset!`) instead of re-parsing the
  # SQL; `finalize` resets rather than closes, so the stmt stays cached
  # (real `close` runs at pool shutdown). Key is the composed SQL: inlined
  # literals mean id-bearing queries key per-id (fine for the bench;
  # STMT_CACHE_CAP bounds growth, beyond which statements are transient and
  # closed on finalize). With placeholder binding on (roundhouse#12) the
  # key is instead the static shape (`WHERE id = ?`), so id-varying
  # queries share one cached statement.
  # ── per-request SQL query cache (Rails AR query-cache semantics) ──
  # Identical SELECTs within one request replay the first result set;
  # any `exec` (writes ride exec per the Db contract) invalidates.
  # Fiber-local so Puma's thread-per-request can't cross-pollute.
  # Entries capture rows AS CONSUMED plus an eof flag: a point-lookup
  # reader that steps once caches one row + eof=false, and a later
  # consumer wanting more rows promotes to a real re-executed
  # statement (rare). Enabled per-request by the dispatch; nil ⇒ off
  # (tests, scripts) with a single fiber-storage read of overhead.
  _rh_qc_cap_rows_env = ENV["ROUNDHOUSE_QC_CAPTURE_ROWS"].to_i
  QC_CAPTURE_ROWS = _rh_qc_cap_rows_env > 0 ? _rh_qc_cap_rows_env : 256
  _rh_qc_entries_env = ENV["ROUNDHOUSE_QC_MAX_ENTRIES"].to_i
  QC_MAX_ENTRIES = _rh_qc_entries_env > 0 ? _rh_qc_entries_env : 1_024
  _rh_qc_rows_env = ENV["ROUNDHOUSE_QC_MAX_ROWS"].to_i
  QC_MAX_CACHED_ROWS = _rh_qc_rows_env > 0 ? _rh_qc_rows_env : 32_768
  _rh_qc_entry_bytes_env = ENV["ROUNDHOUSE_QC_MAX_ENTRY_BYTES"].to_i
  QC_MAX_ENTRY_BYTES = _rh_qc_entry_bytes_env > 0 ? _rh_qc_entry_bytes_env : (4 * 1024 * 1024)
  _rh_qc_bytes_env = ENV["ROUNDHOUSE_XREQ_QC_MAX_BYTES"].to_i
  QC_MAX_TOTAL_BYTES = _rh_qc_bytes_env > 0 ? _rh_qc_bytes_env : (32 * 1024 * 1024)
  _rh_xreq_sql_env = ENV["ROUNDHOUSE_XREQ_QC_MAX_SQL_BYTES"].to_i
  XREQ_QC_MAX_TOTAL_SQL_BYTES = _rh_xreq_sql_env > 0 ? _rh_xreq_sql_env : 16_384
  XREQ_QC_MAX_TAIL_SQL_BYTES = _rh_xreq_sql_env > 0 ? _rh_xreq_sql_env : 16_384
  # Reject non-deterministic SQL functions unconditionally; SQLite date/time
  # calls are validated by a strict positive allowlist (`xreq_deterministic_datetime_calls?`)
  # so only proven-deterministic column expressions (e.g. `date(created_at, '-10800 seconds')`,
  # `strftime('%H', created_at, '-10800 seconds')`) remain eligible for cross-request caching.
  XREQ_NON_DETERMINISTIC_RE = /\b(?:CURRENT_TIME(?:STAMP)?|CURRENT_DATE|RANDOM|RANDOMBLOB|CHANGES|LAST_INSERT_ROWID|TOTAL_CHANGES|SQLITE_VERSION)\b/i.freeze
  XREQ_DATETIME_CALL_RE = /\b(DATETIME|DATE|TIME|JULIANDAY|STRFTIME|UNIXEPOCH)\s*\(/i.freeze
  XREQ_DATETIME_ANY_CALL_RE = /(?:\b|["`\[])(?:DATETIME|DATE|TIME|JULIANDAY|STRFTIME|UNIXEPOCH)(?:\b|["`\]])(?:\s|\/\*.*?\*\/|--[^\n]*\n)*\(/im.freeze
  XREQ_QUOTED_DATETIME_CALL_RE = /["`\[](?:DATETIME|DATE|TIME|JULIANDAY|STRFTIME|UNIXEPOCH)["`\]](?:\s|\/\*.*?\*\/|--[^\n]*\n)*\(/im.freeze
  XREQ_SQL_COMMENT_RE = /--|\/\*/.freeze
  XREQ_SAFE_COL_REF_RE = /\A(?:"[A-Za-z_][A-Za-z0-9_]*"|[A-Za-z_][A-Za-z0-9_]*)(?:\.(?:"[A-Za-z_][A-Za-z0-9_]*"|[A-Za-z_][A-Za-z0-9_]*))?\z/.freeze
  XREQ_SAFE_STRFTIME_FMT_RE = /\A'[A-Za-z0-9%:_\/T \-+.]*'\z/.freeze
  XREQ_SAFE_DT_MODIFIER_RE = /\A'(?:[+-]?\d+(?:\.\d+)?\s+(?:years?|months?|days?|hours?|minutes?|seconds?)|start of (?:month|year|day))'\z/i.freeze
  XREQ_ATTACHED_SCHEMA_RE = /\b(?:FROM|JOIN)\s+(?:["`\[][^"`\]]+["`\]]|\w+)\s*\./i.freeze

  def self.in_read_snapshot?
    conn = (@pool.nil? && Fiber[:db_handle].nil?) ? nil : current_dbh
    !conn.nil? && !conn.closed? && conn.instance_variable_get(:@rh_snapshot) == :open
  end

  def self.read_snapshot_token
    conn = (@pool.nil? && Fiber[:db_handle].nil?) ? nil : current_dbh
    return nil if conn.nil? || conn.closed? || !conn.instance_variable_get(:@rh_snapshot).equal?(:open)
    conn.instance_variable_get(:@rh_snapshot_tok)
  end

  def self.current_data_version_handle
    conn = (@pool.nil? && Fiber[:db_handle].nil?) ? nil : current_dbh
    return nil if conn.nil? || conn.closed?
    conn
  end

  def self.current_data_version
    conn = (@pool.nil? && Fiber[:db_handle].nil?) ? nil : current_dbh
    return nil if conn.nil? || conn.closed?
    conn.fixed_statement_first_value("PRAGMA data_version")
  end

  def self.xreq_qcache_enabled?
    cached = @xreq_qcache_enabled
    return cached unless cached.nil?
    path = @path
    return false if path.nil? || path == ":memory:" || path.start_with?("file:")
    env_flag = ENV["ROUNDHOUSE_XREQ_QCACHE"]
    if env_flag && !env_flag.empty?
      v = env_flag.strip.downcase
      enabled = v != "0" && v != "false" && v != "off"
    else
      enabled = !(defined?(Rails) && Rails.respond_to?(:env_name) && Rails.env_name.to_s == "test")
    end
    if defined?(Rails) && Rails.respond_to?(:env_name) && Rails.env_name.to_s == "production"
      @xreq_qcache_enabled = enabled
    end
    enabled
  end

  def self.xreq_connection_views_re(conn)
    return false if conn.nil? || conn.closed?
    sv = conn.fixed_statement_first_value("PRAGMA schema_version")
    if conn.instance_variable_get(:@rh_xreq_views_sv) == sv
      return conn.instance_variable_get(:@rh_xreq_views_re)
    end
    rows = conn.execute("SELECT name FROM sqlite_master WHERE type = 'view'")
    re = if rows.empty?
      false
    else
      alts = []
      rows.each do |r|
        raw = r[0].to_s.b
        alts << Regexp.escape(raw)
        if raw.include?('"'.b)
          alts << Regexp.escape(raw.gsub('"'.b, '""'.b))
        end
      end
      Regexp.new("(?<![A-Za-z0-9_])(?:" + alts.join("|") + ")(?![A-Za-z0-9_])".b, Regexp::IGNORECASE).freeze
    end
    conn.instance_variable_set(:@rh_xreq_views_sv, sv)
    conn.instance_variable_set(:@rh_xreq_views_re, re)
    re
  end

  def self.xreq_deterministic_datetime_calls?(sql_b)
    return false if XREQ_SQL_COMMENT_RE.match?(sql_b)
    return false if XREQ_QUOTED_DATETIME_CALL_RE.match?(sql_b)
    pos = 0
    matched = 0
    while (m = XREQ_DATETIME_CALL_RE.match(sql_b, pos))
      matched += 1
      fn = m[1].downcase
      open_end = m.end(0)
      close_idx = sql_b.byteindex(")", open_end)
      return false if close_idx.nil?
      inner = sql_b.byteslice(open_end, close_idx - open_end)
      return false if inner.include?("(") || inner.include?(")")
      args = inner.split(",").map(&:strip)
      return false if args.empty? || args.any?(&:empty?)
      if fn == "strftime"
        return false if args.length < 2
        return false unless XREQ_SAFE_STRFTIME_FMT_RE.match?(args[0])
        return false unless XREQ_SAFE_COL_REF_RE.match?(args[1])
        i = 2
      else
        return false unless XREQ_SAFE_COL_REF_RE.match?(args[0])
        i = 1
      end
      while i < args.length
        return false unless XREQ_SAFE_DT_MODIFIER_RE.match?(args[i])
        i += 1
      end
      pos = close_idx + 1
    end
    matched > 0
  end

  def self.xreq_cacheable_sql?(sql, conn = nil, views_re = nil)
    sz = sql.bytesize
    return false if sz > XREQ_QC_MAX_TOTAL_SQL_BYTES
    sql_b = sql.b
    return false unless sql.start_with?("SELECT ") || sql.start_with?("WITH ") || STMT_CACHE_SELECT_RE.match?(sql_b)
    from_idx = sql.byteindex(" FROM ")
    tail = from_idx ? (sz - from_idx) : sz
    return false if tail > XREQ_QC_MAX_TAIL_SQL_BYTES
    return false if defined?(SqlFunctions)
    return false if XREQ_NON_DETERMINISTIC_RE.match?(sql_b)
    return false if XREQ_DATETIME_ANY_CALL_RE.match?(sql_b) && !xreq_deterministic_datetime_calls?(sql_b)
    return false if XREQ_ATTACHED_SCHEMA_RE.match?(sql_b)
    if views_re.nil? && !conn.nil?
      views_re = xreq_connection_views_re(conn)
    end
    if views_re
      return false if views_re.match?(sql_b)
    end
    true
  end

  def self.clear_xreq_qcache!
    @xreq_qcache_enabled = nil
    conn = (@pool.nil? && Fiber[:db_handle].nil?) ? nil : current_dbh
    if conn && !conn.closed?
      xreq = conn.instance_variable_get(:@rh_xreq_qcache)
      xreq.clear unless xreq.nil?
      xrows = conn.instance_variable_get(:@rh_xreq_rows)
      xrows[0] = 0 unless xrows.nil?
      xbytes = conn.instance_variable_get(:@rh_xreq_bytes)
      xbytes[0] = 0 unless xbytes.nil?
      conn.instance_variable_set(:@rh_local_write_gen, conn.instance_variable_get(:@rh_local_write_gen).to_i + 1)
    end
    @write_generation = write_generation + 1
    Fiber[:__rh_peer_batches] = nil
    Fiber[:__rh_peer_shared_batches] = nil
    Fiber[:__rh_peer_map] = nil
    Fiber[:__rh_assoc_cache] = nil
    nil
  end

  def self.query_cache_begin
    # The partial replays stay registered: `uncached` and `exec_params`
    # turn the cache back on inside the same request, and a later write
    # must still reach them. A lease's end drops an abandoned request's
    # (`release_open_statements`).
    # Materialize lazily on the first query (`own_qcache`) so 0-query
    # requests (e.g. health checks) execute zero SQLite pragmas and
    # allocate zero cache/generation objects. Store state in a shared
    # mutable Array holder `[cache_or_lazy, gen, rows_box, bytes_box]` so
    # child fibers/threads created before materialization still invalidate
    # the parent's cache on write.
    Fiber[:rh_qcache_owner] = Fiber.current
    Fiber[:rh_qcache] = [:lazy, nil, nil, nil]
    Fiber[:rh_qcache_xreq_conn] = nil
    Fiber[:rh_qcache_xreq_new] = nil
    Fiber[:rh_qcache_xreq_seen] = nil
    nil
  end

  def self.materialize_qcache(holder)
    conn = if !defined?(SqlFunctions) && xreq_qcache_enabled? && @query_log.nil? && (!@pool.nil? || !Fiber[:db_handle].nil?)
      current_dbh
    end
    if !conn.nil? && !conn.closed? && !(conn.transaction_active? && conn.instance_variable_get(:@rh_snapshot) != :open) && !conn.instance_variable_get(:@rh_has_attached_db)
      xreq = conn.instance_variable_get(:@rh_xreq_qcache)
      if xreq.nil? && conn.execute("PRAGMA database_list").any? { |r| r[1] != "main" && r[1] != "temp" }
        conn.instance_variable_set(:@rh_has_attached_db, true)
      else
        # If a read snapshot is wanted for this request, open and pin it once
        # right here before checking `PRAGMA data_version` so the immediately
        # following `begin_snapshot` is a no-op instead of running a second
        # `PRAGMA data_version` on every warm GET request.
        if conn.instance_variable_get(:@rh_snapshot) == :wanted && !conn.transaction_active?
          conn.execute("BEGIN")
          conn.instance_variable_set(:@rh_snapshot, :open)
          tok = (@rh_snapshot_seq = (@rh_snapshot_seq || 0) + 1)
          conn.instance_variable_set(:@rh_snapshot_tok, tok)
          conn.fixed_statement_first_value("SELECT 1 FROM sqlite_master LIMIT 1")
        end
        dv = conn.fixed_statement_first_value("PRAGMA data_version")
        wgen = write_generation
        lwgen = conn.instance_variable_get(:@rh_local_write_gen).to_i
        if xreq.nil?
          xreq = {}
          xrows = [0]
          xbytes = [0]
          conn.instance_variable_set(:@rh_xreq_qcache, xreq)
          conn.instance_variable_set(:@rh_xreq_rows, xrows)
          conn.instance_variable_set(:@rh_xreq_bytes, xbytes)
          conn.instance_variable_set(:@rh_xreq_dv, dv)
          conn.instance_variable_set(:@rh_xreq_wgen, wgen)
          conn.instance_variable_set(:@rh_xreq_local_wgen, lwgen)
        else
          xrows = conn.instance_variable_get(:@rh_xreq_rows)
          xbytes = conn.instance_variable_get(:@rh_xreq_bytes)
          if conn.instance_variable_get(:@rh_xreq_dv) != dv ||
             conn.instance_variable_get(:@rh_xreq_wgen) != wgen ||
             conn.instance_variable_get(:@rh_xreq_local_wgen) != lwgen
            xreq.clear
            xrows[0] = 0
            xbytes[0] = 0
            conn.instance_variable_set(:@rh_xreq_dv, dv)
            conn.instance_variable_set(:@rh_xreq_wgen, wgen)
            conn.instance_variable_set(:@rh_xreq_local_wgen, lwgen)
          end
        end
        holder[0] = xreq
        holder[1] = Object.new
        holder[2] = xrows
        holder[3] = xbytes
        Fiber[:rh_qcache_xreq_conn] = conn
        Fiber[:rh_qcache_xreq_new] = nil
        Fiber[:rh_qcache_xreq_seen] = nil
        return xreq
      end
    end
    qcache = {}
    holder[0] = qcache
    # Shared via holder: a child thread copies the holder reference, so its write reaches this fiber's cache and captures.
    holder[1] = Object.new
    holder[2] = [0]
    holder[3] = [0]
    Fiber[:rh_qcache_xreq_conn] = nil
    Fiber[:rh_qcache_xreq_new] = nil
    Fiber[:rh_qcache_xreq_seen] = nil
    qcache
  end

  def self.xreq_lookup(qcache, conn, key)
    hit = qcache[key]
    return nil if hit.nil?
    return hit unless conn.equal?(Fiber[:rh_qcache_xreq_conn])
    return hit if conn.instance_variable_get(:@rh_snapshot) == :open
    seen = Fiber[:rh_qcache_xreq_seen]
    return hit if !seen.nil? && seen.key?(key)
    dv = conn.fixed_statement_first_value("PRAGMA data_version")
    wgen = write_generation
    lwgen = conn.instance_variable_get(:@rh_local_write_gen).to_i
    if conn.instance_variable_get(:@rh_xreq_dv) != dv ||
       conn.instance_variable_get(:@rh_xreq_wgen) != wgen ||
       conn.instance_variable_get(:@rh_xreq_local_wgen) != lwgen
      qcache.clear
      xrows = conn.instance_variable_get(:@rh_xreq_rows)
      xrows[0] = 0 unless xrows.nil?
      xbytes = conn.instance_variable_get(:@rh_xreq_bytes)
      xbytes[0] = 0 unless xbytes.nil?
      conn.instance_variable_set(:@rh_xreq_dv, dv)
      conn.instance_variable_set(:@rh_xreq_wgen, wgen)
      conn.instance_variable_set(:@rh_xreq_local_wgen, lwgen)
      holder = Fiber[:rh_qcache]
      holder[1] = Object.new unless holder.nil?
      @qc_write_epoch = Object.new
      Fiber[:rh_qcache_xreq_new] = nil
      Fiber[:rh_qcache_xreq_seen] = nil
      return nil
    end
    (seen || (Fiber[:rh_qcache_xreq_seen] = {}))[key] = true
    hit
  end

  # This fiber's query cache, or nil. Fiber storage is copied into a
  # thread or fiber started from this one, and the copy would share the
  # Hash: the job drain thread, which a request's first job starts, read
  # that request's cache for the life of the process, and only its own
  # writes emptied it. The cache carries the fiber that turned it on, as
  # the partial replays do (`own_partials`); another reads the database.
  # A write is not asked who owns the cache: whoever copied the slot
  # still empties it (`write`), as before.
  def self.own_qcache
    holder = Fiber[:rh_qcache]
    return nil if holder.nil? || !Fiber[:rh_qcache_owner].equal?(Fiber.current)
    qc = holder[0]
    qc.equal?(:lazy) ? materialize_qcache(holder) : qc
  end
  # Whether a statement's SQL writes, for one prepared rather than run
  # through `Db.write`. The Spinel shim asks SQLite (`sqlite3_stmt_readonly`);
  # these bindings do not expose it, so the leading verb decides (past any
  # leading comments), and for a CTE the verb after its definitions.
  QC_LEADING_TRIVIA = %r{\A(?:\s+|/\*.*?\*/|--[^\n]*(?:\n|\z))*}m
  # Atomic, unlike QC_LEADING_TRIVIA: more follows it here, and backtracking over a long run of spaces is exponential.
  SQL_TRIVIA = %r{(?>(?:\s+|/\*.*?\*/|--[^\n]*(?:\n|\z))*)}m
  TXN_WORD = /\A#{SQL_TRIVIA}(BEGIN|COMMIT|END|ROLLBACK|SAVEPOINT|RELEASE)\b/i
  ROLLBACK_TO = /\A#{SQL_TRIVIA}ROLLBACK\b#{SQL_TRIVIA}(?:TRANSACTION\b#{SQL_TRIVIA})?TO\b/i

  def self.txn_word(sql)
    # Bytes: a bound value may hold invalid UTF-8, which a regexp refuses.
    raw = sql.to_s.b
    word = raw[TXN_WORD, 1]
    return nil if word.nil?
    word = word.upcase
    word == "ROLLBACK" && raw.match?(ROLLBACK_TO) ? "ROLLBACK TO" : word
  end

  QC_WRITE_VERB = /\A(INSERT|UPDATE|DELETE|REPLACE|CREATE|DROP|ALTER|ROLLBACK)\b/i
  # Quoted literals, quoted identifiers and comments, whose words are not verbs.
  QC_NOT_SQL_WORDS = %r{'(?:[^']|'')*'|"(?:[^"]|"")*"|`[^`]*`|\[[^\]]*\]|/\*.*?\*/|--[^\n]*}m

  def self.write_sql?(sql)
    return false if sql.is_a?(String) && sql.start_with?("SELECT ")
    raw = sql.to_s
    raw = raw.b unless raw.valid_encoding?
    s = raw.sub(QC_LEADING_TRIVIA, "")
    return true if s.match?(QC_WRITE_VERB)
    return false if !s.match?(/\AWITH\b/i)
    # A CTE's own statement is the first verb outside its parenthesised
    # definitions; a DML word inside them (or a `REPLACE()` call) is not it.
    depth = 0
    s.gsub(QC_NOT_SQL_WORDS, " ").scan(/[()]|[[:alnum:]_$]+/) do |tok|
      if tok == "("
        depth += 1
      elsif tok == ")"
        depth -= 1
      elsif depth == 0
        verb = tok.upcase
        return %w[INSERT UPDATE DELETE REPLACE].include?(verb) if %w[SELECT VALUES INSERT UPDATE DELETE REPLACE].include?(verb)
      end
    end
    false
  end

  # A prepared write (a ROLLBACK too) first completes this fiber's partial
  # replays and marks the ones reading on from an open statement stale, and
  # empties the query cache, as `Db.write` does.
  def self.note_prepared_write(sql)
    is_write = write_sql?(sql)
    if is_write
      Fiber[:rh_exec_rowid] = nil
      Fiber[:rh_exec_changes] = nil
    end
    return nil if !is_write
    note_data_write(sql)
    partials = own_partials(false)
    if !partials.nil? && !partials.empty?
      # A ROLLBACK runs even when a completion fails, as through `Db.write`.
      raw = sql.to_s
      raw = raw.b unless raw.valid_encoding?
      complete_before_write(raw.sub(QC_LEADING_TRIVIA, ""))
    end
    empty_query_cache
    nil
  end


  def self.query_cache_end
    complete_partial_replays
  ensure
    conn = Fiber[:rh_qcache_xreq_conn]
    holder = Fiber[:rh_qcache]
    qcache = holder.nil? ? nil : holder[0]
    if !conn.nil? && !qcache.nil? && !qcache.equal?(:lazy) && !conn.closed? && qcache.equal?(conn.instance_variable_get(:@rh_xreq_qcache))
      xrows = conn.instance_variable_get(:@rh_xreq_rows)
      xbytes = conn.instance_variable_get(:@rh_xreq_bytes)
      if conn.transaction_active? && conn.instance_variable_get(:@rh_snapshot) != :open
        qcache.clear
        xrows[0] = 0 unless xrows.nil?
        xbytes[0] = 0 unless xbytes.nil?
      elsif (added = Fiber[:rh_qcache_xreq_new])
        views_re = xreq_connection_views_re(conn)
        i = 0
        n = added.length
        while i < n
          sql = added[i]
          hit = qcache[sql]
          if !hit.nil? && (!hit[:eof] || hit[:rows].nil? || hit[:rows].length > QC_CAPTURE_ROWS || !xreq_cacheable_sql?(sql, nil, views_re))
            qcache.delete(sql)
            if xrows && hit[:rows]
              r = xrows[0] - hit[:rows].length
              xrows[0] = r > 0 ? r : 0
            end
            if xbytes
              b = xbytes[0] - hit[:bytes].to_i
              xbytes[0] = b > 0 ? b : 0
            end
          end
          i += 1
        end
      end
    end
    # Off even when a completion raised, as the Spinel shim's `qc_end`.
    Fiber[:rh_qcache] = nil
    Fiber[:rh_qcache_xreq_conn] = nil
    Fiber[:rh_qcache_xreq_new] = nil
    Fiber[:rh_qcache_xreq_seen] = nil
    Fiber[:__rh_peer_batches] = nil
    Fiber[:__rh_peer_shared_batches] = nil
    Fiber[:__rh_peer_pins] = nil
    Fiber[:__rh_assoc_cache] = nil
  end

  def self.qc_generation
    holder = Fiber[:rh_qcache]
    holder.nil? ? nil : holder[1]
  end

  # The slots, not `own_qcache`: a write by a fiber or thread the request started must reach the request's cache too.
  def self.empty_query_cache
    @qc_write_epoch = Object.new
    holder = Fiber[:rh_qcache]
    qcache = nil
    if !holder.nil?
      # A new object, not a count: two threads adding to one count can lose a write.
      holder[1] = Object.new
      qcache = holder[0]
      qcache.clear unless qcache.nil? || qcache.equal?(:lazy)
      qc_rows = holder[2]
      qc_rows[0] = 0 unless qc_rows.nil?
      qc_bytes = holder[3]
      qc_bytes[0] = 0 unless qc_bytes.nil?
    end
    Fiber[:rh_qcache_xreq_new] = nil
    Fiber[:rh_qcache_xreq_seen] = nil
    Fiber[:__rh_peer_batches] = nil
    Fiber[:__rh_peer_shared_batches] = nil
    Fiber[:__rh_peer_pins] = nil
    Fiber[:__rh_assoc_cache] = nil
    conn = (!@pool.nil? || !Fiber[:db_handle].nil?) ? current_dbh : nil
    if conn && !conn.closed?
      xreq = conn.instance_variable_get(:@rh_xreq_qcache)
      if !xreq.nil?
        xreq.clear unless xreq.equal?(qcache)
        xrows = conn.instance_variable_get(:@rh_xreq_rows)
        xrows[0] = 0 unless xrows.nil?
        xbytes = conn.instance_variable_get(:@rh_xreq_bytes)
        xbytes[0] = 0 unless xbytes.nil?
      end
      conn.instance_variable_set(:@rh_local_write_gen, conn.instance_variable_get(:@rh_local_write_gen).to_i + 1)
    end
  end

  # A replay handle over a cached result. One whose result is partial (the
  # first consumer stopped early) would re-run its SQL once its consumer
  # passes the captured rows; it is kept so `complete_partial_replays` can
  # read the rest first.
  def self.replay_handle(hit, sql)
    handle = StmtHandle.new(nil, false, nil, sql, hit, 0)
    own_partials(true) << handle if !hit[:eof]
    handle
  end

  # The fiber's own partial replays. Fiber storage is inherited by child
  # fibers and threads as a shallow copy, so the list carries the fiber
  # that made it: another fiber starts its own and never completes,
  # removes or reads these.
  def self.own_partials(create)
    reg = Fiber[:rh_qc_partials]
    return reg[1] if !reg.nil? && reg[0].equal?(Fiber.current)
    return nil if !create
    reg = [Fiber.current, []]
    Fiber[:rh_qc_partials] = reg
    reg[1]
  end

  # A ROLLBACK runs even when a partial replay's completion fails: the
  # transaction must end. The replays that could not read their rows
  # refuse to re-run instead (they would skip rows by count).
  def self.complete_before_write(sql)
    complete_partial_replays
    mark_live_replays_stale
  rescue StandardError
    raise if !sql.to_s.sub(QC_LEADING_TRIVIA, "").upcase.start_with?("ROLLBACK")
    partials = own_partials(false)
    partials.each { |h| h.stale = true } if !partials.nil?
    Fiber[:rh_qc_partials] = nil
    nil
  end


  # A partial replay that re-ran its SQL after a write, or after a block
  # the cache is off for, would skip rows by count and drop or repeat
  # rows. Rails' read already holds its rows, so before either each such
  # replay reads the rest of its rows now; the captured ones stay as
  # captured (#2475).
  # Rows a completion reads for one partial replay, as the Spinel shim's
  # `QC_COMPLETE_ROWS`. Past them the replay goes on from the open stmt,
  # so a large result is not copied.
  QC_COMPLETE_ROWS = 256

  def self.complete_partial_replays
    partials = own_partials(false)
    return nil if partials.nil?
    # A handle leaves the list once its rows are read (or it is done), so
    # one that raises keeps itself and every later one for a retried write.
    # One left reading from an open stmt stays, for a write to mark stale.
    i = 0
    while i < partials.length
      handle = partials[i]
      if handle.read_ahead
        # It took over a completion's open stmt: it stays on the list while
        # that stmt is open, so a later write still marks it stale.
        if handle.stmt.nil?
          partials.delete_at(i)
        else
          i += 1
        end
        next
      end
      hit = handle.replay
      if hit.nil? || hit[:eof] || handle.done || handle.closed
        partials.delete_at(i)
        next
      end
      if handle.live
        i += 1
        next
      end
      conn = current_dbh
      begin_snapshot(conn)
      stmt = nil
      keep = false
      rows = hit[:rows].dup
      begin
        stmt = conn.prepare(handle.sql)
        row = stmt.step
        skipped = 0
        while !row.nil? && skipped < hit[:rows].length
          skipped += 1
          row = stmt.step
        end
        while !row.nil? && rows.length < QC_COMPLETE_ROWS
          rows << dup_row_strings(row)
          row = stmt.step
        end
        keep = !row.nil?
      rescue SQLite3::Exception => e
        Db.raise_statement_error(e.message, e.is_a?(SQLite3::BusyException))
      ensure
        stmt.close if !stmt.nil? && !keep
      end
      handle.replay = { rows: rows, names: hit[:names], types: hit[:types], eof: !keep, sql: hit[:sql], bytes: hit[:bytes].to_i, has_strings: true }
      if keep
        # The stmt is left on the row after them; the connection's open set
        # owns it until the replay takes it over or is finalized.
        open = open_statements(conn)
        live = StmtHandle.new(stmt, false, open, handle.sql)
        live.row = row
        open[stmt] = live
        handle.live = live
        i += 1
      else
        partials.delete_at(i)
      end
    end
    nil
  end

  # A write crosses each replay going on from an open stmt: SQLite leaves
  # that stmt's view of the write undefined, so the replay raises when it
  # next needs the stmt, as on the Spinel shim.
  def self.mark_live_replays_stale
    partials = own_partials(false)
    partials.each { |h| h.stale = true if h.live || h.read_ahead } if !partials.nil?
    nil
  end

  # Is the replay cache on for this fiber? (`ActiveRecord::Base.uncached`)
  def self.query_cache_enabled?
    qcache = Fiber[:rh_qcache]
    !qcache.nil? && Fiber[:rh_qcache_owner].equal?(Fiber.current)
  end

  # Statement identity => owning handle, on the leased connection. This
  # protects both cache hits and eviction, starting before the first step.
  def self.open_statements(conn)
    open = conn.instance_variable_get(:@rh_open)
    if open.nil?
      open = {}.compare_by_identity
      conn.instance_variable_set(:@rh_open, open)
    end
    open
  end

  # Abandoned handles must not publish a partial replay capture. Called
  # before checkin (including exceptions) and before pool shutdown.
  def self.release_open_statements(conn)
    # The lease ends: replays it left partial are abandoned with it.
    Fiber[:rh_qc_partials] = nil
    open = conn.instance_variable_get(:@rh_open)
    error = nil
    open.each_value do |entry|
      begin
        release_statement(entry, conn)
      rescue StandardError => e
        error ||= e
      end
    end unless open.nil?
    raise error if error
  end

  def self.prepare(sql)
    check_writable!(sql)
    return prepare_marked(sql) if sql.include?("\x01")
    prepare_plain(sql)
  rescue SQLite3::Exception => e
    Db.raise_statement_error(e.message, e.is_a?(SQLite3::BusyException))
  end

  # Prepare without re-entering prepare_marked. After lift_binds, the
  # bound/inline SQL may still contain \x01 inside string literals
  # (bind_literal leaves such values unmarked); those bytes are data,
  # not marks, and must reach SQLite intact.
  def self.prepare_plain(sql)
    if !@secondary_pools.empty? && (sec = _active_secondary_pool(sql))
      return sec.prepare(sql)
    end
    # A `?`-bearing SQL string is a placeholder query (roundhouse#12):
    # its result depends on the runtime binds set AFTER prepare, which
    # aren't in the SQL key — so it must NOT participate in the
    # result-replay query cache (replaying would serve one bind value's
    # rows for another). The prepared-statement cache below still keys on
    # the shared shape, which is the whole point. (Heuristic: a literal
    # value containing `?` would also skip qcache — a safe miss, never a
    # wrong result.)
    parameterized = sql.include?("?")
    qcache = own_qcache
    conn = current_dbh
    begin_snapshot(conn)
    if !qcache.nil? && !parameterized && (hit = xreq_lookup(qcache, conn, sql))
      # A replay is not a round trip, and `capture_sql` does not count
      # it — the same rule as Rails' SQLCounter, which skips CACHE
      # events, and as the spinel lane's `Db.prepare`.
      if sql_instrumenting? && ActiveSupport::Notifications.respond_to?(:sql_cached)
        ActiveSupport::Notifications.sql_cached(sql)
      end
      return replay_handle(hit, sql)
    end
    @query_log.push(LOGGED_TRANSACTION_SQL.fetch(sql, sql)) unless @query_log.nil?
    t0 = sql_instrumenting? ? Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) : nil
    cache = conn.instance_variable_get(:@rh_stmt_cache)
    if cache.nil?
      cache = {}
      conn.instance_variable_set(:@rh_stmt_cache, cache)
      # Recency apart from the cache: statement => its SQL, by identity,
      # least recently used first. A hit moves one pointer-keyed entry
      # instead of deleting and re-inserting the SQL text in `cache`.
      conn.instance_variable_set(:@rh_stmt_recent, {}.compare_by_identity)
      conn.instance_variable_set(:@rh_stmt_sizes, {}.compare_by_identity)
      conn.instance_variable_set(:@rh_stmt_bytes, 0)
    end
    recent = conn.instance_variable_get(:@rh_stmt_recent)
    sizes = conn.instance_variable_get(:@rh_stmt_sizes)
    if sizes.nil?
      sizes = {}.compare_by_identity
      conn.instance_variable_set(:@rh_stmt_sizes, sizes)
    end
    open = conn.instance_variable_get(:@rh_open) || open_statements(conn)
    stmt = cache[sql]
    # Asked only of a statement not held, and never held: run again, it would change the schema unseen.
    ddl = stmt.nil? && sql.start_with?(*DDL_STARTS)
    forget_statements(conn) if ddl
    if ddl || !stmt_cacheable_sql?(sql)
      begin
        stmt = conn.prepare(sql)
      rescue StandardError
        if t0 && defined?(ActiveSupport::Notifications) && ActiveSupport::Notifications.respond_to?(:sql)
          ActiveSupport::Notifications.sql(LOGGED_TRANSACTION_SQL.fetch(sql, sql), (Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) - t0) / 1_000_000_000.0)
        end
        raise
      end
      cached = false
    else
      cached = true
      if !stmt.nil? && open.key?(stmt)
        # A nested reader of this shape needs its own cursor and bindings.
        begin
          stmt = conn.prepare(sql)
        rescue StandardError
          if t0 && defined?(ActiveSupport::Notifications) && ActiveSupport::Notifications.respond_to?(:sql)
            ActiveSupport::Notifications.sql(LOGGED_TRANSACTION_SQL.fetch(sql, sql), (Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) - t0) / 1_000_000_000.0)
          end
          raise
        end
        cached = false
      elsif stmt.nil?
        begin
          stmt = conn.prepare(sql)
        rescue StandardError
          if t0 && defined?(ActiveSupport::Notifications) && ActiveSupport::Notifications.respond_to?(:sql)
            ActiveSupport::Notifications.sql(LOGGED_TRANSACTION_SQL.fetch(sql, sql), (Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) - t0) / 1_000_000_000.0)
          end
          raise
        end
        stmt_bytes = stmt.respond_to?(:memused) ? stmt.memused.to_i : (sql.bytesize * 16)
        stmt_bytes = sql.bytesize if stmt_bytes < sql.bytesize
        total_bytes = conn.instance_variable_get(:@rh_stmt_bytes).to_i
        evict_for_cap = cache.size >= STMT_CACHE_CAP
        while evict_for_cap || (!cache.empty? && total_bytes + stmt_bytes > STMT_CACHE_MAX_TOTAL_BYTES)
          evict_for_cap = false
          # Evict least-recently-used (`recent` is insertion-ordered and
          # hits below re-insert there, so its earliest key is the LRU). Skip
          # any statement still held by an open handle — closing it
          # under a live cursor would break nested prepare patterns. If
          # everything is somehow in use, insert past the cap (soft
          # bound) rather than close a live statement.
          live = nil
          recent.each_key do |candidate|
            next if open.key?(candidate)
            live = candidate
            break
          end
          break if live.nil?
          evicted = live
          evicted_sql = recent.delete(live)
          evicted_bytes = sizes.delete(live)
          cache.delete(evicted_sql)
          total_bytes -= (evicted_bytes || (evicted_sql ? evicted_sql.bytesize : 0))
          total_bytes = 0 if total_bytes < 0
          conn.instance_variable_set(:@rh_stmt_bytes, total_bytes)
          begin
            evicted.close
          rescue StandardError
            # The fresh prepare already succeeded. Own both resources
            # before propagating the eviction error so lease cleanup can
            # close the fresh statement and quarantine a failed evictee.
            open[evicted] = StmtHandle.new(evicted, false, open, evicted_sql) unless evicted.closed?
            open[stmt] = StmtHandle.new(stmt, false, open, sql) unless stmt.closed?
            raise
          end
        end
        cache[sql] = stmt
        recent[stmt] = -sql
        sizes[stmt] = stmt_bytes
        conn.instance_variable_set(:@rh_stmt_bytes, total_bytes + stmt_bytes)
      else
        # Only a successful release makes a statement idle: it is already
        # reset and unbound. Re-insert to record recency (LRU discipline).
        kept = recent.delete(stmt)
        recent[stmt] = kept.nil? ? -sql : kept
      end
    end
    handle = StmtHandle.new(stmt, cached, open, sql)
    handle.sql_spent = Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) - t0 if t0
    open[stmt] = handle
    handle.capture = { rows: [], names: stmt.columns, types: (stmt.respond_to?(:types) ? stmt.types : nil), eof: false, sql: sql, gen: qc_generation, epoch: @qc_write_epoch, bytes: 0, has_strings: false } if !qcache.nil? && !parameterized
    handle
  end

  # A Relation read with its hash-condition values marked for binding
  # (`Relation#bind_literal`). `Relation.lift_binds` answers the SQL
  # with placeholders, which shares the prepared-statement cache by
  # shape, and the key: the same read with the values written in. The
  # request result cache is keyed on that, so a bound read and an inline
  # read of the same rows share an entry, and a partial replay promotes
  # by re-running it. Kind/value pairs follow from index 2 — "i" an
  # integer, "s" a string — one per placeholder, in order.
  def self.prepare_marked(marked)
    binds = ActiveRecord::Relation.lift_binds(marked)
    sql = binds[0].to_s
    key = binds[1].to_s
    return prepare_plain(key) if binds.length <= 2
    primary = @secondary_pools.empty? || _active_secondary_pool(sql).nil?
    qcache = primary ? own_qcache : nil
    conn = primary ? current_dbh : nil
    begin_snapshot(conn) if primary
    cacheable = !qcache.nil? && !key.include?("?")
    if cacheable && (hit = xreq_lookup(qcache, conn, key))
      if sql_instrumenting? && ActiveSupport::Notifications.respond_to?(:sql_cached)
        ActiveSupport::Notifications.sql_cached(key)
      end
      return replay_handle(hit, key)
    end
    handle = prepare_plain(sql)
    i = 2
    while i < binds.length
      if binds[i] == "i"
        bind_int(handle, i / 2, binds[i + 1].to_i)
      else
        bind_text(handle, i / 2, binds[i + 1])
      end
      i += 2
    end
    handle.capture = { rows: [], names: handle.stmt.columns, types: (handle.stmt.respond_to?(:types) ? handle.stmt.types : nil), eof: false, sql: key, gen: qc_generation, epoch: @qc_write_epoch, bytes: 0, has_strings: false } if cacheable
    handle
  end

  # Explicit uncached reads skip statement reuse, but the separate
  # request result cache still applies. Partial replays already promote
  # to a transient statement, which finalize closes.
  def self.prepare_uncached(sql)
    if !@secondary_pools.empty? && (sec = _active_secondary_pool(sql))
      return sec.prepare(sql)
    end
    check_writable!(sql)
    qcache = own_qcache
    conn = current_dbh
    begin_snapshot(conn)
    parameterized = sql.include?("?")
    if !qcache.nil? && !parameterized && (hit = xreq_lookup(qcache, conn, sql))
      if sql_instrumenting? && ActiveSupport::Notifications.respond_to?(:sql_cached)
        ActiveSupport::Notifications.sql_cached(sql)
      end
      return replay_handle(hit, sql)
    end
    @query_log.push(LOGGED_TRANSACTION_SQL.fetch(sql, sql)) unless @query_log.nil?
    t0 = sql_instrumenting? ? Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) : nil
    begin
      stmt = conn.prepare(sql)
    rescue StandardError
      if t0 && defined?(ActiveSupport::Notifications) && ActiveSupport::Notifications.respond_to?(:sql)
        ActiveSupport::Notifications.sql(LOGGED_TRANSACTION_SQL.fetch(sql, sql), (Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) - t0) / 1_000_000_000.0)
      end
      raise
    end
    handle = statement_handle(open_statements(conn), stmt, sql, false, !qcache.nil? && !parameterized)
    handle.sql_spent = Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) - t0 if t0
    handle
  end

  # Transient handles use the same ownership and bounded capture contract.
  # The cached path constructs its handle inline on the query hot path.
  def self.statement_handle(open, stmt, sql, cached, capture_rows)
    handle = StmtHandle.new(stmt, cached, open, sql)
    open[stmt] = handle
    handle.capture = { rows: [], names: stmt.columns, types: (stmt.respond_to?(:types) ? stmt.types : nil), eof: false, sql: sql, gen: qc_generation, epoch: @qc_write_epoch, bytes: 0, has_strings: false } if capture_rows
    handle
  end

  def self._dml_query?(sql)
    return false if sql.is_a?(String) && sql.start_with?("SELECT ")
    return false unless defined?(::SqliteAdapter::DML_QUERY)
    raw = sql.to_s
    raw = raw.b unless raw.valid_encoding?
    raw.match?(::SqliteAdapter::DML_QUERY)
  end

  def self._fetch_rows(sql)
    handle = _dml_query?(sql) ? exec_returning(ActiveRecord::Relation.inline_sql(sql)) : prepare(sql)
    begin
      _fetch_rows_from_handle(handle)
    ensure
      finalize(handle)
    end
  end

  def self._fetch_rows_with_meta(sql)
    handle = _dml_query?(sql) ? exec_returning(ActiveRecord::Relation.inline_sql(sql)) : prepare(sql)
    begin
      cols = _stmt_columns(handle)
      types = _stmt_types(handle)
      rows = _fetch_rows_from_handle(handle)
      [rows, cols, types]
    ensure
      finalize(handle)
    end
  end

  def self._fetch_rows_from_handle(entry)
    if (hit = entry.replay)
      if hit[:eof] && entry.pos == 0
        src = hit[:rows]
        n = src.length
        entry.pos = n
        return [] if n == 0
        out = Array.new(n)
        i = 0
        if hit[:has_strings] == false
          while i < n
            out[i] = src[i].dup
            i += 1
          end
        else
          while i < n
            out[i] = dup_row_strings(src[i])
            i += 1
          end
        end
        return out
      end
      out = []
      out << entry.row while step?(entry)
      return out
    end
    raise ActiveRecord::StatementInvalid, "a cached read crossed a write before it could read its remaining rows; they are no longer defined (see roundhouse #2475)" if entry.stale
    if !entry.stepped
      entry.stepped = true
      note_prepared_write(entry.sql)
    end
    if entry.sql_spent
      entry.step_t0 = Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond)
      rows = entry.stmt.to_a
      entry.sql_spent += Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) - entry.step_t0
      entry.step_t0 = nil
      flush_statement_timing(entry)
    else
      rows = entry.stmt.to_a
      record_prepared_write_meta(entry)
    end
    if (c = entry.capture)
      n = rows.length
      if n > QC_CAPTURE_ROWS
        entry.capture = nil
      else
        captured = Array.new(n)
        total_bytes = 0
        has_strings = false
        exceeded = false
        i = 0
        while i < n
          row = rows[i]
          cols_len = row.length
          row_bytes = 64 + cols_len * 8
          dup_row = row.dup
          j = 0
          while j < cols_len
            v = dup_row[j]
            if v.instance_of?(::String)
              has_strings = true
              row_bytes += 40 + v.bytesize
              dup_row[j] = v.dup unless v.frozen?
            end
            j += 1
          end
          total_bytes += row_bytes
          if total_bytes > QC_MAX_ENTRY_BYTES
            exceeded = true
            break
          end
          captured[i] = dup_row
          i += 1
        end
        if exceeded
          entry.capture = nil
        else
          c[:rows] = captured
          c[:bytes] = total_bytes
          c[:has_strings] = has_strings
          c[:eof] = true
        end
      end
    end
    rows
  rescue StandardError => e
    statement_failed(entry, "step", e)
  end

  def self.step?(handle)
    entry = handle
    if (hit = entry.replay)
      if entry.pos < hit[:rows].length
        src_row = hit[:rows][entry.pos]
        entry.row = hit[:has_strings] == false ? src_row.dup : dup_row_strings(src_row)
        entry.pos += 1
        return true
      end
      return false if hit[:eof]
      if entry.stale
        raise ActiveRecord::StatementInvalid, "a cached read crossed a write before it could read its remaining rows; they are no longer defined (see roundhouse #2475)"
      end
      if (live = entry.live)
        # A completion read ahead and left the stmt on the next row.
        entry.live = nil
        entry.stmt = live.stmt
        entry.open = live.open
        entry.open[live.stmt] = entry
        entry.replay = nil
        entry.promoted = true
        entry.read_ahead = true
        entry.row = live.row
        return true
      end
      # Cached prefix exhausted without eof (original consumer stopped
      # early) — promote to a real transient statement, fast-forwarded
      # past the rows already replayed.
      conn = current_dbh
      begin_snapshot(conn)
      stmt = conn.prepare(entry.sql)
      entry.stmt = stmt
      entry.replay = nil
      entry.promoted = true
      entry.open = open_statements(conn)
      entry.open[stmt] = entry
      entry.pos.times { stmt.step }
      row = stmt.step
      entry.row = row
      return !row.nil?
    end
    raise ActiveRecord::StatementInvalid, "a cached read crossed a write before it could read its remaining rows; they are no longer defined (see roundhouse #2475)" if entry.stale
    if !entry.stepped
      entry.stepped = true
      note_prepared_write(entry.sql)
    end
    if entry.sql_spent
      entry.step_t0 = Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond)
      row = entry.stmt.step
      entry.sql_spent += Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) - entry.step_t0
      entry.step_t0 = nil
      flush_statement_timing(entry) if row.nil?
    else
      row = entry.stmt.step
      record_prepared_write_meta(entry) if row.nil?
    end
    entry.row = row
    if (c = entry.capture)
      if row.nil?
        c[:eof] = true
      elsif c[:rows].length >= QC_CAPTURE_ROWS
        # Bounded like the spinel shim's (db.rb, `QC_CAPTURE_ROWS`): the
        # cache is for the point lookups a page repeats, and a result
        # past the bound is not kept — the same rows come back from a
        # re-execution rather than a replay.
        entry.capture = nil
      else
        cols_len = row.length
        row_bytes = 64 + cols_len * 8
        dup_row = row.dup
        row_has_str = false
        j = 0
        while j < cols_len
          v = dup_row[j]
          if v.instance_of?(::String)
            row_has_str = true
            row_bytes += 40 + v.bytesize
            dup_row[j] = v.dup unless v.frozen?
          end
          j += 1
        end
        next_bytes = c[:bytes].to_i + row_bytes
        if next_bytes > QC_MAX_ENTRY_BYTES
          entry.capture = nil
        else
          c[:bytes] = next_bytes
          c[:has_strings] = true if row_has_str
          c[:rows] << dup_row
        end
      end
    end
    !row.nil?
  rescue StandardError => e
    statement_failed(entry, "step", e)
  end

  def self.statement_failed(entry, _operation, error)
    if entry.step_t0 && entry.sql_spent
      entry.sql_spent += Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) - entry.step_t0
      entry.step_t0 = nil
    end
    entry.closed = true
    entry.replay = nil
    begin
      flush_statement_timing(entry)
    ensure
      begin
        release_statement(entry)
      rescue StandardError
        # Failed closes remain owned until lease cleanup quarantines them.
      end
    end
    Db.raise_statement_error(error.message, error.is_a?(SQLite3::BusyException)) if error.is_a?(SQLite3::Exception)
    raise error
  end

  def self._current_row(handle)
    handle.row
  end

  def self._stmt_columns(handle)
    if (r = handle.replay)
      r[:names]
    else
      handle.stmt.columns
    end
  end

  def self._stmt_types(handle)
    if (r = handle.replay)
      r[:types]
    else
      stmt = handle.stmt
      stmt && stmt.respond_to?(:types) ? stmt.types : nil
    end
  end

  def self._row_int(v)
    v.to_i
  end

  def self._row_int_opt(v)
    v.nil? ? nil : v.to_i
  end

  def self._row_float(v)
    v.to_f
  end

  def self._row_float_opt(v)
    v.nil? ? nil : v.to_f
  end

  def self._row_decimal_opt(v, scale = nil)
    if v.instance_of?(Float)
      number = BigDecimal(v, 0)
      return scale.nil? ? number : number.round(scale)
    end
    v.nil? ? nil : ActiveSupport.cast_decimal_column(v, scale)
  end

  def self._row_bool(v)
    v.to_i != 0
  end

  def self._row_bool_opt(v)
    v.nil? ? nil : v.to_i != 0
  end

  def self._row_text(v)
    return "" if v.nil?
    s = v.is_a?(String) ? v : v.to_s
    if s.encoding == Encoding::BINARY
      utf8 = s.dup.force_encoding(Encoding::UTF_8)
      return utf8 if utf8.valid_encoding?
    end
    s
  end

  def self._row_text_opt(v)
    return nil if v.nil?
    s = v.is_a?(String) ? v : v.to_s
    if s.encoding == Encoding::BINARY
      utf8 = s.dup.force_encoding(Encoding::UTF_8)
      return utf8 if utf8.valid_encoding?
    end
    s
  end

  def self._row_binary(v)
    v.nil? ? "" : v.to_s
  end

  def self._row_binary_opt(v)
    v.nil? ? nil : v.to_s
  end

  def self._row_value(v, col_type)
    if v.is_a?(String) && v.encoding == Encoding::BINARY
      unless col_type && col_type.to_s.casecmp?("blob")
        utf8 = v.dup.force_encoding(Encoding::UTF_8)
        return utf8 if utf8.valid_encoding?
      end
    end
    v
  end

  def self.column_int(handle, i)
    handle.row[i].to_i
  end

  def self.column_float(handle, i)
    handle.row[i].to_f
  end

  def self.column_text(handle, i)
    v = handle.row[i]
    return "" if v.nil?
    s = v.to_s
    if s.encoding == Encoding::BINARY
      utf8 = s.dup.force_encoding(Encoding::UTF_8)
      return utf8 if utf8.valid_encoding?
    end
    s
  end

  # Nullable-column reads. A column the schema declares nullable holds
  # NULL until something sets it, and NULL is not the type's zero:
  # `column_text` collapsing it to "" makes a nullable UNIQUE column
  # collide row-to-row, and `column_int`'s 0 makes `where(fk: nil)`
  # match nothing. These are the reads the lowerer emits for those
  # columns; the non-`_opt` readers stay exactly as they were for
  # NOT NULL columns, which is most of them.
  def self.column_int_opt(handle, i)
    v = handle.row[i]
    v.nil? ? nil : v.to_i
  end

  def self.column_float_opt(handle, i)
    v = handle.row[i]
    v.nil? ? nil : v.to_f
  end

  def self.column_decimal_opt(handle, i, scale = nil)
    _row_decimal_opt(handle.row[i], scale)
  end

  def self.column_text_opt(handle, i)
    v = handle.row[i]
    return nil if v.nil?
    s = v.to_s
    if s.encoding == Encoding::BINARY
      utf8 = s.dup.force_encoding(Encoding::UTF_8)
      return utf8 if utf8.valid_encoding?
    end
    s
  end

  def self.column_bool_opt(handle, i)
    v = handle.row[i]
    v.nil? ? nil : v.to_i != 0
  end

  # Raw typed column read: the value exactly as the sqlite3 gem
  # returns it — Integer for INTEGER affinity, Float for REAL, String
  # for TEXT, and crucially nil for NULL (column_text collapses NULL
  # to "", which breaks Rails semantics like `group_by(&:fk)[nil]`
  # and integer-column truthiness). Whole-row hydration
  # (SqliteAdapter.select_rows) reads through this so model attributes
  # carry real types, matching what ActiveRecord hands the app.
  def self.column_value(handle, i)
    v = handle.row[i]
    if v.is_a?(String) && v.encoding == Encoding::BINARY
      col_type = if handle.replay
        rtypes = handle.replay[:types]
        rtypes ? rtypes[i] : nil
      else
        stmt = handle.stmt
        stmt && stmt.respond_to?(:types) ? stmt.types[i] : nil
      end
      unless col_type && col_type.to_s.casecmp?("blob")
        utf8 = v.dup.force_encoding(Encoding::UTF_8)
        return utf8 if utf8.valid_encoding?
      end
    end
    v
  end

  def self.column_count(handle)
    e = handle
    return e.replay[:names].length if e.replay
    e.stmt.columns.length
  end

  def self.column_name(handle, i)
    e = handle
    return e.replay[:names][i] if e.replay
    e.stmt.columns[i]
  end

  # Release the per-call handle. A cached stmt is reset! (rewound + read
  # lock dropped) and kept for reuse; a transient (over-cap or
  # replay-promoted) stmt is closed; a pure replay handle held no
  # statement at all. A capture is published to the request's query
  # cache on release — even a partial one (eof=false): the next
  # identical SELECT replays the consumed prefix and promotes past it
  # only if it wants more.
  def self.finalize(entry)
    return if entry.nil?
    if entry.stmt.nil?
      # A replay handle: nothing left to complete, and only the stmt a
      # completion left open to close.
      entry.done = true
      live = entry.live
      entry.live = nil
      begin
        flush_statement_timing(entry)
      ensure
        release_statement(live) if !live.nil?
      end
      return
    end
    begin
      flush_statement_timing(entry)
      if (c = entry.capture)
        qcache = own_qcache
        # Single-row queries (`LIMIT 1` or non-grouped `SELECT COUNT(...)`)
        # normally stop after reading their sole row without a second `step` to
        # reach `SQLITE_DONE`. Probe once while the cursor is still positioned
        # so completed single-row captures record `eof: true` and survive
        # cross-request query-cache pruning.
        if !qcache.nil? && !c[:eof] && !entry.stale && !entry.stmt.closed? &&
           !c[:rows].nil? && c[:rows].length == 1
          csql = c[:sql]
          if csql.end_with?(" LIMIT 1") ||
             (csql.start_with?("SELECT COUNT(") && !csql.include?(" GROUP BY ") && !csql.include?(" UNION "))
            begin
              c[:eof] = true if entry.stmt.step.nil?
            rescue StandardError
              # Leave eof false on any SQLite error; release_statement will reset/close.
            end
          end
        end
        # A capture a write crossed holds rows from both sides of it;
        # Rails' cache never sees those (the write empties it after the
        # read), so it is not published.
        if !qcache.nil? && !qcache.key?(c[:sql]) && c[:gen].equal?(qc_generation) && c[:epoch].equal?(@qc_write_epoch)
          c_rows = c[:rows].length
          c_bytes = c[:bytes].to_i
          if c_rows <= QC_MAX_CACHED_ROWS && c_bytes <= QC_MAX_TOTAL_BYTES
            holder = Fiber[:rh_qcache]
            qc_rows = holder.nil? ? nil : holder[2]
            qc_bytes = holder.nil? ? nil : holder[3]
            total_rows = qc_rows ? qc_rows[0] : 0
            total_bytes = qc_bytes ? qc_bytes[0] : 0
            while !qcache.empty? && (qcache.size >= QC_MAX_ENTRIES || total_rows + c_rows > QC_MAX_CACHED_ROWS || total_bytes + c_bytes > QC_MAX_TOTAL_BYTES)
              _, evicted = qcache.shift
              if evicted
                total_rows -= evicted[:rows].length if evicted[:rows]
                total_bytes -= evicted[:bytes].to_i
              end
              total_rows = 0 if total_rows < 0
              total_bytes = 0 if total_bytes < 0
            end
            sql_key = c[:sql]
            unless sql_key.frozen?
              sql_key = sql_key.dup.freeze
              c[:sql] = sql_key
            end
            qcache[sql_key] = c
            qc_rows[0] = total_rows + c_rows if qc_rows
            qc_bytes[0] = total_bytes + c_bytes if qc_bytes
            if (xconn = Fiber[:rh_qcache_xreq_conn])
              added = Fiber[:rh_qcache_xreq_new]
              if added.nil?
                Fiber[:rh_qcache_xreq_new] = [sql_key]
              else
                added << sql_key
              end
              if xconn.instance_variable_get(:@rh_snapshot) != :open
                (Fiber[:rh_qcache_xreq_seen] ||= {})[sql_key] = true
              end
            end
          end
        end
      end
    ensure
      release_statement(entry)
    end
  end

  def self.release_statement(entry, conn = nil)
    stmt = entry.stmt
    return if stmt.nil?
    error = nil
    if entry.cached
      begin
        stmt.reset!
      rescue StandardError => e
        error = e
      end
      begin
        stmt.clear_bindings!
      rescue StandardError => e
        error ||= e
      end
      if error
        conn ||= current_dbh
        cache = conn.instance_variable_get(:@rh_stmt_cache)
        recent = conn.instance_variable_get(:@rh_stmt_recent)
        sizes = conn.instance_variable_get(:@rh_stmt_sizes)
        removed_sql = recent ? recent.delete(stmt) : nil
        removed_bytes = sizes ? sizes.delete(stmt) : nil
        if cache
          if removed_sql
            cache.delete(removed_sql)
            cur_bytes = conn.instance_variable_get(:@rh_stmt_bytes).to_i - (removed_bytes || removed_sql.bytesize)
            conn.instance_variable_set(:@rh_stmt_bytes, cur_bytes < 0 ? 0 : cur_bytes)
          else
            cache.delete_if { |_sql, cached| cached.equal?(stmt) }
          end
        end
        entry.cached = false
      end
    end
    unless entry.cached
      begin
        stmt.close
      rescue StandardError => e
        error ||= e
      end
    end
    # A failed close still owns its native cursor. Keep the handle in the
    # connection's open set so lease cleanup can quarantine it.
    if error.nil? || stmt.closed?
      entry.open.delete(stmt)
      entry.stmt = nil
    end
    entry.capture = nil
    raise error if error
  end

  # The gem checks SQLite return codes. Failed binds must also abandon
  # captures and release checkouts when rescued within a lease.
  def self.bind_value(handle, idx, value)
    raise "statement is not bindable" if handle.stmt.nil?
    value = value.to_f if defined?(BigDecimal) && value.is_a?(BigDecimal)
    handle.stmt.bind_param(idx, value)
    nil
  rescue StandardError => e
    statement_failed(handle, "bind", e)
  end

  def self.bind_int(handle, idx, value)
    bind_value(handle, idx, value)
  end

  def self.bind_int_opt(handle, idx, value)
    bind_int(handle, idx, value)
  end

  def self.bind_text_opt(handle, idx, value)
    value.nil? ? bind_value(handle, idx, nil) : bind_text(handle, idx, value)
  end

  def self.bind_bool_opt(handle, idx, value)
    bind_value(handle, idx, value.nil? ? nil : (value ? 1 : 0))
  end

  def self.bind_text(handle, idx, value)
    value = value.to_s
    # Match escape_string's storage class exactly. The gem otherwise binds
    # every BINARY string as BLOB and every UTF-8 string (even NUL) as TEXT;
    # SQLite equality does not equate the same bytes across those classes.
    if value.include?("\0") || (value.encoding == Encoding::BINARY && !value.ascii_only?)
      bind_value(handle, idx, value.b)
    elsif value.encoding == Encoding::BINARY
      bind_value(handle, idx, value.encode(Encoding::UTF_8))
    else
      bind_value(handle, idx, value)
    end
  rescue StandardError => error
    # Encoding checks/conversion can raise before bind_value is entered.
    statement_failed(handle, "bind", error)
  end

  def self.bind_bool(handle, idx, value)
    bind_value(handle, idx, value.nil? ? nil : (value ? 1 : 0))
  end

  def self.last_insert_rowid
    conn = current_dbh
    meta = Fiber[:rh_exec_rowid]
    return meta[1] if meta && (meta[0].equal?(conn) || meta[2] == true)
    conn.last_insert_row_id
  end

  def self.changes
    conn = current_dbh
    meta = Fiber[:rh_exec_changes]
    return meta[1] if meta && (meta[0].equal?(conn) || meta[2] == true)
    conn.changes
  end

  # Query-log capture — the test-side analog of Rails'
  # `ActiveSupport::Notifications.subscribed(counter, "sql.active_record")`
  # (activerecord testing/query_assertions.rb). Records the SQL every
  # prepare/exec issues during the block and returns it as an Array of
  # SQL strings, the shape Rails' `capture_sql` yields. Nestable: an
  # outer capture is restored on exit. Production never calls this, so
  # the funnel hook stays a single nil check off the hot path.
  #
  # The only instrument that can see the `includes(:assoc)` N+1:
  # byte-identical `compare` is blind to it (eager-load and N+1 render
  # the same HTML; only the query strategy differs). See issue #27.
  def self.capture_sql
    prev = @query_log
    log = []
    @query_log = log
    begin
      yield
    ensure
      @query_log = prev
    end
    log
  end

  # Funnel hook: record one SQL string into the active capture, if any.
  # No-op (single nil check) when no capture is installed.
  # Transaction control as Rails' SQLite adapter logs it (activerecord 8,
  # `SQLite3::DatabaseStatements`: `"BEGIN #{mode} TRANSACTION"`, and every
  # transaction here begins IMMEDIATE, as Rails 8's do), for what a
  # `sql.active_record` subscriber or a query capture sees. The statement
  # run is the bare word.
  LOGGED_TRANSACTION_SQL = { "BEGIN" => "BEGIN immediate TRANSACTION", "COMMIT" => "COMMIT TRANSACTION", "ROLLBACK" => "ROLLBACK TRANSACTION" }.freeze

  def self.sql_instrumenting?
    return false unless defined?(ActiveSupport::Notifications)
    ActiveSupport::Notifications.sql_listening? ||
      (ActiveSupport::Notifications.respond_to?(:process_listening?) && ActiveSupport::Notifications.process_listening?)
  end

  def self.record_prepared_write_meta(entry)
    return if entry.nil? || entry.write_meta_recorded || !entry.stepped
    sql = entry.sql
    return unless write_sql?(sql)
    entry.write_meta_recorded = true
    conn = entry.exec_dbh || current_dbh
    is_sec = !entry.exec_dbh.nil?
    Fiber[:rh_exec_rowid] = [conn, conn.last_insert_row_id, is_sec]
    Fiber[:rh_exec_changes] = [conn, conn.changes, is_sec]
    nil
  end

  def self.flush_statement_timing(entry)
    record_prepared_write_meta(entry)
    spent_ns = entry.sql_spent
    return if spent_ns.nil?
    entry.sql_spent = nil
    spent = spent_ns / 1_000_000_000.0
    sql = entry.sql
    saved_rowid = Fiber[:rh_exec_rowid]
    saved_changes = Fiber[:rh_exec_changes]
    begin
      if defined?(ActiveSupport::Notifications) && ActiveSupport::Notifications.respond_to?(:sql)
        prev_conn = Fiber[:rh_last_sql_connection]
        Fiber[:rh_last_sql_connection] = entry.sec_connection if entry.sec_connection
        begin
          ActiveSupport::Notifications.sql(LOGGED_TRANSACTION_SQL.fetch(sql, sql), spent)
        ensure
          Fiber[:rh_last_sql_connection] = prev_conn
        end
      end
    ensure
      if write_sql?(sql) && saved_rowid && saved_changes
        Fiber[:rh_exec_rowid] = saved_rowid
        Fiber[:rh_exec_changes] = saved_changes
      end
    end
  end

  @ar_query_logger = nil
  @filtered_table_columns = {}
  @global_filter_attributes = []

  def self.ar_query_logger=(logger)
    @ar_query_logger = logger
  end

  def self._normalize_filter_list(filters)
    Array(filters).filter_map do |f|
      if f.is_a?(Regexp)
        f
      else
        s = f.to_s
        s.empty? ? nil : s
      end
    end
  end

  def self._column_filtered?(col, filters)
    col_down = col.downcase
    filters.any? { |f| f.is_a?(Regexp) ? f.match?(col) : col_down.include?(f.downcase) }
  end

  def self.global_filter_attributes=(filters)
    @global_filter_attributes = _normalize_filter_list(filters)
  end

  def self.register_filtered_table_columns(table, filters, explicit_override: true)
    return if table.nil? || table.to_s.empty?
    list = _normalize_filter_list(filters)
    if list.empty? && !explicit_override
      @filtered_table_columns.delete(table.to_s)
    else
      @filtered_table_columns[table.to_s] = list
    end
  end

  def self._effective_filtered_columns(table)
    if @filtered_table_columns.key?(table)
      list = @filtered_table_columns[table]
      list.empty? ? nil : list
    else
      @global_filter_attributes.empty? ? nil : @global_filter_attributes
    end
  end

  SQL_ASSIGN_END_KEYWORD = /\A\s+(?:WHERE|RETURNING|FROM|ORDER|GROUP|LIMIT|AND|OR|ON|DO|SET|VALUES)\b/i

  def self._mask_filtered_assignments(sql_fragment, filters)
    out = +""
    i = 0
    n = sql_fragment.length
    while i < n
      ch = sql_fragment[i]
      if ch == "'"
        out << ch
        i += 1
        while i < n
          c = sql_fragment[i]
          out << c
          i += 1
          if c == "'"
            if i < n && sql_fragment[i] == "'"
              out << "'"
              i += 1
            else
              break
            end
          end
        end
        next
      elsif ch == '"' && (m = sql_fragment[i..].match(/\A"((?:""|[^"])+)"(\s*=\s*)/))
        raw_col = m[1]
        col = raw_col.gsub('""', '"')
        eq = m[2]
        if _column_filtered?(col, filters)
          out << '"' << raw_col << '"' << eq << "[FILTERED]"
          i += m[0].length
          # Scan balanced expression (parentheses, single/double quoted literals)
          # through the assignment boundary (top-level comma, closing paren,
          # semicolon, or SQL clause keyword).
          depth = 0
          in_sq = false
          in_dq = false
          while i < n
            c = sql_fragment[i]
            if in_sq
              if c == "'"
                if i + 1 < n && sql_fragment[i + 1] == "'"
                  i += 2
                  next
                end
                in_sq = false
              end
              i += 1
            elsif in_dq
              if c == '"'
                if i + 1 < n && sql_fragment[i + 1] == '"'
                  i += 2
                  next
                end
                in_dq = false
              end
              i += 1
            elsif c == "'"
              in_sq = true
              i += 1
            elsif c == '"'
              in_dq = true
              i += 1
            elsif c == "("
              depth += 1
              i += 1
            elsif c == ")"
              break if depth == 0
              depth -= 1
              i += 1
            elsif depth == 0 && (c == "," || c == ";")
              break
            elsif depth == 0 && c =~ /\s/ && sql_fragment[i..].match?(SQL_ASSIGN_END_KEYWORD)
              break
            else
              i += 1
            end
          end
          next
        end
      end
      out << ch
      i += 1
    end
    out
  end

  def self._mask_filtered_sql(sql)
    return sql if @filtered_table_columns.empty? && @global_filter_attributes.empty?
    if (m = /\A(INSERT(?:\s+OR\s+\w+)?\s+INTO\s+"([^"]+)"\s*\(([^)]+)\)\s*VALUES\s*)(.*)\z/im.match(sql))
      prefix = m[1]
      tbl = m[2]
      col_list = m[3]
      rest = m[4]
      filters = _effective_filtered_columns(tbl)
      return sql unless filters
      cols = col_list.split(",").map { |c| c.strip.delete('"') }
      filtered_idxs = {}
      cols.each_with_index do |col, idx|
        filtered_idxs[idx] = true if _column_filtered?(col, filters)
      end
      return sql if filtered_idxs.empty?
      masked_tuples, tail = _mask_sql_value_tuples(rest, cols.length, filtered_idxs)
      return sql if masked_tuples.nil?
      tail = _mask_filtered_assignments(tail, filters) unless tail.empty?
      return "#{prefix}#{masked_tuples}#{tail}"
    elsif (m = /\AUPDATE\s+"([^"]+)"\s+SET\s+/im.match(sql))
      tbl = m[1]
      filters = _effective_filtered_columns(tbl)
      return sql unless filters
      return _mask_filtered_predicates(_mask_filtered_assignments(sql, filters), filters)
    elsif (m = /\ADELETE\s+FROM\s+"([^"]+)"/i.match(sql))
      filters = _effective_filtered_columns(m[1])
      return sql unless filters
      return _mask_filtered_predicates(sql, filters)
    end
    sql
  end

  SQL_LITERAL = /X?'(?:[^']|'')*'|-?\d+(?:\.\d+)?(?:e[+-]?\d+)?\b/i
  # The String literals come first, so that a value which reads like a condition (`'"token" = 5'`) is passed over whole.
  SQL_PREDICATE = /
    '(?:[^']|'')*' |
    "((?:""|[^"])+)"(
      \s*(?:<=|>=|!=|<>|=|<|>)\s*#{SQL_LITERAL} |
      \s+(?:NOT\s+)?LIKE\s+#{SQL_LITERAL} |
      \s+(?:NOT\s+)?BETWEEN\s+#{SQL_LITERAL}\s+AND\s+#{SQL_LITERAL} |
      \s+(?:NOT\s+)?IN\s*\(\s*#{SQL_LITERAL}(?:\s*,\s*#{SQL_LITERAL})*
    )
  /ix

  def self._mask_filtered_predicates(sql, filters)
    sql.gsub(SQL_PREDICATE) do |found|
      m = Regexp.last_match
      next found if m[1].nil? || !_column_filtered?(m[1].gsub('""', '"'), filters)
      %("#{m[1]}"#{m[2].gsub(SQL_LITERAL, "[FILTERED]")})
    end
  end

  def self._mask_sql_value_tuples(rest, expected_cols, filtered_idxs)
    out = +""
    i = 0
    n = rest.length
    tuple_count = 0
    loop do
      while i < n && rest[i] =~ /\s/
        out << rest[i]
        i += 1
      end
      break unless i < n && rest[i] == "("
      start_inner = i + 1
      i += 1
      depth = 1
      in_str = false
      while i < n && depth > 0
        ch = rest[i]
        if in_str
          if ch == "'"
            if i + 1 < n && rest[i + 1] == "'"
              i += 2
              next
            end
            in_str = false
          end
        elsif ch == "'"
          in_str = true
        elsif ch == "("
          depth += 1
        elsif ch == ")"
          depth -= 1
        end
        i += 1
      end
      return [nil, ""] unless depth == 0
      inner = rest[start_inner...(i - 1)]
      vals = _split_sql_values(inner)
      return [nil, ""] unless vals.length == expected_cols
      masked = vals.each_with_index.map { |v, idx| filtered_idxs[idx] ? "[FILTERED]" : v }
      out << "(" << masked.join(", ") << ")"
      tuple_count += 1
      ws_start = i
      i += 1 while i < n && rest[i] =~ /\s/
      if i < n && rest[i] == ","
        out << rest[ws_start..i]
        i += 1
      else
        i = ws_start
        break
      end
    end
    return [nil, ""] if tuple_count == 0
    [out, rest[i..] || ""]
  end

  def self._split_sql_values(str)
    vals = []
    buf = +""
    in_str = false
    depth = 0
    i = 0
    n = str.length
    while i < n
      ch = str[i]
      if in_str
        buf << ch
        if ch == "'"
          if i + 1 < n && str[i + 1] == "'"
            buf << "'"
            i += 2
            next
          end
          in_str = false
        end
      elsif ch == "'"
        in_str = true
        buf << ch
      elsif ch == "("
        depth += 1
        buf << ch
      elsif ch == ")"
        depth -= 1 if depth > 0
        buf << ch
      elsif ch == "," && depth == 0
        vals << buf.strip
        buf = +""
      else
        buf << ch
      end
      i += 1
    end
    vals << buf.strip unless buf.strip.empty?
    vals
  end

  def self.record_query(sql, spent = 0.0)
    sql = LOGGED_TRANSACTION_SQL.fetch(sql, sql)
    @query_log.push(sql) unless @query_log.nil?
    if @ar_query_logger && @ar_query_logger.debug?
      @ar_query_logger.debug("  SQL (#{(spent * 1000.0).round(1)}ms)  #{_mask_filtered_sql(sql)}")
    end
    if defined?(ActiveSupport::Notifications) && ActiveSupport::Notifications.respond_to?(:sql)
      ActiveSupport::Notifications.sql(sql, spent)
    end
  end

  # SQL-value escaping primitives — lowerer-emitted code uses these to
  # inline literals (and runtime values when the placeholder-bind gate is
  # off). With the gate on, runtime values instead flow through `bind_*`
  # above; both shims (this gem-backed one and spinel-FFI) now support
  # binding. Inlining stays safe regardless since the lowerer controls
  # every string that flows here.
  # BYTES go out as a hex BLOB literal, `X'…'`. A NUL cannot ride a
  # quoted literal at all (it ends the SQL text: "unrecognized token"),
  # and a binary value stored as TEXT sorts before every BLOB, so a
  # `t.binary` column filled half one way and half the other orders
  # wrong. Bytes = BINARY-encoded and not plain ASCII (lobsters'
  # `[a, b, c].pack("CCC")` confidence_order), or any string holding a
  # NUL. An ASCII-only BINARY string stays text, as it always was.
  # One new String for a value without a quote: `gsub` copied every value
  # whether or not it held one, and each `+` built another (three per value;
  # a Campfire page quotes ~35). The closing quote is appended in place, which
  # gives the answer the second `+` gave, its encoding included.
  def self.escape_string(s)
    str = s.to_s
    if str.include?("\0") || (str.encoding == Encoding::BINARY && !str.ascii_only?)
      return "X'" + str.unpack1("H*") + "'"
    end
    quoted = str.include?("'") ? str.gsub("'", "''") : str
    ("'" + quoted) << "'"
  end

  def self.escape_int(n)
    n.to_i.to_s
  end

  # Nullable-column writes: nil renders the SQL keyword NULL rather
  # than `''` / `0`, so what the schema calls nullable round-trips as
  # nil instead of coming back as the type's zero.
  def self.escape_string_opt(s)
    s.nil? ? "NULL" : escape_string(s)
  end

  # `t.binary` columns (the lowerer's `ValueType::Binary`). This shim
  # tells bytes from text by the value's encoding, so they are its text
  # methods; the separate names are for a target that cannot (Rust).
  def self.escape_binary(s)
    escape_string(s)
  end

  def self.escape_binary_opt(s)
    escape_string_opt(s)
  end

  def self.column_binary(stmt, i)
    v = stmt.row[i]
    v.nil? ? "" : v.to_s
  end

  def self.column_binary_opt(stmt, i)
    v = stmt.row[i]
    v.nil? ? nil : v.to_s
  end

  def self.escape_int_opt(n)
    n.nil? ? "NULL" : escape_int(n)
  end

  def self.escape_float_opt(f)
    f.nil? ? "NULL" : f.to_f.to_s
  end

  # Not `to_f`: a decimal may have more digits than a Float holds.
  def self.escape_decimal_opt(d)
    d.nil? ? "NULL" : d.is_a?(Integer) ? d.to_s : d.to_s("F")
  end

  def self.escape_bool_opt(b)
    b.nil? ? "NULL" : escape_bool(b)
  end

  # Render an integer list for `IN (...)` eager-load batches (issue
  # #27). Empty list → "NULL" so `IN (NULL)` is valid SQL matching no
  # rows (an empty `IN ()` is a syntax error).
  #
  # An all-Integer list (every preload batch) goes through
  # `JSON.generate`, which writes the whole list in C: two objects for
  # any length, where `map { to_s }.join` costs one String per id (a
  # room render preloads ~160 ids). Anything else keeps `to_i`, which is
  # what makes the list safe to inline.
  def self.escape_int_list(ids)
    return "NULL" if ids.empty?
    return JSON.generate(ids)[1..-2] if ids.all?(Integer)

    ids.map { |i| i.to_i.to_s }.join(", ")
  end

  # The same `IN (...)` batch over string keys (a uuid primary key): each
  # key quoted as a literal, never `to_i`'d to its leading digits.
  def self.escape_string_list(ids)
    return "NULL" if ids.empty?

    ids.map { |i| escape_string(i.to_s) }.join(", ")
  end

  # SQLite stores booleans as 0/1 integers (no native bool type) —
  # AR `t.boolean :col` maps to INTEGER affinity. Emit the inline
  # literal directly; saves a CAST round-trip vs `'true'`/`'false'`.
  def self.escape_bool(b)
    b ? "1" : "0"
  end

  # Read a boolean column. SQLite returns 0/1 (integer), we widen to
  # Ruby's bool. Nulls coerce to false.
  def self.column_bool(handle, idx)
    column_int(handle, idx) != 0
  end
end

# See Db.note_data_write. The ruby lane uses the sqlite3 gem's own
# Database, which is what ResponseCache observes; spinel has its own
# SQLite3::Database and does not load this file.
module SQLite3
  module DataVersionGeneration
    def get_first_value(*args)
      sql = args[0]
      return super unless !sql.nil? && sql == "PRAGMA data_version"
      # Compiled once per connection (FixedStatements): the observer asks
      # on every cached read.
      value = args.length == 1 ? fixed_statement_first_value(sql) : super
      base = value.is_a?(Integer) ? value : 0
      base + Db.write_generation
    end
  end

  # Statements a connection runs over and over with nothing to bind —
  # transaction control on every request and write, and the observer's
  # `PRAGMA data_version` — compiled once per connection and reset after
  # each run. The gem's `execute` and `get_first_value` prepare and close
  # a statement every call: measured on campfire's users profile, these
  # were about 10 of the ~14 statements each request prepared.
  #
  # Inside `execute`, not beside it, so every caller (Db's snapshot,
  # permit and transaction paths, an app's own `execute("BEGIN")`) takes
  # it, and anything that wraps a connection's `execute` still sees each
  # call. A statement that raises is reset all the same, so the next run
  # starts clean; `close` finalizes them first. A connection inherited
  # across fork is dropped, not closed (Db.adopt_after_fork), and its
  # statements go with it.
  module FixedStatements
    # Transaction control: no rows, so `execute` answers the gem's empty
    # result. `PRAGMA data_version` has a row; only `get_first_value`
    # (DataVersionGeneration) takes it through here.
    FIXED = { "BEGIN" => true, "BEGIN IMMEDIATE" => true, "COMMIT" => true, "ROLLBACK" => true }.freeze
    NO_ROWS = [].freeze

    def execute(sql, bind_vars = [], &block)
      return super unless block.nil? && (bind_vars.nil? || bind_vars.empty?) && FIXED.key?(sql)
      stmt = fixed_statement(sql)
      begin
        stmt.step
      ensure
        stmt.reset!
      end
      NO_ROWS
    end

    def close
      fixed = @rh_fixed_statements
      @rh_fixed_statements = nil
      fixed&.each_value { |stmt| stmt.close unless stmt.closed? }
      super
    end

    def fixed_statement_first_value(sql)
      stmt = fixed_statement(sql)
      begin
        row = stmt.step
      ensure
        stmt.reset!
      end
      row.nil? ? nil : row[0]
    end

    private

    def fixed_statement(sql)
      cache = (@rh_fixed_statements ||= {})
      stmt = cache[sql]
      if stmt.nil? || stmt.closed?
        stmt = prepare(sql)
        cache[sql] = stmt
      end
      stmt
    end
  end
end
SQLite3::Database.prepend(SQLite3::FixedStatements)
SQLite3::Database.prepend(SQLite3::DataVersionGeneration)

# `SqliteAdapter.quote_column_name` in one String on CRuby. The shared body
# (sqlite_adapter.rb, which Spinel compiles too) takes `to_s` (a new String
# for a Symbol), `gsub` (a copy even with no quote to double) and the quoted
# String: three per identifier, and a relation quotes its table and columns
# on every statement it writes (a Campfire page ~30-60, a message POST 68).
# Interpolation reads a Symbol's name without copying it, so an identifier
# with no `"` inside is the quoted String alone; one with a `"` takes the
# shared body, and so does anything but a plain String or Symbol: interpolation
# skips the `to_s` a String subclass defines. The same text and encoding either way.
module SqliteAdapterQuoteOnce
  def quote_column_name(name)
    return super unless name.instance_of?(Symbol) || name.instance_of?(String)
    quoted = "\"#{name}\""
    return quoted if quoted.index("\"", 1) == quoted.length - 1
    super
  end
end
SqliteAdapter.singleton_class.prepend(SqliteAdapterQuoteOnce) if defined?(SqliteAdapter)

module ActiveRecord
  class Base
    def self.connected_to(role: nil, shard: nil, prevent_writes: false, &block)
      Db.connected_to(self == ActiveRecord::Base, role, shard, prevent_writes, &block)
    end

    def self.while_preventing_writes(enabled = true, &block)
      base = self == ActiveRecord::Base
      Db.connected_to(base, Db.scope_role(base), nil, enabled, &block)
    end

    def self.connected_to?(role:, shard: :default)
      current_role == role.to_sym && current_shard == shard.to_sym
    end

    def self.current_role
      Db.scope_role(self == ActiveRecord::Base)
    end

    def self.current_shard
      Db.scope_shard(self == ActiveRecord::Base)
    end

    def self.current_preventing_writes
      Db.scope_prevent(self == ActiveRecord::Base)
    end

    def self.default_shard
      self == ActiveRecord::Base ? :default : Db.default_shard
    end
  end
end
