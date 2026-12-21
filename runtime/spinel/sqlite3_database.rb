# frozen_string_literal: true
# `SQLite3::Database` — the sqlite3 gem's connection class, for the
# spinel binary, over the libsqlite3 FFI `runtime/db.rb` declares
# (`SQL`). The ruby family loads the gem itself under this file's path
# (`project::ruby_runtime_files`), so this is spinel's alone.
#
# The surface is the one campfire reaches (rubys/roundhouse#698):
#
# - `ResponseCache` keeps a second, READ-ONLY connection as an observer —
#   `SQLite3::Database.new(path, readonly: true)` — and reads
#   `get_first_value("PRAGMA data_version")`, which changes whenever ANY
#   connection (another process included) commits. It must be its own
#   connection: data_version is only comparable on the one that read it.
# - `SqliteWalCheckpoint` opens the block form, sets
#   `busy_handler_timeout = 1_000` and `execute`s
#   `PRAGMA wal_checkpoint(PASSIVE)`.
#
# As the gem does: `new` opens (READWRITE|CREATE, or READONLY) and raises
# `SQLite3::CantOpenException` when it cannot; the block form yields the
# database and closes it after; `execute` binds its parameters (by
# position, or by name from a Hash),
# steps the first statement of its SQL and answers its rows, each an Array of column values (Integer,
# Float, String, nil); `get_first_row` / `get_first_value` read the first
# of those; a failed prepare or step raises `SQLite3::SQLException`
# (`SQLite3::BusyException` for SQLITE_BUSY), carrying sqlite's message.
# `busy_handler_timeout=` is sqlite's own busy timeout: it retries a
# locked database for that many milliseconds, which is what the gem's
# handler does (the gem's also releases Ruby's GVL; this lane has none).
#
# And the part a schema-owning app reaches (a search index kept
# in SQLite): `execute_batch` runs every statement of its SQL, binding
# `bind_vars` to each one that has exactly that many `?`s, and answers
# the first row of the last statement (nil when it returns none);
# `transaction` runs `begin <mode> transaction` (deferred by default)
# and, with a block, commits when the block returns and rolls back when
# it raises, answering the block's value; `commit`, `rollback` and
# `transaction_active?` are the gem's.
module SQLite3
  class Exception < StandardError
  end

  class CantOpenException < SQLite3::Exception
  end

  class SQLException < SQLite3::Exception
  end

  class BusyException < SQLite3::Exception
  end

  class Statement
    def initialize(db, stmt)
      @db = db
      @stmt = stmt
      @closed = false
      # prepare_statement answers nil for SQL that is only comments or semicolons: there is nothing to step
      @done = stmt.nil?
    end

    def bind_params(*bind_vars)
      raise SQLite3::Exception, "cannot use a closed statement" if @closed
      return self if @stmt.nil?
      return self if bind_vars.empty?
      @db._rh_bind_params(@stmt, bind_vars)
      self
    end

    def columns
      raise SQLite3::Exception, "cannot use a closed statement" if @closed
      out = []
      return out if @stmt.nil?
      n = SQL.sqlite3_column_count(@stmt)
      i = 0
      while i < n
        out.push(SQL.sqlite3_column_name(@stmt, i))
        i += 1
      end
      out
    end

    def step
      raise SQLite3::Exception, "cannot use a closed statement" if @closed
      return nil if @done
      rc = @db._rh_step(@stmt)
      if rc == SQL::DONE
        @done = true
        return nil
      end
      @db._rh_raise_error(rc) if rc != SQL::ROW
      @db._rh_row(@stmt)
    end

    def each
      while true
        r = step
        break if r.nil?
        yield r
      end
      self
    end

    def reset!
      raise SQLite3::Exception, "cannot use a closed statement" if @closed
      return self if @stmt.nil?
      @done = false
      rc = SQL.sqlite3_reset(@stmt)
      @db._rh_raise_error(rc) if rc != SQL::OK
      self
    end

    def closed?
      @closed
    end

    def close
      return nil if @closed
      @closed = true
      SQL.sqlite3_finalize(@stmt) unless @stmt.nil?
      nil
    end
  end

  class AuthorizationException < SQLite3::Exception
  end

  # C trampoline for `sqlite3_set_authorizer` and per-call statement
  # preparation: routes SQLite's authorizer callback through an integer slot
  # table back into Ruby, and prepares statements using a C stack-local out
  # pointer so `sqlite3_prepare_v2` never holds `Db.prepare_lock` across user
  # authorizer callbacks (which may query another `SQLite3::Database`). Lives
  # in this file (not `runtime/db.rb`) so programs that never load
  # `SQLite3::Database` do not declare an `ffi_callback`.
  module AuthFFI
    ffi_source <<~'C'
      #include <sqlite3.h>
      #include <stdint.h>

      typedef int (*rh_sqlite3_auth_cb)(long slot, int action, const char *a, const char *b, const char *c, const char *d);
      static rh_sqlite3_auth_cb rh_sqlite3_auth_fn = 0;
      static char rh_sqlite3_empty_stmt;

      static int rh_sqlite3_auth_trampoline(void *ud, int action, const char *a, const char *b, const char *c, const char *d) {
        if (!rh_sqlite3_auth_fn) return SQLITE_DENY;
        return rh_sqlite3_auth_fn((long)(intptr_t)ud, action, a, b, c, d);
      }

      int rh_sqlite3_set_authorizer(void *db, long slot, rh_sqlite3_auth_cb cb) {
        rh_sqlite3_auth_fn = cb;
        return sqlite3_set_authorizer((sqlite3 *)db, rh_sqlite3_auth_trampoline, (void *)(intptr_t)slot);
      }

      int rh_sqlite3_clear_authorizer(void *db) {
        return sqlite3_set_authorizer((sqlite3 *)db, 0, 0);
      }

      void *rh_sqlite3_prepare(void *db, const char *sql) {
        sqlite3_stmt *stmt = 0;
        int rc = sqlite3_prepare_v2((sqlite3 *)db, sql, -1, &stmt, 0);
        if (rc != SQLITE_OK) {
          if (stmt) sqlite3_finalize(stmt);
          return 0;
        }
        if (!stmt) return (void *)&rh_sqlite3_empty_stmt;
        return (void *)stmt;
      }

      int rh_sqlite3_is_empty_stmt(void *stmt) {
        return stmt == (void *)&rh_sqlite3_empty_stmt ? 1 : 0;
      }

      int rh_sqlite3_errcode(void *db) {
        return sqlite3_errcode((sqlite3 *)db);
      }
    C
    ffi_callback :sqlite3_auth_cb, [:long, :int, :str, :str, :str, :str], :int
    ffi_func :rh_sqlite3_set_authorizer, [:ptr, :long, :sqlite3_auth_cb], :int
    ffi_func :rh_sqlite3_clear_authorizer, [:ptr], :int
    ffi_func :rh_sqlite3_prepare, [:ptr, :str], :ptr
    ffi_func :rh_sqlite3_is_empty_stmt, [:ptr], :int
    ffi_func :rh_sqlite3_errcode, [:ptr], :int
  end

  class Database
    BUSY = 5
    AUTH = 23

    @auth_lock = Mutex.new
    @auth_slots = {}
    @auth_exceptions = {}
    @auth_next_id = 0

    def self._rh_register_authorizer(auth)
      @auth_lock.synchronize do
        @auth_next_id += 1
        id = @auth_next_id
        @auth_slots[id] = auth
        id
      end
    end

    def self._rh_unregister_authorizer(id)
      return nil if id.nil?
      @auth_lock.synchronize do
        @auth_slots.delete(id)
        @auth_exceptions.delete(id)
      end
      nil
    end

    def self._rh_clear_authorizer_exception(id)
      return nil if id.nil?
      @auth_lock.synchronize { @auth_exceptions.delete(id) }
      nil
    end

    def self._rh_take_authorizer_exception(id)
      return nil if id.nil?
      @auth_lock.synchronize { @auth_exceptions.delete(id) }
    end

    def self._rh_dispatch_authorizer(slot, action, a, b, c, d)
      auth = @auth_lock.synchronize { @auth_slots[slot] }
      return 1 if auth.nil?
      res = auth.call(action, a, b, c, d)
      if res == true
        0
      elsif res == false
        1
      elsif res.is_a?(Integer)
        res
      else
        2
      end
    rescue ::Exception => e
      @auth_lock.synchronize { @auth_exceptions[slot] ||= e }
      1
    end

    def initialize(path, readonly: false)
      @closed = false
      @readonly = readonly
      @lock = Mutex.new
      @auth_slot = nil
      flags = readonly ? SQL::OPEN_URI_READONLY : SQL::OPEN_URI_RWC
      rc = 0
      @dbh = 0
      Db.prepare_lock.synchronize do
        rc = SQL.sqlite3_open_v2(path.to_s, SQL.sq_db_out, flags, nil)
        @dbh = SQL.read_ptr(SQL.sq_db_out)
      end
      if rc != SQL::OK
        # sqlite hands back a handle even when the open fails; it holds
        # the message and must still be closed.
        message = SQL.sqlite3_errmsg(@dbh)
        SQL.sqlite3_close(@dbh)
        @closed = true
        raise SQLite3::CantOpenException, message
      end
      if block_given?
        begin
          yield self
        ensure
          close
        end
      end
    end

    def self.open(path, readonly: false)
      SQLite3::Database.new(path, readonly: readonly)
    end

    def readonly?
      @readonly
    end

    def closed?
      @lock.synchronize { @closed }
    end

    def close
      @lock.synchronize do
        return nil if @closed
        # Not sqlite3_close, which refuses while a statement is open: the gem closes with close_v2 and never raises.
        SQL.sqlite3_close_v2(@dbh)
        unless @auth_slot.nil?
          Database._rh_unregister_authorizer(@auth_slot)
          @auth_slot = nil
        end
        @closed = true
      end
      nil
    end

    def busy_timeout=(milliseconds)
      @lock.synchronize { SQL.sqlite3_busy_timeout(@dbh, milliseconds) }
      milliseconds
    end

    def busy_handler_timeout=(milliseconds)
      @lock.synchronize { SQL.sqlite3_busy_timeout(@dbh, milliseconds) }
      milliseconds
    end

    # Installs (or clears, when nil) a SQLite authorizer callback on this
    # connection, matching the sqlite3 gem's `Database#authorizer=`: the
    # callable receives `(action_code, a, b, c, d)` and returns `0`/`true`
    # (allow), `1`/`false` (deny, raising `SQLite3::AuthorizationException`),
    # or `2`/`nil` (ignore).
    def authorizer=(auth)
      @lock.synchronize do
        raise SQLite3::Exception, "cannot use a closed database" if @closed
        if auth.nil?
          clear_authorizer_locked
        else
          old = @auth_slot
          slot = Database._rh_register_authorizer(auth)
          rc = AuthFFI.rh_sqlite3_set_authorizer(@dbh, slot, Database.method(:_rh_dispatch_authorizer))
          if rc != SQL::OK
            Database._rh_unregister_authorizer(slot)
            raise_error(rc)
          end
          @auth_slot = slot
          Database._rh_unregister_authorizer(old)
        end
      end
      auth
    end

    # `bind_vars` fill the statement's placeholders as the gem's
    # `execute(sql, bind_vars = [])` does (`Statement#bind_params`): one
    # value or an Array of them, flattened, each taking the next `?`; a
    # Hash among them binds by name. A value is nil, an Integer,
    # true/false (0/1), a Float (a REAL) or a String (its bytes, NULs
    # included). Anything else raises rather than binding as text.
    def execute(sql, bind_vars = [])
      @lock.synchronize do
        raise SQLite3::Exception, "cannot use a closed database" if @closed
        stmt = prepare_statement(sql)
        return [] if stmt.nil?
        rows = []
        begin
          bind_params(stmt, bind_vars)
          while true
            rc = SQL.sqlite3_step(stmt)
            err = @auth_slot.nil? ? nil : Database._rh_take_authorizer_exception(@auth_slot)
            raise err unless err.nil?
            break if rc == SQL::DONE
            raise_error(rc) if rc != SQL::ROW
            rows.push(row(stmt))
          end
        ensure
          SQL.sqlite3_finalize(stmt)
        end
        rows
      end
    end

    def get_first_row(sql, *bind_vars)
      execute(sql, bind_vars).first
    end

    def get_first_value(sql, *bind_vars)
      first = execute(sql, bind_vars).first
      first.nil? ? nil : first[0]
    end

    # The gem's: every statement of `sql` in turn, each stepped once.
    # `bind_vars` bind to a statement only when it has exactly that many
    # `?`s (the others run with theirs unbound, i.e. NULL). Answers the
    # last statement's first row, nil when that statement returns none.
    def execute_batch(sql, bind_vars = [])
      result = nil
      @lock.synchronize do
        raise SQLite3::Exception, "cannot use a closed database" if @closed
        rest = sql.strip
        until rest.empty?
          head = first_statement(rest)
          rest = rest[head.length, rest.length - head.length].strip
          result = step_once(head, bind_vars, result)
        end
      end
      result
    end

    # `begin <mode> transaction`; with a block, the gem's shape: the block
    # gets the database, a StandardError it raises rolls back and
    # propagates, anything else (the block returning, a break) commits,
    # and the call answers the block's value. Without a block it answers
    # true and leaves the transaction open.
    def transaction(mode = :deferred)
      execute("begin #{mode} transaction")
      if block_given?
        abort = false
        begin
          yield self
        rescue StandardError
          abort = true
          raise
        ensure
          if abort
            rollback
          else
            commit
          end
        end
      else
        true
      end
    end

    def commit
      execute("commit transaction")
      true
    end

    def rollback
      execute("rollback transaction")
      true
    end

    # After close the handle is gone; the gem raises before asking SQLite.
    def transaction_active?
      @lock.synchronize do
        raise SQLite3::Exception, "cannot use a closed database" if @closed
        SQL.sqlite3_get_autocommit(@dbh) == 0
      end
    end

    def prepare(sql)
      stmt = @lock.synchronize do
        raise SQLite3::Exception, "cannot use a closed database" if @closed
        prepare_statement(sql)
      end
      wrapped = SQLite3::Statement.new(self, stmt)
      if block_given?
        begin
          yield wrapped
        ensure
          wrapped.close
        end
      else
        wrapped
      end
    end

    def changes
      @lock.synchronize do
        raise SQLite3::Exception, "cannot use a closed database" if @closed
        SQL.sqlite3_changes(@dbh)
      end
    end

    def last_insert_row_id
      @lock.synchronize do
        raise SQLite3::Exception, "cannot use a closed database" if @closed
        SQL.sqlite3_last_insert_rowid(@dbh)
      end
    end

    def _rh_bind_params(stmt, bind_vars)
      bind_params(stmt, bind_vars)
    end

    def _rh_row(stmt)
      row(stmt)
    end

    # An authorizer SQLite calls again while stepping (it changed after the prepare) raises here, as in step_once.
    def _rh_step(stmt)
      Database._rh_clear_authorizer_exception(@auth_slot) unless @auth_slot.nil?
      rc = SQL.sqlite3_step(stmt)
      err = @auth_slot.nil? ? nil : Database._rh_take_authorizer_exception(@auth_slot)
      raise err unless err.nil?
      rc
    end

    def _rh_raise_error(rc)
      raise_error(rc)
    end

    private

    def prepare_statement(sql)
      Database._rh_clear_authorizer_exception(@auth_slot) unless @auth_slot.nil?
      stmt = AuthFFI.rh_sqlite3_prepare(@dbh, sql)
      err = @auth_slot.nil? ? nil : Database._rh_take_authorizer_exception(@auth_slot)
      unless err.nil?
        if !stmt.nil? && AuthFFI.rh_sqlite3_is_empty_stmt(stmt) == 0
          SQL.sqlite3_finalize(stmt)
        end
        raise err
      end
      if stmt.nil?
        rc = AuthFFI.rh_sqlite3_errcode(@dbh)
        raise_error(rc == SQL::OK ? 1 : rc)
      end
      return nil if AuthFFI.rh_sqlite3_is_empty_stmt(stmt) != 0
      stmt
    end

    # One statement of a batch, stepped once: its first row, nil when it
    # returns none. Only comments or semicolons prepare to no statement;
    # the gem skips those, keeping the answer it had.
    def step_once(sql, bind_vars, previous)
      stmt = prepare_statement(sql)
      return previous if stmt == nil
      first = nil
      begin
        if bind_vars.length == SQL.sqlite3_bind_parameter_count(stmt)
          bind_params(stmt, bind_vars)
        end
        rc = SQL.sqlite3_step(stmt)
        err = @auth_slot.nil? ? nil : Database._rh_take_authorizer_exception(@auth_slot)
        raise err unless err.nil?
        if rc == SQL::ROW
          first = row(stmt)
        elsif rc != SQL::DONE
          raise_error(rc)
        end
      ensure
        SQL.sqlite3_finalize(stmt)
      end
      first
    end

    # The leading statement of `sql`: up to the first `;` that sqlite
    # itself reads as ending a complete statement (not one inside a
    # string, a comment or a trigger body), or all of it when none does.
    def first_statement(sql)
      from = 0
      while true
        at = sql.index(";", from)
        return sql if at.nil?
        head = sql[0, at + 1]
        return head if SQL.sqlite3_complete(head) != 0
        from = at + 1
      end
    end

    # The gem's `Statement#bind_params`: the values flattened, a Hash
    # binding each value by its key and anything else by position. Only
    # the positional ones advance the position.
    def bind_params(stmt, bind_vars)
      index = 1
      [bind_vars].flatten.each do |var|
        if var.is_a?(Hash)
          var.each { |key, value| bind(stmt, param_index(stmt, key), value) }
        else
          bind(stmt, index, var)
          index += 1
        end
      end
    end

    # The gem's `Statement#bind_param` key: a Symbol or String names a
    # `:name` placeholder (the colon added when it does not lead), an
    # Integer is the position itself.
    def param_index(stmt, key)
      index =
        if key.is_a?(Integer)
          key
        else
          name = key.to_s
          name = ":" + name unless name.start_with?(":")
          SQL.sqlite3_bind_parameter_index(stmt, name)
        end
      raise SQLite3::Exception, "no such bind parameter" if index == 0
      index
    end

    def bind(stmt, idx, value)
      rc =
        if value.nil?
          SQL.sqlite3_bind_null(stmt, idx)
        elsif value.is_a?(Integer)
          SQL.sqlite3_bind_int64(stmt, idx, value)
        elsif value == true || value == false
          SQL.sqlite3_bind_int64(stmt, idx, value ? 1 : 0)
        elsif value.is_a?(Float)
          SQL.sqlite3_bind_double(stmt, idx, value)
        elsif value.is_a?(String)
          text = value.to_s
          SQL.sqlite3_bind_text(stmt, idx, text, text.bytesize, -1)
        else
          raise ArgumentError, "SQLite3::Database#execute: cannot bind #{value.class} here"
        end
      raise_error(rc) if rc != SQL::OK
    end

    def row(stmt)
      out = []
      n = SQL.sqlite3_column_count(stmt)
      i = 0
      while i < n
        t = SQL.sqlite3_column_type(stmt, i)
        if t == SQL::NULL_TYPE
          out.push(nil)
        elsif t == SQL::INTEGER_TYPE
          out.push(SQL.sqlite3_column_int64(stmt, i))
        elsif t == SQL::FLOAT_TYPE
          out.push(SQL.sqlite3_column_double(stmt, i))
        elsif t == SQL::BLOB_TYPE
          # Not column_text: it stops at the first NUL byte of a BLOB.
          out.push(SQL.rh_sqlite3_column_blob(stmt, i))
        else
          out.push(SQL.sqlite3_column_text(stmt, i))
        end
        i += 1
      end
      out
    end

    def clear_authorizer_locked
      return if @auth_slot.nil?
      AuthFFI.rh_sqlite3_clear_authorizer(@dbh)
      Database._rh_unregister_authorizer(@auth_slot)
      @auth_slot = nil
    end

    def raise_error(rc)
      message = SQL.sqlite3_errmsg(@dbh)
      raise SQLite3::BusyException, message if rc == BUSY
      raise SQLite3::AuthorizationException, message if rc == AUTH
      raise SQLite3::SQLException, message
    end
  end
end
