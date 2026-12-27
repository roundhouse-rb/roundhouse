# frozen_string_literal: true
# Primitive Db surface — JRuby variant. Same `module Db` contract as
  # The query cache keeps results up to this many rows — see db.rb.
  QC_CAPTURE_ROWS = 16

# `db_cruby.rb` (the CRuby/`sqlite3`-gem shim) and `db.rb` (the spinel
# FFI shim), but backed by JDBC: the `sqlite3` gem is a C extension with
# no JRuby build, so JRuby talks to SQLite through the Xerial
# `sqlite-jdbc` driver (the `jdbc-sqlite3` gem) over `java.sql`.
#
# API (identical to db_cruby.rb — `sqlite_adapter.rb` and the
# lowerer-emitted `_adapter_*` methods are unchanged across all shims):
#
#   Db.configure(path)         — open a database (":memory:" for tests)
#   Db.close                   — close all connections
#   Db.exec(sql)               — run DDL / INSERT / UPDATE / DELETE
#   Db.prepare(sql)            — prepare a SELECT, returns a stmt handle
#   Db.bind_int(stmt, i, value) — bind an integer at a one-based position
#   Db.bind_text(stmt, i, value) — bind text at a one-based position
#   Db.bind_bool(stmt, i, value) — bind a boolean as SQLite's 0/1
#   Db.step?(stmt)             — advance, returns true if a row arrived
#   Db.column_int(stmt, i)     — read int column at zero-based index
#   Db.column_text(stmt, i)    — read text column at zero-based index
#   Db.column_count(stmt)      — number of columns in the prepared row
#   Db.column_name(stmt, i)    — name of column at zero-based index
#   Db.finalize(stmt)          — release the prepared stmt
#   Db.last_insert_rowid       — id of the last INSERTed row
#   Db.changes                 — affected-row count of the last statement
#
# THREAD-SAFETY: JRuby has no GVL, so Puma's worker threads run truly in
# parallel. db_cruby.rb once keyed statement handles into a single global
# `@rows` hash with a shared `@next_id` counter — safe only under CRuby's
# GVL, and it raced here and under TruffleRuby until it adopted this
# file's design. Here the stmt handle is an opaque `Stmt` wrapper object
# returned straight from `prepare`; callers only ever pass it back to
# `Db.*` (verified against `sqlite_adapter.rb`), so there is no shared
# mutable handle table to race on. The per-connection prepared-statement cache lives on the
# leased `Conn` (one thread at a time via `with_connection`), so it needs
# no lock either — same invariant db_cruby.rb relies on.
#
# JDBC notes: column indices are 1-based (we add 1 to the zero-based
# contract index). Execution is deferred until `step?` or a metadata
# read so all parameters can be bound after `prepare` returns.

require "jdbc/sqlite3"
Jdbc::SQLite3.load_driver
# NB: connect through `org.sqlite.SQLiteDataSource`, NOT
# `java.sql.DriverManager`. DriverManager lives in the JVM bootstrap
# classloader and can't see the sqlite-jdbc driver that the gem registers
# from JRuby's classloader, so `DriverManager.getConnection` raises "No
# suitable driver found". The SQLiteDataSource instantiates the driver
# directly, sidestepping that visibility gap.
java_import org.sqlite.SQLiteDataSource

module Db
  # See `db_cruby.rb`: seen by an Enumerator's fiber, not by a new thread.
  def self.active_db_pool
    held = Fiber[:rh_active_db_pool]
    held && held[0].equal?(Thread.current) ? held[1] : nil
  end

  def self.active_db_pool=(pool)
    Fiber[:rh_active_db_pool] = pool.nil? ? nil : [Thread.current, pool].freeze
  end

  # Per-connection prepared-statement cache bound (roundhouse#12). Mirrors
  # db_cruby.rb: beyond this many distinct SQL strings on one connection,
  # further statements are transient (closed on finalize) rather than
  # cached — bounds growth when inlined literals key queries per-id.
  STMT_CACHE_CAP = 128

  # A pooled connection plus its prepared-statement cache. The cache is
  # keyed by SQL (including placeholders for bound values) → JDBC
  # PreparedStatement. Because `with_connection` leases a Conn to exactly
  # one thread for a request's duration, the cache needs no lock.
  class Conn
    attr_reader :raw, :stmt_cache, :open_statements
    # Whether a BEGIN this lane ran is still open. JDBC's autocommit flag
    # does not see a BEGIN issued as SQL, so `exec` keeps it.
    attr_accessor :in_txn

    def initialize(raw)
      @raw = raw
      @stmt_cache = {}
      @open_statements = {}.compare_by_identity
      @in_txn = false
    end
  end

  # Opaque per-prepare handle. Holds the (possibly cached) JDBC
  # PreparedStatement, the lazily-executed ResultSet, an `executed` latch
  # so repeated `step?`s don't re-run the query, and whether the
  # PreparedStatement is cached (kept open) or transient (closed on
  # finalize).
  #
  # The query cache (see `query_cache_begin`) rides on the same handle:
  # `capture` collects a real statement's rows as they are stepped, for
  # the request's cache; `replay` is the cached result a later identical
  # SELECT answers from, `row`/`pos` its cursor, and `sql` the key both
  # need. A replay handle has no PreparedStatement until it is promoted
  # (see `step?`).
  class Stmt
    attr_accessor :pstmt, :rs, :executed, :cached, :sql, :capture, :replay, :row, :pos, :open, :done, :stale, :live, :read_ahead, :conn

    def initialize(pstmt, cached)
      @pstmt = pstmt
      @rs = nil
      @executed = false
      @cached = cached
      @sql = nil
      @capture = nil
      @replay = nil
      @row = nil
      @pos = 0
      @open = nil
      @done = false
      @stale = false
      @live = nil
      @read_ahead = false
      @conn = nil
    end
  end

  @free      = nil
  @all       = nil
  @mutex     = nil
  @cv        = nil
  @quarantined = []
  @missing_connections = 0
  # Query-log capture (issue #27) — see db_cruby.rb. `nil` ⇒ not
  # capturing; an Array ⇒ accumulate each issued SQL string.
  @query_log = nil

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
  # every concurrently-serving thread can hold its own JDBC connection, unless the app's database.yml
  # names one for this environment.
  def self.configure(path, pool_size: configured_pool_size(ENV.fetch("RAILS_MAX_THREADS", "3").to_i))
    @mutex = Mutex.new
    @cv    = ConditionVariable.new
    @free  = []
    @all   = []
    @quarantined = []
    @missing_connections = 0
    @path = path
    pool_size.times do
      conn = open_connection
      @free << conn
      @all  << conn
    end
  end

  def self.open_connection
    ds = SQLiteDataSource.new
    ds.set_url("jdbc:sqlite:#{@path}")
    raw = ds.get_connection
    raw.set_auto_commit(true)
    # STATED, not inherited — see the note in db_cruby.rb's open_pool.
    # The three Db shims must not agree on durability by whichever
    # SQLite each happened to link.
    st = raw.create_statement
    st.execute("PRAGMA journal_mode=WAL")
    st.execute("PRAGMA synchronous=NORMAL")
    st.execute("PRAGMA busy_timeout=5000")
    # Not SQLite's default (off): Rails' DEFAULT_PRAGMAS turn it on, as db.rb's PRAGMAS do.
    st.execute("PRAGMA foreign_keys=ON")
    # The app's own `pragmas:` from config/database.yml, after the pins
    # above (generated: `project::apply_database_pragmas`).
    # >>> generated: database-pragmas
    # <<< generated: database-pragmas
    st.close
    Conn.new(raw)
  end

  # The Conn this thread should read/write through. Set by
  # `with_connection` (request scope); falls back to the pool's first
  # connection for single-thread test/dev modes. `Fiber[:k]` is
  # fiber-storage — under Puma's thread-per-request it is effectively
  # thread-local (each worker thread's root fiber).
  def self.current_dbh
    c = Fiber[:db_handle]
    return c if lease_visible?
    @free[0]
  end

  # `ActiveRecord::Base.transaction`'s per-thread nesting depth
  # (connection.rb) — see the contract note in runtime/ruby/db.rbs.
  # Mirrors db_cruby.rb: `Fiber[:k]` for the same reason `current_dbh`
  # above uses it.
  def self._txn_depth
    own_txn_state
    d = Fiber[:ar_txn_depth]
    d.nil? ? 0 : d
  end

  def self._txn_depth=(value)
    own_txn_state
    Fiber[:ar_txn_depth] = value
  end

  # The transaction state above and below belongs to the thread that
  # wrote it, as a lease does (`lease_visible?`). Mirrors db_cruby.rb's
  # `own_txn_state`: fiber storage is copied into a thread started from
  # this one, and a thread started inside a transaction read its depth
  # while leasing a connection of its own with nothing open on it; one
  # started after it still shared the two lists. A thread started
  # inside a pinned transaction works on that transaction's connection
  # and keeps the state; the pin does not stand in for the owner,
  # because the commit callbacks read these lists after the COMMIT ends
  # it, so the thread that pins takes the state as its own first.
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
    own_txn_state
    bits = Fiber[:ar_txn_joinable_bits]
    bits.nil? ? 0 : bits
  end

  def self._txn_joinable_bits=(value)
    own_txn_state
    Fiber[:ar_txn_joinable_bits] = value
  end

  # The open transaction's enlisted writes (connection.rb), held in the
  # same per-thread storage as the depth.
  def self._txn_records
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

  # The relations whose `scoping { }` block runs on this thread,
  # innermost last (relation.rb's `Relation.current_scope_for`), in
  # `Thread.current` for the reason the unscoped tables are. Nil until
  # the first push, which seeds the list with its element.
  def self._current_scopes
    Thread.current[:ar_current_scopes]
  end

  def self._push_current_scope(scope)
    scopes = Thread.current[:ar_current_scopes]
    if scopes.nil?
      scopes = [scope]
      Thread.current[:ar_current_scopes] = scopes
    else
      scopes << scope
    end
    scopes
  end

  # Request-scoped connection lease. Mirrors db_cruby.rb: checks out a
  # Conn under @mutex (parking on @cv while the pool is momentarily
  # exhausted), binds it to fiber-storage so `current_dbh` resolves to it
  # for the block, and returns it on completion (even on raise).
  # Whether this thread is inside a `with_connection` lease. What
  # `Rails::Executor#wrap` asks before taking one: Rails' executor is
  # re-entrant, and a second lease on a thread that holds one would
  # rebind the connection and, on release, unbind the outer lease's.
  def self.in_lease?
    lease_visible?
  end

  # Same rule as db_cruby.rb. An ordinary lease stays with its owner
  # thread. A fixture BEGIN pin is shared with threads the example
  # starts, so they see the uncommitted rows.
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
    current_dbh.in_txn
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

  def self.with_connection
    # Re-entrant, as db_cruby.rb. A BEGIN outside a lease pins its
    # connection; a second checkout would miss those uncommitted rows.
    if in_lease?
      result = yield
      return result
    end
    conn = nil
    lease_all = nil
    @mutex.synchronize do
      while @free.empty?
        if @missing_connections > 0
          replace_connection
        else
          @cv.wait(@mutex)
        end
      end
      conn = @free.pop
      lease_all = @all
    end
    Fiber[:db_handle] = conn
    Fiber[:db_owner] = Thread.current
    Fiber[:db_txn_pin] = false
    request_failed = false
    begin
      yield
    rescue Exception
      request_failed = true
      raise
    ensure
      cleanup_error = nil
      closed = conn.raw.is_closed
      begin
        release_open_statements(conn) unless closed
      rescue StandardError => e
        cleanup_error = e
      ensure
        Fiber[:db_handle] = nil
        Fiber[:db_owner] = nil
        begin
          # `Db.close` inside the lease closes `conn` and `configure`
          # replaces `@all`. Pushing that handle onto the new `@free`
          # would make the next checkout a closed JDBC connection.
          same_pool = !closed && !lease_all.nil? && !@all.nil? && @all.equal?(lease_all)
          if same_pool && conn.open_statements.empty?
            @mutex.synchronize do
              if !conn.raw.is_closed && !@free.nil? && !@all.nil? && @all.equal?(lease_all)
                @free.push(conn)
                @cv.signal
              end
            end
          elsif same_pool
            quarantine_connection(conn)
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
        # A failed opener must also wake waiters so checkout can retry it
        # or raise, rather than wait for a connection that cannot check in.
        @cv.broadcast
      end
    end
    close_connection(conn)
  end

  # Called under @mutex; a failed open leaves the missing capacity intact.
  def self.replace_connection
    replacement = open_connection
    @all << replacement
    @free << replacement
    @missing_connections -= 1
  end

  def self.close_connection(conn)
    error = nil
    begin
      release_open_statements(conn)
    rescue StandardError => e
      error = e
    end
    conn.stmt_cache.each_value do |pstmt|
      begin
        pstmt.close unless pstmt.is_closed
      rescue StandardError => e
        error ||= e
      end
    end
    begin
      conn.raw.close unless conn.raw.is_closed
    rescue StandardError => e
      error ||= e
    end
    error
  end

  def self.close
    # Same as db_cruby.rb. This shim's live handle is the fiber lease.
    # Schema switch closes that checkout too: leaving it set makes the
    # next statement keep using the JDBC connection we just closed.
    Fiber[:db_handle] = nil
    Fiber[:db_owner] = nil
    Fiber[:db_txn_pin] = false
    return if @all.nil?
    error = nil
    @all.each do |conn|
      close_error = close_connection(conn)
      error ||= close_error
    end
    @free = nil
    # A closed connection can still own idle statements whose close failed.
    remaining = @all.reject do |conn|
      conn.raw.is_closed && conn.open_statements.empty? &&
        conn.stmt_cache.each_value.all?(&:is_closed)
    end
    @quarantined = remaining
    @all = remaining.empty? ? nil : remaining
    raise error if error
  end

  # A BEGIN outside a lease binds its connection until COMMIT or
  # ROLLBACK, as db_cruby.rb's `reserve_txn_connection` does. The test
  # shim's fixture transaction is that BEGIN; a later `with_connection`
  # has to see its uncommitted rows.
  def self.reserve_txn_connection
    conn = nil
    @mutex.synchronize do
      while @free.empty?
        if @missing_connections > 0
          replace_connection
        else
          @cv.wait(@mutex)
        end
      end
      conn = @free.pop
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
    # Not whichever is pinned: a statement finalized late may be another connection's
    return nil if !Fiber[:db_handle].equal?(conn) || conn.in_txn
    Fiber[:db_handle] = nil
    Fiber[:db_owner] = nil
    Fiber[:db_txn_pin] = false
    @mutex.synchronize do
      @free.unshift(conn)
      @cv.signal
    end
    nil
  end

  def self.exec(sql)
    record_query(sql)
    # Any exec is (per the Db contract) DDL or a write — Rails
    # invalidates the whole query cache on write; so do we.
    complete_before_write(sql)
    empty_query_cache
    word = txn_word(sql)
    reserve_txn_connection if word == "BEGIN" && !in_lease?
    conn = current_dbh
    # IMMEDIATE, as db_cruby.rb and Rails 8's SQLite adapter begin: the
    # write lock is taken at BEGIN, where SQLite lets the connection wait
    # for it (`busy_timeout`), not at the first write, where a transaction
    # that has already read fails at once behind another writer. A BEGIN
    # that names no mode is one however it is spaced or cased, as `word`
    # reads it, with or without the word TRANSACTION (SQLite's grammar has
    # no other form); a mode the caller names (`BEGIN DEFERRED
    # TRANSACTION`) goes out as written.
    sql = "BEGIN IMMEDIATE" if word == "BEGIN" && ["BEGIN", "BEGIN TRANSACTION"].include?(sql.upcase.split.join(" "))
    st = conn.raw.create_statement
    begin
      st.execute(sql)
      conn.in_txn = true if word == "BEGIN"
      conn.in_txn = false if word == "COMMIT" || word == "END" || word == "ROLLBACK"
    rescue Java::JavaSql::SQLException => e
      Db.raise_statement_error(e.message, e.message.include?("SQLITE_BUSY"))
    ensure
      # Again: another thread sharing the cache can read the old rows while the write runs.
      empty_query_cache
      st.close
      release_txn_pin_if_idle(conn)
    end
    nil
  end

  # A write that returns rows (`INSERT … RETURNING`, roundhouse#91),
  # as in db_cruby.rb: the query cache is cleared, every row is read
  # before the statement closes, and the handle replays them (step,
  # column_*, finalize as for a read). `changes` is the write's row count.
  def self.exec_returning(sql)
    v = loaded_sqlite_version
    if !returning_supported?(v)
      raise "Db.exec_returning: RETURNING needs SQLite 3.35 or newer; this driver bundles " + v.to_s
    end
    record_query(sql)
    complete_before_write(sql)
    empty_query_cache
    rows = []
    names = []
    st = current_dbh.raw.create_statement
    begin
      if st.execute(sql)
        rs = st.get_result_set
        begin
          md = rs.get_meta_data
          n = md.get_column_count
          names = (1..n).map { |k| md.get_column_name(k) }
          while rs.next
            rows << (1..n).map { |k| rs.get_object(k) }
          end
        ensure
          rs.close
        end
      end
    rescue Java::JavaSql::SQLException => e
      Db.raise_statement_error(e.message, e.message.include?("SQLITE_BUSY"))
    ensure
      # Again: another thread sharing the cache can read the old rows while the write runs.
      empty_query_cache
      st.close
    end
    handle = Stmt.new(nil, false)
    handle.sql = sql
    handle.replay = { rows: rows, names: names, eof: true }
    handle
  end

  # Test-only hook, matching the Spinel SQLite shim's (db.rb) accessor of
  # the same name: always 0 here, since an exec_returning handle is a
  # plain Stmt object — there is no persistent array of outstanding
  # captures to leak.
  def self.qc_cursor_count
    0
  end

  # RETURNING arrived in SQLite 3.35.0 (3035000). An older library gets
  # a clear error rather than a syntax error, as #91 agreed.
  def self.returning_supported?(version_number)
    version_number >= 3035000
  end

  # The SQLite the JDBC driver bundles, as 3035000 for 3.35.0. Asked
  # once per process.
  def self.loaded_sqlite_version
    @sqlite_version ||= begin
      st = current_dbh.raw.create_statement
      begin
        rs = st.execute_query("SELECT sqlite_version()")
        rs.next
        major, minor, patch = rs.get_string(1).to_s.split(".").map(&:to_i)
        rs.close
        major * 1_000_000 + minor.to_i * 1000 + patch.to_i
      ensure
        st.close
      end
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

  # Prepared-statement cache (roundhouse#12). A cache hit reuses the open
  # PreparedStatement only when idle. Xerial's `executeQuery` in `step?`
  # resets the cursor before execution; release clears old parameters.
  # `finalize` closes the ResultSet and keeps the cached statement. Busy
  # hits and over-cap statements are transient, closed on finalize.
  # Placeholder queries reuse one cached statement across bound values;
  # STMT_CACHE_CAP bounds growth for other SQL shapes.
  def self.prepare(sql)
    return prepare_marked(sql) if sql.include?("\x01")
    prepare_plain(sql)
  rescue Java::JavaSql::SQLException => e
    Db.raise_statement_error(e.message, e.message.include?("SQLITE_BUSY"))
  end

  # Prepare without re-entering prepare_marked. Post-lift SQL may still
  # contain \x01 inside string literals (unmarked bind_literal values);
  # those bytes are data and must not be stripped or re-dispatched.
  def self.prepare_plain(sql)
    # A `?`-bearing SQL string is a placeholder query (roundhouse#12):
    # its result depends on binds set after prepare, which are not in
    # the key, so it never joins the result-replay cache.
    parameterized = sql.include?("?")
    qcache = own_qcache
    if !qcache.nil? && !parameterized && (hit = qcache[sql])
      # A replay is not a round trip, and `capture_sql` does not count
      # it — Rails' SQLCounter skips CACHE events, and so do the other
      # two shims.
      return replay_handle(hit, sql)
    end
    record_query(sql)
    reserve_for_begin(sql)
    conn   = current_dbh
    cache  = conn.stmt_cache
    pstmt  = cache[sql]
    cached = true
    if !pstmt.nil? && conn.open_statements.key?(pstmt)
      pstmt = conn.raw.prepare_statement(sql)
      cached = false
    elsif pstmt.nil?
      pstmt = conn.raw.prepare_statement(sql)
      if cache.size < STMT_CACHE_CAP
        cache[sql] = pstmt
      else
        cached = false
      end
    end
    st = Stmt.new(pstmt, cached)
    st.conn = conn
    st.open = conn.open_statements
    st.open[pstmt] = st
    st.sql = sql
    st.capture = { rows: [], names: nil, eof: false, gen: qc_generation } if !qcache.nil? && !parameterized
    st
  rescue Java::JavaSql::SQLException
    release_txn_pin_if_idle(Fiber[:db_handle])
    raise
  end

  # A Relation read with its hash-condition values marked for binding;
  # see db_cruby.rb's `prepare_marked`. `stmt.sql` stays the placeholder
  # SQL (the statement cache's key); the capture carries the result-cache
  # key, the read with its values written in, which `finalize` publishes
  # under and a promoting replay re-runs.
  def self.prepare_marked(marked)
    binds = ActiveRecord::Relation.lift_binds(marked)
    sql = binds[0].to_s
    key = binds[1].to_s
    return prepare_plain(key) if binds.length <= 2
    qcache = own_qcache
    cacheable = !qcache.nil? && !key.include?("?")
    if cacheable && (hit = qcache[key])
      return replay_handle(hit, key)
    end
    st = prepare_plain(sql)
    i = 2
    while i < binds.length
      if binds[i] == "i"
        bind_int(st, i / 2, binds[i + 1].to_i)
      else
        bind_text(st, i / 2, binds[i + 1])
      end
      i += 2
    end
    st.capture = { rows: [], names: nil, eof: false, key: key, gen: qc_generation } if cacheable
    st
  end

  # Explicit uncached reads skip statement reuse, retaining result replay.
  # finalize closes real transient statements, including replay promotion.
  def self.prepare_uncached(sql)
    qcache = own_qcache
    parameterized = sql.include?("?")
    if !qcache.nil? && !parameterized && (hit = qcache[sql])
      return replay_handle(hit, sql)
    end
    record_query(sql)
    reserve_for_begin(sql)
    conn = current_dbh
    pstmt = conn.raw.prepare_statement(sql)
    st = Stmt.new(pstmt, false)
    st.conn = conn
    st.open = conn.open_statements
    st.open[pstmt] = st
    st.sql = sql
    st.capture = { rows: [], names: nil, eof: false, gen: qc_generation } if !qcache.nil? && !parameterized
    st
  rescue Java::JavaSql::SQLException
    release_txn_pin_if_idle(Fiber[:db_handle])
    raise
  end

  # Run the query exactly once, lazily. `sqlite_adapter.rb`'s `select_rows`
  # calls `column_count` before the first `step?`, so either entry point
  # may be first to need a live ResultSet — execute on whichever wins and
  # latch it so the other reuses the same cursor.
  def self.ensure_executed(stmt)
    return if stmt.executed
    note_prepared_write(stmt.sql)
    # Not `execute_query`, nor `get_meta_data` to tell: Xerial raises from both for a statement with no result columns (#2492).
    if stmt.pstmt.execute
      stmt.rs = stmt.pstmt.get_result_set
    else
      note_prepared_txn(stmt)
    end
    stmt.executed = true
  end

  # As `exec` does, but here: the statement belongs to one connection from its
  # prepare. `finalize` gives back one whose BEGIN never ran.
  def self.reserve_for_begin(sql)
    reserve_txn_connection if txn_word(sql) == "BEGIN" && !in_lease?
    nil
  end

  # `in_txn` is kept by hand, unlike db_cruby.rb's `transaction_active?`, so a
  # prepared BEGIN or COMMIT has to move it as one through `exec` does.
  def self.note_prepared_txn(stmt)
    case txn_word(stmt.sql)
    when "BEGIN" then stmt.conn.in_txn = true
    when "COMMIT", "END", "ROLLBACK" then stmt.conn.in_txn = false
    end
    nil
  end

  def self.step?(stmt)
    if (hit = stmt.replay)
      if stmt.pos < hit[:rows].length
        stmt.row = hit[:rows][stmt.pos]
        stmt.pos += 1
        return true
      end
      return false if hit[:eof]
      if stmt.stale
        raise ActiveRecord::StatementInvalid, "a cached read crossed a write before it could read its remaining rows; they are no longer defined (see roundhouse #2475)"
      end
      if !(live = stmt.live).nil?
        # A completion read ahead and left the ResultSet on the next row.
        stmt.live = nil
        stmt.pstmt = live.pstmt
        stmt.rs = live.rs
        stmt.executed = true
        stmt.cached = false
        stmt.replay = nil
        stmt.open = live.open
        stmt.open[live.pstmt] = stmt
        stmt.read_ahead = true
        return true
      end
      # Cached prefix exhausted without eof (the first consumer stopped
      # early) — promote to a real transient statement, fast-forwarded
      # past the rows already replayed.
      conn = current_dbh
      pstmt = conn.raw.prepare_statement(stmt.sql)
      stmt.pstmt = pstmt
      stmt.cached = false
      stmt.replay = nil
      stmt.open = conn.open_statements
      stmt.open[pstmt] = stmt
      ensure_executed(stmt)
      stmt.pos.times { stmt.rs.next }
      return stmt.rs.next
    end
    raise ActiveRecord::StatementInvalid, "a cached read crossed a write before it could read its remaining rows; they are no longer defined (see roundhouse #2475)" if stmt.stale
    ensure_executed(stmt)
    ok = !stmt.rs.nil? && stmt.rs.next
    if (c = stmt.capture)
      if ok && c[:rows].length >= QC_CAPTURE_ROWS
        # Bounded like the other two shims (db.rb `QC_CAPTURE_ROWS`).
        stmt.capture = nil
      elsif ok
        c[:names] = column_names_of(stmt) if c[:names].nil?
        n = c[:names].length
        row = Array.new(n)
        i = 0
        while i < n
          row[i] = stmt.rs.get_object(i + 1)
          i += 1
        end
        c[:rows] << row
      else
        c[:eof] = true
      end
    end
    ok
  rescue StandardError => e
    statement_failed(stmt, "step", e)
  end

  def self.column_names_of(stmt)
    md = stmt.rs.get_meta_data
    n = md.get_column_count
    (1..n).map { |k| md.get_column_name(k) }
  end

  def self._current_row(_stmt)
    nil
  end

  def self._stmt_columns(_stmt)
    nil
  end

  def self.column_int(stmt, i)
    return stmt.row[i].to_i if stmt.replay
    stmt.rs.get_int(i + 1)
  end

  def self.column_float(stmt, i)
    return stmt.row[i].to_f if stmt.replay
    stmt.rs.get_double(i + 1)
  end

  # Per-request query cache — Rails' Active Record query cache: an
  # identical SELECT within one request replays the first result, and
  # any write (`exec`) empties the cache. The shared overlay dispatch
  # brackets every request with these two calls. Fiber storage is
  # thread-local under Puma's thread-per-request, so each worker thread
  # has its own cache. Same design as db_cruby.rb and db.rb.
  def self.query_cache_begin
    # The partial replays stay registered: `uncached` and `exec_params`
    # turn the cache back on inside the same request, and a later write
    # must still reach them. A lease's end drops an abandoned request's
    # (`release_open_statements`).
    Fiber[:rh_qcache_owner] = Fiber.current
    Fiber[:rh_qcache] = {}
    # Shared, not an integer in the slot: a child thread copies the slot, and its write must reach this fiber's captures.
    Fiber[:rh_qc_gen] = [Object.new]
  end

  # This fiber's query cache, or nil. Fiber storage is copied into a
  # thread or fiber started from this one, and the copy would share the
  # Hash: the job drain thread, which a request's first job starts, read
  # that request's cache for the life of the process, and only its own
  # writes emptied it. The cache carries the fiber that turned it on, as
  # the partial replays do (`own_partials`); another reads the database.
  # A write is not asked who owns the cache: whoever copied the slot
  # still empties it (`exec`, `exec_returning`), as before.
  def self.own_qcache
    qcache = Fiber[:rh_qcache]
    return nil if qcache.nil? || !Fiber[:rh_qcache_owner].equal?(Fiber.current)
    qcache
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
    s = sql.to_s.sub(QC_LEADING_TRIVIA, "")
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
    return nil if !write_sql?(sql)
    partials = own_partials(false)
    if !partials.nil? && !partials.empty?
      # A ROLLBACK runs even when a completion fails, as through `Db.write`.
      complete_before_write(sql.to_s.sub(QC_LEADING_TRIVIA, ""))
    end
    empty_query_cache
    nil
  end

  def self.query_cache_end
    complete_partial_replays
  ensure
    # Off even when a completion raised, as the Spinel shim's `qc_end`.
    Fiber[:rh_qcache] = nil
    Fiber[:rh_qc_gen] = nil
  end

  def self.qc_generation
    gen = Fiber[:rh_qc_gen]
    gen.nil? ? nil : gen[0]
  end

  # The slots, not `own_qcache`: a write by a fiber or thread the request started must reach the request's cache too.
  def self.empty_query_cache
    gen = Fiber[:rh_qc_gen]
    # A new object, not a count: two threads adding to one count can lose a write.
    gen[0] = Object.new unless gen.nil?
    qcache = Fiber[:rh_qcache]
    qcache.clear unless qcache.nil?
  end

  # A replay handle over a cached result. One whose result is partial (the
  # first consumer stopped early) would re-run its SQL once its consumer
  # passes the captured rows; it is kept so `complete_partial_replays` can
  # read the rest first.
  def self.replay_handle(hit, sql)
    st = Stmt.new(nil, false)
    st.sql = sql
    st.replay = hit
    own_partials(true) << st if !hit[:eof]
    st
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
    partials.each { |st| st.stale = true } if !partials.nil?
    Fiber[:rh_qc_partials] = nil
    nil
  end


  # As in db_cruby.rb: before a write, and before a block the cache is off
  # for, each partial replay reads the rest of its rows, so it never
  # re-runs its SQL after the write and skips rows by count (#2475).
  # Rows a completion reads for one partial replay, as the other shims'
  # `QC_COMPLETE_ROWS`. Past them the replay goes on from the open
  # ResultSet, so a large result is not copied.
  QC_COMPLETE_ROWS = 256

  def self.complete_partial_replays
    partials = own_partials(false)
    return nil if partials.nil?
    # A handle leaves the list once its rows are read (or it is done), so
    # one that raises keeps itself and every later one for a retried write.
    # One left reading from an open ResultSet stays, for a write to mark stale.
    k = 0
    while k < partials.length
      st = partials[k]
      if st.read_ahead
        # It took over a completion's open ResultSet: it stays on the list
        # while that is open, so a later write still marks it stale.
        if st.pstmt.nil?
          partials.delete_at(k)
        else
          k += 1
        end
        next
      end
      hit = st.replay
      if hit.nil? || hit[:eof] || st.done
        partials.delete_at(k)
        next
      end
      if !st.live.nil?
        k += 1
        next
      end
      conn = current_dbh
      pstmt = conn.raw.prepare_statement(st.sql)
      rows = hit[:rows].dup
      keep = false
      rs = nil
      begin
        rs = pstmt.execute_query
        n = rs.get_meta_data.get_column_count
        ok = rs.next
        skipped = 0
        while ok && skipped < hit[:rows].length
          skipped += 1
          ok = rs.next
        end
        while ok && rows.length < QC_COMPLETE_ROWS
          row = Array.new(n)
          i = 0
          while i < n
            row[i] = rs.get_object(i + 1)
            i += 1
          end
          rows << row
          ok = rs.next
        end
        keep = ok
      ensure
        pstmt.close if !keep
      end
      done = { rows: rows, names: hit[:names], eof: !keep }
      done[:key] = hit[:key] if hit.key?(:key)
      st.replay = done
      if keep
        # The ResultSet is left on the row after them; the connection's open
        # set owns it until the replay takes it over or is finalized.
        live = Stmt.new(pstmt, false)
        live.sql = st.sql
        live.rs = rs
        live.executed = true
        live.open = conn.open_statements
        live.open[pstmt] = live
        st.live = live
        k += 1
      else
        partials.delete_at(k)
      end
    end
    nil
  rescue Java::JavaSql::SQLException => e
    Db.raise_statement_error(e.message, e.message.include?("SQLITE_BUSY"))
  end

  # A write crosses each replay going on from an open ResultSet: it raises
  # when it next needs it, as on the other shims.
  def self.mark_live_replays_stale
    partials = own_partials(false)
    partials.each { |st| st.stale = true if !st.live.nil? || st.read_ahead } if !partials.nil?
    nil
  end

  # Is the replay cache on for this fiber? (`ActiveRecord::Base.uncached`)
  def self.query_cache_enabled?
    !own_qcache.nil?
  end

  # The request read snapshot and background checkpoints are
  # implemented in the CRuby and Spinel shims (db_cruby.rb, db.rb), not
  # yet in this one. Here they
  # are accepted and do nothing, so the shared dispatcher and test
  # harness call them unconditionally; this lane still reads in
  # autocommit and checkpoints inside COMMIT.
  def self.read_snapshot_begin
    nil
  end

  def self.read_snapshot_end
    nil
  end

  def self.checkpoint_in_background!
    nil
  end

  def self.column_text(stmt, i)
    if stmt.replay
      v = stmt.row[i]
      return v.nil? ? "" : v.to_s
    end
    v = stmt.rs.get_string(i + 1)
    v.nil? ? "" : v.to_s
  end

  # Nullable-column reads (see db_cruby.rb): NULL stays nil instead of
  # collapsing to the type's zero. JDBC reports NULL out-of-band —
  # `getObject` is nil, and `wasNull` after a typed get — so read the
  # object first and only then coerce.
  def self.column_int_opt(stmt, i)
    v = stmt.replay ? stmt.row[i] : stmt.rs.get_object(i + 1)
    v.nil? ? nil : v.to_i
  end

  def self.column_float_opt(stmt, i)
    v = stmt.replay ? stmt.row[i] : stmt.rs.get_object(i + 1)
    v.nil? ? nil : v.to_f
  end

  def self.column_decimal_opt(stmt, i, scale = nil)
    ActiveSupport.cast_decimal_column(stmt.replay ? stmt.row[i] : stmt.rs.get_object(i + 1), scale)
  end

  def self.column_text_opt(stmt, i)
    v = stmt.replay ? stmt.row[i] : stmt.rs.get_string(i + 1)
    v.nil? ? nil : v.to_s
  end

  def self.column_bool_opt(stmt, i)
    v = stmt.replay ? stmt.row[i] : stmt.rs.get_object(i + 1)
    v.nil? ? nil : v.to_i != 0
  end

  # Raw typed column read (see db_cruby.rb): JDBC getObject gives the
  # driver's native value — Integer/Long for INTEGER affinity, Double
  # for REAL, String for TEXT, nil for NULL. Normalize java.lang
  # numerics via to_i/to_f pass-through is unnecessary — JRuby coerces
  # them to Ruby Integer/Float on comparison and arithmetic.
  def self.column_value(stmt, i)
    return stmt.row[i] if stmt.replay
    stmt.rs.get_object(i + 1)
  end

  # Read column metadata from the ResultSet (valid once the query has run
  # but before the first row is fetched). Universally supported across
  # JDBC drivers — unlike PreparedStatement.getMetaData(), whose
  # pre-execution behaviour varies. `ensure_executed` makes a
  # `column_count`-before-`step?` call order work.
  def self.column_count(stmt)
    return stmt.replay[:names].length if stmt.replay
    ensure_executed(stmt)
    return 0 if stmt.rs.nil?
    stmt.rs.get_meta_data.get_column_count
  rescue StandardError => e
    statement_failed(stmt, "step", e)
  end

  def self.column_name(stmt, i)
    return stmt.replay[:names][i] if stmt.replay
    ensure_executed(stmt)
    return nil if stmt.rs.nil?
    stmt.rs.get_meta_data.get_column_name(i + 1)
  rescue StandardError => e
    statement_failed(stmt, "step", e)
  end

  # Release the per-call handle. A pure replay held no statement. A
  # capture is published to the request's query cache on release — even
  # a partial one (eof false): the next identical SELECT replays the
  # consumed prefix and promotes past it only if it wants more. Then
  # close the ResultSet (if a query ran); a cached PreparedStatement
  # stays open with no bound values for reuse, a transient one is closed.
  def self.finalize(stmt)
    if stmt.pstmt.nil?
      # A replay handle: nothing left to complete, and only the ResultSet a
      # completion left open to close.
      stmt.done = true
      live = stmt.live
      stmt.live = nil
      release_statement(live) if !live.nil?
      return nil
    end
    if (c = stmt.capture)
      # A capture that never stepped has no column names yet; the next
      # consumer would find an empty, eof-less prefix and promote, which
      # is correct but pointless — leave it out.
      qcache = own_qcache
      key = c[:key] || stmt.sql
      # A capture a write crossed holds rows from both sides of it; Rails'
      # cache never sees those, so it is not published.
      if !c[:names].nil? && !qcache.nil? && !qcache.key?(key) && c[:gen].equal?(qc_generation)
        qcache[key] = c
      end
    end
    begin
      release_statement(stmt)
    ensure
      release_txn_pin_if_idle(stmt.conn)
    end
    nil
  end

  # Lease cleanup also covers raises before finalize and replay promotion;
  # abandoned captures must not enter the request's result cache.
  def self.release_open_statements(conn)
    # The lease ends: replays it left partial are abandoned with it.
    Fiber[:rh_qc_partials] = nil
    error = nil
    conn.open_statements.each_value do |stmt|
      begin
        release_statement(stmt, conn)
      rescue StandardError => e
        error ||= e
      end
    end
    raise error if error
  end

  def self.release_statement(stmt, conn = nil)
    pstmt = stmt.pstmt
    return nil if pstmt.nil?
    error = nil
    begin
      stmt.rs.close if stmt.rs
    rescue StandardError => e
      error = e
    end
    if stmt.cached
      begin
        pstmt.clear_parameters
      rescue StandardError => e
        error ||= e
      end
      if error
        conn ||= current_dbh
        cache = conn.stmt_cache
        cache.delete(stmt.sql) if cache[stmt.sql].equal?(pstmt)
        stmt.cached = false
      end
    end
    unless stmt.cached
      begin
        pstmt.close
      rescue StandardError => e
        error ||= e
      end
    end
    if error.nil? || (pstmt.is_closed && (stmt.rs.nil? || stmt.rs.is_closed))
      stmt.open.delete(pstmt)
      stmt.pstmt = nil
      stmt.rs = nil
    end
    stmt.capture = nil
    raise error if error
    nil
  end

  def self.statement_failed(stmt, _operation, error)
    stmt.replay = nil
    # Xerial can close the native statement after an execute error. Evict
    # the failed checkout instead of leaving a poisoned cache entry.
    cache = current_dbh.stmt_cache
    cache.delete(stmt.sql) if cache[stmt.sql].equal?(stmt.pstmt)
    stmt.cached = false
    begin
      release_statement(stmt)
    rescue StandardError
      # Failed closes remain owned until lease cleanup quarantines them.
    end
    # Not left to finalize, which returns early once the statement is released
    release_txn_pin_if_idle(stmt.conn)
    Db.raise_statement_error(error.message, error.message.include?("SQLITE_BUSY")) if error.is_a?(Java::JavaSql::SQLException)
    raise error
  end

  # Optional primitives preserve nil for callers binding a SQL NULL.
  # Generated nullable equality uses IS NULL without a slot, or = ? with a slot.
  def self.bind_int_opt(handle, idx, value)
    ps = handle.pstmt
    raise "statement is not bindable" if ps.nil? || handle.executed
    if value.nil?
      ps.set_null(idx, Java::JavaSql::Types::INTEGER)
    else
      ps.set_long(idx, value)
    end
  rescue StandardError => error
    statement_failed(handle, "bind", error)
  end

  def self.bind_text_opt(handle, idx, value)
    ps = handle.pstmt
    raise "statement is not bindable" if ps.nil? || handle.executed
    if value.nil?
      ps.set_null(idx, Java::JavaSql::Types::VARCHAR)
    else
      bind_text(handle, idx, value)
    end
  rescue StandardError => error
    statement_failed(handle, "bind", error)
  end

  def self.bind_bool_opt(handle, idx, value)
    bind_bool(handle, idx, value)
  end

  # Bind positions are one-based. Keep the full SQLite integer width.
  def self.bind_int(stmt, idx, value)
    raise "statement is not bindable" if stmt.pstmt.nil? || stmt.executed
    if value.nil?
      stmt.pstmt.set_null(idx, Java::JavaSql::Types::INTEGER)
    else
      stmt.pstmt.set_long(idx, value)
    end
  rescue StandardError => error
    statement_failed(stmt, "bind", error)
  end

  # Match the inline writer, including ASCII-only BINARY strings as TEXT.
  def self.bind_text(stmt, idx, value)
    pstmt = stmt.pstmt
    raise "statement is not bindable" if pstmt.nil? || stmt.executed
    value = value.to_s
    if value.include?("\0") || (value.encoding == Encoding::BINARY && !value.ascii_only?)
      pstmt.set_bytes(idx, value.to_java_bytes)
    else
      pstmt.set_string(idx, value)
    end
  rescue StandardError => error
    statement_failed(stmt, "bind", error)
  end

  # SQLite boolean values are integers, with NULL distinct from false/0.
  def self.bind_bool(stmt, idx, value)
    pstmt = stmt.pstmt
    raise "statement is not bindable" if pstmt.nil? || stmt.executed
    if value.nil?
      pstmt.set_null(idx, Java::JavaSql::Types::INTEGER)
    else
      pstmt.set_int(idx, value ? 1 : 0)
    end
  rescue StandardError => error
    statement_failed(stmt, "bind", error)
  end

  def self.last_insert_rowid
    st = current_dbh.raw.create_statement
    rs = st.execute_query("SELECT last_insert_rowid()")
    rs.next
    v = rs.get_long(1)
    rs.close
    st.close
    v
  end

  def self.changes
    st = current_dbh.raw.create_statement
    rs = st.execute_query("SELECT changes()")
    rs.next
    v = rs.get_int(1)
    rs.close
    st.close
    v
  end

  # Query-log capture — identical to db_cruby.rb (issue #27). Records the
  # SQL every prepare/exec issues during the block, returns it as an
  # Array; nestable. Production never calls this, so `record_query` stays
  # a single nil check off the hot path.
  def self.capture_sql
    prev = @query_log
    log  = []
    @query_log = log
    begin
      yield
    ensure
      @query_log = prev
    end
    log
  end

  # Transaction control as Rails' SQLite adapter logs it (activerecord 8,
  # `SQLite3::DatabaseStatements`: `"BEGIN #{mode} TRANSACTION"`, and every
  # transaction here begins IMMEDIATE, as Rails 8's do), for what a
  # `sql.active_record` subscriber or a query capture sees. The statement
  # run is the bare word.
  LOGGED_TRANSACTION_SQL = { "BEGIN" => "BEGIN immediate TRANSACTION", "COMMIT" => "COMMIT TRANSACTION", "ROLLBACK" => "ROLLBACK TRANSACTION" }.freeze

  def self.record_query(sql)
    sql = LOGGED_TRANSACTION_SQL.fetch(sql, sql)
    @query_log.push(sql) unless @query_log.nil?
    if defined?(ActiveSupport::Notifications) && ActiveSupport::Notifications.respond_to?(:sql)
      ActiveSupport::Notifications.sql(sql)
    end
  end

  # SQL-value escaping primitives — copied verbatim from db_cruby.rb.
  # Writes and queries without bound parameters inline their values;
  # the lowerer controls every string that flows here.
  # BYTES go out as a hex BLOB literal, `X'…'`. A NUL cannot ride a
  # quoted literal at all (it ends the SQL text: "unrecognized token"),
  # and a binary value stored as TEXT sorts before every BLOB, so a
  # `t.binary` column filled half one way and half the other orders
  # wrong. Bytes = BINARY-encoded and not plain ASCII (lobsters'
  # `[a, b, c].pack("CCC")` confidence_order), or any string holding a
  # NUL. An ASCII-only BINARY string stays text, as it always was.
  def self.escape_string(s)
    str = s.to_s
    if str.include?("\0") || (str.encoding == Encoding::BINARY && !str.ascii_only?)
      return "X'" + str.unpack1("H*") + "'"
    end
    "'" + str.gsub("'", "''") + "'"
  end

  def self.escape_int(n)
    n.to_i.to_s
  end

  # Nullable-column writes (see db_cruby.rb): nil renders NULL.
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
    column_text(stmt, i)
  end

  def self.column_binary_opt(stmt, i)
    column_text_opt(stmt, i)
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

  def self.escape_int_list(ids)
    return "NULL" if ids.empty?

    ids.map { |i| i.to_i.to_s }.join(", ")
  end

  # The same `IN (...)` batch over string keys (a uuid primary key): each
  # key quoted as a literal, never `to_i`'d to its leading digits.
  def self.escape_string_list(ids)
    return "NULL" if ids.empty?

    ids.map { |i| escape_string(i.to_s) }.join(", ")
  end

  def self.escape_bool(b)
    b ? "1" : "0"
  end

  def self.column_bool(stmt, idx)
    column_int(stmt, idx) != 0
  end
end
