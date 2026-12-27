# frozen_string_literal: true
# Primitive Db surface — the layer that per-model adapter code sits on
# top of. The contract is database-agnostic; this file is the
# SQLite-via-libsqlite3-FFI implementation, the runtime spinel-compiled
# binaries use. The sqlite3-gem-backed sibling (`db_cruby.rb`) is the
# stock-CRuby implementation; both define `module Db` with the same
# external API. main.rb requires this file (the FFI variant);
# test_helper.rb requires `db_cruby` (the gem variant) so the existing
# `ruby -Itest test/...` developer loop keeps working under stock CRuby.
#
# API (the contract every Db shim must satisfy — must match db_cruby.rb):
#
#   Db.configure(path)         — open a database (":memory:" for tests)
#   Db.close                   — close the database
#   Db.exec(sql)               — run DDL / INSERT / UPDATE / DELETE
#   Db.prepare(sql)            — prepare a SELECT, returns stmt handle
#   Db.step?(stmt)             — advance, returns true if a row arrived
#   Db.column_int(stmt, i)     — read int column at zero-based index
#   Db.column_float(stmt, i)   — read float (REAL) column at zero-based index
#   Db.column_text(stmt, i)    — read text column at zero-based index
#   Db.column_count(stmt)      — number of columns in the prepared row
#   Db.column_name(stmt, i)    — name of column at zero-based index
#   Db.finalize(stmt)          — release the prepared stmt
#   Db.bind_int(stmt, i, v)    — bind int to `?` param i (1-based)
#   Db.bind_text(stmt, i, v)   — bind string to `?` param i (1-based)
#   Db.bind_bool(stmt, i, v)   — bind 0/1 to `?` param i (1-based)
#   Db.last_insert_rowid       — id of the last INSERTed row
#   Db.changes                 — affected-row count of the last statement
#   Db.escape_string(s)        — SQL-quote a string value
#   Db.escape_int(n)           — render an integer for SQL inlining
#
# Stmt handles are opaque pointers (`:ptr`) returned by sqlite3_prepare_v2
# via the SQL.stmt_out out-buffer. Two value paths coexist: the lowerer
# INLINES literals (`escape_string`/`escape_int`, both shimmed below) and
# BINDS runtime values (`bind_*`) when the placeholder-bind gate is on
# (roundhouse#12, ROUNDHOUSE_PARAM_BINDS). Binding keys the
# prepared-statement cache by static shape (`WHERE id = ?`) instead of
# per-value, so a query hammered with varying ids reuses one cached stmt.
# `bind_text` is unblocked at the FFI layer (spinel #576 +
# matz/spinel#686 doc fix).
#
# Module-level state is `@slots`: one DbSlot per database and role the
# app reaches (one, for an app on one database), each holding `pools`,
# N independent DbPool shards of M opaque
# dbh ptrs each (see `configure` for why it is sharded rather than one
# opaque dbh ptrs). `Db.current_conn` reads Thread.current[:db_conn] when
# set (request-scoped checkout) and falls back to the pool's first free
# handle otherwise (single-fiber test/dev mode). Existing call sites don't
# care which path they're on; they just call Db.X.
#
# Pattern mirrors `examples/ffi/sqlite/blog.rb` in the spinel repo —
# the same `ffi_func` declarations, the same out-buffer plumbing.

# Bare-metal SQLite3 FFI bindings. Only the surface area Roundhouse's
# lowerer-emitted `_adapter_*` methods need.
module SQL
  ffi_lib "sqlite3"

  ffi_const :OK,   0
  ffi_const :ROW,  100
  ffi_const :DONE, 101
  ffi_const :BUSY, 5
  # sqlite3_column_type storage classes. NULL is the one the nullable
  # reads have always needed; the rest let `column_value` hand back the
  # driver's native type instead of everything-as-text.
  ffi_const :INTEGER_TYPE, 1
  ffi_const :FLOAT_TYPE, 2
  ffi_const :TEXT_TYPE, 3
  ffi_const :BLOB_TYPE, 4
  ffi_const :NULL_TYPE, 5
  # open_v2 flags: READWRITE | CREATE | URI. The first two are what plain
  # `sqlite3_open` uses, so a non-URI path opens identically either way.
  ffi_const :OPEN_URI_RWC, 70
  # READONLY | URI, for `SQLite3::Database.new(path, readonly: true)`.
  ffi_const :OPEN_URI_READONLY, 65

  ffi_func :sqlite3_open,              [:str, :ptr],                          :int
  # `sqlite3_open` honors a `file:` URI only on a build compiled with
  # SQLITE_USE_URI; Ubuntu's is, but that is a property of the distro's sqlite
  # and not of this program. `open_v2` takes the flag explicitly, so a URI path
  # means the same thing on every build — and getting it wrong is quiet in the
  # worst way: without URI handling sqlite treats the whole
  # `file:x?mode=memory&cache=shared` string as a FILENAME and cheerfully
  # creates a file with that name, so the process serves a fresh empty database
  # from disk while every log line says it opened the one that was asked for.
  ffi_func :sqlite3_open_v2,           [:str, :ptr, :int, :str],              :int
  ffi_func :sqlite3_close,             [:ptr],                                :int
  ffi_func :sqlite3_close_v2,          [:ptr],                                :int
  # Online backup — copies one open database over another at the PAGE level.
  # Used to seed an in-memory database from a file: it replaces the whole
  # destination, so schema DDL already run against the empty destination is
  # simply superseded rather than conflicting. `step(-1)` means "all remaining
  # pages in one call", which is what a boot-time seed wants (the incremental
  # form exists to avoid holding a lock, and at boot nothing else is reading).
  ffi_func :sqlite3_backup_init,       [:ptr, :str, :ptr, :str],              :ptr
  ffi_func :sqlite3_backup_step,       [:ptr, :int],                          :int
  ffi_func :sqlite3_backup_finish,     [:ptr],                                :int
  ffi_func :sqlite3_exec,              [:ptr, :str, :ptr, :ptr, :ptr],        :int
  ffi_func :sqlite3_prepare_v2,        [:ptr, :str, :int, :ptr, :ptr],        :int
  ffi_func :sqlite3_step,              [:ptr],                                :int
  ffi_func :sqlite3_stmt_readonly,     [:ptr],                                :int
  # A stmt's SQL text: `qc_note_write` reads it only for a read-only stmt with
  # no columns (transaction control), to tell a ROLLBACK apart.
  ffi_func :sqlite3_sql,               [:ptr],                                :str
  ffi_func :sqlite3_finalize,          [:ptr],                                :int
  # Prepared-statement reuse (roundhouse#12, Path A.1). `reset` rewinds a
  # stepped stmt so it can be re-stepped; `clear_bindings` drops any bound
  # params. Cached `Db.finalize` calls these instead of `sqlite3_finalize`,
  # which now runs only at pool shutdown (see DbConn#finalize_all).
  ffi_func :sqlite3_reset,             [:ptr],                                :int
  ffi_func :sqlite3_clear_bindings,    [:ptr],                                :int
  # SQLITE_STMTSTATUS_RUN: first native steps, including replay promotions.
  # Only the boot-time opt-in diagnostic reads this native counter.
  ffi_func :sqlite3_stmt_status,       [:ptr, :int, :int],                     :int
  # Placeholder binding (roundhouse#12, Path A.2). `bind_int64` binds a
  # `?` param to an integer (int64 so lobsters-scale ids don't truncate);
  # `bind_text` binds the full byte length, including embedded
  # NULs (a negative nbyte would truncate at the first NUL). Its
  # destructor -1 is `SQLITE_TRANSIENT`
  # (`((sqlite3_destructor_type)-1)`) so sqlite copies the bytes before
  # returning — safe even if the Ruby string is later GC'd. int→:ptr
  # coercion for the -1 destructor is the spinel primitive validated in
  # spinel's test/ffi_ptr_int_literal.rb.
  ffi_func :sqlite3_bind_int64,        [:ptr, :int, :long],                   :int
  ffi_func :sqlite3_bind_double,       [:ptr, :int, :double],                 :int
  ffi_func :sqlite3_bind_null,         [:ptr, :int],                          :int
  ffi_func :sqlite3_bind_text,         [:ptr, :int, :str, :int, :ptr],        :int
  ffi_func :sqlite3_bind_blob,         [:ptr, :int, :str, :int, :ptr],        :int
  # `sqlite3_column_type` reports the storage class of a column in the
  # current row; 5 is SQLITE_NULL. The nullable-column reads below need
  # it because `sqlite3_column_int` cannot distinguish a stored 0 from
  # NULL (both come back as 0).
  ffi_func :sqlite3_column_type,       [:ptr, :int],                          :int
  ffi_func :sqlite3_column_int,        [:ptr, :int],                          :int
  ffi_func :sqlite3_column_double,     [:ptr, :int],                          :double
  ffi_func :sqlite3_column_text,       [:ptr, :int],                          :str
  # Not `:str` for a BLOB: it stops at the first NUL and answers a UTF-8 String, where the sqlite3 gem answers every byte as ASCII-8BIT.
  ffi_source <<~C
    #include <sqlite3.h>
    const char *rh_sqlite3_column_blob(void *stmt, int i) {
      const void *p = sqlite3_column_blob((sqlite3_stmt *)stmt, i);
      sp_ffi_bin_len = sqlite3_column_bytes((sqlite3_stmt *)stmt, i);
      return p ? (const char *)p : "";
    }
  C
  ffi_func :rh_sqlite3_column_blob,    [:ptr, :int],                          :binstr
  ffi_func :sqlite3_column_count,      [:ptr],                                :int
  ffi_func :sqlite3_column_name,       [:ptr, :int],                          :str
  ffi_func :sqlite3_errmsg,            [:ptr],                                :str
  ffi_func :sqlite3_last_insert_rowid, [:ptr],                                :long
  ffi_func :sqlite3_changes,           [:ptr],                                :int
  # 3035000 for 3.35.0; Db.exec_returning needs at least that.
  ffi_func :sqlite3_libversion_number, [],                                    :int
  # 0 while the connection is inside a transaction (BEGIN … COMMIT),
  # non-zero in autocommit — the "is a transaction open?" probe the
  # request read snapshot and the write permit ask before acting.
  ffi_func :sqlite3_get_autocommit,    [:ptr],                                :int
  # `SQLite3::Database` (runtime/spinel/sqlite3_database.rb): a busy
  # timeout per connection, and 64-bit integer columns.
  ffi_func :sqlite3_busy_timeout,      [:ptr, :int],                          :int
  ffi_func :sqlite3_column_int64,      [:ptr, :int],                          :long
  # `execute_batch` splits its SQL where `sqlite3_complete` says a
  # statement ends, and binds only a statement with as many `?`s as values.
  ffi_func :sqlite3_complete,          [:str],                                :int
  ffi_func :sqlite3_bind_parameter_count, [:ptr],                             :int
  # A Hash of bind values binds each value to its `:name`.
  ffi_func :sqlite3_bind_parameter_index, [:ptr, :str],                       :int

  # Out-params — sqlite3_open writes the db handle here, prepare_v2
  # writes the stmt handle. 8 bytes is enough for a 64-bit pointer.
  ffi_buffer :db_out,   8
  ffi_buffer :stmt_out, 8
  # Separate from db_out: the seed source is opened while the pool's handles
  # already exist, and reusing db_out would overwrite a live one.
  ffi_buffer :seed_out, 8
  # The background checkpointer's own connection, opened from its thread
  # after the pool exists — its own buffer for the same reason as seed_out.
  ffi_buffer :ckpt_out, 8
  # `SQLite3::Database`'s own out-params, so an app's connection never
  # writes into a buffer the pool reads.
  ffi_buffer :sq_db_out, 8
  ffi_buffer :sq_stmt_out, 8
  ffi_read_ptr :read_ptr, 0
end

# One pooled SQLite connection plus its prepared-statement cache
# (roundhouse#12). Prepared stmts are bound to the connection they were
# prepared on and carry their own cursor, so the cache MUST be
# per-connection: a global SQL->stmt map would let two cooperative fibers
# (each leasing a different pool handle) hand back the same stmt and
# corrupt each other's cursor mid-iteration. Because the pool leases a
# DbConn to exactly one fiber at a time, the per-connection cache is also
# concurrency-safe without a mutex.
#
# Cache key is the fully-composed SQL string. With the placeholder-bind
# gate on (roundhouse#12), runtime values emit as `?` and the key is the
# static query shape (`WHERE id = ?`), so a query hammered with varying
# ids reuses one entry. With the gate off the lowerer inlines literals
# (`WHERE id = 1`) and id-bearing queries key per-id; the CAP below
# bounds growth in that mode.
#
# CAP bounds the CACHE. Until 2026-07-29 it did NOT bound the prepared
# STATEMENTS, and the difference was the AOT lane's whole memory story.
# Past the cap `prepare_cached` still prepared a stmt and returned it
# UNCACHED, and `Db.finalize` — which resets rather than closes, correct
# for a cached stmt that must survive for its next use — never finalized
# it. Nothing held a reference, so every query past the cap leaked one
# sqlite3 stmt and its compiled program. With the bind gate OFF (the
# default) keys are per-VALUE, so the cap is reached almost immediately
# and effectively every query leaked: measured at ~8 MB per 114-visit
# benchmark iteration, growing linearly to the 535 MB peak the published
# page reports — the worst cell on it, and above Rails.
#
# What made that hard to see from outside: it is invisible to the obvious
# probes. Replaying ONE route is flat however many times (its few shapes
# fit under the cap), and it is indifferent to page size — 4560 renders of
# the 292 KB /u tree retain the same ~27 MB as 4560 renders of the 2 KB
# /about. Only a MIX of routes overflows the cap, so the growth looked
# like it tracked route variety rather than the cap it actually tracked.
#
# Cache new SQL until the request boundary, then evict back to CAP.
# Reentrant prepares of an already checked-out statement are transient;
# DbConn tracks their ownership too, so finalize really closes them.
# The lease's ensure releases abandoned cursors before trimming, including
# when hydration or a bind expression raised before Db.finalize.
# One owned statement: the composed SQL and its prepared stmt ptr. A concrete
# user class (not a raw ptr) so an Array of these types concretely the way
# ConnectionPool's @free does — spinel infers the element type from the
# first `push`, which lets `length`/`[]` resolve (a poly_array of bare ptrs
# does not support them).
class Stmt
  def initialize(sql, ptr, cached)
    @sql = sql
    @ptr = ptr
    @cached = cached
    @in_use = true
    @closed = false
    @stat_runs = 0
  end

  def cached
    @cached
  end

  def stat_runs
    @stat_runs
  end

  def sql
    @sql
  end

  def ptr
    @ptr
  end

  def in_use
    @in_use
  end

  def closed
    @closed
  end

  def checkout
    @in_use = true
    nil
  end

  def release
    rc = SQL::OK
    if @cached
      reset_rc = SQL.sqlite3_reset(@ptr)
      clear_rc = SQL.sqlite3_clear_bindings(@ptr)
      rc = reset_rc == SQL::OK ? clear_rc : reset_rc
      # A failed reset/clear cannot leave an idle, reusable cache entry.
      @cached = false if rc != SQL::OK
    end
    if !@cached
      # Read before finalize, which destroys the pointer even on failure.
      @stat_runs = SQL.sqlite3_stmt_status(@ptr, 6, 0) if DbConn::STMT_STATS
      close_rc = SQL.sqlite3_finalize(@ptr)
      rc = close_rc if rc == SQL::OK
      # sqlite3_finalize destroys the statement even when it reports the
      # preceding execution error. No native resource remains owned.
      @closed = true
    end
    @in_use = false
    rc
  end
end

# One cached SELECT result in a request's query cache: the rows as they
# were stepped, every column of each, plus whether the consumer reached
# the end. Cells are stored by STORAGE CLASS in four parallel typed
# arrays (kind + int + float + text, indexed row * ncols + col) rather
# than as one poly row array, so a replayed read is a typed array index
# and nothing is boxed. `eof` false means the first consumer stopped
# early (a `LIMIT 1` reader steps once and never asks again); a replay
# that wants more than the recorded prefix promotes to a real
# re-execution (see DbConn#qc_step?), the same rule as db_cruby.rb.
class QcEntry
  def initialize(sql, ncols, names)
    @sql = sql
    @ncols = ncols
    @names = names
    @kinds = []
    @ints = []
    @floats = [0.0]
    @floats.pop
    @texts = [""]
    @texts.pop
    @nrows = 0
    @eof = false
  end

  def qc_sql
    @sql
  end

  def ncols
    @ncols
  end

  def col_names
    @names
  end

  def nrows
    @nrows
  end

  def eof
    @eof
  end

  def mark_eof
    @eof = true
    nil
  end

  # Copy the current row of a real stmt, every column, by storage class:
  # 0 NULL, 1 INTEGER, 2 REAL, 3 TEXT (a BLOB is kept as its binary
  # String, as Db.column_value answers it).
  def record_row(stmt)
    i = 0
    while i < @ncols
      t = SQL.sqlite3_column_type(stmt, i)
      if t == SQL::NULL_TYPE
        @kinds.push(0)
        @ints.push(0)
        @floats.push(0.0)
        @texts.push("")
      elsif t == SQL::INTEGER_TYPE
        @kinds.push(1)
        @ints.push(SQL.sqlite3_column_int64(stmt, i))
        @floats.push(0.0)
        @texts.push("")
      elsif t == SQL::FLOAT_TYPE
        @kinds.push(2)
        @ints.push(0)
        @floats.push(SQL.sqlite3_column_double(stmt, i))
        @texts.push("")
      else
        @kinds.push(3)
        @ints.push(0)
        @floats.push(0.0)
        v = Db.cell_text(stmt, i)
        @texts.push(v.nil? ? "" : v)
      end
      i += 1
    end
    @nrows += 1
    nil
  end

  def cell_kind(row, i)
    v = @kinds[row * @ncols + i]
    # Spinel tip (ea683750+): Array[Integer]#[] is Integer? (sp_oint).
    # Coalesce so qc_int / column_int stay plain Integer and
    # `_adapter_count` does not unify to sp_oint against sp_poly_count_val.
    v.nil? ? 0 : v
  end

  def cell_int(row, i)
    v = @ints[row * @ncols + i]
    v.nil? ? 0 : v
  end

  def cell_float(row, i)
    v = @floats[row * @ncols + i]
    v.nil? ? 0.0 : v
  end

  def cell_text(row, i)
    v = @texts[row * @ncols + i]
    v.nil? ? "" : v
  end

  # The first `rows` rows of `other` (same SQL), cell for cell: rows a
  # replay has already read keep the values it read (#2441).
  def copy_rows(other, rows)
    r = 0
    while r < rows
      i = 0
      while i < @ncols
        @kinds.push(other.cell_kind(r, i))
        @ints.push(other.cell_int(r, i))
        @floats.push(other.cell_float(r, i))
        @texts.push(other.cell_text(r, i))
        i += 1
      end
      @nrows += 1
      r += 1
    end
    nil
  end
end

# A replay in progress: which entry, which row the cursor sits on (-1
# before the first step), and the real stmt it promoted to when the
# recorded prefix ran out (0 = still replaying).
class QcCursor
  def initialize(entry, preparable)
    @entry = entry
    @preparable = preparable
    @pos = -1
    @promoted = false
    @real_ptr = nil
    @live_ptr = nil
    @stale = false
  end

  # A write ran on the connection after `qc_end` left `live_ptr` open:
  # what that stmt reads next is undefined (#2441).
  def stale
    @stale
  end

  def mark_stale
    @stale = true
    nil
  end

  # The real stmt `qc_end` left positioned just past the rows it read
  # for this replay, when the result ran past its bound (#2441).
  def live_ptr
    @live_ptr
  end

  def preparable
    @preparable
  end

  def promoted
    @promoted
  end

  def qc_entry
    @entry
  end

  def row_pos
    @pos
  end

  def advance_row
    @pos += 1
    nil
  end

  def real_ptr
    @real_ptr
  end

  def promote_to(ptr)
    @promoted = true
    @real_ptr = ptr
    nil
  end

  # The rows read when the cache ended, in place of the partial capture,
  # and the stmt that goes on past them (nil at eof); the position stays
  # where the consumer is (#2441).
  def complete_with(entry, live)
    @entry = entry
    @live_ptr = live
    nil
  end
end

class DbConn
  CAP = 128
  # Distinct prepared SQL retained for RH_STMT_STATS. Past this, the snapshot
  # keeps the cap and sets distinct_sql_capped instead of storing every string.
  STAT_SQL_CAP = 4096
  STMT_STATS_DEST = ENV.fetch("RH_STMT_STATS", "")
  STMT_STATS = STMT_STATS_DEST != "" && STMT_STATS_DEST != "0"

  def initialize(dbh)
    @dbh = dbh
    @entries = []
    # The same cached statements keyed by SQL, so a miss is a Hash probe
    # instead of a scan of @entries. SQL that inlines its values misses
    # almost every time: campfire's sidebar for a user with 10,000 direct
    # rooms prepares 30,011 distinct strings in one lease, and a scan per
    # miss made that request quadratic in its own statements. Each SQL is
    # in @entries at most once (a busy hit is a transient), so one key
    # per entry; every place that drops an entry drops its key.
    @entry_by_sql = {}
    # Every checkout, including busy-hit transients and replay promotions.
    # Entry flags protect ownership before step and after SQLITE_DONE;
    # the usually short list avoids hash mutations on the query hot path.
    @open = []
    # The per-request query cache (see `qc_begin`). Off until a request
    # leases this connection, so scripts and tests that call Db directly
    # see plain round trips unless they ask.
    @qc_on = false
    @qc_by_sql = {}
    @qc_recording = {}
    @qc_cursors = []
    # The request read snapshot (Db.read_snapshot_begin): 0 off, 1 wanted,
    # 2 open, plus the bracket depth. On the connection because a snapshot
    # IS one connection's transaction, and the lease gives it one holder.
    @snap = 0
    @snap_depth = 0
    # Whether this connection's holder has the write permit (Db.exec).
    # The permit belongs to the CONNECTION for the same reason: BEGIN and
    # COMMIT run under one lease, and nothing else uses it meanwhile.
    @holds_permit = false
    # wal_autocheckpoint=0 applied (Db.checkpoint_in_background!).
    @manual_ckpt = false
    @stat_hits = 0
    @stat_misses = 0
    @stat_failures = 0
    @stat_peak = 0
    @stat_trims = 0
    @stat_evictions = 0
    @stat_finalizations = 0
    @stat_runs = 0
    @stat_transient = 0
    @stat_qc_hits = 0
    @stat_qc_misses = 0
    @stat_qc_bypasses = 0
    @stat_sql = nil
    @stat_sql_capped = false
    @stat_sql = {} if STMT_STATS
  end

  def dbh
    @dbh
  end

  def snap
    @snap
  end

  def snap=(v)
    @snap = v
  end

  def snap_depth
    @snap_depth
  end

  def snap_depth=(v)
    @snap_depth = v
  end

  def holds_permit
    @holds_permit
  end

  def holds_permit=(v)
    @holds_permit = v
  end

  def manual_ckpt
    @manual_ckpt
  end

  def manual_ckpt=(v)
    @manual_ckpt = v
  end

  def in_txn?
    SQL.sqlite3_get_autocommit(@dbh) == 0
  end

  # Run a statement with no rows (BEGIN, COMMIT) through the prepared-
  # statement cache instead of `sqlite3_exec`, which parses its SQL on
  # every call. The snapshot issues two of these per GET; re-preparing
  # them each time is the cost that made the snapshot a net loss on the
  # CRuby lane. Returns true on success.
  def run_cached(sql)
    ptr = prepare_cached(sql)
    rc = SQL.sqlite3_step(ptr)
    # Internal snapshot statements obey the same checkout contract as reads.
    # A failed reset disposes the statement; callers retain their rollback path.
    begin
      release(ptr)
    rescue StandardError
      return false
    end
    rc == SQL::DONE
  end

  # Return an idle cached statement, or a transient on a busy hit. A
  # paused outer cursor must keep both its position and its bindings.
  # Search from the most-recent end of the concretely typed Stmt array.
  # Hits move to that end so repeated hot lookups stop at the first entry.
  # A miss skips the search: @entry_by_sql says the SQL is not cached.
  # New SQL is cached without a cap check; trim! bounds it at lease end.
  def prepare_cached(sql)
    return prepare_owned(sql, true) if @entry_by_sql[sql].nil?

    cached = true
    last = @entries.length - 1
    i = last
    while i >= 0
      e = @entries[i]
      if e.sql == sql
        # Move in place: keep the array's concrete element type and the
        # statement pointer, including any cursor currently using it.
        if i < last
          j = i
          while j < last
            @entries[j] = @entries[j + 1]
            j += 1
          end
          @entries[last] = e
        end
        if !e.in_use
          # Only a successful release makes a statement idle; its cursor
          # and bindings are already reset and cleared.
          @stat_hits += 1 if STMT_STATS
          e.checkout
          @open.push(e)
          return e.ptr
        end
        cached = false
        break
      end
      i -= 1
    end
    prepare_owned(sql, cached)
  end

  # Reads with many SQL shapes share checkout and lease cleanup with
  # busy-hit transient statements.
  def prepare_uncached(sql)
    prepare_owned(sql, false)
  end

  # Keep @entries and @entry_by_sql in lockstep: every cached insert and
  # drop goes through these two so a later eviction path cannot update
  # one structure without the other.
  def index_cached(entry)
    @entries.push(entry)
    @entry_by_sql[entry.sql] = entry
    nil
  end

  def unindex_cached(entry)
    @entry_by_sql.delete(entry.sql)
    nil
  end

  def prepare_owned(sql, cached)
    # `SQL.stmt_out` is ONE 8-byte out-buffer for the whole process (an
    # `ffi_buffer`, static C storage). Under parallel OS workers two
    # connections preparing at the same moment wrote their statement
    # pointers into it in turn, and one of them read the other's: a
    # statement then belonged to two connections, and the second use of
    # it — a `sqlite3_clear_bindings` on a handle another thread was
    # stepping, or a finalize of a statement already finalized — took the
    # process down within a second of parallel load on the room page
    # (matz/spinel#4312: needed many requests on distinct connections,
    # not the collector; the lease and the pool were clean). The prepare
    # and the read of its out-buffer are one critical section now. No
    # raise inside the lock: `synchronize` has no ensure on this lane.
    rc = 0
    st = 0
    Db.prepare_lock.synchronize do
      rc = SQL.sqlite3_prepare_v2(@dbh, sql, -1, SQL.stmt_out, nil)
      st = rc == SQL::OK ? SQL.read_ptr(SQL.stmt_out) : 0
    end
    if rc != SQL::OK
      @stat_failures += 1 if STMT_STATS
      Db.raise_statement_error("Db.prepare failed (" + rc.to_s + "): " + SQL.sqlite3_errmsg(@dbh) + " — sql: " + sql, rc == SQL::BUSY)
    end
    entry = Stmt.new(sql, st, cached)
    index_cached(entry) if cached
    @open.push(entry)
    if STMT_STATS
      @stat_misses += 1
      @stat_transient += 1 if !cached
      remember_stat_sql(sql)
      @stat_peak = @entries.length if @entries.length > @stat_peak
    end
    st
  end

  # Logical finalize. Unlike a cached statement, a busy-hit transient has
  # no future owner and must be finalized, not just reset.
  def release(ptr)
    # Nested readers normally finish in reverse order, so the common
    # case is the tail. Arbitrary finalize order is supported too.
    i = @open.length - 1
    while i >= 0
      e = @open[i]
      if e.ptr == ptr
        rc = e.release
        stats_released(e) if STMT_STATS && e.closed
        @open.delete_at(i)
        if rc != SQL::OK
          discard_closed
          raise "Db.release failed (" + rc.to_s + "): " + SQL.sqlite3_errmsg(@dbh)
        end
        return nil
      end
      i -= 1
    end
    nil
  end

  # The lease boundary owns every remaining checkout. Do not publish
  # partial query-cache captures from readers that failed to finalize.
  def release_all
    rc = SQL::OK
    i = 0
    while i < @open.length
      release_rc = @open[i].release
      stats_released(@open[i]) if STMT_STATS && @open[i].closed
      rc = release_rc if rc == SQL::OK
      i += 1
    end
    @open.clear
    # The lease is over: a replay its request never finalized (it raised
    # first) is dropped here, since the cache toggles keep in-flight
    # cursors (#2441).
    @qc_cursors = []
    if rc != SQL::OK
      discard_closed
      raise "Db.release failed (" + rc.to_s + "): " + SQL.sqlite3_errmsg(@dbh)
    end
    nil
  end

  def discard_closed
    i = @entries.length - 1
    while i >= 0
      if @entries[i].closed
        unindex_cached(@entries[i])
        @stat_evictions += 1 if STMT_STATS
        @entries.delete_at(i)
      end
      i -= 1
    end
    nil
  end

  # Bring the cache back to CAP after lease cleanup. An explicit mid-lease
  # trim retains live entries even if that leaves the cache above CAP.
  #
  # Keeps the CAP most-recent entries — the tail, since `prepare_cached`
  # appends misses and moves hits there. With per-value keys recency is the best
  # available proxy for reuse; with shapes the whole set fits and this
  # never fires. Rebuilds the array rather than deleting in place: a fresh
  # Array whose first push is a Stmt types concretely, which is the same
  # reason `Stmt` is a class and not a bare ptr.
  def trim!
    return nil if @entries.length <= CAP
    keep = []
    drop_before = @entries.length - CAP
    @stat_trims += 1 if STMT_STATS
    i = 0
    while i < @entries.length
      if i < drop_before && !@entries[i].in_use
        unindex_cached(@entries[i])
        if STMT_STATS
          @stat_evictions += 1
          stats_finalize(@entries[i].ptr)
        end
        SQL.sqlite3_finalize(@entries[i].ptr)
      else
        keep.push(@entries[i])
      end
      i += 1
    end
    @entries = keep
    nil
  end

  # ── the per-request query cache ─────────────────────────────────────
  #
  # Rails wraps every request in the Active Record query cache: an
  # identical SELECT within one request replays the first result, and
  # any write empties the cache. The CRuby shim (db_cruby.rb) has had
  # the same discipline since issue #12; this lane had only the
  # prepared-statement cache above, so every repeat was a round trip —
  # campfire's `Current.account` is `Account.first`, asked 23 times per
  # page, and a message's `room` 40 times on a room page. Rails answers
  # those from this cache, which is why its count is what it is.
  #
  # The cache lives on the CONNECTION, which `Db.with_connection` leases
  # to exactly one request at a time — so it needs no fiber-local, and
  # a thread-per-connection server leases the same way.
  #
  # Handles: a replay is an INTEGER, the 1-based index of its cursor in
  # `@qc_cursors`; a real stmt is its FFI POINTER, as before. The two are
  # different kinds of value, and the `Db.step?` / `Db.column_*` /
  # `Db.finalize` funnel asks `is_a?(Integer)` to tell them apart, so the
  # emitted readers are unchanged. (Not a sign bit: a pointer cannot be
  # compared with 0.)
  #
  # Only non-parameterized SQL participates: a `?`-bearing string's
  # result depends on binds set after prepare, which are not in the key.
  def qc_on?
    @qc_on
  end

  # Neither end of the cache drops `@qc_cursors`: a replay already being
  # stepped keeps its rows until it is finalized (`qc_finalize` pops it),
  # as a Rails read already being iterated does across `uncached`, which
  # ends the cache for its block and starts it again after (#2441). The
  # lease's `release_all` drops any its request abandoned.
  def qc_begin
    @qc_on = true
    @qc_by_sql = {}
    @qc_recording = {}
    nil
  end

  def qc_end
    begin
      qc_complete_partial_replays
    ensure
      # A completion that raised (its table dropped, say) still turns the
      # cache off; that replay promotes as before if stepped on.
      qc_close
    end
  end

  # The cache off at a lease end: nothing there steps on, and
  # `release_all` drops the cursors next.
  def qc_close
    @qc_on = false
    @qc_by_sql = {}
    @qc_recording = {}
    nil
  end

  # Rows `qc_end` reads ahead for one partial replay. Past them the replay
  # goes on from the stmt itself, so a large result is not copied.
  QC_COMPLETE_ROWS = 256

  # A replay that has not yet passed its partial capture would re-run its
  # SQL when it does, after whatever a write or a cache-off block changes,
  # and skip rows by count. Rails' read already holds its rows, so each
  # such replay runs its SQL now, before that write or block (`qc_clear`,
  # `qc_note_write`, `qc_end`): it keeps up to
  # QC_COMPLETE_ROWS rows, and past them the stmt stays open where it
  # is, to be stepped on as any live read is.
  def qc_complete_partial_replays
    i = 0
    while i < @qc_cursors.length
      c = @qc_cursors[i]
      if !c.nil? && !c.promoted && c.live_ptr.nil? && !c.qc_entry.eof
        sql = c.qc_entry.qc_sql
        ptr = c.preparable ? prepare_cached(sql) : prepare_uncached(sql)
        live = nil
        begin
          prefix = c.qc_entry
          rows = qc_entry_for(ptr, sql)
          # The captured rows stay as captured; the run supplies only
          # what follows them.
          rows.copy_rows(prefix, prefix.nrows)
          more = true
          skipped = 0
          while more && skipped < prefix.nrows
            more = step_checked(ptr)
            skipped += 1
          end
          more = step_checked(ptr) if more
          while more && rows.nrows < QC_COMPLETE_ROWS
            rows.record_row(ptr)
            more = step_checked(ptr)
          end
          if more
            live = ptr
          else
            rows.mark_eof
          end
        ensure
          release(ptr) if live.nil?
        end
        c.complete_with(rows, live)
      end
      i += 1
    end
    nil
  end

  # A write: Rails empties the whole cache. In-flight captures are
  # abandoned too, so a SELECT that began before the write cannot
  # install pre-write rows after it. A replay that has not passed its
  # partial capture reads the rest of its rows first: Rails' read holds
  # them already, and a re-run after the write would skip rows by count
  # (#2475).
  def qc_clear
    qc_complete_partial_replays if !@qc_cursors.empty?
    qc_forget_after_write
  end

  # A ROLLBACK runs even when a partial replay's completion fails: the
  # transaction must end. The replays that could not read their rows
  # refuse to re-run instead (they would skip rows by count).
  def qc_clear_rollback
    begin
      qc_complete_partial_replays if !@qc_cursors.empty?
    rescue StandardError
      qc_mark_partial_stale
    end
    qc_forget_after_write
  end

  def qc_mark_partial_stale
    i = 0
    while i < @qc_cursors.length
      c = @qc_cursors[i]
      c.mark_stale if !c.nil? && !c.promoted && c.live_ptr.nil? && !c.qc_entry.eof
      i += 1
    end
    nil
  end

  def qc_forget_after_write
    @qc_by_sql = {}
    @qc_recording = {}
    # A replay going on from a stmt `qc_end` left open cannot keep its
    # unread rows across this write (SQLite leaves an open SELECT's view
    # of the same connection's later writes undefined); it raises when it
    # next needs that stmt instead of answering rows that may be wrong.
    qc_mark_open_stale
    nil
  end

  # Replays reading from an open stmt that a write now crosses: one
  # `qc_end` left open, or one already promoted while the cache is off
  # (the `uncached` block main raised in). With the cache on, a promoted
  # replay reads on as any live stmt does.
  def qc_mark_open_stale
    i = 0
    while i < @qc_cursors.length
      c = @qc_cursors[i]
      c.mark_stale if !c.nil? && (!c.live_ptr.nil? || (c.promoted && !@qc_on))
      i += 1
    end
    nil
  end

  # A write that reaches a stmt without `Db.write` (and so `qc_clear`),
  # such as DML `SqliteAdapter.each_row` prepares: SQLite says whether
  # the stmt writes, whatever its text looks like.
  #
  # SQLite counts a ROLLBACK read-only, but it restores rows a partial
  # replay would re-run against: it completes the replays first too, and
  # runs even when a completion fails (`qc_clear_rollback`).
  def qc_note_write(ptr)
    if SQL.sqlite3_stmt_readonly(ptr) != 0
      return nil if SQL.sqlite3_column_count(ptr) > 0
      return nil if !qc_skip_sql_trivia(SQL.sqlite3_sql(ptr)).upcase.start_with?("ROLLBACK")
      begin
        qc_complete_partial_replays
      rescue StandardError
        qc_mark_partial_stale
      end
      qc_forget_after_write
      return nil
    end
    qc_complete_partial_replays
    qc_forget_after_write
  end

  # `sql` past its leading whitespace and block/line comments: the text
  # `sqlite3_sql` returns is the statement as written.
  def qc_skip_sql_trivia(sql)
    t = sql.strip
    while true
      if t.start_with?("/*")
        i = t.index("*/")
        return "" if i.nil?
        t = t[i + 2, t.length].strip
      elsif t.start_with?("--")
        i = t.index("\n")
        return "" if i.nil?
        t = t[i + 1, t.length].strip
      else
        return t
      end
    end
  end

  def qc_refuse_stale(c)
    raise "a cached read stepping a live statement crossed a write; its remaining rows are no longer defined (see roundhouse #2441)" if c.stale
    nil
  end

  # The handle for `sql`: a replay handle on a hit, else the real stmt
  # (recording its rows as they are stepped, when the cache is on).
  # Returns 0 as "no replay" so `Db.prepare` can tell the two apart.
  def qc_lookup(sql, preparable = true)
    # SQL-only replay cannot distinguish values bound to the same shape.
    if !@qc_on || sql.include?("?")
      @stat_qc_bypasses += 1 if STMT_STATS
      return 0
    end
    e = @qc_by_sql[sql]
    if e.nil?
      @stat_qc_misses += 1 if STMT_STATS
      return 0
    end
    @stat_qc_hits += 1 if STMT_STATS
    @qc_cursors.push(QcCursor.new(e, preparable))
    @qc_cursors.length
  end

  # Start recording a real stmt's rows for `sql`. Nested identical SQL
  # owns distinct pointers and therefore distinct captures.
  def qc_record(sql, ptr)
    return nil if !@qc_on || sql.include?("?")
    return nil if !@qc_recording[ptr].nil?
    # A write (`UPDATE ... RETURNING`) is never replayed or run again by a
    # promotion: Rails does not cache it, and SQLite writes at the first
    # step whatever the reader does after.
    return nil if SQL.sqlite3_stmt_readonly(ptr) == 0
    ncols = SQL.sqlite3_column_count(ptr)
    names = []
    i = 0
    while i < ncols
      n = SQL.sqlite3_column_name(ptr, i)
      names.push(n.nil? ? "" : n)
      i += 1
    end
    @qc_recording[ptr] = QcEntry.new(sql, ncols, names)
    nil
  end

  # A fresh, unbounded capture of `ptr`'s rows (Db.exec_returning).
  def qc_entry_for(ptr, sql)
    ncols = SQL.sqlite3_column_count(ptr)
    names = []
    i = 0
    while i < ncols
      n = SQL.sqlite3_column_name(ptr, i)
      names.push(n.nil? ? "" : n)
      i += 1
    end
    QcEntry.new(sql, ncols, names)
  end

  # A replay handle over rows already read in full. Unlike a cache hit it
  # is never published, and it works with the request cache off: cursors
  # last until the next lease boundary (qc_begin/qc_end).
  def qc_adopt(entry)
    @qc_cursors.push(QcCursor.new(entry, false))
    @qc_cursors.length
  end

  # Test-only: the live slot count, to check that `qc_finalize` actually
  # shrinks `@qc_cursors` back down instead of only nilling a slot.
  def qc_cursors_count
    @qc_cursors.length
  end

  # A capture is BOUNDED at this many rows; a result that grows past it
  # is abandoned and the statement runs again if asked again. What the
  # cache exists for is the point lookup a page repeats — campfire's
  # `Account.first` 22 times, a message's `room` 20 times — and every
  # one of those is a row or two. Capturing an unbounded result costs a
  # copy of every text cell of every row (sqlite's cell is only valid
  # until the next step), and on the room page that was ~2,700 String
  # allocations per request — a quarter of all it makes — recording 100
  # messages and 100 rich-text bodies that nothing ever replayed.
  QC_CAPTURE_ROWS = 16

  # Called after every real step. Appends the row (or marks eof) — or,
  # past the bound, drops the capture.
  def qc_record_step(ptr, has_row)
    return nil if !@qc_on
    e = @qc_recording[ptr]
    return nil if e.nil?
    if has_row
      if e.nrows >= QC_CAPTURE_ROWS
        @qc_recording.delete(ptr)
        return nil
      end
      e.record_row(ptr)
    else
      e.mark_eof
    end
    nil
  end

  # Called at a real stmt's finalize: publish its capture, even a
  # partial one — the next identical SELECT replays the consumed prefix
  # and promotes past it only if it wants more.
  def qc_install(ptr)
    return nil if !@qc_on
    e = @qc_recording[ptr]
    return nil if e.nil?
    @qc_recording.delete(ptr)
    @qc_by_sql[e.qc_sql] = e if @qc_by_sql[e.qc_sql].nil?
    nil
  end

  def qc_cursor(handle)
    @qc_cursors[handle - 1]
  end

  # The real stmt a replay promoted to, or nil while it is still replaying.
  def qc_ptr(handle)
    c = qc_cursor(handle)
    return nil if !c.promoted
    c.real_ptr
  end

  def step_checked(ptr)
    qc_note_write(ptr) if @qc_on || !@qc_cursors.empty?
    rc = SQL.sqlite3_step(ptr)
    return true if rc == SQL::ROW
    return false if rc == SQL::DONE
    step_failed(ptr, rc)
  end

  # Reset failed cursors to release locks and consume SQLite's last step
  # error, but keep their checkout owned until finalize or lease cleanup.
  # Releasing here would let an old ensure-finalizer reset a new reader
  # using the same raw pointer. Only error paths pay for this extra reset.
  def step_failed(ptr, rc)
    msg = SQL.sqlite3_errmsg(@dbh)
    @qc_recording.delete(ptr)
    SQL.sqlite3_reset(ptr)
    Db.raise_statement_error("Db.step failed (" + rc.to_s + "): " + msg, rc == SQL::BUSY)
  end

  def bind_checked(ptr, idx, rc)
    return nil if rc == SQL::OK
    msg = SQL.sqlite3_errmsg(@dbh)
    @qc_recording.delete(ptr)
    SQL.sqlite3_reset(ptr)
    Db.raise_statement_error("Db.bind failed (" + rc.to_s + ") at parameter " + idx.to_s + ": " + msg, rc == SQL::BUSY)
  end

  def qc_step?(handle)
    c = qc_cursor(handle)
    if c.promoted
      qc_refuse_stale(c)
      return step_checked(c.real_ptr)
    end
    e = c.qc_entry
    if c.row_pos + 1 < e.nrows
      c.advance_row
      return true
    end
    return false if e.eof
    if !c.live_ptr.nil?
      # `qc_end` read ahead and left the stmt on the row after them.
      qc_refuse_stale(c)
      c.promote_to(c.live_ptr)
      c.advance_row
      return true
    end
    # The first consumer stopped before the end and this one wants more:
    # re-run the real statement and fast-forward past what was replayed.
    qc_refuse_stale(c)
    ptr = c.preparable ? prepare_cached(e.qc_sql) : prepare_uncached(e.qc_sql)
    c.promote_to(ptr)
    n = 0
    while n < e.nrows
      step_checked(ptr)
      n += 1
    end
    step_checked(ptr)
  end

  # Releases the cursor slot, same as a real stmt's finalize releasing
  # its checkout. An already-finalized handle is a silent no-op, as
  # `release` is for a real ptr already removed from `@open`.
  #
  # `@qc_cursors` is only cleared wholesale at a lease boundary
  # (qc_begin/qc_end), so a script calling exec_returning + finalize
  # outside with_connection kept every capture forever. Nil the slot and
  # pop any now-trailing nils so the array does not grow unbounded, while
  # every other live handle keeps its index (a popped middle slot would
  # shift them).
  def qc_finalize(handle)
    c = qc_cursor(handle)
    return nil if c.nil?
    if c.promoted
      release(c.real_ptr)
    elsif !c.live_ptr.nil?
      release(c.live_ptr)
    end
    @qc_cursors[handle - 1] = nil
    @qc_cursors.pop while !@qc_cursors.empty? && @qc_cursors.last.nil?
    nil
  end

  # Cell reads for a replaying cursor, by the recorded storage class.
  def qc_kind(handle, i)
    c = qc_cursor(handle)
    c.qc_entry.cell_kind(c.row_pos, i)
  end

  def qc_int(handle, i)
    c = qc_cursor(handle)
    k = c.qc_entry.cell_kind(c.row_pos, i)
    return c.qc_entry.cell_int(c.row_pos, i) if k == 1
    return c.qc_entry.cell_float(c.row_pos, i).to_i if k == 2
    return c.qc_entry.cell_text(c.row_pos, i).to_i if k == 3
    0
  end

  def qc_float(handle, i)
    c = qc_cursor(handle)
    k = c.qc_entry.cell_kind(c.row_pos, i)
    return c.qc_entry.cell_float(c.row_pos, i) if k == 2
    return c.qc_entry.cell_int(c.row_pos, i).to_f if k == 1
    return c.qc_entry.cell_text(c.row_pos, i).to_f if k == 3
    0.0
  end

  def qc_text(handle, i)
    c = qc_cursor(handle)
    k = c.qc_entry.cell_kind(c.row_pos, i)
    return c.qc_entry.cell_text(c.row_pos, i) if k == 3
    return c.qc_entry.cell_int(c.row_pos, i).to_s if k == 1
    return c.qc_entry.cell_float(c.row_pos, i).to_s if k == 2
    ""
  end

  def qc_column_count(handle)
    qc_cursor(handle).qc_entry.ncols
  end

  def qc_column_name(handle, i)
    qc_cursor(handle).qc_entry.col_names[i]
  end

  # Real finalize of every cached stmt — pool-shutdown path only.
  def finalize_all
    begin
      release_all
    ensure
      i = 0
      while i < @entries.length
        stats_finalize(@entries[i].ptr) if STMT_STATS
        SQL.sqlite3_finalize(@entries[i].ptr)
        i += 1
      end
      @entries.clear
      # Bulk wipe: no per-entry unindex; the map goes with the array.
      @entry_by_sql = {}
    end
    nil
  end

  # Keep distinct SQL only while diagnostics are on, and only up to the cap.
  def remember_stat_sql(sql)
    return nil if @stat_sql[sql]
    if @stat_sql.length >= STAT_SQL_CAP
      @stat_sql_capped = true
      return nil
    end
    @stat_sql[sql] = true
    nil
  end

  # Stmt#release read this counter while a transient or failed cached
  # pointer was still alive. It can now be collected without rereading it.
  def stats_released(entry)
    @stat_runs += entry.stat_runs
    @stat_finalizations += 1
    nil
  end

  def stats_finalize(ptr)
    @stat_runs += SQL.sqlite3_stmt_status(ptr, 6, 0)
    @stat_finalizations += 1
    nil
  end

  # Snapshots are for an idle pool or the owning script's thread. They add
  # no locks to a connection's exclusively leased request path.
  def dump_stmt_stats(phase, connection)
    return nil unless STMT_STATS
    runs = @stat_runs
    @entries.each { |entry| runs += SQL.sqlite3_stmt_status(entry.ptr, 6, 0) }
    # Explicit transient reads outside a lease can remain live at snapshot.
    @open.each do |entry|
      runs += SQL.sqlite3_stmt_status(entry.ptr, 6, 0) if !entry.cached && !entry.closed
    end
    line = "RH_STMT_STATS phase=" + phase + " connection=" + connection +
      " hits=" + @stat_hits.to_s + " misses=" + @stat_misses.to_s +
      " prepare_failures=" + @stat_failures.to_s +
      " entries=" + @entries.length.to_s + " peak_entries=" + @stat_peak.to_s +
      " distinct_sql=" + @stat_sql.length.to_s +
      " distinct_sql_capped=" + (@stat_sql_capped ? "1" : "0") +
      " trims=" + @stat_trims.to_s + " evictions=" + @stat_evictions.to_s +
      " finalizations=" + @stat_finalizations.to_s +
      " transient_prepares=" + @stat_transient.to_s +
      " qc_hits=" + @stat_qc_hits.to_s + " qc_misses=" + @stat_qc_misses.to_s +
      " qc_bypasses=" + @stat_qc_bypasses.to_s +
      " executions=" + runs.to_s
    if STMT_STATS_DEST == "1"
      $stderr.puts line
    else
      begin
        File.open(STMT_STATS_DEST, "a") { |file| file.puts line }
      rescue StandardError => e
        $stderr.puts "RH_STMT_STATS write failed: " + e.message
      end
    end
    nil
  end
end

# Dedicated SQLite connection pool (roundhouse#12). A single-use object so
# its instance ivars type concretely: @conns is a DbConn PtrArray (objects
# keep their tag, unlike the generic ConnectionPool's int slot), @free is
# an IntArray stack of available indices into @conns.
class DbPool
  # PRAGMAs ARE PER-CONNECTION, so they run on every handle the pool opens,
  # not once on the first. (The same reason runtime/go/v2/db.go sets them in
  # the DSN rather than with a one-shot Exec.)
  #
  # WHY THESE, MEASURED. This runtime was the only one setting no pragmas at
  # all — kotlin, csharp, go and typescript each set theirs — and a file-backed
  # server pays for that on every request. SQLite's default page cache is 2 MB;
  # the lobsters fixture is 42 MB, so a long-lived process re-reads the same
  # pages from the OS on every visit instead of keeping the working set. On the
  # bench that showed up as ~400 `pread64` syscalls per /top visit, with 75% of
  # the profile inside libsqlite3 and under 6% in compiled code. One query
  # repeated six times on one connection against that fixture: 1,762 preads at
  # the default, 516 with a large cache — the rest was re-reading what it had
  # already read.
  #
  # cache_size is NEGATIVE on purpose: sqlite reads a positive value as a page
  # COUNT and a negative one as a KiB budget, so -65536 is 64 MiB regardless of
  # page_size, while 65536 would be 64k PAGES — 256 MiB at the 4 KiB default,
  # and silently different again on a fixture built with another page size.
  #
  # An in-memory database ignores all three (its pages are already the heap),
  # which is harmless: this is a fixed cost at boot on a path that then does
  # nothing.
  PRAGMAS = [
    "PRAGMA cache_size=-65536",
    # Read pages straight out of the page cache by mapping the file, which
    # drops the read() syscall and its copy for everything that fits.
    "PRAGMA mmap_size=268435456",
    # WAL for readers-alongside-writer, and a bounded wait rather than an
    # immediate SQLITE_BUSY when a write does overlap — what the sibling
    # runtimes set, and what a pool of connections on one file needs.
    "PRAGMA journal_mode=WAL",
    "PRAGMA busy_timeout=5000",
    # NORMAL, because FULL fsyncs the WAL on EVERY COMMIT and Rails does
    # not. Measured on the bench box: 1000 commits cost 5.573s at FULL
    # and 0.046s at NORMAL — 5.57ms against 0.05ms, a factor of 100.
    #
    # It was costing us a published number. campfire writes a presence
    # row per cable connection, so the 1,000-socket connect storm read
    # 5.87s with presence on and 0.32s with it off; the 5.55s difference
    # is 1000 fsyncs almost exactly. Nothing about the accept path was
    # slow — it does ~10,000 accepts/s, and draining the backlog is no
    # faster than one accept per wake.
    #
    # AND IT WAS NOT A LIKE-FOR-LIKE COMPARISON — for a reason that is
    # not in anyone's code. Asked directly, the Rails oracle's live
    # connection answers `synchronous = 1`, and so does the CRuby emit's,
    # which sets NO pragmas at all: both link the sqlite3 gem's bundled
    # SQLite, whose WAL default is NORMAL. The binary links its own, and
    # that one defaults to FULL. So three lanes on one benchmark were
    # running two different durability settings, decided by a
    # compile-time default nobody had written down.
    #
    # Which is why this is SET rather than left to agree by accident.
    # The sibling shims (db_cruby.rb, db_jruby.rb) also state
    # synchronous=NORMAL (and WAL) explicitly; leaving it to the gem's
    # bundled default would move them silently on a rebuild, and that
    # is the shape of bug this line exists to remove.
    #
    # The trade is the standard WAL one and worth stating: NORMAL is
    # safe across a process crash and risks only the most recent commits
    # on OS or power failure. That is the guarantee campfire ships with,
    # so it is the one to match.
    "PRAGMA synchronous=NORMAL",
    # Not SQLite's default (off): Rails' DEFAULT_PRAGMAS turn it on, so a row naming a missing parent raises InvalidForeignKey.
    "PRAGMA foreign_keys=ON",
  ].freeze

  def initialize(path, n)
    @conns = []
    @free  = []
    @lock  = Mutex.new
    @cv    = ConditionVariable.new
    i = 0
    while i < n
      rc = SQL.sqlite3_open_v2(path, SQL.db_out, SQL::OPEN_URI_RWC, nil)
      if rc != SQL::OK
        # Best-effort error surface — sqlite3_errmsg requires a valid db
        # handle, which we don't have on open failure. The numeric rc +
        # path are the only signals we can raise pre-handle.
        raise "Db.configure: sqlite3_open(" + path + ") failed (" + rc.to_s + ")"
      end
      dbh = SQL.read_ptr(SQL.db_out)
      # Deliberately not raising on a refused pragma. Every one of these is an
      # optimization or a politeness; none changes a query's RESULT. A build of
      # sqlite that declines one (journal_mode=WAL on a read-only mount, say)
      # should still serve, slower, rather than fail to boot — and a pragma
      # that silently did nothing is what the numbers above would reveal.
      PRAGMAS.each { |p| SQL.sqlite3_exec(dbh, p, nil, nil, nil) }
      # The app's own `pragmas:` from config/database.yml, after PRAGMAS
      # (generated: `project::apply_database_pragmas`).
      # >>> generated: database-pragmas
      # <<< generated: database-pragmas
      @conns.push(DbConn.new(dbh))
      @free.push(i)
      i += 1
    end
  end

  def available
    n = 0
    @lock.synchronize do
      n = @free.length
    end
    n
  end

  # Pop a free connection index (LIFO), parking this green thread while
  # the pool is empty: `release` signals. (The lease used to spin on a
  # scheduler pause; a condition variable is the shape for threads.)
  # With a `timeout`, -1 when none came free within it.
  def lease(timeout = 0.0)
    idx = -1
    @lock.synchronize do
      deadline = Process.clock_gettime(Process::CLOCK_MONOTONIC) + timeout
      expired = false
      while @free.length == 0 && !expired
        if timeout <= 0.0
          @cv.wait(@lock)
        elsif deadline > Process.clock_gettime(Process::CLOCK_MONOTONIC)
          @cv.wait(@lock, deadline - Process.clock_gettime(Process::CLOCK_MONOTONIC))
        else
          expired = true
        end
      end
      idx = @free.delete_at(@free.length - 1) if !expired
    end
    idx
  end

  def release(idx)
    @lock.synchronize do
      @free.push(idx)
      @cv.signal
    end
    nil
  end

  # Claim connection index `idx` SPECIFICALLY, not "any free index" —
  # `pin_transaction` always claims index 0, the same connection
  # `current_conn`'s unleased fallback hands out, so a `with_connection`
  # lease elsewhere cannot also check that connection out from under an
  # open, unleased (bare) transaction. Waits, like `lease`, while
  # another lease already holds it.
  def reserve(idx)
    @lock.synchronize do
      claimed = false
      while !claimed
        i = 0
        while i < @free.length
          if @free[i] == idx
            @free.delete_at(i)
            claimed = true
            i = @free.length
          else
            i += 1
          end
        end
        @cv.wait(@lock) if !claimed
      end
    end
    nil
  end

  def conn(idx)
    @conns[idx]
  end

  def first
    @conns[0]
  end

  def size
    @conns.length
  end

  # Finalize every cached stmt on every connection, then close the handles.
  def close_all
    error = nil
    i = 0
    while i < @conns.length
      c = @conns[i]
      begin
        c.finalize_all
      rescue StandardError => e
        error = e if error.nil?
      ensure
        SQL.sqlite3_close(c.dbh)
      end
      i += 1
    end
    raise error if !error.nil?
  end

  def dump_stmt_stats(phase, shard)
    i = 0
    while i < @conns.length
      @conns[i].dump_stmt_stats(phase, shard.to_s + ":" + i.to_s)
      i += 1
    end
    nil
  end
end

# The write permit of one database file, shared by every pool slot open
# on that file. See `Db.acquire_permit`.
class DbPermit
  attr_reader :lock, :cv
  attr_accessor :held, :checkpointing

  def initialize
    @lock = Mutex.new
    @cv = ConditionVariable.new
    @held = false
    @checkpointing = false
  end
end

# One pool slot: Rails' ConnectionPool for one shard and role. Two roles
# on one file are two slots that share the file's write permit.
# `replica` (`replica: true`) refuses writes whatever the scope says.
class DbSlot
  attr_reader :path, :pools, :permit, :replica
  attr_accessor :closed

  def initialize(path, pools, permit, replica)
    @path = path
    @pools = pools
    @permit = permit
    @replica = replica
    @closed = false
  end
end

# One `connected_to` block running on a thread. A nil role or shard
# inherits; `global` is a block on ActiveRecord::Base itself; `slot` is
# -1 when no pool is defined for it; `held` is the lease it set aside.
# A parked frame holds a handle's lease without selecting its slot for models.
class DbScope
  attr_reader :global, :role, :shard, :prevent
  attr_accessor :slot, :held, :from, :lease, :parked, :connection, :home, :pool

  def initialize(global, role, shard, prevent)
    @global = global
    @role = role
    @shard = shard
    @prevent = prevent
    @slot = 0
    @held = nil
    @from = 0
    @lease = -1
    @parked = false
    @connection = nil
    @home = nil
    @pool = nil
  end
end

# Temporal intrinsics (`ActiveSupport.parse_db_time` in the synthesized
# column readers, `db_now` in fill_timestamps) — chained off Db, the one
# require every persistence-touching bootstrap (main.rb AND the emitted
# test_helper) already loads. Mirrors the db_cruby/db_jruby chain the
# CRuby/JRuby materialization inserts; before this file existed the
# calls were unresolved and spinel's old silent gate nil'd them
# (spinel#1661 — the strict gate in spinel 1356cb14 surfaced it).
require_relative "active_support_time_parsing"

module Db
  # Own connection pool (roundhouse#12). Was
  # ActiveRecord::ConnectionAdapters::ConnectionPool, but that generic
  # stores handles in an sp_IntArray slot — a DbConn* flattens to a bare
  # machine word there and reads back tagged INT, so a later `.dbh` call
  # (guarded `tag == OBJ`) silently no-ops to NULL. A dedicated single-use
  # pool object (DbPool, below) keeps its connections in an INSTANCE-ivar
  # array, which spinel types as a concrete DbConn PtrArray (same shape as
  # DbConn#@entries) — preserving the object tag.
  # Slot 0 is the database `configure` opened (Rails' primary); `route`
  # adds one per shard and role.
  @slots = nil
  # Query-log capture (issue #27). `nil` ⇒ not capturing; an Array ⇒
  # accumulate the SQL each prepare/exec issues. Kept in parity with the
  # cruby shim (db_cruby.rb); see `capture_sql` below.
  @query_log = nil
  # RH_SQL_TRACE=1 prints every SQL string this process prepares to
  # stderr, the way `RAILS_LOG_LEVEL=debug` shows Rails' queries: a real
  # sqlite3 round trip as `  SQL ...`, a replay from the request's query
  # cache (DbConn#qc_*) as `  CACHE ...`, which is Rails' own spelling.
  # scripts/campfire-queries counts the two apart.
  @sql_trace = false
  # The write permit, the bounded wait for it, and the background
  # checkpointer — see `acquire_permit` and `checkpoint_in_background!`.
  @write_permit_timeout = 5.0
  # Each file's permit, kept across `close`: a checkpoint loop outlives
  # the pools it was started for, and must queue with the writers of a
  # later `configure` on the same file.
  @permits = {}
  # Rails' `checkout_timeout`, for a thread that holds a lease and selects
  # another pool: two that each hold what the other waits for raise.
  @checkout_timeout = 5.0
  @db_path = ""
  CHECKPOINT_INTERVAL = 0.25
  CHECKPOINT_RESTART_FRAMES = 8192 # ~32 MB of 4 KB pages

  # Pool size: kwarg wins; otherwise DATABASE_POOL_SIZE env (the same
  # knob the rust target reads — set it to the server's max concurrent
  # connections so no fiber parks waiting for a handle); else a modest
  # default. Each entry is one FFI sqlite3 handle to `path`.
  def self.configure(path, pool_size: 8)
    @sql_trace = ENV.fetch("RH_SQL_TRACE", "") != ""
    @db_path = path
    n = pool_size
    ev = ENV["DATABASE_POOL_SIZE"]
    if !ev.nil? && ev != ""
      n = ev.to_i
    end
    # SHARDED, because one pool means one Mutex on every request and that
    # mutex — not the queries under it — was what pinned the server to a
    # couple of OS workers. `with_connection` takes the pool lock twice per
    # request (lease, release) and holds it for a few instructions; measured
    # on campfire's cheapest authenticated route at 12 workers, that cost
    # 2,449 req/s on 1.32 cores. Taking the same lock once per THREAD instead
    # of once per request gave 15,648 req/s on 8.05 cores, evenly spread over
    # all twelve — 6x, from deleting contention rather than work.
    #
    # A thread cannot simply KEEP a connection, which is what that experiment
    # did: campfire holds a green thread per WebSocket, thousands of them, and
    # pinning a handle to each would exhaust any pool. So the pool is split
    # into independent shards and a thread is assigned one for its life. The
    # shard is a whole DbPool — the same class, unchanged — so this adds no
    # new locking of its own: a thread leases from and releases to one shard,
    # blocks only on that shard's own condition variable, and is woken only by
    # its own shard's releases. There is no cross-shard wakeup to lose.
    #
    # The cost of the split is that a shard can be busy while another is idle.
    # Threads are assigned round-robin, so shards carry equal numbers of them;
    # sizing keeps at least 4 handles per shard, since a shard of one is a
    # mutex with extra steps.
    # One permit per database file, keyed by its expanded path so that
    # `data.sqlite3` and `./data.sqlite3` share it; the slot opens `path`
    # as given.
    key = File.expand_path(path)
    @permits[key] = DbPermit.new if !@permits.key?(key)
    @slots = [DbSlot.new(path, open_pools(path, n), @permits[key], false)]
    @route_shards = [:default]
    @route_roles = [:writing]
    @route_slots = [0]
    @default_shard = :default
    @routed = false
    @assign_lock = Mutex.new
    @next_pool = 0
    # >>> generated: database-routes
    # <<< generated: database-routes
  end

  def self.open_pools(path, n)
    stripes = n / 4
    stripes = 1 if stripes < 1
    stripes = 8 if stripes > 8
    pools = []
    per = n / stripes
    per = 1 if per < 1
    i = 0
    while i < stripes
      pools.push(DbPool.new(path, per))
      i += 1
    end
    pools
  end

  def self.mkdir_parent(path)
    begin
      Dir.mkdir(path)
    rescue Errno::EEXIST
      raise unless Dir.exist?(path)
    end
    nil
  end

  # Register the pool of one shard and role: Rails' `connects_to`,
  # resolved at build time. An empty `path` is the primary, slot 0.
  # `schema` creates the tables, only for a writable configuration that
  # names the app's schema file.
  def self.route(shard, role, path, replica, schema, n)
    index = 0
    if path != ""
      if schema && !replica
        directory = File.dirname(path)
        parent = directory.start_with?("/") ? "/" : ""
        directory.split("/").each do |part|
          if !part.empty?
            parent += "/" if !parent.empty? && parent != "/"
            parent += part
            mkdir_parent(parent) unless Dir.exist?(parent)
          end
        end
      end
      key = File.expand_path(path)
      @permits[key] = DbPermit.new if !@permits.key?(key)
      @slots.push(DbSlot.new(path, open_pools(path, n), @permits[key], replica))
      index = @slots.length - 1
      if schema
        conn = @slots[index].pools[0].first
        Schema.statements.each { |sql| exec_raw(conn, ActiveRecord::Relation.inline_sql(sql)) }
      end
    end
    known = false
    i = 0
    while i < @route_slots.length
      if @route_shards[i] == shard && @route_roles[i] == role
        @route_slots[i] = index
        known = true
      end
      i += 1
    end
    if !known
      @route_shards.push(shard)
      @route_roles.push(role)
      @route_slots.push(index)
    end
    @routed = true
    nil
  end

  # The connection class's default shard; Base's own stays `:default`.
  def self.default_shard
    @default_shard
  end

  # This thread's `connected_to` blocks. A thread variable: its fibers
  # share it and a new thread starts empty, as Rails' default `:thread`.
  def self.scopes
    stack = Thread.current.thread_variable_get(:db_scopes)
    if stack.nil?
      stack = [DbScope.new(true, nil, nil, false)]
      stack.clear
      Thread.current.thread_variable_set(:db_scopes, stack)
    end
    stack
  end

  # Rails' `current_role`, `current_shard`, `current_preventing_writes`.
  # `base`: for Base itself, which a block on the connection class skips.
  def self.scope_role(base)
    stack = scopes
    i = stack.length - 1
    while i >= 0
      role = stack[i].role
      return role if !role.nil? && (stack[i].global || !base)
      i -= 1
    end
    :writing
  end

  def self.scope_shard(base)
    stack = scopes
    i = stack.length - 1
    while i >= 0
      shard = stack[i].shard
      return shard if !shard.nil? && (stack[i].global || !base)
      i -= 1
    end
    base ? :default : @default_shard
  end

  def self.scope_prevent(base)
    stack = scopes
    i = stack.length - 1
    while i >= 0
      return stack[i].prevent if !stack[i].parked && (stack[i].global || !base)
      i -= 1
    end
    false
  end

  # A held handle is available to its statements without changing the models' route.
  def self.scope_slot
    stack = scopes
    i = stack.length - 1
    while i >= 0
      return stack[i].slot if !stack[i].parked
      i -= 1
    end
    route_slot(@default_shard, :writing)
  end

  def self.held_connection(index)
    conn = nil
    scopes.each do |frame|
      home = frame.home
      next if !home.nil? && home.closed
      conn = frame.held if frame.from == index && !frame.held.nil?
      conn = frame.connection if frame.parked && frame.slot == index && !frame.connection.nil? && home == @slots[index]
    end
    conn
  end

  def self.hold_slot(index, base)
    enter_slot(index, base)
    frame = scopes[scopes.length - 1]
    frame.connection = Thread.current[:db_conn]
    frame.parked = true
    Thread.current[:db_conn] = frame.held if frame.slot != frame.from
    nil
  end

  # The slot the models reach now. No pool for the role and shard
  # raises, as Rails does at the first query; never the primary instead.
  def self.slot
    return @slots[0] if !@routed
    index = scope_slot
    if index < 0
      shard = scope_shard(false)
      role = scope_role(false)
      parts = []
      parts.push("'" + shard.to_s + "' shard") if shard != :default
      parts.push("'" + role.to_s + "' role") if role != :writing
      raise ActiveRecord::ConnectionNotDefined, "No database connection defined" + (parts.empty? ? "" : " for " + parts.join(" and ")) + "."
    end
    @slots[index]
  end

  def self.route_slot(shard, role)
    i = 0
    while i < @route_slots.length
      return @route_slots[i] if @route_shards[i] == shard && @route_roles[i] == role
      i += 1
    end
    -1
  end

  # Rails' `connected_to` (`with_role_and_shard`). An explicit reading
  # role turns the guard on. When the block selects another slot, the
  # thread's lease on the outer one is set aside, so a query inside
  # leases from the selected pool, or takes back the lease an outer block
  # set aside there (a second lease would wait on this thread). A block
  # that returns a relation is refused: Rails loads it there, and a
  # loaded relation here does not keep its rows through `first`.
  def self.connected_to(global, role, shard, prevent)
    raise ArgumentError, "must provide a `shard` and/or `role`." if role.nil? && shard.nil?
    stack = scopes
    before = scope_slot
    home = @slots.nil? || before < 0 ? nil : @slots[before]
    frame = DbScope.new(global, role, shard, prevent || role == :reading)
    frame.home = home
    stack.push(frame)
    @routed = true
    frame.slot = route_slot(scope_shard(false), scope_role(false))
    switched = frame.slot != before
    outer = nil
    reuse = nil
    if switched
      if _txn_depth > 0 || Thread.current[:db_txn_pin] == true || (in_lease? && transaction_open?)
        stack.pop
        raise NotImplementedError, "connected_to selects another database inside an open transaction; a transaction across databases is not supported yet"
      end
      outer = Thread.current[:db_conn]
      frame.held = outer
      frame.from = before
      reuse = held_connection(frame.slot)
      Thread.current[:db_conn] = reuse
    end
    error = nil
    begin
      if outer.nil? || frame.slot < 0 || !reuse.nil?
        result = yield
      else
        with_connection(@checkout_timeout) do
          result = yield
          nil
        end
      end
      if result.is_a?(ActiveRecord::Relation)
        raise NotImplementedError, "connected_to returns a relation, which is not carried yet; load it in the block (to_a)"
      end
    rescue Exception => e
      error = e
    ensure
      begin
        # A transaction the block began and never ended goes no further.
        exec("ROLLBACK") if switched && (Thread.current[:db_txn_pin] == true || (in_lease? && transaction_open?))
      rescue StandardError => e
        # Ignore a rollback failure only when SQLite already ended the transaction.
        error = e if error.nil? && (Thread.current[:db_txn_pin] == true || (in_lease? && transaction_open?))
      ensure
        Thread.current[:db_conn] = (home.nil? || !home.closed) ? outer : nil if switched
        stack.pop
      end
    end
    raise error if !error.nil?
    result
  end

  def self.checkout_timeout=(seconds)
    @checkout_timeout = seconds
  end

  def self.checkout_expired
    "could not obtain a connection from the pool within " + @checkout_timeout.to_s + " seconds; all pooled connections were in use"
  end

  # The slot a connection handle taken now stays on (Rails raises when
  # no pool is defined). -1 on one database; -2 before `configure`: the
  # class's default then, the pool a handle Rails hands out at boot is on.
  def self.connection_slot(base)
    return -2 if @slots.nil?
    return -1 if !@routed
    return route_slot(scope_shard(false), scope_role(false)) if !base && slot
    index = route_slot(scope_shard(true), scope_role(true))
    raise ActiveRecord::ConnectionNotDefined, "No database connection defined." if index < 0
    index
  end

  # A handle's statement runs on its slot, between these two, leased as
  # a block's queries are. The write guard is the handle's class's where
  # the statement runs, as in Rails.
  def self.enter_slot(index, base)
    index = route_slot(base ? :default : @default_shard, :writing) if index < 0
    stack = scopes
    before = scope_slot
    if index != before && (_txn_depth > 0 || Thread.current[:db_txn_pin] == true || (in_lease? && transaction_open?))
      raise NotImplementedError, "a connection taken on another database is used inside an open transaction; a transaction across databases is not supported yet"
    end
    frame = DbScope.new(false, nil, nil, scope_prevent(base))
    frame.slot = index
    frame.from = before
    stack.push(frame)
    if index != before
      frame.held = Thread.current[:db_conn]
      reuse = nil
      reuse = held_connection(index)
      Thread.current[:db_conn] = reuse
    end
    frame.home = slot
    # Leased also on a thread that holds none: the unleased fallback is the
    # slot's first connection, which threads would share through a handle.
    return nil if !Thread.current[:db_conn].nil? || !@routed
    pool = pool_for_thread
    frame.pool = pool
    frame.lease = pool.lease(@checkout_timeout)
    if frame.lease < 0
      Thread.current[:db_conn] = frame.held
      stack.pop
      raise ActiveRecord::ConnectionTimeoutError, checkout_expired
    end
    Thread.current[:db_conn] = pool.conn(frame.lease)
    nil
  end

  # Released and restored also when the connection's cleanup raises.
  def self.leave_slot
    stack = scopes
    frame = stack[stack.length - 1]
    parked = frame.parked
    home = frame.home
    closed = home.nil? || home.closed
    pool = frame.pool
    route_connection = Thread.current[:db_conn]
    frame.parked = false
    Thread.current[:db_conn] = frame.connection if parked && frame.lease >= 0 && !closed
    begin
      if frame.lease >= 0
        begin
          if !closed
            conn = current_conn
            release_abandoned_write(conn)
            conn.release_all
            conn.trim!
          end
        ensure
          pool.release(frame.lease) if !pool.nil?
        end
      end
    ensure
      Thread.current[:db_conn] = frame.held if !closed && (frame.lease >= 0 || frame.slot != frame.from)
      Thread.current[:db_conn] = route_connection if !closed && parked && frame.slot != frame.from
      Thread.current[:db_conn] = nil if closed
      stack.pop
    end
    nil
  end

  # Rails' write guard (`ensure_writes_are_allowed`), with its SQLite
  # adapter's own read pattern: a guard against accidental writes, not a
  # permission (a `WITH ... INSERT` passes, as in Rails).
  READ_QUERY = /\A(?:[(\s]|--.*\n|\/\*(?:[^*]|\*[^\/])*\*\/)*(?:pragma|begin|commit|explain|release|rollback|savepoint|select|with)/i
  OPEN_TRANSACTION = /\A(?:[(\s]|--.*\n|\/\*(?:[^*]|\*[^\/])*\*\/)*(?:begin|savepoint)\b/i
  def self.refuse_write(sql)
    return nil if !@routed
    if sql.match?(OPEN_TRANSACTION) && scope_slot != route_slot(scope_shard(false), scope_role(false))
      raise NotImplementedError, "BEGIN or SAVEPOINT on a connection outside the active model route is not supported yet"
    end
    return nil if !slot.replica && !scope_prevent(false)
    return nil if sql.match?(READ_QUERY)
    raise ActiveRecord::ReadOnlyError, "Write query attempted while in readonly mode: " + sql
  end

  # The shard this thread uses, chosen once and remembered. Round-robin
  # under a lock taken ONCE per thread — the thing being avoided is a lock
  # per request, not a lock ever.
  def self.pool_for_thread
    pools = slot.pools
    pi = Thread.current[:db_pool]
    return pools[pi] if pi != nil
    n = 0
    @assign_lock.synchronize do
      n = @next_pool
      @next_pool = n + 1
    end
    pi = n % pools.length
    Thread.current[:db_pool] = pi
    pools[pi]
  end

  # Replace this database's contents with those of the file at `src_path`,
  # page for page, then leave planner statistics behind.
  #
  # WHAT IT IS FOR. An in-memory database is the shape the ruby-bench lobsters
  # benchmark measures, and the shape every interpreted lane here already runs
  # (`file:lobsters_bench?mode=memory&cache=shared`, seeded by
  # scripts/lobsters-replay through the sqlite3 gem's Backup). This is the same
  # seed for a compiled binary, which cannot borrow the harness's gem: without
  # it the AOT lane serves from disk while the lanes it is charted against serve
  # from RAM, and pays ~400 `pread64` syscalls per query-heavy request that they
  # do not — a difference read off the profile as the compiler being slower.
  #
  # A page-level backup, not table-by-table SQL: it copies indexes and
  # sqlite_stat1 as they are, needs no list of tables, and cannot get insertion
  # order wrong against foreign keys. It REPLACES the destination, so schema DDL
  # already run against the empty database is superseded rather than conflicting
  # — the same reason the CRuby lane can seed after boot.
  #
  # Runs on the pool's first connection. With a shared-cache in-memory database
  # every pooled handle sees one database, so seeding through one seeds all;
  # with a file database it is the same file. Boot-time only — a live reader
  # would hold a lock the backup has to wait for.
  def self.seed_from_file(src_path)
    dest = current_conn.dbh
    rc = SQL.sqlite3_open_v2(src_path, SQL.seed_out, SQL::OPEN_URI_RWC, nil)
    if rc != SQL::OK
      raise "Db.seed_from_file: cannot open " + src_path + " (" + rc.to_s + ")"
    end
    src = SQL.read_ptr(SQL.seed_out)
    bk = SQL.sqlite3_backup_init(dest, "main", src, "main")
    if bk.nil?
      # errmsg lives on the DESTINATION handle for a failed backup_init.
      msg = SQL.sqlite3_errmsg(dest)
      SQL.sqlite3_close(src)
      raise "Db.seed_from_file: backup_init failed: " + msg
    end
    step_rc = SQL.sqlite3_backup_step(bk, -1)
    SQL.sqlite3_backup_finish(bk)
    SQL.sqlite3_close(src)
    # DONE, not OK, is success for a completed step(-1); OK means pages remain,
    # which for -1 would mean it did not finish.
    if step_rc != SQL::DONE
      raise "Db.seed_from_file: backup_step(" + src_path + ") -> " + step_rc.to_s
    end
    # The fixture ships without sqlite_stat1, and an unplanned database
    # misplans the hottest-stories SELECT into a full-table walk plus a
    # temp-btree sort instead of reading hotness_idx to the LIMIT. Every other
    # lane ANALYZEs its seeded copy for exactly this reason; skipping it here
    # would hand one lane a planner accident the others do not have.
    exec("ANALYZE")
  end

  # The DbConn this fiber should read/write through. Set by
  # `with_connection` (request scope); falls back to the first connection
  # for single-fiber test/dev/boot (e.g. DDL) modes. `Fiber[:k]` is
  # spinel's per-fiber storage indexer (#577/#578). The stored value is a
  # real DbConn object (tag OBJ), so the `.dbh`/`.prepare_cached` calls on
  # the result resolve — unlike the int-boxed ConnectionPool path.
  # Serialises `sqlite3_prepare_v2` and the read of its shared out-buffer
  # across OS workers (DbConn#prepare_cached). Created at load: the first
  # prepare can come from any thread.
  @prepare_lock = Mutex.new
  def self.prepare_lock
    @prepare_lock
  end

  # `ActiveRecord::Base.connection_db_config` answers from these
  # (runtime/spinel/active_record_db_config.rb): the database this
  # process configured, the adapter name Rails would report for it, and
  # whether the holder is inside a transaction of its own — the request
  # read snapshot is the shim's, not the app's, so it does not count.
  def self.database_path
    @db_path
  end

  def self.adapter_name
    "sqlite3"
  end

  # Whether this thread is being killed: its `ensure` clauses run with
  # status "aborting". Rails' `within_new_transaction` rolls back then,
  # rather than committing a block that never finished.
  def self.thread_aborting?
    Thread.current.status == "aborting"
  end

  def self.transaction_open?
    conn = current_conn
    conn.in_txn? && conn.snap != 2
  end

  def self.current_conn
    c = Thread.current[:db_conn]
    return c if !c.nil?
    slot.pools[0].first
  end

  # `ActiveRecord::Base.transaction`'s per-thread nesting depth
  # (connection.rb) — see the contract note in runtime/ruby/db.rbs.
  def self._txn_depth
    d = Thread.current[:ar_txn_depth]
    d.nil? ? 0 : d
  end

  def self._txn_depth=(value)
    Thread.current[:ar_txn_depth] = value
  end

  # Bit `depth - 1` of this integer is whether that frame can be joined.
  # Same thread slot as the depth. See runtime/ruby/db.rbs.
  def self._txn_joinable_bits
    bits = Thread.current[:ar_txn_joinable_bits]
    bits.nil? ? 0 : bits
  end

  def self._txn_joinable_bits=(value)
    Thread.current[:ar_txn_joinable_bits] = value
  end

  # The open transaction's enlisted writes (connection.rb), held in the
  # same per-thread storage as the depth.
  def self._txn_records
    records = Thread.current[:ar_txn_records]
    if records.nil?
      records = [ActiveRecord::EnlistedRecord.new(ActiveRecord::Base.new, 0)]
      records.clear
      Thread.current[:ar_txn_records] = records
    end
    records
  end

  # The work `current_transaction.after_commit` holds for the COMMIT
  # (ActiveRecord::Base._after_commit), beside the records above. Seeded
  # and cleared, as the records are, so the element type is the work's.
  def self._txn_callbacks
    work = Thread.current[:ar_txn_callbacks]
    if work.nil?
      work = [-> { nil }]
      work.clear
      Thread.current[:ar_txn_callbacks] = work
    end
    work
  end

  # The tables whose model is inside `Model.unscoped { … }` on this
  # thread (relation.rb's `Relation.unscoped_tables`). Seeded and
  # cleared, as the records are, so the element type is String.
  def self._unscoped_tables
    tables = Thread.current[:ar_unscoped_tables]
    if tables.nil?
      tables = [""]
      tables.clear
      Thread.current[:ar_unscoped_tables] = tables
    end
    tables
  end

  # The relations whose `scoping { }` block runs on this thread,
  # innermost last (relation.rb's `Relation.current_scope_for`). Nil
  # until the first push, which seeds the list with its element, so the
  # element type is the relation's without a placeholder relation.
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

  # Request-scoped connection lease for the thread-per-connection
  # server. Leases a connection index (parking on the pool's condition
  # variable while none is free), binds its DbConn to this thread's
  # storage, runs the block, then releases the index. With pool_size >=
  # the workers' concurrency the wait never trips.
  #
  # The release is in an `ensure`. It used not to be ("no begin/ensure
  # (not used elsewhere in spinel-compiled code) … acceptable on the
  # happy path"), and every 500 then leaked one lease for good: after
  # pool-size of them on one shard, every request that shard's threads
  # served parked in `lease` forever. scripts/campfire-http-shape found
  # it — a sweep that alternates routes put the one route that raised on
  # the same shard each time, and the binary stopped answering it after
  # four. Any signed-in user who can reach a 500 could wedge a shard.
  # `capture_sql` below has used `ensure` on this lane all along.
  # Whether this thread is inside a `with_connection` lease. What
  # `Rails::Executor#wrap` asks before taking one: Rails' executor is
  # re-entrant, and a second lease on a thread that holds one would
  # rebind the connection and, on release, unbind the outer lease's.
  def self.in_lease?
    !Thread.current[:db_conn].nil?
  end

  # Rails' SQLite `disable_referential_integrity`: fixtures load and tables empty in any order. Not foreign_keys=OFF alone: that pragma is a no-op inside a transaction, where defer_foreign_keys moves the check to COMMIT instead.
  def self.without_foreign_keys
    Db.with_connection do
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
  end

  # Rails' `check_all_foreign_keys_valid!`, which its fixture loader runs after a load (`verify_foreign_keys_for_fixtures`).
  def self.check_foreign_keys!
    tables = []
    Db.with_connection do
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

  def self.with_connection(timeout = 0.0)
    # Re-entrant: a nested lease, or one inside a transaction that a BEGIN
    # outside any lease pinned (`pin_transaction`), keeps the thread's
    # connection. A second lease would rebind it and, on release, unbind
    # (and roll back) the outer holder's.
    #
    # Do not write `return yield if …`: Spinel tip (ea683750+) inlines that
    # form at each call site and, when the block raises, emits
    # `sp_oint_arg(({ raise…; 0; }))` — an int where sp_oint is required.
    # Binding the yield result first keeps the early-return path well-typed.
    unless Thread.current[:db_conn].nil?
      result = yield
      return result
    end
    home = slot
    pool = pool_for_thread
    idx = pool.lease(timeout)
    raise ActiveRecord::ConnectionTimeoutError, checkout_expired if idx < 0
    conn = pool.conn(idx)
    Thread.current[:db_conn] = conn
    prepare_for_checkpointer(conn) if home.permit.checkpointing
    # Rails wraps every request in the query cache; so does this lease.
    conn.qc_begin
    request_error = nil
    begin
      result = yield
    rescue Exception => e
      request_error = e
    ensure
      # Not left for the next statement to close: that may be the next request's, which would record this one's query.
      cleanup_error = nil
      begin
        ActiveSupport::Notifications.sql_close if sql_events?
      rescue StandardError => e
        cleanup_error = e
      end
      # `Db.close` inside the lease closes every slot and with it `conn`.
      # Snapshot and rollback cleanup talk to SQLite, so skip them when
      # this pool is no longer the live one. The lease index still goes
      # back to the pool that issued it.
      if !home.closed
        begin
          if conn.snap_depth > 0
            conn.snap_depth = 1
            read_snapshot_end
          end
        rescue StandardError => e
          cleanup_error = e
        end
        begin
          release_abandoned_write(conn)
        rescue StandardError => e
          cleanup_error = e if cleanup_error.nil?
        end
        begin
          conn.qc_close
          conn.release_all
        rescue StandardError => e
          cleanup_error = e if cleanup_error.nil?
        ensure
          conn.trim!
          Thread.current[:db_conn] = nil
        end
      else
        Thread.current[:db_conn] = nil
      end
      pool.release(idx)
      raise cleanup_error if !cleanup_error.nil? && request_error.nil?
    end
    raise request_error if !request_error.nil?
    result
  end

  def self.close
    # A closed handle left in the thread slot is the next statement's
    # connection. Schema purge closes and reopens the same path.
    Thread.current[:db_conn] = nil
    Thread.current[:db_pool] = nil
    # A pin left set would `release(0)` on the pool `configure` opens next.
    Thread.current[:db_txn_pin] = false
    error = nil
    if !@slots.nil?
      pools = []
      @slots.each do |s|
        s.closed = true
        s.pools.each { |pool| pools.push(pool) }
        # Lease cleanup skips `release_abandoned_write` once this pool is
        # gone. An open BEGIN would otherwise leave the permit held, and
        # the next write waits out the permit timeout.
        release_permit(s.permit)
      end
      begin
        i = 0
        while i < pools.length
          begin
            pools[i].close_all
            pools[i].dump_stmt_stats("close", i) if DbConn::STMT_STATS
          rescue StandardError => e
            error = e if error.nil?
          end
          i += 1
        end
      ensure
        @slots = nil
      end
    end
    raise error if !error.nil?
  end

  def self.dump_stmt_stats(phase = "snapshot")
    return nil if !DbConn::STMT_STATS || @slots.nil?
    @slots.each do |s|
      i = 0
      while i < s.pools.length
        s.pools[i].dump_stmt_stats(phase, i)
        i += 1
      end
    end
    nil
  end

  # DDL + INSERT/UPDATE/DELETE. `sqlite3_exec` doesn't return rows;
  # callers that want last_insert_rowid / changes consult those
  # accessors immediately after.
  # The query cache, by hand — for tests and scripts that call Db outside
  # a `with_connection` lease (the lease brackets it on its own).
  def self.query_cache_begin
    current_conn.qc_begin
  end

  def self.query_cache_end
    current_conn.qc_end
  end

  # Is the replay cache on for this connection? `ActiveRecord::Base.
  # uncached` turns it off for a block and back on after.
  def self.query_cache_enabled?
    current_conn.qc_on?
  end

  # ── The request read snapshot ──
  #
  # The same policy as db_cruby.rb, which carries the full rationale:
  # the dispatcher brackets a GET/HEAD; the first `prepare` opens a
  # deferred BEGIN; the first `exec` ends it (a write inside a stale
  # snapshot fails at once with SQLITE_BUSY, no busy handler consulted);
  # the next read opens a fresh one. Brackets nest and only the outermost
  # end closes. A connection already in the app's own transaction is
  # left alone.
  def self.read_snapshot_begin
    conn = current_conn
    conn.snap = 1 if conn.snap_depth == 0
    conn.snap_depth = conn.snap_depth + 1
    true
  end

  def self.read_snapshot_end
    conn = current_conn
    conn.snap_depth = conn.snap_depth - 1
    return true if conn.snap_depth > 0
    open = conn.snap == 2
    conn.snap = 0
    if open && !conn.run_cached("COMMIT")
      SQL.sqlite3_exec(conn.dbh, "ROLLBACK", nil, nil, nil)
    end
    true
  end

  def self.begin_snapshot(conn)
    return nil if conn.snap != 1
    return nil if conn.in_txn?
    conn.snap = 2 if conn.run_cached("BEGIN")
    nil
  end

  def self.end_snapshot(conn)
    return nil if conn.snap != 2
    if !conn.run_cached("COMMIT")
      SQL.sqlite3_exec(conn.dbh, "ROLLBACK", nil, nil, nil)
    end
    conn.snap = 1
    nil
  end

  # ── The write permit ──
  #
  # Writers in this process queue here instead of racing for SQLite's
  # lock through the busy handler, which on this lane sleeps in C and
  # holds an OS worker the whole time. Held for one autocommit statement,
  # or from BEGIN to COMMIT/ROLLBACK, by the CONNECTION (see DbConn). The
  # wait is bounded: after @write_permit_timeout a writer goes straight
  # to SQLite, which is the behaviour before the permit existed — a
  # transaction that starts a thread which writes and joins it gets
  # SQLITE_BUSY rather than a hang. No raise inside `synchronize`
  # (it has no ensure on this lane), so neither of these raises.
  # Tests shorten the bound to exercise the timeout path quickly.
  def self.write_permit_timeout=(seconds)
    @write_permit_timeout = seconds
  end

  # The permit is the file's (DbPermit): the one of the slot this thread
  # is on, unless the checkpointer names its own.
  def self.acquire_permit(permit = slot.permit)
    got = false
    permit.lock.synchronize do
      deadline = Process.clock_gettime(Process::CLOCK_MONOTONIC) + @write_permit_timeout
      timed_out = false
      while permit.held && !timed_out
        remaining = deadline - Process.clock_gettime(Process::CLOCK_MONOTONIC)
        if remaining <= 0
          timed_out = true
        else
          permit.cv.wait(permit.lock, remaining)
        end
      end
      if !timed_out
        permit.held = true
        got = true
      end
    end
    got
  end

  def self.release_permit(permit = slot.permit)
    permit.lock.synchronize do
      permit.held = false
      permit.cv.signal
    end
    nil
  end

  def self.release_abandoned_write(conn)
    held = conn.holds_permit
    return nil if !held && !conn.in_txn?
    SQL.sqlite3_exec(conn.dbh, "ROLLBACK", nil, nil, nil) if conn.in_txn?
    if held
      conn.holds_permit = false
      release_permit
    end
    nil
  end

  # ── Checkpoints off the request path ──
  #
  # db_cruby.rb has the rationale. Called once by the server boot
  # (scaffold/main.rb): starts one thread with its own connection that
  # runs PASSIVE every CHECKPOINT_INTERVAL and RESTART (under the permit)
  # past CHECKPOINT_RESTART_FRAMES; each pooled connection turns its own
  # automatic checkpoint off at its next lease. With `--workers N` the
  # first worker runs it for the file, and the others keep SQLite's
  # automatic checkpoint. Only a database file has a WAL to checkpoint.
  # Not left open across `fork`: a child inherits SQLite's record of the locks the parent holds, not the locks, and
  # every statement on the file fails with SQLITE_PROTOCOL.
  def self.close_before_fork
    @slots.each do |s|
      s.pools.each { |pool| pool.close_all } if s.closed == false && forks_closed?(s.path)
    end
    nil
  end

  def self.reopen_after_fork
    @slots.each do |s|
      if s.closed == false && forks_closed?(s.path)
        i = 0
        while i < s.pools.length
          s.pools[i] = DbPool.new(s.path, s.pools[i].size)
          i += 1
        end
      end
    end
    nil
  end

  # Not an in-memory database: closing it loses its rows, and it has no file to lock.
  def self.forks_closed?(path)
    path != "" && !path.include?(":memory:") && !path.include?("mode=memory")
  end

  def self.checkpoint_in_background!
    # One loop per file; one opened after an earlier call gets its own.
    @slots.each do |s|
      path = s.path
      permit = s.permit
      next if permit.checkpointing || path == "" || path == ":memory:" || path.start_with?("file:")
      permit.checkpointing = true
      Thread.new do
        Db.checkpoint_loop(path, permit)
      end
    end
    nil
  end

  def self.prepare_for_checkpointer(conn)
    return nil if conn.manual_ckpt
    SQL.sqlite3_exec(conn.dbh, "PRAGMA wal_autocheckpoint=0", nil, nil, nil)
    conn.manual_ckpt = true
    nil
  end

  def self.checkpoint_loop(path, permit)
    rc = 0
    dbh = nil
    # Each file's loop opens through the one out-buffer.
    @prepare_lock.synchronize do
      rc = SQL.sqlite3_open_v2(path, SQL.ckpt_out, SQL::OPEN_URI_RWC, nil)
      dbh = SQL.read_ptr(SQL.ckpt_out)
    end
    return 0 if rc != SQL::OK
    conn = DbConn.new(dbh)
    SQL.sqlite3_exec(conn.dbh, "PRAGMA busy_timeout=100", nil, nil, nil)
    while true
      sleep(CHECKPOINT_INTERVAL)
      ptr = conn.prepare_cached("PRAGMA wal_checkpoint(PASSIVE)")
      frames = 0
      if SQL.sqlite3_step(ptr) == SQL::ROW
        frames = SQL.sqlite3_column_int(ptr, 1)
      end
      # The checkpointer also checks statements out of this cache. Release
      # ownership every iteration, including a failed checkpoint step.
      begin
        conn.release(ptr)
      rescue StandardError
        nil
      end
      if frames >= CHECKPOINT_RESTART_FRAMES && acquire_permit(permit)
        SQL.sqlite3_exec(conn.dbh, "PRAGMA wal_checkpoint(RESTART)", nil, nil, nil)
        release_permit(permit)
      end
    end
    0
  end

  def self.exec(sql)
    record_query(sql)
    conn = current_conn
    # A bare BEGIN reserves (and binds) the connection BEFORE it runs,
    # not after: reserving only once the BEGIN has already executed
    # left a window, between the statement completing and the
    # reservation removing index 0 from the pool's free list, where a
    # `with_connection` lease on another thread could still check that
    # same connection out — same race `pin_transaction` otherwise
    # closes, just narrowed to this one statement instead of the whole
    # transaction. A failed BEGIN releases the reservation: no
    # transaction opened, so there is nothing left to protect.
    if sql == "BEGIN" && !conn.in_txn? && !in_lease?
      slot.pools[0].reserve(0)
      begin
        write(conn, sql, false)
      rescue Exception => e
        slot.pools[0].release(0)
        raise e
      end
      Thread.current[:db_conn] = conn
      Thread.current[:db_txn_pin] = true
    else
      # A COMMIT or ROLLBACK that itself raises (SQLite already aborted
      # the transaction some other way) must not skip pin_transaction:
      # without it the reservation this thread took at BEGIN leaks, and
      # on pool_size 1 no other thread can ever lease again. A plain
      # `begin/ensure` with no `rescue` clause is the one shape Spinel
      # (matz/spinel#8182) runs the `ensure` for even when the exception
      # propagates uncaught, so this needs no explicit duplicate the way
      # `self.transaction`'s `rescue`-plus-`ensure` does. pin_transaction
      # reads `conn.in_txn?` itself to decide whether to release — a
      # raise that left the transaction genuinely open (not SQLite's
      # doing) keeps the reservation, same as a successful write that
      # hasn't reached COMMIT/ROLLBACK yet.
      begin
        write(conn, sql, false)
      ensure
        pin_transaction(conn)
      end
    end
    # A value, not `nil`: spinel compiles a method ending in a bare nil
    # as void, and `Db.with_connection { Db.exec(...) }` assigns the
    # block's value (`result = yield`), which cannot hold a void.
    ActiveSupport::Notifications.sql_close if sql_events?
    true
  end

  # A BEGIN outside a lease binds its connection to this thread until
  # the transaction ends, as db_pg.rb does (roundhouse#585). Without it a
  # lease taken inside the transaction (`Rails::Executor#wrap`, a cable
  # broadcast, a job) checked out ANOTHER connection: its writes waited
  # out the write permit and failed on SQLite's lock, or, when the shard
  # handed back the transaction's own connection, `release_abandoned_write`
  # rolled the transaction back at the lease's end and the rest of the
  # block autocommitted. Pinned, `in_lease?` is true, so the executor and
  # `with_connection` reuse the connection instead of leasing.
  #
  # The pin ALSO claims a real lease on the pool (`DbPool#reserve`), not
  # just the thread-local binding: `current_conn`'s unleased fallback is
  # always the slot's `pools[0].first` (index 0), the exact connection this pins,
  # so without a real reservation a `with_connection` lease on another
  # thread could check that same connection out from under this open,
  # unleased transaction — with pool_size 1 there is nowhere else for it
  # to come from. Its cleanup (`release_abandoned_write`) would then roll
  # this thread's still-open transaction back out from under it.
  #
  # `self.exec`'s own BEGIN case reserves and pins BEFORE running the
  # statement (see its comment) rather than waiting for this method to
  # notice `conn.in_txn?` afterward, so the `elsif !in_lease?` branch
  # below is a defensive fallback for any OTHER path that might open a
  # transaction, not the one BEGIN itself takes.
  def self.pin_transaction(conn)
    if !conn.in_txn?
      if Thread.current[:db_txn_pin] == true
        Thread.current[:db_conn] = nil
        slot.pools[0].release(0)
      end
      Thread.current[:db_txn_pin] = false
    elsif !in_lease?
      slot.pools[0].reserve(0)
      Thread.current[:db_conn] = conn
      Thread.current[:db_txn_pin] = true
    end
    nil
  end

  # A write that returns rows (`INSERT … RETURNING`, roundhouse#91): it
  # runs under exec's discipline (query cache cleared, snapshot ended,
  # write permit), every row is read before the permit goes back, and
  # the handle replays them like a query-cache hit. `changes` is the
  # write's row count. Finalize the handle as for a read.
  def self.exec_returning(sql)
    v = SQL.sqlite3_libversion_number
    if !returning_supported?(v)
      raise "Db.exec_returning: RETURNING needs SQLite 3.35 or newer; this process links " + v.to_s
    end
    record_query(sql)
    conn = current_conn
    e = write(conn, sql, true)
    ActiveSupport::Notifications.sql_close if sql_events?
    raise "Db.exec_returning: no result for " + sql if e.nil?
    conn.qc_adopt(e)
  end

  # Test-only hook: the current connection's live query-cache cursor
  # count (see `DbConn#qc_cursors_count`). Lets a shared test script
  # (tests/param_binds_runtime.rb) assert captures do not accumulate
  # without pulling in connection internals.
  def self.qc_cursor_count
    current_conn.qc_cursors_count
  end

  # RETURNING arrived in SQLite 3.35.0 (3035000). An older library gets
  # a clear error rather than a syntax error, as #91 agreed.
  def self.returning_supported?(version_number)
    version_number >= 3035000
  end

  # exec's write path. `returning` reads the rows into a QcEntry and
  # returns it; otherwise nil.
  def self.write(conn, sql, returning)
    refuse_write(sql)
    out = nil
    # Any exec is (per the Db contract) DDL or a write — Rails
    # invalidates the whole query cache on write; so do we.
    rollback = conn.qc_skip_sql_trivia(sql).upcase.start_with?("ROLLBACK")
    rollback ? conn.qc_clear_rollback : conn.qc_clear
    # Every pool's on this thread, as Rails' `clear_query_caches_for_current_thread`:
    # a connection a block set aside, a reader's on the same file among them,
    # would otherwise replay a read from before this write.
    if @routed
      scopes.each do |f|
        home = f.home
        next if !home.nil? && home.closed
        held = f.held
        (rollback ? held.qc_clear_rollback : held.qc_clear) if !held.nil?
        end_snapshot(held) if !held.nil? && @slots[f.from].permit == slot.permit
        parked = f.connection
        (rollback ? parked.qc_clear_rollback : parked.qc_clear) if f.parked && !parked.nil?
        end_snapshot(parked) if f.parked && !parked.nil? && @slots[f.slot].permit == slot.permit
      end
    end
    end_snapshot(conn)
    if conn.holds_permit
      # Inside this connection's own transaction: already permitted.
      begin
        out = run_write(conn, sql, returning)
      ensure
        if sql == "ROLLBACK" || (sql == "COMMIT" && !conn.in_txn?)
          conn.holds_permit = false
          release_permit
        end
      end
    elsif conn.in_txn?
      # A transaction begun WITHOUT the permit (its wait timed out):
      # SQLite's lock is already held, nothing to queue for.
      out = run_write(conn, sql, returning)
    elsif sql == "BEGIN"
      # IMMEDIATE, as Rails 8's SQLite adapter begins: the write lock is
      # taken at BEGIN, never by upgrading a stale read part way through.
      got = acquire_permit
      conn.holds_permit = got
      ok = false
      begin
        exec_raw(conn, "BEGIN IMMEDIATE")
        ok = true
      ensure
        if !ok && got
          conn.holds_permit = false
          release_permit
        end
      end
    else
      got = acquire_permit
      begin
        out = run_write(conn, sql, returning)
      ensure
        release_permit if got
      end
    end
    out
  end

  def self.run_write(conn, sql, returning)
    return returning_raw(conn, sql) if returning
    exec_raw(conn, sql)
    nil
  end

  def self.returning_raw(conn, sql)
    ptr = conn.prepare_uncached(sql)
    e = conn.qc_entry_for(ptr, sql)
    begin
      while conn.step_checked(ptr)
        e.record_row(ptr)
      end
      e.mark_eof
    ensure
      conn.release(ptr)
    end
    e
  end
  def self.exec_raw(conn, sql)
    h = conn.dbh
    rc = SQL.sqlite3_exec(h, sql, nil, nil, nil)
    if rc != SQL::OK
      msg = SQL.sqlite3_errmsg(h)
      Db.raise_statement_error("Db.exec failed (" + rc.to_s + "): " + msg + " — sql: " + sql, rc == SQL::BUSY)
    end
    nil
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
    message.include?("UNIQUE constraint failed")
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

  # Returns the stmt pointer; caller advances with `step?`, reads
  # columns with `column_int` / `column_text`, releases with
  # `finalize`. The -1 length argument lets sqlite measure the SQL
  # itself (NUL-terminated).
  def self.prepare(sql)
    return prepare_marked(sql) if sql.include?("\x01")
    prepare_plain(sql)
  end

  # Prepare without re-entering prepare_marked. Post-lift SQL may still
  # contain \x01 inside string literals (unmarked bind_literal values);
  # those bytes are data and must not be stripped or re-dispatched.
  def self.prepare_plain(sql)
    refuse_write(sql)
    conn = current_conn
    handle = conn.qc_lookup(sql)
    if handle != 0
      # A replay is not a round trip: the capture log (Rails' SQLCounter
      # ignores CACHE events too) and the trace both say so.
      if @sql_trace
        $stderr.puts "  CACHE " + sql
      end
      ActiveSupport::Notifications.sql_cached(sql) if sql_events?
      return handle
    end
    record_query(sql)
    begin_snapshot(conn)
    ptr = conn.prepare_cached(sql)
    ActiveSupport::Notifications.sql_prepared if sql_events?
    conn.qc_record(sql, ptr)
    ptr
  end

  # A Relation read with its hash-condition values marked for binding;
  # see db_cruby.rb's `prepare_marked`. The result cache records and
  # replays under `key` (the values written in), so a replay that
  # promotes re-runs that inline SQL and needs no binds.
  def self.prepare_marked(marked)
    binds = ActiveRecord::Relation.lift_binds(marked)
    sql = binds[0].to_s
    key = binds[1].to_s
    return prepare_plain(key) if binds.length <= 2
    refuse_write(sql)
    conn = current_conn
    handle = conn.qc_lookup(key)
    if handle != 0
      if @sql_trace
        $stderr.puts "  CACHE " + key
      end
      ActiveSupport::Notifications.sql_cached(sql) if sql_events?
      return handle
    end
    record_query(sql)
    begin_snapshot(conn)
    ptr = conn.prepare_cached(sql)
    ActiveSupport::Notifications.sql_prepared if sql_events?
    i = 2
    while i < binds.length
      if binds[i] == "i"
        bind_int(ptr, i / 2, binds[i + 1].to_i)
      else
        bind_text(ptr, i / 2, binds[i + 1])
      end
      i += 2
    end
    conn.qc_record(key, ptr)
    ptr
  end

  # Bypass statement reuse for nullable shape overflow, retaining the
  # separate request result cache. A partial replay must promote uncached.
  # Finalize releases the transient immediately; abandoned handles close
  # at lease release. Outside with_connection they remain owned until
  # Db.close, so scripts must finalize explicitly after use.
  def self.prepare_uncached(sql)
    # Keep shared cache keys string-typed even when the compiled program
    # has no transient call site from which Spinel can infer this argument.
    sql = sql.to_s
    refuse_write(sql)
    conn = current_conn
    handle = conn.qc_lookup(sql, false)
    if handle != 0
      $stderr.puts "  CACHE " + sql if @sql_trace
      ActiveSupport::Notifications.sql_cached(sql) if sql_events?
      return handle
    end
    record_query(sql)
    begin_snapshot(conn)
    ptr = conn.prepare_uncached(sql)
    ActiveSupport::Notifications.sql_prepared if sql_events?
    conn.qc_record(sql, ptr)
    ptr
  end

  # Query-log capture — see db_cruby.rb for the full rationale (the
  # test-side analog of Rails' `sql.active_record` SQLCounter; the one
  # instrument that can see the includes(:assoc) N+1 `compare` is blind
  # to, issue #27). Kept in parity across both Db shims.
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

  def self.record_query(sql)
    sql = LOGGED_TRANSACTION_SQL.fetch(sql, sql)
    @query_log.push(sql) unless @query_log.nil?
    ActiveSupport::Notifications.sql_open(sql) if sql_events?
    if @sql_trace
      $stderr.puts "  SQL " + sql
    end
  end

  def self.sql_trace?
    @sql_trace
  end

  # Not `sql` at record time as the other shims publish: this one times the statement, prepare and steps, and publishes when it is done.
  def self.sql_events?
    defined?(ActiveSupport::Notifications) && ActiveSupport::Notifications.respond_to?(:sql_open) &&
      ActiveSupport::Notifications.sql_listening?
  end

  def self.step?(stmt)
    if stmt.is_a?(Integer)
      return current_conn.qc_step?(stmt)
    end
    conn = current_conn
    unless sql_events?
      has_row = conn.step_checked(stmt)
      conn.qc_record_step(stmt, has_row)
      return has_row
    end
    started = ActiveSupport::Notifications.sql_step_begin
    has_row = conn.step_checked(stmt)
    ActiveSupport::Notifications.sql_step_end(started, !has_row)
    conn.qc_record_step(stmt, has_row)
    has_row
  end

  # A replay handle that has promoted to a real stmt reads through that
  # stmt; one still replaying reads its recorded cells. Returns the
  # pointer to read through, or nil for "answer from the cells".
  def self.replay_ptr(stmt)
    current_conn.qc_ptr(stmt)
  end

  def self.column_int(stmt, i)
    if stmt.is_a?(Integer)
      p = Db.replay_ptr(stmt)
      return current_conn.qc_int(stmt, i) if p.nil?
      stmt = p
    end
    SQL.sqlite3_column_int64(stmt, i)
  end

  def self.column_float(stmt, i)
    if stmt.is_a?(Integer)
      p = Db.replay_ptr(stmt)
      return current_conn.qc_float(stmt, i) if p.nil?
      stmt = p
    end
    SQL.sqlite3_column_double(stmt, i)
  end

  # The libsqlite3 column buffer is invalidated by the next step or
  # finalize on the same stmt. Force a copy by appending an empty
  # string so the value survives downstream use. Mirrors the pattern
  # in spinel's reference blog.rb FFI example.
  def self.column_text(stmt, i)
    if stmt.is_a?(Integer)
      p = Db.replay_ptr(stmt)
      return current_conn.qc_text(stmt, i) if p.nil?
      stmt = p
    end
    s = Db.cell_text(stmt, i)
    s.nil? ? "" : s
  end

  def self.cell_text(stmt, i)
    return SQL.rh_sqlite3_column_blob(stmt, i) if SQL.sqlite3_column_type(stmt, i) == SQL::BLOB_TYPE
    SQL.sqlite3_column_text(stmt, i)
  end

  # Raw typed column read — the driver's native value, the same contract
  # the gem-backed shims (db_cruby/db_jruby) answer: Integer for an
  # INTEGER storage class, Float for REAL, String for TEXT, nil for NULL.
  #
  # Dispatches on the STORAGE CLASS of the value in THIS row, not on the
  # column's declared type. SQLite is dynamically typed and both gem
  # shims report what is actually stored, so storage class is what keeps
  # the AOT tree's hydration in step with the CRuby lane. Caching
  # `sqlite3_column_decltype` once per statement would save the probe
  # below, but it would diverge from the shims exactly when storage class
  # and declaration disagree — and it cannot detect NULL at all, which is
  # the whole reason the nullable reads need a per-row probe.
  #
  # Costs one `sqlite3_column_type` call per column per row on top of the
  # value read. That is the same price `column_int_opt` and friends
  # already pay, and it is unavoidable: `sqlite3_column_int` cannot tell
  # a stored 0 from NULL. Before this, every value arrived as text, so
  # `pluck(:thread_id)` handed back `"19948"` where the model attribute
  # held `19948` and every Hash lookup between them missed.
  #
  # Integers read through `sqlite3_column_int64` (64-bit), matching
  # `column_int`, `column_int_opt`, and `QueryCacheEntry#record_row` so
  # bigint columns and sums past 2^31 keep their full value. BLOB falls
  # to the text read — no corpus caller stores one, and text is a more
  # useful stand-in than raising.
  def self.column_value(stmt, i)
    if stmt.is_a?(Integer)
      p = Db.replay_ptr(stmt)
      if p.nil?
        conn = current_conn
        k = conn.qc_kind(stmt, i)
        return nil if k == 0
        return conn.qc_int(stmt, i) if k == 1
        return conn.qc_float(stmt, i) if k == 2
        return conn.qc_text(stmt, i)
      end
      stmt = p
    end
    t = SQL.sqlite3_column_type(stmt, i)
    if t == SQL::NULL_TYPE
      nil
    elsif t == SQL::INTEGER_TYPE
      SQL.sqlite3_column_int64(stmt, i)
    elsif t == SQL::FLOAT_TYPE
      SQL.sqlite3_column_double(stmt, i)
    else
      # The FFI's `:str` return is already a GC string of its own
      # (`sp_str_dup_external` at the boundary — spinel's docs/FFI.md:
      # "builds the result String by strlen"), so nothing here reaches
      # sqlite's buffer after the call. The `+ ""` this used to carry
      # was a second copy of every text cell of every row.
      Db.cell_text(stmt, i)
    end
  end

  # Nullable-column reads (see db_cruby.rb): NULL stays nil rather than
  # collapsing to "" / 0. Unlike the gem-backed shims there is no
  # native value to inspect, so these dispatch on the column's storage
  # class first.
  def self.column_int_opt(stmt, i)
    if stmt.is_a?(Integer)
      p = Db.replay_ptr(stmt)
      if p.nil?
        conn = current_conn
        return nil if conn.qc_kind(stmt, i) == 0
        return conn.qc_int(stmt, i)
      end
      stmt = p
    end
    if SQL.sqlite3_column_type(stmt, i) == SQL::NULL_TYPE
      nil
    else
      SQL.sqlite3_column_int64(stmt, i)
    end
  end

  def self.column_float_opt(stmt, i)
    if stmt.is_a?(Integer)
      p = Db.replay_ptr(stmt)
      if p.nil?
        conn = current_conn
        return nil if conn.qc_kind(stmt, i) == 0
        return conn.qc_float(stmt, i)
      end
      stmt = p
    end
    if SQL.sqlite3_column_type(stmt, i) == SQL::NULL_TYPE
      nil
    else
      SQL.sqlite3_column_double(stmt, i)
    end
  end

  def self.column_decimal_opt(stmt, i, scale = nil)
    ActiveSupport.cast_decimal_column(Db.column_float_opt(stmt, i), scale)
  end

  def self.column_text_opt(stmt, i)
    if stmt.is_a?(Integer)
      p = Db.replay_ptr(stmt)
      if p.nil?
        conn = current_conn
        return nil if conn.qc_kind(stmt, i) == 0
        return conn.qc_text(stmt, i)
      end
      stmt = p
    end
    Db.cell_text(stmt, i)
  end

  def self.column_bool_opt(stmt, i)
    if stmt.is_a?(Integer)
      p = Db.replay_ptr(stmt)
      if p.nil?
        conn = current_conn
        return nil if conn.qc_kind(stmt, i) == 0
        return conn.qc_int(stmt, i) != 0
      end
      stmt = p
    end
    if SQL.sqlite3_column_type(stmt, i) == SQL::NULL_TYPE
      nil
    else
      SQL.sqlite3_column_int64(stmt, i) != 0
    end
  end

  def self.column_count(stmt)
    if stmt.is_a?(Integer)
      p = Db.replay_ptr(stmt)
      return current_conn.qc_column_count(stmt) if p.nil?
      stmt = p
    end
    SQL.sqlite3_column_count(stmt)
  end

  # libsqlite3's `sqlite3_column_name` returns a pointer owned by the
  # stmt; force a copy by appending an empty string so the value
  # survives the next step / finalize, mirroring `column_text`.
  def self.column_name(stmt, i)
    if stmt.is_a?(Integer)
      p = Db.replay_ptr(stmt)
      return current_conn.qc_column_name(stmt, i) if p.nil?
      stmt = p
    end
    s = SQL.sqlite3_column_name(stmt, i)
    s.nil? ? "" : s
  end

  # roundhouse#12 Path A.1: with caching on, "finalize" means rewind the
  # cached stmt (reset cursor + clear any bound params) so the next call
  # reuses it. Busy-hit and explicit uncached reads are finalized on release.
  def self.finalize(stmt)
    conn = current_conn
    if stmt.is_a?(Integer)
      conn.qc_finalize(stmt)
      return nil
    end
    ActiveSupport::Notifications.sql_close if sql_events?
    conn.qc_install(stmt)
    conn.release(stmt)
    nil
  end

  # Placeholder binding (roundhouse#12, Path A.2). Bind one `?` param
  # (1-based index, sqlite convention) on a prepared stmt before the
  # first `step?`. The lowerer emits `Db.bind_int`/`bind_text`/
  # `bind_bool` calls straight after `Db.prepare` when the query carries
  # runtime WHERE values, so those queries key the prepared-statement
  # cache by shape (`WHERE id = ?`) not value. A cached stmt was already
  # reset + clear_bindings'd at its previous `finalize`, so re-binding
  # here starts clean.
  def self.bind_int(stmt, idx, value)
    # A nullable caller must not lose nil at the typed FFI integer boundary.
    bind_int_opt(stmt, idx, value)
  end

  def self.bind_int_opt(stmt, idx, value)
    raise "Db.bind failed (21): cannot bind a replay cursor" if stmt.is_a?(Integer)
    if value.nil?
      current_conn.bind_checked(stmt, idx, SQL.sqlite3_bind_null(stmt, idx))
    else
      current_conn.bind_checked(stmt, idx, SQL.sqlite3_bind_int64(stmt, idx, value))
    end
  end

  def self.bind_text_opt(stmt, idx, value)
    raise "Db.bind failed (21): cannot bind a replay cursor" if stmt.is_a?(Integer)
    if value.nil?
      current_conn.bind_checked(stmt, idx, SQL.sqlite3_bind_null(stmt, idx))
    else
      bind_text(stmt, idx, value)
    end
  end

  def self.bind_bool_opt(stmt, idx, value)
    raise "Db.bind failed (21): cannot bind a replay cursor" if stmt.is_a?(Integer)
    if value.nil?
      current_conn.bind_checked(stmt, idx, SQL.sqlite3_bind_null(stmt, idx))
    else
      current_conn.bind_checked(stmt, idx, SQL.sqlite3_bind_int64(stmt, idx, value ? 1 : 0))
    end
  end

  def self.bind_text(stmt, idx, value)
    raise "Db.bind failed (21): cannot bind a replay cursor" if stmt.is_a?(Integer)
    # Preserve all bytes at the FFI boundary, including embedded NULs. Bytes
    # only a BLOB can hold bind as one, as the inline writer (escape_string)
    # stores them, so a lookup meets the stored class.
    if Db.blob_bytes?(value)
      current_conn.bind_checked(stmt, idx, SQL.sqlite3_bind_blob(stmt, idx, value, value.bytesize, -1))
    else
      current_conn.bind_checked(stmt, idx, SQL.sqlite3_bind_text(stmt, idx, value, value.bytesize, -1))
    end
  end

  # SQLite has no native bool — bind 0/1, matching escape_bool's inline
  # form and the INTEGER affinity `t.boolean` columns get.
  def self.bind_bool(stmt, idx, value)
    raise "Db.bind failed (21): cannot bind a replay cursor" if stmt.is_a?(Integer)
    if value.nil?
      current_conn.bind_checked(stmt, idx, SQL.sqlite3_bind_null(stmt, idx))
    else
      current_conn.bind_checked(stmt, idx, SQL.sqlite3_bind_int64(stmt, idx, value ? 1 : 0))
    end
  end

  def self.last_insert_rowid
    SQL.sqlite3_last_insert_rowid(current_conn.dbh)
  end

  def self.changes
    SQL.sqlite3_changes(current_conn.dbh)
  end

  # Same SQL-value escaping shape as the gem-backed sibling. Single-
  # quote doubling matches sqlite's literal-string syntax; non-string
  # input goes through `to_s` first (Ruby semantics).
  #
  # Bytes no quoted literal can carry are a BLOB literal: a NUL (the
  # statement text ends at it) or bytes that are not UTF-8 (`gsub` refuses
  # them). lobsters' comment `confidence_order` is three packed bytes.
  def self.escape_string(s)
    str = s.to_s
    return "X'" + str.unpack1("H*") + "'" if Db.blob_bytes?(str)
    "'" + str.gsub("'", "''") + "'"
  end

  # Not the ASCII-8BIT tag alone: this runtime reads headers and cookies as binary, and a session token so tagged must stay the TEXT its row holds.
  def self.blob_bytes?(str)
    return true if str.include?("\0")
    return !str.valid_encoding? unless str.encoding == Encoding::ASCII_8BIT
    !str.dup.force_encoding("UTF-8").valid_encoding?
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

  # Render an integer list for `IN (...)` eager-load batches (issue
  # #27). Empty list → "NULL" so `IN (NULL)` is valid SQL matching no
  # rows (an empty `IN ()` is a syntax error). Mirrors the cruby shim.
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

  # SQLite stores booleans as 0/1 integers (no native bool type) —
  # mirrors the cruby sibling shim.
  def self.escape_bool(b)
    b ? "1" : "0"
  end

  # Read a boolean column. SQLite returns 0/1 (integer), widen to bool.
  def self.column_bool(stmt, idx)
    column_int(stmt, idx) != 0
  end
end

# Rails' role and shard switching (ActiveRecord::ConnectionHandling). A
# block on Base applies to every class; one on the connection class
# leaves Base's own role and shard alone.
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
