# frozen_string_literal: true
# Ruby-family model surfaces: raw-SQL connections and request-key finders.
#
# Rails hands back the adapter itself here; this runtime hands back a
# thin stateless facade over the per-target `Db` primitive shim — just
# the members the corpus reaches for when it drops below the Relation
# layer (lobsters' Keystore upserts, hand-written aggregate queries,
# `quote`/`quote_string` in SQL-building helpers). Statically
# resolvable by construction: fixed methods, no method_missing.
#
# Result rows are `Hash[String, untyped]` — raw SQL is the one place
# the row shape is genuinely dynamic (aliased aggregates, computed
# columns), so a typed bag is the honest contract rather than an
# avoidable erasure.
# `generate_unique_secure_token`'s generator: a package on the spinel
# tree and the stdlib on CRuby, as `runtime/tempfile.rb` has it.
require "securerandom"

module ActiveModel
  class RangeError < ::RangeError
  end
end

module ActiveRecord
  # Not an ivar on each class: Rails' class_attribute is inherited until a subclass sets its own, so the reader walks the ancestors through this table
  module TimestampSwitches
    @switches = { "ActiveRecord::Base" => true }

    def self.store(name, value)
      @switches[name] = value
      value
    end

    def self.lookup(name)
      @switches[name]
    end
  end

  # `raise ActiveRecord::Rollback` inside `transaction { }` rolls it back
  # quietly: the transaction rescues it and answers nil. Here beside
  # `transaction`, which only the ruby family has.
  class Rollback < StandardError
  end

  # Integer finder inputs must be validated before entering a typed adapter.
  # Keep validity separate from the Integer payload: every signed 64-bit
  # value, including INT64_MIN, is a valid payload, never a nil sentinel.
  # The current SQLite adapter has signed 64-bit integer keys even for
  # schema.rb `id: :integer`; narrower adapter widths need their own metadata.
  class IntegerKeyCast
    attr_reader :valid, :value

    # Validity is separate so every signed Integer can remain a payload.
    def initialize(valid, value)
      @valid = valid
      @value = value
    end

    # Preserve String keys; ordinary scalar inputs use their decimal text.
    def self.input_text(id)
      if id.nil?
        ""
      elsif id.is_a?(String)
        id
      else
        id.to_s
      end
    end

    # Apply Rails decimal-prefix rules and the adapter range before to_i.
    def self.parse(id)
      # An Integer already has a native representation. Keep it intact,
      # including MIN, rather than round-tripping through decimal formatting.
      if id.is_a?(Integer)
        return IntegerKeyCast.new(false, 0) if id < -9223372036854775808
        return IntegerKeyCast.new(false, 0) if id > 9223372036854775807
        return IntegerKeyCast.new(true, id)
      elsif id.is_a?(Float)
        # Numeric inputs truncate their VALUE, not a scientific-notation
        # String prefix. Use an exclusive 2**63 upper bound: Float(MAX)
        # rounds up to 2**63. These comparisons also reject NaN/infinities
        # before to_i, while preserving the exactly representable MIN.
        return IntegerKeyCast.new(false, 0) unless id >= -9223372036854775808.0 && id < 9223372036854775808.0
        return IntegerKeyCast.new(true, id.to_i)
      end
      text = input_text(id)
      i = number_start(text)
      negative = text[i, 1].to_s == "-"
      if negative || text[i, 1].to_s == "+"
        i += 1
      end
      digits = +""
      found = false
      while i < text.length
        char = text[i, 1].to_s
        if digit_value(char) >= 0
          digits = digits + char unless digits.empty? && char == "0"
          return IntegerKeyCast.new(false, 0) if digits.length > 19
          found = true
          i += 1
        elsif char == "_" && found && digit_value(text[i + 1, 1].to_s) >= 0
          # Ruby's decimal to_i accepts single underscores BETWEEN digits.
          # "1_0" is 10; "1__0" stops at the first underscore and is 1.
          i += 1
        else
          break
        end
      end
      return IntegerKeyCast.new(false, 0) unless found
      digits = "0" if digits.empty?
      limit = negative ? "9223372036854775808" : "9223372036854775807"
      return IntegerKeyCast.new(false, 0) if exceeds_limit(digits, limit)
      # Apply the sign BEFORE conversion: +2**63 is not representable,
      # while -2**63 is. Native to_i must never see an overflowing input.
      signed = negative ? "-" + digits : digits
      IntegerKeyCast.new(true, signed.to_i)
    end

    # Locate the optional sign/digits after Ruby-compatible ASCII whitespace.
    def self.number_start(text)
      i = 0
      while i < text.length
        char = text[i, 1].to_s
        if char != " " && char != "\t" && char != "\n" &&
           char != "\r" && char != "\v" && char != "\f"
          return i
        end
        i += 1
      end
      i
    end

    # Decimal ASCII digit, or -1; Unicode numeric characters are not IDs.
    def self.digit_value(char)
      digits = "0123456789"
      i = 0
      while i < digits.length
        return i if digits[i, 1].to_s == char
        i += 1
      end
      -1
    end

    # Compare normalized unsigned text without overflowing a native Integer.
    def self.exceeds_limit(digits, limit)
      return true if digits.length > limit.length
      return false if digits.length < limit.length
      i = 0
      while i < digits.length
        value = digit_value(digits[i, 1].to_s)
        bound = digit_value(limit[i, 1].to_s)
        return true if value > bound
        return false if value < bound
        i += 1
      end
      false
    end
  end

  # PostgreSQL's uuid type as Rails casts a value bound to it
  # (OID::Uuid#cast_value): the value's text when it matches
  # ACCEPTABLE_UUID, `\A(\{)?([a-fA-F0-9]{4}-?){8}(?(1)\}|)\z`, in
  # canonical form (lowercase 8-4-4-4-12), and nil otherwise, which
  # Rails binds as NULL. Sent as written, PostgreSQL rejects a blank or
  # malformed literal (`invalid input syntax for type uuid`). The answer
  # is "" for no uuid, so it stays a String: a real one is never blank.
  class UuidCast
    def self.cast_text(value)
      text = value.to_s
      i = 0
      stop = text.length
      if text[0, 1].to_s == "{"
        return "" unless stop >= 2 && text[stop - 1, 1].to_s == "}"
        i = 1
        stop -= 1
      end
      hex = +""
      groups = 0
      while groups < 8
        return "" if i + 4 > stop
        k = 0
        while k < 4
          char = text[i + k, 1].to_s.downcase
          return "" unless "0123456789abcdef".include?(char)
          hex << char
          k += 1
        end
        i += 4
        i += 1 if i < stop && text[i, 1].to_s == "-"
        groups += 1
      end
      return "" unless i == stop
      "#{hex[0, 8]}-#{hex[8, 4]}-#{hex[12, 4]}-#{hex[16, 4]}-#{hex[20, 12]}"
    end
  end

  # The edges of `Model.transaction`, for work that has to wait for the
  # COMMIT. No-ops here, so this file stays self-contained; the
  # Ruby-family job registry (runtime/job_registry.rb) redefines them to
  # hold the ActiveJob payloads of jobs that set
  # `enqueue_after_transaction_commit`, and a later definition wins.
  module TransactionHooks
    def self.began
      nil
    end

    def self.committed
      nil
    end

    def self.rolled_back
      nil
    end
  end

  # One write an open transaction holds the commit callbacks of: the
  # record, and what the write was (0 create, 1 update, 2 destroy).
  # `Base.transaction` runs the held callbacks after its outermost
  # COMMIT and drops them on a ROLLBACK, restoring the record's
  # persisted state as Rails' `rolledback!` does. Kind 3 is not a
  # write yet: a `touch_later` the outermost transaction applies just
  # before its COMMIT (`Base._flush_deferred_touches`), whose own touch
  # then enlists as an update.
  # Rails 7.2's `Model.current_transaction`: the open transaction, or
  # none (Rails' NullTransaction), as far as `after_commit` is concerned.
  # `after_commit` takes its work as a lambda, as ActiveJob's queue does:
  # `lower::transaction_after_commit` turns the app's block into one, so
  # the runtime types fully on every lane.
  class Transaction
    def after_commit(work)
      ActiveRecord::Base._after_commit(work)
    end

    def open?
      depth = Db._txn_depth
      depth > 0 && ActiveRecord::Base._txn_parent_joinable?(depth)
    end
  end

  class EnlistedRecord
    attr_reader :record, :kind

    def initialize(record, kind)
      @record = record
      @kind = kind
    end
  end

  # Row set from `Connection#execute` / `#exec_query`. Mirrors the
  # slice of `ActiveRecord::Result` the corpus uses: `to_a`, `first`,
  # `each`, `rows`, `columns`, and the `affected_rows` a bulk write
  # (`insert_all`, `upsert_all`) answers.
  class Result
    # `affected_rows` below zero: the rows' own count, as for a read.
    # `columns`: what a statement named, which a result with no rows has too (`RETURNING id` answers `["id"]`).
    def initialize(rows, affected_rows = -1, columns = nil)
      @rows = rows
      @affected_rows = affected_rows
      @columns = columns
    end

    # Rails 8's count of the rows the statement wrote. A write that
    # returned no rows passes its count; one that returned them (or a
    # read) answers how many there are.
    def affected_rows
      @affected_rows < 0 ? @rows.length : @affected_rows
    end

    # A bulk insert's answer, inlined: each given row's returned values (nil for a row it skipped), and `columns` named
    # unless no row was given, as Rails answers `Result.empty` for an empty batch.
    def self.inserting(given, columns)
      returned = []
      given.each do |attrs|
        row = yield attrs
        returned << row unless row.nil?
      end
      Result.new(returned, -1, given.empty? ? nil : columns)
    end

    def columns
      return @rows[0].keys unless @rows.empty? || _repeats_a_column?
      @columns.nil? ? [] : @columns
    end

    # A Hash row holds one value for a column that was named twice (`returning: [:qty, :qty]`).
    def _repeats_a_column?
      names = @columns
      !names.nil? && !@rows.empty? && names.length > @rows[0].length
    end

    # Rails' shape: each row an Array of its values, in column order
    # (`to_a` is the hashes). campfire reads ids an `insert_all!`
    # returned with `.rows.flatten`.
    def rows
      names = @columns
      return @rows.map { |row| row.values } if names.nil? || !_repeats_a_column?
      @rows.map { |row| names.map { |name| row[name] } }
    end

    def to_a
      @rows
    end

    def first
      @rows.first
    end

    def each
      @rows.each do |row|
        yield row
      end
      @rows
    end

    def map
      mapped = @rows.map { |row| yield row }
      mapped
    end

    def any?
      !@rows.empty?
    end

    def empty?
      @rows.empty?
    end
  end

  # `connection.schema_cache.columns_hash(table)`: each column's declared
  # type and its length limit, read from the table's own definition.
  class SchemaCache
    def columns_hash(table)
      columns = {}
      Connection.shared.select_rows("PRAGMA table_info(#{Connection.shared.quote(table.to_s)})").each do |row|
        name = row[1].to_s
        columns[name] = Column.new(name, row[2].to_s, row[3].to_i == 0)
      end
      columns
    end
  end

  class Column
    attr_reader :name, :sql_type, :null

    def initialize(name, sql_type, null = true)
      @name = name
      @sql_type = sql_type
      @null = null
    end

    # Rails' `type`: the declared SQL type as the Symbol Rails' type map names it.
    def type
      declared = @sql_type.downcase
      return :integer if declared.start_with?("int", "bigint", "smallint", "tinyint", "mediumint", "serial", "bigserial")
      return :string if declared.start_with?("varchar", "character varying", "char")
      return :boolean if declared.start_with?("bool")
      return :float if declared.start_with?("real", "float", "double")
      return :decimal if declared.start_with?("decimal", "numeric")
      return :datetime if declared.start_with?("datetime", "timestamp")
      return :date if declared.start_with?("date")
      return :time if declared.start_with?("time")
      return :binary if declared.start_with?("blob", "bytea")
      return :jsonb if declared.start_with?("jsonb")
      return :json if declared.start_with?("json")
      return :hstore if declared == "hstore" || declared.end_with?(".hstore")
      return :uuid if declared.start_with?("uuid")
      :text
    end

    # `varchar(255)` declares 255; a bare type (sqlite's `text`) none, as Rails reads it.
    def limit
      open = @sql_type.index("(")
      return nil if open.nil?
      close = @sql_type.index(")", open)
      return nil if close.nil?
      digits = @sql_type[open + 1, close - open - 1].to_s.strip
      return nil if digits.empty? || !digits.match?(/\A\d+\z/)
      digits.to_i
    end
  end

  # `connection.raw_connection` — see `Connection#raw_connection`.
  class RawConnection
    # SQLite3::Database#transaction: BEGIN in the given mode, the block,
    # COMMIT; ROLLBACK and re-raise on an exception.
    #
    # When SQLite is already in a transaction — the test shim's fixture
    # BEGIN, or a raw transaction this method already opened — a second
    # BEGIN fails ("cannot start a transaction within a transaction")
    # and a COMMIT would end the outer one. Nest a savepoint and
    # release it, or roll back to it, so the outer transaction stays
    # open. `Room::MessagesCount.with_immediate_write` takes this path
    # inside a fixture example, because that frame is hidden from
    # `transaction_open?` (see active_record_db_config.rb).
    # ROLLBACK TO plus RELEASE. A SQLite error here means the transaction
    # already ended; the caller's exception is the one that matters.
    def self._rollback_savepoint(name)
      begin
        Db.exec("ROLLBACK TO SAVEPOINT #{name}")
        Db.exec("RELEASE SAVEPOINT #{name}")
      rescue StandardError
        # SQLite may already have ended the transaction itself.
      end
      nil
    end

    # The pg gem's `exec_params(sql, params)`: SQL with `$1`, `$2`…
    # placeholders, each param bound as text (nil binds NULL), answering
    # the rows as Hashes of column name to text, or nil for NULL, as
    # PG::Result yields them without a type map. Callers write it on
    # `connection.raw_connection` to drop below the query layer
    # (`SELECT pgp_sym_decrypt($1, $2)`). Like the pg gem's, the call
    # reaches the database every time: the request's replay cache is
    # keyed on SQL text, not on binds, so it is off for the call, as
    # `Base.uncached` turns it off, and it starts empty again after, so
    # no read cached before a write here is answered after it. On
    # SQLite, `$1` is a named parameter, bound in the order the names
    # first appear.
    def exec_params(sql, params = [])
      was = Db.query_cache_enabled?
      Db.query_cache_end if was
      rows = []
      begin
        rows = _exec_params(sql, params)
      ensure
        Db.query_cache_begin if was
      end
      rows
    end

    # `exec_params`'s statement, with the replay cache off: prepared
    # past the statement cache, since its SQL is the caller's, and
    # finalized in an `ensure`.
    def _exec_params(sql, params)
      # PostgreSQL refuses a call that leaves a `$n` without a value;
      # SQLite would bind it NULL, so the count is checked here first.
      if Db.adapter_name != "postgresql"
        wanted = RawConnection._placeholder_count(sql)
        if wanted != params.length
          raise ArgumentError, "bind message supplies #{params.length} parameters, but prepared statement requires #{wanted}"
        end
      end
      stmt = Db.prepare_uncached(sql)
      rows = []
      begin
        i = 0
        while i < params.length
          v = params[i]
          Db.bind_text_opt(stmt, i + 1, v.nil? ? nil : v.to_s)
          i += 1
        end
        ncols = Db.column_count(stmt)
        names = []
        j = 0
        while j < ncols
          names.push(Db.column_name(stmt, j))
          j += 1
        end
        while Db.step?(stmt)
          row = {}
          j = 0
          while j < ncols
            row[names[j]] = Db.column_text_opt(stmt, j)
            j += 1
          end
          rows << row
        end
      ensure
        Db.finalize(stmt)
      end
      rows
    end

    # The highest `$n` in `sql`, the number of values PostgreSQL wants
    # for it (0 when it has none). The check runs off PostgreSQL, where
    # SQLite reads the SQL: a `$n` inside a string literal, a quoted
    # identifier ("x", `x` or [x]) or a comment is text, not a parameter, and so is one
    # that continues an identifier (`a$1`) (#2443). SQLite has no
    # dollar-quoted bodies and does not nest block comments.
    def self._placeholder_count(sql)
      max = 0
      i = 0
      n = sql.length
      while i < n
        c = sql[i].to_s
        if c == "'" || c == "\"" || c == "`"
          i = RawConnection._quoted_end(sql, i, c)
        elsif c == "["
          # SQLite's bracket identifier ends at the first `]`.
          i += 1
          i += 1 while i < n && sql[i].to_s != "]"
          i += 1
        elsif c == "-" && i + 1 < n && sql[i + 1].to_s == "-"
          i += 2
          i += 1 while i < n && sql[i].to_s != "\n"
        elsif c == "/" && i + 1 < n && sql[i + 1].to_s == "*"
          i = RawConnection._block_comment_end(sql, i)
        elsif c == "$"
          prev = i > 0 ? sql[i - 1].to_s : ""
          if prev != "" && RawConnection._ident_char?(prev)
            i += 1
          elsif i + 1 < n && RawConnection._digit?(sql[i + 1].to_s)
            j = i + 1
            v = 0
            while j < n && RawConnection._digit?(sql[j].to_s)
              v = v * 10 + sql[j].to_s.to_i
              j += 1
            end
            max = v if v > max
            i = j
          else
            i += 1
          end
        else
          i += 1
        end
      end
      max
    end

    def self._digit?(c)
      c != "" && "0123456789".include?(c)
    end

    def self._ident_char?(c)
      c != "" && "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ_0123456789".include?(c)
    end

    # Just past the quote that closes the literal or identifier opened by
    # `quote` at `start`; a doubled quote stays inside it.
    def self._quoted_end(sql, start, quote)
      n = sql.length
      j = start + 1
      while j < n
        if sql[j].to_s == quote
          return j + 1 if j + 1 >= n || sql[j + 1].to_s != quote
          j += 2
        else
          j += 1
        end
      end
      n
    end

    # Just past the `*/` that closes the comment at `start` (SQLite does
    # not nest them).
    def self._block_comment_end(sql, start)
      n = sql.length
      j = start + 2
      while j < n
        return j + 2 if sql[j].to_s == "*" && j + 1 < n && sql[j + 1].to_s == "/"
        j += 1
      end
      n
    end

    def transaction(mode = :deferred)
      if Db.transaction_open?
        name = "rh_raw_#{Db._txn_depth}"
        Db.exec("SAVEPOINT #{name}")
        begin
          result = yield
        rescue Exception => e
          RawConnection._rollback_savepoint(name)
          raise e
        end
        Db.exec("RELEASE SAVEPOINT #{name}")
        result
      else
        Db.exec("BEGIN #{mode.to_s.upcase} TRANSACTION")
        begin
          result = yield
        rescue Exception => e
          begin
            Db.exec("ROLLBACK")
          rescue StandardError
            # SQLite may have ended the transaction itself already.
          end
          raise e
        end
        Db.exec("COMMIT")
        result
      end
    end
  end

  class Connection
    def self.shared
      @shared ||= Connection.new
    end

    # The pool slot this handle was taken on (-1 for the shared handle),
    # and whether on ActiveRecord::Base: as in Rails, its pool and guard.
    def initialize(slot = -1, base = false)
      @slot = slot
      @base = base
    end

    # `Base.with_connection`'s hold on the handle's slot for its block.
    # Nothing to hold for the shared handle (-1) or one taken before the
    # databases are open (-2): their statements stay as they were.
    def _hold_slot
      Db.hold_slot(@slot, @base) if @slot >= 0
      nil
    end

    def _release_slot
      Db.leave_slot if @slot >= 0
      nil
    end

    # This runtime's only backend. Lobsters branches on this to pick
    # its upsert dialect; the SQLite arm is the one we execute.
    def adapter_name
      "SQLite"
    end

    # Rails `quote`: a full SQL literal, quotes included for strings.
    # `Db.escape_string` already wraps in single quotes (sqlite literal
    # syntax with '' doubling).
    def quote(value)
      Arel::Nodes.quote_scalar(value)
    end

    # Rails `quote_string`: escaped but UNquoted (callers embed it
    # inside their own quotes).
    def quote_string(str)
      str.gsub("'", "''")
    end

    # Run raw SQL, collecting every row as name→value. DML statements
    # simply produce zero rows. Delegates to the adapter's row loop
    # (which resolves column names once, not rows×cols times).
    def execute(sql)
      Db.enter_slot(@slot, @base) if @slot != -1
      begin
        Result.new(ActiveRecord.adapter.select_rows(sql))
      ensure
        Db.leave_slot if @slot != -1
      end
    end

    # `select_rows(sql)` — Rails' rows as Arrays of values, in column
    # order (campfire's tests read an `EXPLAIN QUERY PLAN`'s detail with
    # `select_rows(…).map(&:last)`).
    def select_rows(sql)
      Db.enter_slot(@slot, @base) if @slot != -1
      begin
        ActiveRecord.adapter.select_rows(sql).map { |row| row.values }
      ensure
        Db.leave_slot if @slot != -1
      end
    end

    # `select_value(sql)` — the first column of the first row, or nil
    # (campfire's room test counts FTS rows this way).
    def select_value(sql)
      select_rows(sql).dig(0, 0)
    end

    # Schema questions the app asks before touching a table (campfire's
    # `Room::MessagesCount.ensure!` checks both before installing its
    # triggers), answered from SQLite's own catalog.
    def data_source_exists?(name)
      !select_value("SELECT 1 FROM sqlite_master WHERE type IN ('table', 'view') AND name = #{quote(name.to_s)}").nil?
    end

    # sqlite's `INSERT … ON CONFLICT (cols) DO NOTHING`, as Rails' SQLite3Adapter answers.
    def supports_insert_conflict_target?
      true
    end

    def schema_cache
      SchemaCache.new
    end

    def column_exists?(table, column)
      select_rows("PRAGMA table_info(#{quote(table.to_s)})").any? { |row| row[1].to_s == column.to_s }
    end

    # The sqlite3 gem's connection under the adapter. Only its
    # `transaction(mode)` is reached: campfire repairs its counters in one
    # `BEGIN IMMEDIATE` write transaction.
    def raw_connection
      raise NotImplementedError, "raw_connection is not carried in an app that routes by role and shard" if Db.connection_slot(false) >= 0
      RawConnection.new
    end

    def exec_query(sql)
      execute(sql)
    end

    # `select_all(sql)` — the same rows under the name Rails' query
    # interface gives them (lobsters' TrafficHelper reads its activity
    # range this way).
    def select_all(sql)
      execute(sql)
    end

    # Rails' `exec_update(sql, name, binds)` / `exec_delete`: DML with
    # positional `?` binds, answering the rows affected. lobsters
    # recomputes a comment's score this way (`UPDATE comments SET …
    # confidence_order = unhex(?) WHERE id = ?`), on every comment and
    # vote save. The binds go through `sanitize_sql`, the escaping every
    # other raw-SQL entry here already uses; `name` is Rails' log label.
    def exec_update(sql, name = nil, binds = [])
      Db.enter_slot(@slot, @base) if @slot != -1
      begin
        ActiveRecord.adapter.execute_ddl(Base.sanitize_sql([sql] + binds))
        ActiveRecord.adapter.changes
      ensure
        Db.leave_slot if @slot != -1
      end
    end

    # lobsters' FullTextSearch drops an index row this way
    # (`DELETE FROM … where rowid = ?`).
    def exec_delete(sql, name = nil, binds = [])
      exec_update(sql, name, binds)
    end

    # lobsters' FullTextSearch adds an index row this way (`INSERT INTO …
    # (rowid, …) values (?, …)`). Rails answers a Result; an INSERT
    # selects nothing, so it is an empty one.
    def exec_insert(sql, name = nil, binds = [])
      exec_update(sql, name, binds)
      Result.new([])
    end
  end

  # The Base half of the Ruby-family model surface. Lives HERE (not base.rb)
  # deliberately: base.rb is transpiled into every strict target's
  # runtime via the runtime_loader tables, and this surface uses
  # begin/rescue (which several emitters don't lower yet) and the
  # Connection class (which those tables don't ship). This file is
  # walked only into the ruby-family trees, and active_record.rb
  # requires it AFTER base.rb so the reopen sees the real class.

  # Not in relation.rb: the strict targets' `Db` never raises RecordNotUnique.
  class Relation
    # Rails' `lock`: `FOR UPDATE`, or the clause given, ends the SELECT;
    # `lock(false)` takes it off. SQLite has no row locks, and Rails'
    # SQLite adapter writes none, so neither does this there.
    def lock(locking = true)
      rel = unloaded_spawn
      clause = ""
      if Db.adapter_name == "postgresql"
        if locking == true
          clause = "FOR UPDATE"
        elsif locking.is_a?(String)
          clause = locking
        end
      end
      rel.lock_clause!(clause)
    end

    def create_or_find_by(conditions, &block)
      refuse_unsaved_owner
      created = new_in_scope(conditions)
      begin
        model.transaction(requires_new: true) do
          yield created if block_given?
          # Not left to `save`'s own answer: a record that is not saved takes back what the block wrote.
          raise ActiveRecord::Rollback unless save_in_list(created, false)
        end
      rescue ActiveRecord::RecordNotUnique
        return find_by!(conditions)
      end
      created
    end

    def create_or_find_by!(conditions, &block)
      refuse_unsaved_owner
      created = new_in_scope(conditions)
      begin
        model.transaction(requires_new: true) do
          yield created if block_given?
          save_in_list(created, true)
        end
      rescue ActiveRecord::RecordNotUnique
        return find_by!(conditions)
      end
      created
    end
  end

  class Base
    def self.table_exists?
      Connection.shared.data_source_exists?(table_name)
    end

    def self.column_names
      Connection.shared.select_rows("PRAGMA table_info(#{Connection.shared.quote(table_name)})").map { |row| row[1].to_s }
    end

    # Rails' `columns`: each of the table's columns, with whether it may be null (Doorkeeper's `secret_required?`).
    def self.columns
      SchemaCache.new.columns_hash(table_name).values
    end

    # Rails' `columns_hash`, by column name (aasm's `columns_hash[column_name].type`).
    def self.columns_hash
      SchemaCache.new.columns_hash(table_name)
    end

    # Rails' `attribute_names`: the record's attributes as Strings, its table's columns less those a partial `select` left out,
    # then the names an `attribute` declaration adds.
    def attribute_names
      unloaded = @__unloaded_columns
      names = self.class.column_names
      names = names.reject { |name| unloaded.include?(name.to_sym) } unless unloaded.nil?
      names + self.class.schema_attribute_api_names.map { |name| name.to_s }
    end

    # Rails' read-only records: one a `readonly` relation loaded, or one
    # `readonly!` marked, raises ReadOnlyRecord on save, destroy,
    # `update_column(s)` or `touch`.
    def readonly?
      @readonly == true
    end

    def readonly!
      @readonly = true
      self
    end

    # A row `Relation#eager_rows` kept: its owner's list may lack others.
    def _eager_row?
      @eager_row == true
    end

    def _eager_row!
      @eager_row = true
      self
    end

    # A model with an `attr_readonly` answers its own list (`ingest::attr_readonly`).
    def self.readonly_attributes
      none = [""]
      none.pop
      none
    end

    def self.readonly_attribute?(name)
      readonly_attributes.include?(name)
    end

    def _readonly_attributes?
      false
    end

    # What the writer of an `attr_readonly` column starts with (`lower::readonly_attributes`).
    def _assigned_readonly(name)
      raise ReadonlyAttributeError.new(name) unless new_record? || @__taking_row == true
      nil
    end

    # Rails checks `update_column` and its kin apart from an assignment, ahead of it and with another error.
    def _verify_readonly_attribute(name)
      column = self.class._resolve_attribute_alias(name)
      raise ActiveRecordError.new("#{column} is marked as readonly") if self.class.readonly_attribute?(column)
      nil
    end

    def _raise_readonly_record_error
      raise ReadOnlyRecord.new("#{self.class.name} is marked as readonly")
    end

    def assign_attributes(attributes)
      _assign_attributes_hash(attributes)
    end

    # Not a call to `assign_attributes`: Rails' alias keeps the original body when a model overrides it.
    def attributes=(attributes)
      _assign_attributes_hash(attributes)
    end

    def _assign_attributes_hash(attributes)
      unless attributes.is_a?(Hash)
        raise ArgumentError, "assign_attributes requires an attribute Hash"
      end
      # A Hash value last, as Rails assigns it.
      attributes.each { |name, value| _assign_mass_attribute(name.to_s, value) unless value.is_a?(Hash) }
      attributes.each { |name, value| _assign_mass_attribute(name.to_s, value) if value.is_a?(Hash) }
      nil
    end

    def _assign_mass_attribute(name, value)
      _unknown_mass_attribute(name)
    end

    # A name `new` or `update` was given and does not read itself.
    def _assign_unlisted_attribute(name, value)
      _assign_mass_attribute(name.to_s, value)
      nil
    end

    # What `new` or `update` was given with the names as Symbols: of a name given as a String too the last stands, in its
    # own place. The CRuby overlay's keeps both.
    def _given_by_symbol(attrs)
      return attrs unless attrs.is_a?(Hash)
      given = {}
      attrs.each do |name, value|
        key = name.to_s.to_sym
        given.delete(key)
        given[key] = value
      end
      given
    end

    # Each name `new` was given, in turn, with the Hash that has its value.
    def _each_attribute_given(attrs)
      attrs.each { |name, _value| yield name, attrs }
      nil
    end

    # Each name `update` was given, those of a Hash value last, as Rails assigns them.
    def _each_attribute_in_turn(attrs)
      attrs.each { |name, value| yield name unless value.is_a?(Hash) }
      attrs.each { |name, value| yield name if value.is_a?(Hash) }
      nil
    end

    # A name the model itself declares no writer for.
    def _assign_undeclared_attribute(name, _value)
      _unknown_mass_attribute(name)
    end

    def _unknown_mass_attribute(name)
      raise ActiveModel::UnknownAttributeError.new(self, name, "unknown attribute '#{name}' for #{self.class.name}.")
    end

    # Ruby-family only, beside the other reopens here: strict targets have
    # no `Type::Value`, no untyped `self[name]` and no relation `all`.
    # A column a partial `select` left out reads nil here, where `[]`
    # raises: Rails' `[]` passes `read_attribute` the raising block and
    # `read_attribute` alone has none (attribute_methods/read.rb).
    # The key is normalized first: Rails keys `@attributes` by the
    # canonical name, so `read_attribute("title")` and
    # `read_attribute(:title)` read the same attribute. Compared as given,
    # a String key matched no name in the unloaded list and fell through
    # to the generated `[]`, whose column arm raises for a left-out column.
    # Lowering turns a literal String key into a Symbol; this is for the
    # key an app only holds at runtime (`read_attribute(key)`).
    def read_attribute(name)
      key = name.to_sym
      unloaded = @__unloaded_columns
      return nil unless unloaded.nil? || !unloaded.include?(key)
      self[key]
    end

    # Not `read_attribute`: a Symbol names no attribute here, and the block answers for a column the row's `select` left out.
    def _read_attribute(name)
      return nil unless name.is_a?(String)
      key = name.to_sym
      if has_attribute?(key)
        # Not through `read_attribute`, which an app may define over this.
        value = self[key]
        return value unless value.is_a?(String) && self.class.schema_columns.include?(key)
        # The slot holds a temporal column's stored text.
        cast = ActiveRecord::Relation.new(self.class, false)._attribute_value(value, key)
        return self.class.schema_time_columns.include?(key) ? ActiveSupport.present_db(cast) : cast
      end
      unloaded = @__unloaded_columns
      return nil if unloaded.nil? || !unloaded.include?(key)
      block_given? ? yield(name) : nil
    end

    # Not `present?`: a String of spaces and `false` are present here.
    def attribute_present?(name)
      value = read_attribute(name)
      return false if value.nil?
      return !value.empty? if value.is_a?(String) || value.is_a?(Array) || value.is_a?(Hash)
      true
    end

    def write_attribute(name, value)
      self[name] = value
    end

    # Rails' `slice(*methods)`: the named attributes, String-keyed (Rails
    # wraps the Hash in a HashWithIndifferentAccess), from Symbol or
    # String names, flattened as Rails flattens them. Rails reads each
    # name through `public_send`; this runtime reads it through the `[]`
    # column indexer, as `read_attribute` does, so a name that is not a
    # column raises instead of answering a nil Rails would never give.
    # A strict target's indexer hands back a temporal column's stored
    # text, so that one is parsed into the Time its reader answers.
    def slice(*names)
      columns = self.class.schema_columns
      time_columns = self.class.schema_time_columns
      h = {}
      names.flatten.each do |n|
        name = n.to_sym
        unless columns.include?(name)
          raise NotImplementedError, "slice reads columns only; #{name} is not a column of #{self.class.name}"
        end
        value = self[name]
        value = ActiveSupport.present_db(ActiveSupport.parse_db_time(value)) if value.is_a?(String) && time_columns.include?(name)
        h[name.to_s] = value
      end
      h
    end

    def saved_changes?
      !saved_changes.empty?
    end

    # See base.rb: an update with nothing pending wrote nothing, so the
    # parent a `belongs_to …, touch: true` names is left alone.
    def _wrote_on_update?
      saved_changes?
    end

    # What a polymorphic `*_type` column holds: the class's own name here, its base class's once
    # runtime/spinel/active_record_attribute_keys.rb is loaded.
    def self._polymorphic_type
      name.to_s
    end

    def _polymorphic_type
      self.class.name.to_s
    end

    # Rails' `attribute_in_database`: the stored value, before any change
    # pending on this record. The changes are String-keyed; Rails takes a
    # Symbol as well.
    def attribute_in_database(name)
      attribute_was(name.to_s)
    end

    def self.schema_column_types
      {}
    end

    # The byte width (4 or 8) each plain integer column range-checks a
    # query value against, as Rails' integer type does
    # (Relation#integer_query_limit). Schema-generated models list theirs.
    def self.schema_integer_query_limits
      {}
    end

    def self.schema_decimal_scales
      {}
    end

    def self._no_raw_params?(value)
      if value.is_a?(Hash) && !value.empty? && !Rails.application.action_controller_permit_all_parameters
        raise ActiveModel::ForbiddenAttributesError
      end
      value.nil?
    end

    # A model with a decimal column answers its BigDecimal instead.
    def self._decimal_value(_column, value)
      value.to_f
    end

    # The model a condition under another name (`where(comments: { … })`)
    # is on (Relation#column_predicate). Models with associations list
    # theirs.
    def self._condition_model(_name)
      nil
    end

    # The PostgreSQL uuid columns whose query values cast as Rails' uuid
    # type does (Relation#uuid_query_column?). Schema-generated models on
    # PostgreSQL list theirs.
    def self.schema_uuid_query_columns
      []
    end

    def self.schema_json_coder_columns
      []
    end

    # The enums over an integer column.
    def self.schema_integer_enum_columns
      []
    end

    # Rails' `type_for_attribute(name)`: the column's type name, nil for a
    # name that is no column, and its `serialize …, coder: JSON` coder.
    def self.type_for_attribute(name)
      ActiveRecord::Type::Value.new(schema_column_types[name.to_sym], schema_json_coder_columns.include?(name.to_sym))
    end

    # Rails' `default_scoped`: `all` with the model's `default_scope`,
    # which this runtime does not model (a declared one is reported).
    def self.default_scoped
      all
    end

    # Keep public input intact until schema-selected normalization, then raise
    # the same RecordNotFound for an invalid key or an absent record.
    # Reject nil before a key-typed adapter can coerce it to a real
    # zero/empty-string key.
    def self.find(id)
      raise RecordNotFound.new("Couldn't find #{name} without an ID", name, primary_key, id) if id.nil?
      result = _read_through_relation? ? _find_in_scope(id) : _find_primary_key_input(id)
      raise RecordNotFound.new("Couldn't find #{name} with '#{primary_key}'=#{id.inspect}", name, primary_key, id) if result.nil?
      result
    end

    # `find_by!` with Rails' readers on the error: the model and its key,
    # and no id. Here rather than in the shared base.rb, as with `find`
    # above: base.rb transpiles into the strict targets, whose emitters
    # render only the `raise Class, message` form.
    def self.find_by!(conditions)
      result = find_by(conditions)
      raise RecordNotFound.new("Couldn't find #{name}", name, primary_key) if result.nil?
      result
    end

    # Schema-generated models override this with one normalization path
    # before their scalar adapter. The fallback retains the legacy Ruby
    # contract for hand-written subclasses using the generic adapter.
    def self._find_primary_key_input(id)
      key = _cast_primary_key(id)
      return nil if key.nil?
      _adapter_find_by_id(key)
    end

    # `find` on a scoped model: the row only when the scope keeps it.
    def self._find_in_scope(id)
      key = _cast_primary_key(id)
      return nil if key.nil?
      all.find_by({ primary_key => key })
    end

    # Relation and legacy-adapter finders use this shared conversion.
    # The integer parser never converts an out-of-range decimal string.
    def self._cast_primary_key(id)
      return nil if id.nil?
      return IntegerKeyCast.input_text(id) if _string_primary_key
      cast = IntegerKeyCast.parse(id)
      cast.valid ? cast.value : nil
    end

    # Reject nil before a key-typed adapter can coerce it. Generated
    # models override `_exists_primary_key_input` with schema-selected
    # dispatch (same split as find) so Spinel never compiles String into
    # an Integer adapter slot. No argument asks for any row (Rails'
    # `exists?(conditions = :none)`); the optional argument is a splat
    # so "absent" and `nil` stay distinct without an untyped default.
    def self.exists?(*ids)
      return all.exists? if ids.empty?
      raise ArgumentError, "wrong number of arguments (given #{ids.length}, expected 0..1)" if ids.length > 1
      id = ids[0]
      return false if id.nil?
      # Conditions, not a key (Rails' `exists?(name: "x")`): the Relation
      # answers them, through the default scope when the model has one.
      return all.exists?(id) if id.is_a?(Hash) || id.is_a?(Array)
      if _read_through_relation?
        key = _cast_primary_key(id)
        return false if key.nil?
        return all.where({ primary_key => key }).exists?
      end
      _exists_primary_key_input(id)
    end

    # Fallback for hand-written subclasses using the generic adapter.
    def self._exists_primary_key_input(id)
      key = _cast_primary_key(id)
      return false if key.nil?
      _adapter_exists_by_id?(key)
    end

    # Stateless facade — every member delegates straight to `Db`. One
    # instance per process, as Rails hands every caller (and every
    # model class) the same connection object: a test that stubs
    # `ActiveRecord::Base.connection.transaction_open?` must see that
    # stub through `connection_pool.with_connection`, which a fresh
    # instance per call would lose. Held on Connection, not on Base, so
    # `User.connection` and `ActiveRecord::Base.connection` agree.
    # In a routed app, a handle on the pool the receiver's role and shard
    # select now: Base's own, or the connection class's.
    def self.connection
      slot = Db.connection_slot(self == ActiveRecord::Base)
      slot == -1 ? ActiveRecord::Connection.shared : ActiveRecord::Connection.new(slot, self == ActiveRecord::Base)
    end

    # The generator behind `has_secure_token`, public on every model.
    # Positional where Rails takes `length:`: `lower::secure_token::rewrite_node`
    # moves the keyword, and docs/pipeline/runtime.md says why `alphanumeric`.
    # 24 is Rails' default, `MINIMUM_TOKEN_LENGTH`. Not in base.rb: no strict
    # runtime has `SecureRandom`, so a strict target reports the call instead.
    def self.generate_unique_secure_token(length = 24)
      token = SecureRandom.alphanumeric(length)
      token
    end

    def self.lease_connection
      connection
    end

    # Rails' `connection_handler`, for the call a request's end makes of it (message_bus's `close_db_connection!`).
    def self.connection_handler
      ActiveRecord::ConnectionAdapters::ConnectionHandler.shared
    end

    # Rails' `with_connection` holds one connection for its block: the
    # handle's slot, leased once, so each statement through it is on that
    # connection (a raw BEGIN carries to the next one). The block's value
    # is bound before the slot is left, so the Spinel binary keeps it.
    # `prevent_permanent_checkout:` is taken and not read: it keeps a connection a block leases from staying the
    # thread's after it, and this runtime's handle holds one slot only for the block.
    def self.with_connection(prevent_permanent_checkout: false)
      handle = connection
      handle._hold_slot
      result = nil
      begin
        result = yield handle
      ensure
        handle._release_slot
      end
      result
    end

    # Rails' `Model.sanitize_sql(["insert … values (?, ?)", a, b])` —
    # the array form, which is the one an app writes when it drops
    # below the Relation layer (campfire's `Message::Searchable` keeps
    # its FTS index this way). The head is the fragment and the tail
    # are its binds, escaped left to right, which is exactly what
    # `Relation`'s `where("… ?", x)` already does — same rule, reached
    # from the class instead of from a relation.
    #
    # HERE and not in `base.rb`: this file is the raw-SQL tier the
    # strict targets do not stage, and `sanitize_sql` belongs to it
    # twice over — it escapes through `ActiveRecord.adapter
    # .escape_value`, which is on the RBS adapter contract but NOT on
    # the narrower hand-written Go/Rust adapter interfaces, and its one
    # caller reaches it through `connection.execute`, which lives here
    # too. Put in base.rb it broke `go vet` on every fixture.
    #
    # SPLIT-and-interleave rather than the `sub`-per-bind loop
    # `Relation#substitute_binds` uses: `String#sub` is Ruby vocabulary
    # the Go emitter does not carry either ("sql.Sub undefined"), and
    # Relation gets away with it only because Go does not stage that
    # file. `split` every target speaks.
    #
    # The BIND COUNT is authoritative, not the placeholder count: Ruby
    # drops a trailing empty field, so `"… where rowid = ?"` splits to
    # one part, and appending a bind after each part while binds remain
    # reconstructs it exactly. A `?` with no bind left is dropped, which
    # is the same shape `substitute_binds` leaves it in. Question marks
    # inside single- or double-quoted SQL literals are not placeholders.
    # SQLite does not treat `\` as a string escape — a backslash is
    # literal, so `'\''` ends the quote at the second apostrophe.
    def self.sanitize_sql(statement)
      sql = statement[0].to_s
      out = ""
      bind = 1
      i = 0
      n = sql.length
      quote = nil
      while i < n
        c = sql[i, 1].to_s
        if !quote.nil?
          out = out + c
          quote = nil if c == quote
          i = i + 1
          next
        end
        if c == "'" || c == "\""
          quote = c
          out = out + c
          i = i + 1
          next
        end
        if c == "?"
          if bind < statement.length
            out = out + ActiveRecord.adapter.escape_value(statement[bind])
            bind = bind + 1
          end
          i = i + 1
          next
        end
        out = out + c
        i = i + 1
      end
      out
    end

    # Rails' array-form entry point (`sanitize_sql_array([...])`). Same
    # positional `?` interleave as `sanitize_sql` — apps that name the
    # `_array` form (raw upserts, hand-built fragments) must resolve
    # here (#400). Named Hash / `%s` binds are not modeled yet (would
    # raise the Bar B untyped residual via Hash[untyped] walks).
    def self.sanitize_sql_array(statement)
      sanitize_sql(statement)
    end

    # Rails' `sanitize_sql_for_order` on a String: the ORDER BY fragment
    # as written, unchanged. The Array form is not this: Rails 8.1 checks
    # its fragment with `disallow_raw_sql!`, which a fragment holding `?`
    # never passes (`UnknownAttributeReference`), so it stays unsupported.
    def self.sanitize_sql_for_order(condition)
      condition
    end

    # Rails' `current_transaction`. One database, so every model's is the
    # same; what `after_commit` asks of it is whether one is open.
    def self.current_transaction
      ActiveRecord::Transaction.new
    end

    # `current_transaction.after_commit { ... }`: run the work once the
    # outermost transaction commits (`Base.transaction` runs what is held
    # after the records' commit callbacks), drop it on a ROLLBACK, and
    # run it at once when none is open, as Rails' NullTransaction does.
    # Campfire's password change closes the user's live connections this
    # way: a later save in the same transaction could undo the change an
    # after_commit condition would read.
    #
    # A transaction that cannot be joined is no `current_transaction`
    # either (Rails 7.2's `user_transaction` is NULL_TRANSACTION for it):
    # a transactional test's own never commits, so work registered
    # directly under it runs at once, as Rails runs it.
    def self._after_commit(work)
      depth = Db._txn_depth
      if depth == 0 || !_txn_parent_joinable?(depth)
        work.call
      else
        Db._txn_callbacks << work
      end
      nil
    end

    # The held work registered at and after `from`, run (a COMMIT) or
    # dropped (a ROLLBACK).
    def self._run_after_commits_from(from)
      held = Db._txn_callbacks
      return nil if held.length <= from
      work = held[from, held.length - from]
      held.pop while held.length > from
      work.each { |w| w.call }
      nil
    end

    def self._drop_after_commits_from(from)
      held = Db._txn_callbacks
      held.pop while held.length > from
      nil
    end

    def self._run_after_rollbacks_from(from)
      _drop_after_commits_from(from)
    end

    # Rails' `uncached { }`: the block's reads go to the database, not
    # the per-request replay cache, which comes back on after it.
    def self.uncached
      was = Db.query_cache_enabled?
      Db.query_cache_end if was
      begin
        yield
      ensure
        Db.query_cache_begin if was
      end
    end

    # Rails' `clear_query_caches_for_current_thread`: the replay cache
    # forgets what it holds and stays on (campfire's caching tests clear
    # it between two renders so the second one's queries are counted).
    def self.clear_query_caches_for_current_thread
      if Db.query_cache_enabled?
        Db.query_cache_end
        Db.query_cache_begin
      end
      nil
    end

    # `Model.transaction { ... }` — the block inside BEGIN/COMMIT, with
    # ROLLBACK + re-raise on any exception. A nested call JOINS the
    # outer transaction, as Rails' default (`requires_new: false`) does:
    # no BEGIN of its own, and an exception from it rolls back the whole
    # outer transaction when it reaches the outer block. The depth is
    # per thread, like the connection the transaction runs on.
    #
    # `isolation:`, `requires_new:`, and `joinable:` are Rails'
    # `DatabaseStatements#transaction` keyword options (the same three
    # `with_lock` forwards — see base.rb). `isolation:` is accepted and
    # ignored (no isolation levels). A nested `requires_new: true` runs
    # inside a SAVEPOINT, as Rails' does: an exception or
    # `ActiveRecord::Rollback` from it undoes only its own writes, and
    # the outer transaction carries on.
    #
    # `joinable: false` is Rails' fixture transaction (and
    # `pin_connection!`): a nested `transaction` cannot join it, so it
    # opens a SAVEPOINT even without `requires_new:`. Commit callbacks
    # for the writes inside that savepoint run when the savepoint
    # releases, because the parent is not joinable — the same rule as
    # Rails' `run_commit_callbacks = !current_transaction.joinable?`.
    # A `requires_new:` savepoint under a joinable parent still defers
    # callbacks to the parent. The test shim opens one non-joinable
    # transaction around each example unless the class sets
    # `use_transactional_tests` false.
    #
    # The depth reset on an exception is explicit, in the `rescue`
    # itself, rather than left to the `ensure` below: Spinel
    # (matz/spinel#8182) skips a `begin/rescue/ensure`'s ensure when the
    # exception leaves through the rescue (re-raised) or matches no
    # rescue, and a depth left at 1 turns every later transaction on the
    # thread into a "nested" one with no BEGIN — writes that a ROLLBACK
    # then cannot undo. The `ensure` still carries the SAME reset (CRuby
    # runs both; harmless, since both set the identical value) because a
    # non-local exit from the block — `return`/`break`/`next` out of
    # `transaction { ... }` — never reaches `rescue` at all, only
    # `ensure`. As Rails does, a non-local exit (no exception) COMMITS
    # the outermost transaction rather than rolling it back; `rolled_back`
    # tells `ensure` which happened so the two paths can't double-apply.
    #
    # Each branch keeps its `rescue` clauses in an inner `begin` and its
    # `ensure` in an outer one, rather than one `begin/rescue/ensure`.
    # Spinel inlines a yielding method and its block into the caller, so a
    # nested `transaction { ... }` lands inside the outer one's protected
    # body; an exception leaving that inner region's `ensure` then jumped
    # straight to the outer `ensure` and skipped the outer `rescue` when
    # both clauses sat on one `begin` — the outermost transaction ran its
    # COMMIT for an exception raised in a joined block. A `begin/rescue`
    # nested in a `begin/ensure` gets the right dispatch.
    #
    # The depth itself reads/writes through `Db._txn_depth`/`=` (see
    # runtime/ruby/db.rbs) rather than `Thread.current` directly: a raw
    # `Thread.current[:k]` read has no declared return type for this
    # narrow RBS-only probe (unlike the full pipeline's stdlib model),
    # so it type-checked as the unresolved `Var` here, not the honest
    # gradual `Untyped` — `Db`'s own contract keeps this method
    # concretely typed the same way its `Db.exec` calls already are.
    # `raise ActiveRecord::Rollback` inside the block rolls the
    # transaction back without the exception escaping, and the call
    # answers nil.
    #
    # The outermost transaction's edges are reported to
    # `TransactionHooks` (above). A nested block reports nothing.
    #
    # Bit `depth - 1` of `Db._txn_joinable_bits` records whether the
    # frame at that depth can be joined. A joined call copies its
    # parent's bit onto the new depth so the next nested call still
    # sees the real frame.
    def self._txn_parent_joinable?(depth)
      return false if depth <= 0
      bit = 1 << (depth - 1)
      (Db._txn_joinable_bits & bit) != 0
    end

    def self._txn_note_joinable(depth, joinable)
      bit = 1 << (depth - 1)
      bits = Db._txn_joinable_bits
      if joinable
        Db._txn_joinable_bits = bits | bit
      else
        Db._txn_joinable_bits = bits - (bits & bit)
      end
      nil
    end

    def self.transaction(isolation: nil, requires_new: nil, joinable: true)
      if self == ActiveRecord::Base && Db.connection_slot(true) != Db.connection_slot(false)
        raise NotImplementedError, "ActiveRecord::Base.transaction opens its transaction on Base's own database, which the routed models are not on; open it on the model or its connection class"
      end
      depth = Db._txn_depth
      if depth > 0
        parent_joinable = ActiveRecord::Base._txn_parent_joinable?(depth)
        wants_new = requires_new ? true : false
        open_savepoint = wants_new || !parent_joinable
        savepoint = open_savepoint ? "rh_savepoint_#{depth}" : nil
        # Callbacks run at this savepoint only when the parent cannot
        # be joined. A requires_new savepoint under a joinable parent
        # keeps them enlisted for that parent.
        run_callbacks = open_savepoint && !parent_joinable
        Db.exec("SAVEPOINT #{savepoint}") unless savepoint.nil?
        # The writes a ROLLBACK TO this savepoint undoes are the ones
        # enlisted after this mark.
        mark = Db._txn_records.length
        after_mark = Db._txn_callbacks.length
        new_depth = depth + 1
        Db._txn_depth = new_depth
        if open_savepoint
          ActiveRecord::Base._txn_note_joinable(new_depth, joinable)
        else
          ActiveRecord::Base._txn_note_joinable(new_depth, parent_joinable)
        end
        result = nil
        rolled_back = false
        body_errored = false
        begin
          begin
            begin
              result = yield
              nil
            rescue Exception => e
              body_errored = true
              raise e
            end
          ensure
            if run_callbacks && !body_errored && !Db.thread_aborting?
              ActiveRecord::Base._flush_deferred_touches_from(mark)
            end
          end
        rescue ActiveRecord::Rollback
          # Swallowed by the joined block that saw it, as in Rails: the
          # outer transaction carries on and commits.
          rolled_back = true
          Db._txn_depth = depth
          unless savepoint.nil?
            RawConnection._rollback_savepoint(savepoint)
            begin
              ActiveRecord::Base._rollback_enlisted(mark)
              ActiveRecord::Base._run_after_rollbacks_from(after_mark)
            ensure
              ActiveRecord::Base._drop_after_commits_from(after_mark)
            end
          end
          result = nil
          nil
        rescue Exception => e
          rolled_back = true
          Db._txn_depth = depth
          unless savepoint.nil?
            RawConnection._rollback_savepoint(savepoint)
            begin
              ActiveRecord::Base._rollback_enlisted(mark)
              ActiveRecord::Base._run_after_rollbacks_from(after_mark)
            ensure
              ActiveRecord::Base._drop_after_commits_from(after_mark)
            end
          end
          raise e
        ensure
          if rolled_back
            Db._txn_depth = depth
          elsif Db.thread_aborting?
            Db._txn_depth = depth
            unless savepoint.nil?
              RawConnection._rollback_savepoint(savepoint)
              begin
                ActiveRecord::Base._rollback_enlisted(mark)
                ActiveRecord::Base._run_after_rollbacks_from(after_mark)
              ensure
                ActiveRecord::Base._drop_after_commits_from(after_mark)
              end
            end
          else
            # Normal exit or non-local return/break/throw (including a
            # non-local throw from an after_touch callback during flush):
            # release the savepoint before popping depth and running commit
            # callbacks, matching Rails' `ensure` commit path.
            begin
              Db.exec("RELEASE SAVEPOINT #{savepoint}") unless savepoint.nil?
            rescue Exception => e
              Db._txn_depth = depth
              unless savepoint.nil?
                RawConnection._rollback_savepoint(savepoint)
                begin
                  ActiveRecord::Base._rollback_enlisted(mark)
                  ActiveRecord::Base._run_after_rollbacks_from(after_mark)
                ensure
                  ActiveRecord::Base._drop_after_commits_from(after_mark)
                end
              end
              raise e
            end
            Db._txn_depth = depth
            # After the frame is popped, so a callback's own save sees
            # the parent.
            if run_callbacks
              ActiveRecord::Base._commit_enlisted_from(mark)
              ActiveRecord::Base._run_after_commits_from(after_mark)
            end
          end
        end
        result
      elsif Db.transaction_open?
        # A transaction opened BELOW ActiveRecord (a raw `BEGIN`, or
        # `raw_connection.transaction`) owns the connection: a BEGIN of
        # our own would fail ("cannot start a transaction within a
        # transaction"), and its COMMIT or ROLLBACK is the caller's. The
        # block runs inside it, unwrapped, with commit callbacks running
        # at once as they do outside any transaction this runtime opened.
        begin
          yield
        rescue ActiveRecord::Rollback
          nil
        end
      else
        Db.exec("BEGIN")
        ActiveRecord::TransactionHooks.began
        Db._txn_depth = 1
        ActiveRecord::Base._txn_note_joinable(1, joinable)
        result = nil
        rolled_back = false
        body_errored = false
        begin
          begin
            begin
              result = yield
              nil
            rescue Exception => e
              body_errored = true
              raise e
            end
          ensure
            # Rails' `before_committed!`: flush touches deferred by
            # `touch_later` while the transaction is still open (including on
            # non-local `return`), so a failed flush rolls the whole write back
            # and a non-local `throw` from `after_touch` still reaches the outer
            # `ensure` to commit and restore `Db._txn_depth`.
            ActiveRecord::Base._flush_deferred_touches if !body_errored && !Db.thread_aborting?
          end
        rescue ActiveRecord::Rollback
          # Rails' quiet way out: roll back, raise nothing, answer nil.
          rolled_back = true
          Db._txn_depth = 0
          Db.exec("ROLLBACK")
          begin
            ActiveRecord::TransactionHooks.rolled_back
            ActiveRecord::Base._rollback_enlisted(0)
            ActiveRecord::Base._run_after_rollbacks_from(0)
          ensure
            ActiveRecord::Base._drop_after_commits_from(0)
          end
          result = nil
          nil
        rescue Exception => e
          rolled_back = true
          Db._txn_depth = 0
          begin
            Db.exec("ROLLBACK")
          rescue StandardError
            # SQLite may already have ended the transaction itself (a
            # constraint violation it resolves by aborting the whole
            # transaction, not just the statement, does this) — the
            # ROLLBACK's own failure must not hide the real error below.
          end
          begin
            ActiveRecord::TransactionHooks.rolled_back
            ActiveRecord::Base._rollback_enlisted(0)
            ActiveRecord::Base._run_after_rollbacks_from(0)
          ensure
            ActiveRecord::Base._drop_after_commits_from(0)
          end
          raise e
        ensure
          if rolled_back
            nil
          elsif Db.thread_aborting?
            # A thread killed inside the block (Thread#kill runs its
            # ensure clauses, and no rescue): Rails' `within_new_transaction`
            # rolls back, so writes the block never finished do not land.
            Db._txn_depth = 0
            begin
              Db.exec("ROLLBACK")
            rescue StandardError
              # Already ended by SQLite; nothing left to undo.
            end
            begin
              ActiveRecord::TransactionHooks.rolled_back
              ActiveRecord::Base._rollback_enlisted(0)
              ActiveRecord::Base._run_after_rollbacks_from(0)
            ensure
              ActiveRecord::Base._drop_after_commits_from(0)
            end
          else
            begin
              Db._txn_depth = 0
              Db.exec("COMMIT")
            rescue Exception => e
              Db._txn_depth = 0
              # A failed COMMIT (SQLITE_BUSY, a deferred constraint) leaves
              # the transaction open: end it, and tell the hooks it rolled
              # back so nothing held for it is queued by a later COMMIT.
              begin
                Db.exec("ROLLBACK")
              rescue StandardError
                # Already ended; the COMMIT's error is the one to raise.
              end
              begin
                ActiveRecord::TransactionHooks.rolled_back
                ActiveRecord::Base._rollback_enlisted(0)
                ActiveRecord::Base._run_after_rollbacks_from(0)
              ensure
                ActiveRecord::Base._drop_after_commits_from(0)
              end
              raise e
            end
            # The records' commit callbacks first, then the held jobs,
            # as Rails enqueues after them. A callback that raises ends
            # the COMMIT there, as in Rails' `commit_records`, whose raise
            # comes before the transaction's own callbacks, where
            # `after_all_transactions_commit` enqueues: the held jobs and
            # any `after_commit` work not yet run are dropped, and the
            # caller sees the callback's error. A job that fails to enqueue (a Sidekiq push to a down
            # Redis) raises after the callbacks have all run, so none is
            # skipped or left to fire at a later COMMIT.
            begin
              ActiveRecord::Base._commit_enlisted
              ActiveRecord::Base._run_after_commits_from(0)
            rescue Exception => e
              ActiveRecord::Base._drop_after_commits_from(0)
              ActiveRecord::TransactionHooks.rolled_back
              raise e
            end
            ActiveRecord::TransactionHooks.committed
          end
        end
        result
      end
    end

    # `#with_lock` (`ActiveRecord::Locking::Pessimistic#with_lock`) —
    # locks the record, then runs the block inside a transaction,
    # answering the block's value. Dispatches through
    # `self.class.transaction` (same `self.class.` pattern as
    # `schema_columns` elsewhere in this file) rather than a bare
    # `transaction`: Base has no instance-level transaction delegator
    # like Rails' `ActiveRecord::Transactions#transaction`, only the
    # class one in connection.rb. An exception raised in the block
    # rolls the transaction back and re-raises, same as `transaction`
    # itself.
    #
    # Rails spells the trailing transaction options as a Hash
    # (`args.extract_options!`); here they are the same three keywords
    # `transaction` takes, and the lock clause is the optional
    # positional. Lives in this ruby-family reopen, not base.rb, because
    # it leans on `Base.transaction` (see the note in base.rb).
    def with_lock(lock = nil, isolation: nil, requires_new: nil, joinable: true)
      self.class.transaction(
        isolation: isolation,
        requires_new: requires_new,
        joinable: joinable
      ) do
        lock!(lock)
        yield
      end
    end

    # `#lock!` on the ruby family, where the database may be PostgreSQL
    # (base.rb's `lock!` is the SQLite one every target shares). Rails
    # reloads with `SELECT … FOR UPDATE`; on PostgreSQL that row lock is
    # what makes a second `with_lock` on the same row wait for the first
    # transaction to commit and then read its write. Without it, two
    # concurrent read-check-write blocks both read the old row and both
    # write. Here the lock is taken by its own `SELECT <key> … FOR
    # UPDATE`, then `reload` reads the row: in the same transaction, and
    # after the lock is held, so it reads what the holder committed.
    # SQLite keeps base.rb's behaviour (`_lock_row` does nothing there).
    def lock!(lock = nil)
      return self unless persisted?
      _lock_row(lock)
      reload
    end

    # The row lock `lock!` takes: Rails' `lock` argument, where `true`
    # (and nil, this runtime's "not given") is `FOR UPDATE`, a String is
    # the clause itself (`"FOR SHARE"`, `"FOR UPDATE NOWAIT"`), and
    # `false` takes none. Only on PostgreSQL, and only for a persisted
    # record: Rails' `lock!` reloads nothing for a new one. Outside a
    # transaction the lock ends with the statement, as it does in Rails.
    #
    # `Db.exec_returning`, not a read through the statement cache: a
    # locking read must reach the server every time (Rails never answers
    # one from the query cache), and it also clears the lease's query
    # cache, as Rails' `reload` does before it reads. Its rows are kept:
    # a clause that skips (`FOR UPDATE SKIP LOCKED`) answers none for a
    # row another transaction holds, and Rails' locked `find_by!` then
    # raises RecordNotFound instead of going on without the lock.
    def _lock_row(lock)
      return nil unless Db.adapter_name == "postgresql"
      return nil unless persisted?
      # Not in `lock!`: SQLite's reload drops the edits, as it always has.
      if has_changes_to_save?
        raise "Locking a record with unpersisted changes is not supported. Use `save` to persist the changes, or `reload` to discard them explicitly. Changed attributes: #{changed.inspect.delete("[]")}."
      end
      return nil if lock == false
      clause = lock.is_a?(String) ? lock : "FOR UPDATE"
      stmt = Db.exec_returning("SELECT 1 FROM #{self.class._table_sql} WHERE #{self.class._key_condition_sql(_primary_key_value)} #{clause}")
      found = false
      begin
        found = Db.step?(stmt)
      ensure
        Db.finalize(stmt)
      end
      unless found
        raise RecordNotFound.new("Couldn't find #{self.class.name}", self.class.name, self.class.primary_key.to_s)
      end
      nil
    end

    # `Model.delete_all` for a model without the lowerer-emitted
    # override: the rows the DELETE removed, read off the statement
    # rather than counted beforehand. Ruby-family-only because
    # `changes` is — see base.rb's default.
    def self.delete_all
      return all.delete_all if _read_through_relation?
      ActiveRecord.adapter.delete_all(table_name)
      ActiveRecord.adapter.changes
    end

    # The row of a key as a bulk write names it, and the columns an `insert_all` returns.
    def self._key_condition_sql(id)
      "#{ActiveRecord.adapter.quote_column_name(primary_key.to_s)} = #{ActiveRecord.adapter.escape_value(_cast_primary_key(id))}"
    end

    def self._returned_key_columns
      [primary_key.to_s]
    end

    # `Model.update_counters(id, col: delta, …)` — atomic column
    # increments (`col = col + delta`) on one row, skipping validations
    # and callbacks. Returns the affected-row count.
    # Not `col + delta`: a NULL counter would stay NULL, where Rails' `COALESCE` starts it at 0.
    def self.update_counters(id, counters)
      _update_counters(id, counters, _touched_columns(nil))
    end

    # The columns a `touch:` option names, `updated_at` with them, as Rails' `touch_attributes_with_time` has them.
    def self._touched_columns(touch)
      names = [""]
      names.pop
      return names unless touch

      ["updated_at", "updated_on"].each { |name| names.push(name) if schema_columns.include?(name.to_sym) }
      if touch.is_a?(Array)
        touch.each { |name| names.push(_resolve_attribute_alias(name.to_s)) }
      elsif touch != true
        names.push(_resolve_attribute_alias(touch.to_s))
      end
      names.uniq
    end

    def self._update_counters(id, counters, touched)
      parts = []
      counters.each do |col, delta|
        name = ActiveRecord.adapter.quote_column_name(col.to_s)
        # Not `to_i` for every delta: a decimal column's 0.5 would add nothing.
        amount = delta.is_a?(Integer) || delta.is_a?(String) ? delta.to_i : delta.to_f
        parts.push("#{name} = COALESCE(#{name}, 0) + #{amount}")
      end
      touched.each { |name| parts.push("#{ActiveRecord.adapter.quote_column_name(name)} = #{ActiveRecord.adapter.escape_value(ActiveSupport.db_now)}") }
      parts.push(_lock_bump_sql) unless _lock_column == "" || counters.key?(_lock_column.to_sym)
      sql = "UPDATE #{table_name} SET #{parts.join(", ")} WHERE #{_key_condition_sql(id)}"
      ActiveRecord.adapter.execute_ddl(sql)
      ActiveRecord.adapter.changes
    end

    # `Model.increment_counter(:col, id, by: n)` / `decrement_counter`: Rails' `update_counters(id, col => ±n)`.
    # Not with `touch:`, which also writes timestamps this one does not.
    def self.increment_counter(counter_name, id, by: 1, touch: nil)
      raise NotImplementedError, "increment_counter's touch: is not supported" unless touch.nil?
      update_counters(id, { counter_name.to_sym => by })
    end

    def self.decrement_counter(counter_name, id, by: 1, touch: nil)
      raise NotImplementedError, "decrement_counter's touch: is not supported" unless touch.nil?
      update_counters(id, { counter_name.to_sym => -by })
    end

    # `Model.upsert(attrs, …)` — INSERT that folds into an UPDATE when it
    # collides, in one statement. Rails routes the single-row form
    # through `upsert_all`; so does this.
    def self.upsert(attrs, unique_by: nil, on_duplicate: nil, update_only: nil, returning: nil, record_timestamps: nil)
      upsert_all([attrs], unique_by: unique_by, on_duplicate: on_duplicate, update_only: update_only, returning: returning, record_timestamps: record_timestamps)
    end

    # The predicate of the unique index on `columns` (sorted, joined with
    # ", ") when that index is partial, else "". The lowering overrides it
    # for a model whose table has one. `upsert_all` adds it to the
    # conflict target, as Rails does: SQLite matches a partial index only
    # through its `WHERE`.
    def self._conflict_predicate(columns)
      ""
    end

    # The columns, joined with ", ", of the unique index named `name`,
    # else "". The lowering overrides it for a model whose table has a
    # unique index. A `unique_by:` naming an index means its columns, as
    # Rails' `InsertAll#find_unique_index_for` reads it: the conflict
    # target is the index's columns, never its name.
    def self._unique_index_columns(name)
      ""
    end

    # `unique_by:` as the columns an ON CONFLICT clause names.
    def self._conflict_target(unique_by)
      names = unique_by.is_a?(Array) ? unique_by.map { |c| c.to_s } : [unique_by.to_s]
      return names unless names.length == 1
      indexed = _unique_index_columns(names[0])
      indexed == "" ? names : indexed.split(", ")
    end

    # Rails reads every row's keys as Strings, so a row built from a
    # record's `attributes` with a Symbol key merged over it names each
    # column once, the later value winning. An STI class names itself
    # where the row names no `type`, and what the relation sets on a new
    # record (`scope`) stands over the row's own value, as in Rails.
    def self._string_keyed_rows(rows, scope)
      sti = !_sti_type_names.empty?
      keyed = []
      rows.each do |row|
        one = {}
        one["type"] = name.to_s if sti
        row.each { |column, value| one[column.to_s] = value }
        scope.each { |column, value| one[column.to_s] = value unless sti && column == :type }
        keyed.push(one)
      end
      cols = keyed[0].keys
      keyed.each do |row|
        unless row.keys.sort == cols.sort
          raise ArgumentError, "All objects being inserted must have the same keys"
        end
      end
      keyed
    end

    # The database's clock, as Rails' `high_precision_current_timestamp`
    # stamps a bulk write with it: SQLite's to the millisecond,
    # PostgreSQL's in UTC (the zone this runtime reads a timestamp in).
    def self._database_now_sql
      return "(CURRENT_TIMESTAMP AT TIME ZONE 'UTC')" if Db.adapter_name == "postgresql"
      "STRFTIME('%Y-%m-%d %H:%M:%f', 'NOW')"
    end

    # `left` and `right` are equal, NULL equal to NULL: SQLite's `IS`,
    # which PostgreSQL reads only before NULL/TRUE/FALSE.
    def self._same_value_sql(left, right)
      return "#{left} IS NOT DISTINCT FROM #{right}" if Db.adapter_name == "postgresql"
      "#{left} IS #{right}"
    end

    NO_BULK_SCOPE = {}.freeze

    # What a bulk write called on the model itself takes from `all`: the default scope's or the current scope's values.
    def self._bulk_scope
      _read_through_relation? ? all.scope_attributes : NO_BULK_SCOPE
    end

    def self._quoted_columns(names)
      _quoted_names(names).join(", ")
    end

    # Not `names.map { … }`: Spinel compiles a block here twice and takes the adapter's String for another kind in one of them.
    def self._quoted_names(names)
      quoted = []
      i = 0
      while i < names.length
        quoted.push(ActiveRecord.adapter.quote_column_name(names[i].to_s))
        i += 1
      end
      quoted
    end

    # The created/updated columns Rails 8.1's `record_timestamps` stamps
    # on a bulk write: the table's, less any the rows give.
    def self._bulk_stamps(given, record_timestamps)
      stamping = record_timestamps.nil? ? self.record_timestamps : record_timestamps
      table_cols = schema_columns
      [:created_at, :created_on, :updated_at, :updated_on].select { |c| stamping && table_cols.include?(c) && !given.include?(c.to_s) }
    end

    # `Model.upsert_all(rows, …)` → `INSERT … ON CONFLICT (target) DO
    # UPDATE SET …`, in SQLite's and PostgreSQL's shared syntax.
    #
    # The conflict target is `unique_by` when given (columns, or the name
    # of a unique index), else the model's `primary_key` — which is why
    # that had to become a real per-model value rather than an assumed
    # `id`. Lobsters' Keystore is the case in point: conflicting on `id`
    # would insert a fresh autoincrement row every call and then trip
    # the UNIQUE index on `key`.
    #
    # `on_duplicate:` replaces the generated SET clause with a raw
    # fragment (`Arel.sql("value = value + 1")`). `Arel.sql` answers an
    # `Arel::Nodes::SqlLiteral` whose `to_s` is that text, which the
    # interpolation below reads. Otherwise every non-conflict column is
    # assigned from `excluded`, matching Rails, or only those
    # `update_only:` names (a column or a list).
    #
    # Timestamps as Rails 8.1's `record_timestamps` stamps them: an
    # insert fills every created/updated column a row leaves out, and an
    # update moves `updated_at` only when an assigned column changed; a
    # raw `on_duplicate:` is left as written.
    #
    # NOT Rails-complete, deliberately: no RETURNING (asking for it
    # raises rather than quietly handing back nothing). Answers Rails'
    # `ActiveRecord::Result`, empty, its `affected_rows` the count.
    def self.upsert_all(rows, unique_by: nil, on_duplicate: nil, update_only: nil, returning: nil, record_timestamps: nil)
      _upsert_rows(rows, _bulk_scope, unique_by, on_duplicate, update_only, returning, record_timestamps)
    end

    def self._upsert_rows(rows, scope, unique_by, on_duplicate, update_only, returning, record_timestamps)
      return Result.new([], 0) if rows.length == 0
      if returning
        raise NotImplementedError, "#{name}.upsert_all: RETURNING is not supported"
      end

      keyed = _string_keyed_rows(rows, scope)
      cols = keyed[0].keys
      target_names = _conflict_target(unique_by.nil? ? primary_key : unique_by)

      now = _database_now_sql
      stamps = _bulk_stamps(cols, record_timestamps)
      tuples = keyed.map do |row|
        values = cols.map { |c| _written_sql(c, row[c]) }
        "(" + (values + stamps.map { |_c| now }).join(", ") + ")"
      end

      assigns = on_duplicate
      if assigns.nil?
        updatable = cols.reject { |c| target_names.include?(c) }
        unless update_only.nil?
          only = update_only.is_a?(Array) ? update_only.map { |c| c.to_s } : [update_only.to_s]
          updatable = updatable.select { |c| only.include?(c) }
        end
        # Every column IS the conflict target: there is nothing left to
        # assign, and `DO UPDATE SET` with an empty list is a syntax
        # error. Rails degrades to a no-op insert here too.
        unless updatable.length == 0
          quoted = _quoted_names(updatable)
          unchanged = quoted.map { |c| _same_value_sql("#{table_name}.#{c}", "excluded.#{c}") }.join(" AND ")
          touches = [:updated_at, :updated_on].select { |c| stamps.include?(c) }.map do |c|
            "#{c} = (CASE WHEN (#{unchanged}) THEN #{table_name}.#{c} ELSE #{now} END)"
          end
          assigns = (touches + quoted.map { |c| "#{c} = excluded.#{c}" }).join(", ")
        end
      end
      action = assigns.nil? ? "DO NOTHING" : "DO UPDATE SET #{assigns}"

      predicate = _conflict_predicate(target_names.sort.join(", "))
      conflict_where = predicate == "" ? "" : " WHERE #{predicate}"

      q_table = "\"#{table_name.gsub("\"", "\"\"")}\""
      sql = "INSERT INTO #{q_table} (#{_quoted_columns(cols + stamps.map { |c| c.to_s })}) VALUES #{tuples.join(", ")}" \
            " ON CONFLICT (#{_quoted_columns(target_names)})#{conflict_where} #{action}"
      ActiveRecord.adapter.execute_ddl(sql)
      Result.new([], ActiveRecord.adapter.changes)
    end

    # `Model.insert_all(rows, unique_by:, returning:, record_timestamps:)`
    # and its kin (insert_all.rb): one INSERT for every row, with neither
    # validations nor callbacks. `insert_all` and `insert` skip a row
    # that conflicts (`ON CONFLICT DO NOTHING`, on `unique_by:` when
    # given); `insert_all!` and `insert!` raise RecordNotUnique. The
    # lowering inlines the plain `insert_all(rows)` and
    # `insert_all!(rows, returning: [...])` (`lower::scope_chain`); the
    # other forms reach these.
    #
    # Answers Rails' `ActiveRecord::Result` of the RETURNING columns, one
    # row for each row written: the primary key unless `returning:` names
    # others (a list of columns, or a String of SQL), none for `false`.
    # Every row must carry the same keys; timestamps the rows leave out
    # are stamped as `upsert_all` stamps them.
    def self.insert_all(rows, unique_by: nil, returning: nil, record_timestamps: nil)
      _insert_rows(rows, _bulk_scope, true, unique_by, returning, record_timestamps)
    end

    def self.insert_all!(rows, returning: nil, record_timestamps: nil)
      _insert_rows(rows, _bulk_scope, false, nil, returning, record_timestamps)
    end

    def self.insert(attrs, unique_by: nil, returning: nil, record_timestamps: nil)
      _insert_rows([attrs], _bulk_scope, true, unique_by, returning, record_timestamps)
    end

    def self.insert!(attrs, returning: nil, record_timestamps: nil)
      _insert_rows([attrs], _bulk_scope, false, nil, returning, record_timestamps)
    end

    def self._insert_rows(rows, scope, skip_duplicates, unique_by, returning, record_timestamps)
      return Result.new([], 0) if rows.length == 0
      keyed = _string_keyed_rows(rows, scope)
      cols = keyed[0].keys

      now = _database_now_sql
      stamps = _bulk_stamps(cols, record_timestamps)
      tuples = keyed.map do |row|
        values = cols.map { |c| _written_sql(c, row[c]) }
        "(" + (values + stamps.map { |_c| now }).join(", ") + ")"
      end

      conflict = ""
      if skip_duplicates
        if unique_by.nil?
          conflict = " ON CONFLICT DO NOTHING"
        else
          target_names = _conflict_target(unique_by)
          predicate = _conflict_predicate(target_names.sort.join(", "))
          conflict_where = predicate == "" ? "" : " WHERE #{predicate}"
          conflict = " ON CONFLICT (#{_quoted_columns(target_names)})#{conflict_where} DO NOTHING"
        end
      end

      # `returning: false` asks for nothing; SQL (`Arel.sql("id, …")`) is
      # written as given.
      returned = ""
      if returning.nil?
        returned = _quoted_columns(_returned_key_columns)
      elsif returning.is_a?(Array)
        returned = _quoted_columns(returning.map { |c| c.to_s })
      elsif returning != false
        returned = returning.to_s
      end

      q_table = "\"#{table_name.gsub("\"", "\"\"")}\""
      sql = "INSERT INTO #{q_table} (#{_quoted_columns(cols + stamps.map { |c| c.to_s })}) VALUES #{tuples.join(", ")}#{conflict}"
      named = returning.is_a?(Array) ? returning.map { |c| c.to_s } : (returning.nil? ? _returned_key_columns : nil)
      return Result.new(_returned_rows("#{sql} RETURNING #{returned}"), -1, named) unless returned == ""
      ActiveRecord.adapter.execute_ddl(sql)
      Result.new([], ActiveRecord.adapter.changes)
    end

    # The rows an `INSERT … RETURNING` wrote, read off the handle
    # `Db.exec_returning` answers. A write, so neither the request's
    # query cache nor its read snapshot answers it, as they would a
    # `select_rows`. PostgreSQL's booleans are read here as 1 and 0,
    # SQLite's own values, where Rails answers true and false for them.
    def self._returned_rows(sql)
      booleans = Db.adapter_name == "postgresql" ? schema_boolean_columns.map { |c| c.to_s } : []
      stmt = Db.exec_returning(sql)
      rows = []
      begin
        ncols = Db.column_count(stmt)
        names = []
        i = 0
        while i < ncols
          names.push(Db.column_name(stmt, i))
          i += 1
        end
        while Db.step?(stmt)
          row = {}
          i = 0
          while i < ncols
            value = Db.column_value(stmt, i)
            row[names[i]] = booleans.include?(names[i]) ? ActiveSupport.cast_boolean(value) : value
            i += 1
          end
          rows.push(row)
        end
      ensure
        Db.finalize(stmt)
      end
      rows
    end

    # Rails' `composite_primary_key?`: whether the model keys its records
    # on several columns. One that does answers for itself (`lower::composite_key`).
    def self.composite_primary_key?
      false
    end

    def self.record_timestamps=(value)
      TimestampSwitches.store(name, value)
    end

    def self.record_timestamps
      # Not a `superclass` walk: Spinel then mistypes an unrelated `File.read(path)` whose path may be a Rails::AppPath
      ancestors.each do |klass|
        found = TimestampSwitches.lookup(klass.name)
        return found unless found.nil?
      end
      true
    end

    # Not base.rb's answer: a strict target, which never loads this file, keeps no switch to read
    def stamps_timestamps?
      self.class.record_timestamps
    end

    # `record.update_column(name, value)` — write one attribute straight
    # to the row, skipping validations and callbacks. Sets the in-memory
    # value via the `[]=` indexer, then persists via the same adapter
    # path `save` uses. A record with no row raises, as in Rails.
    def update_column(name, value)
      raise ActiveRecordError, "cannot update a new record" if new_record?
      raise ActiveRecordError, "cannot update a destroyed record" if destroyed?
      _raise_readonly_record_error if readonly?
      _enlist_direct_write
      key = name.to_s
      _verify_readonly_attribute(key) if _readonly_attributes?
      _note_lock unless self.class._lock_column == ""
      self[key.to_sym] = _direct_write_value(key, value)
      @__write_only = [key]
      begin
        _adapter_update
      ensure
        @__write_only = nil
      end
      clear_attribute_change(key) unless _dirty_baseline.nil?
      _direct_write_landed?
    end

    # Rails' mark an autosaving association reads (`ingest::nested_attributes`): the owner's save destroys the record.
    # Alone it changes nothing, as in Rails, and `reload` takes it off.
    def mark_for_destruction
      @__marked_for_destruction = true
    end

    def marked_for_destruction?
      @__marked_for_destruction == true
    end

    # Rails' `increment` / `decrement`: the attribute alone, a nil one counted from 0.
    def increment(attribute, by = 1)
      name = self.class._resolve_attribute_alias(attribute.to_s).to_sym
      self[name] = (self[name] || 0) + by
      self
    end

    def decrement(attribute, by = 1)
      increment(attribute, -by)
    end

    # Rails' `increment!`: the row's own value moves by the difference, so another writer's count is kept, with no
    # validation, save callback or timestamp. With `touch:` the row's timestamps move too and `after_touch` runs, while the
    # record keeps the timestamps it holds. Not a `touch: { time: … }`.
    # A readonly record is not refused, as Rails refuses it in the other writes.
    def increment!(attribute, by = 1, touch: nil)
      raise NotImplementedError, "increment!'s touch: with a time is not supported here" if touch.is_a?(Hash)
      raise ActiveRecordError, "cannot update a new record" if new_record?
      raise ActiveRecordError, "cannot update a destroyed record" if destroyed?
      name = self.class._resolve_attribute_alias(attribute.to_s)
      increment(name, by)
      moved = self[name.to_sym] - (attribute_in_database(name) || 0)
      self.class._update_counters(_primary_key_value, { name.to_sym => moved }, self.class._touched_columns(touch))
      clear_attribute_change(name)
      lock = self.class._lock_column
      unless lock == ""
        held = _held_lock
        _hold_lock((held.nil? ? 0 : held) + 1)
        clear_attribute_change(lock)
      end
      after_touch if touch
      self
    end

    # Rails' `toggle` / `toggle!`: the second saves with no validation.
    def toggle(attribute)
      name = self.class._resolve_attribute_alias(attribute.to_s).to_sym
      self[name] = !self[name]
      self
    end

    def toggle!(attribute)
      toggle(attribute)
      update_attribute(attribute, self[attribute])
    end

    def decrement!(attribute, by = 1, touch: nil)
      increment!(attribute, -by, touch: touch)
    end

    # Not the writer's cast: Rails serializes the value here without checking it, so `"1"` is 1 and an unknown label NULL.
    def _direct_write_value(name, value)
      return value unless self.class.schema_enum_columns.include?(name.to_sym)
      stored = self.class._enum_where_value(name, value)
      stored.is_a?(String) ? value : stored
    end

    # `record.update_columns(a: 1, b: 2)` — several attributes at once,
    # the same way: no validations, no callbacks, no timestamps unless
    # Rails 8's `touch:` option is passed (`touch: true`, `touch: :col`,
    # `touch: [:col, time: t]`, or `touch: { time: t }`).
    #
    # Only the named columns are written, and they stop being pending
    # changes, as in Rails; other unsaved changes stay pending. A record
    # with no row raises.
    def update_columns(attributes)
      raise ActiveRecordError, "cannot update a new record" if new_record?
      raise ActiveRecordError, "cannot update a destroyed record" if destroyed?
      _raise_readonly_record_error if readonly?
      attributes.each { |name, _value| _verify_readonly_attribute(name.to_s) } if _readonly_attributes?
      _enlist_direct_write
      names = [""]
      names.pop
      has_touch = false
      touch_opt = nil
      columns = self.class.schema_columns
      _note_lock unless self.class._lock_column == ""
      attributes.each do |name, value|
        key = name.to_s
        canonical = self.class._resolve_attribute_alias(key)
        if key == "touch" && !columns.include?(canonical.to_sym)
          has_touch = true
          touch_opt = value
          next
        end
        column = canonical.to_sym
        self[column] = _direct_write_value(canonical, value)
        names.push(canonical)
      end
      if has_touch && touch_opt
        touch_time = nil
        extra_cols = [""]
        extra_cols.pop
        if touch_opt.is_a?(Hash)
          touch_time = touch_opt.key?(:time) ? touch_opt[:time] : touch_opt["time"]
        elsif touch_opt.is_a?(Array)
          touch_opt.each do |item|
            if item.is_a?(Hash)
              touch_time = item.key?(:time) ? item[:time] : item["time"]
            else
              extra_cols.push(item.to_s)
            end
          end
        elsif touch_opt != true
          extra_cols.push(touch_opt.to_s)
        end
        now = touch_time.nil? ? ActiveSupport.db_now : touch_time
        [:updated_at, :updated_on].each do |ts|
          ts_name = ts.to_s
          if columns.include?(ts) && !names.include?(ts_name)
            self[ts] = now
            names.push(ts_name)
          end
        end
        extra_cols.each do |col|
          canonical = self.class._resolve_attribute_alias(col)
          col_sym = canonical.to_sym
          if columns.include?(col_sym) && !names.include?(canonical)
            self[col_sym] = now
            names.push(canonical)
          end
        end
      end
      @__write_only = names
      begin
        _adapter_update
      ensure
        @__write_only = nil
      end
      names.each { |name| clear_attribute_change(name) } unless _dirty_baseline.nil?
      _direct_write_landed?
    end

    # `record.delete` — the row goes, with no callbacks (Rails'
    # `Persistence#delete`, beside `destroy`, which runs them).
    def delete
      if persisted?
        self.class._lock_column == "" ? _adapter_delete : _delete_row_at_lock
      end
      @persisted = false
      @destroyed = true
      self
    end

    # Rails' `Base#as_json(only:)` attribute serializer, monomorphized:
    # the corpus reaches it only as `super(only: attrs)` inside a
    # model's own `as_json`, which the as_json_super lowering rewrites
    # to this call. String-keyed like Rails.
    #
    # `only:` NARROWS the attribute set — it does not define it. Rails
    # intersects it with the record's real attributes, so a name in the
    # list that isn't a column contributes nothing. lobsters' User
    # pushes `:homepage` (a typed_store attribute living inside the
    # `settings` column) beside `:about` (a real column); Rails emits
    # only `about`, and echoing the list verbatim added a
    # `"homepage": null` to every user in /hottest's JSON.
    #
    # Values come from the `[]` indexer, which hands back the STORED
    # text — right for every column except a temporal one, which Rails
    # renders as ISO8601 with three fractional digits in the app's zone.
    # `schema_time_columns` is the emitted fact that says which those
    # are.
    # A column a partial `select` left out is no attribute of the record,
    # so it is not written either (Rails' `attribute_names`).
    def _as_json_only(only)
      h = {}
      columns = self.class.schema_columns
      time_columns = self.class.schema_time_columns
      decimal_columns = self.class.schema_decimal_columns
      unloaded = @__unloaded_columns
      declared = self.class.schema_attribute_api_names
      only.each do |k|
        next unless columns.include?(k) || declared.include?(k)
        next if !unloaded.nil? && unloaded.include?(k)
        # Not `[]` for an `attribute` name: serialization reads the public reader, an override too.
        value = declared.include?(k) ? _attribute_api_read(k) : self[k]
        # Not left a Time: a `datetime` attribute holds one, which JSON writes as `TimeWithZone#as_json` does.
        h[k.to_s] = if time_columns.include?(k) && (value.nil? || value.is_a?(String))
          ActiveSupport.json_time(value)
        elsif value.is_a?(Time)
          ActiveSupport::JSON.time_json(value)
        elsif decimal_columns.include?(k)
          ActiveSupport::JSON.jsonable(value)
        else
          value
        end
      end
      h
    end

    # Rails-shape `where` fallback: a lazy Relation, so dynamic
    # call-sites chain off it (`klass.where(short_id: id).exists?` in
    # lobsters' ShortId, where `klass` is a class-valued attribute no
    # static lowering can resolve). Overrides base.rb's Array-returning
    # version, which stays for the strict-target runtime transpiles
    # (no Relation class in their tables); this file is walked only
    # into the ruby-family trees. Lowered call-sites don't land here —
    # they drive a Relation or `_adapter_*` directly. Every form Rails
    # takes forwards as written — a Hash, a SQL string, a string with
    # positional or named binds — as `Relation#where` already takes them.
    def self.where(condition = nil, *args)
      ActiveRecord::Relation.new(self).where(condition, *args)
    end

    # Model finders use the relation's NULL / IN predicates too. A SQL
    # string reaches Relation#find_by's raw-SQL path, as Rails'
    # `find_by("score > 6")` does.
    def self.find_by(conditions)
      ActiveRecord::Relation.new(self).find_by(conditions)
    end

    # `Model.find_or_initialize_by` / `find_or_create_by` /
    # `find_or_create_by!`: Rails delegates them to `all`, so the
    # default scope applies to the find and seeds the built record. The
    # lowered call sites (`lower::first_or_create`) inline the statement
    # forms; these answer the rest (a receiverless call inside a class
    # method, an `||` operand).
    # Not `&block` handed on: the find-or-create lowering takes only a block attached at the call, and a block
    # parameter is untyped where `yield` takes the RBS block's type.
    def self.find_or_initialize_by(conditions)
      ActiveRecord::Relation.new(self).find_or_initialize_by(conditions.to_h) { |record| yield record if block_given? }
    end

    # Not `&block` handed on: the find-or-create lowering takes only a block attached at the call, and a block
    # parameter is untyped where `yield` takes the RBS block's type.
    def self.find_or_create_by(conditions)
      ActiveRecord::Relation.new(self).find_or_create_by(conditions.to_h) { |record| yield record if block_given? }
    end

    # Not `&block` handed on: the find-or-create lowering takes only a block attached at the call, and a block
    # parameter is untyped where `yield` takes the RBS block's type.
    def self.find_or_create_by!(conditions)
      ActiveRecord::Relation.new(self).find_or_create_by!(conditions.to_h) { |record| yield record if block_given? }
    end

    def self.create_or_find_by(conditions)
      ActiveRecord::Relation.new(self).create_or_find_by(conditions.to_h) { |record| yield record if block_given? }
    end

    def self.create_or_find_by!(conditions)
      ActiveRecord::Relation.new(self).create_or_find_by!(conditions.to_h) { |record| yield record if block_given? }
    end

    # `Model.find_sole_by(attrs)` — Rails' `where(attrs).sole`; see
    # Relation#find_sole_by. `Model.sole` is the same on the whole table.
    def self.find_sole_by(conditions)
      ActiveRecord::Relation.new(self).find_sole_by(conditions.to_h)
    end

    def self.sole
      ActiveRecord::Relation.new(self).sole
    end

    # Rails-shape `all` fallback, same story as `where` above: a lazy
    # Relation so refiner chains the lowerers left dynamic
    # (`Category.all.order("category asc, tags.tag asc")…` on lobsters'
    # filters page) chain off it instead of crashing on base.rb's
    # eager-Array version. Lowered call-sites don't land here — the
    # arel pass claims a plain `Model.all` and the scope-chain
    # normalizer re-roots recognized chains onto
    # `ActiveRecord::Relation.new(Model)` directly.
    def self.all
      ActiveRecord::Relation.new(self)
    end

    def self.lock(locking = true)
      all.lock(locking)
    end

    # A Relation over the model with no default scope applied, which is
    # what Rails' UniquenessValidator queries (`finder_class.unscoped`).
    # With a block, Rails runs it with the model's default scope removed
    # from every relation built inside, and returns the block's value.
    # Rails runs that block as `relation.scoping { … }`, so the bare
    # relation is also the model's current scope: an outer `scoping` of
    # the model does not reach in.
    def self.unscoped
      if block_given?
        tables = ActiveRecord::Relation.unscoped_tables
        tables << _table_sql
        # The bare relation is the block's current scope, as Rails'
        # `relation.scoping { yield }` makes it, so an outer scope does
        # not reach in. Pushed here rather than through `scoping`, so the
        # block's value comes straight from this `yield`.
        scopes = Db._push_current_scope(ActiveRecord::Relation.new(self, false))
        value = nil
        begin
          value = yield
        ensure
          scopes.pop
          tables.pop
        end
        return value
      end
      ActiveRecord::Relation.new(self, false)
    end

    NO_DEFAULT_SCOPE_WHERE = {}.freeze

    # The conditions of the model's `default_scope { where(…) }`, which
    # `Relation#initialize` adds; a scoped model's emit overrides this.
    # One Hash for every model with none: each has_many read asks
    # (`_read_through_relation?`), and so does `apply_default_scope!`.
    def self._default_scope_where
      NO_DEFAULT_SCOPE_WHERE
    end

    # Whether the model has default scopes that build on a relation
    # (`default_scope { where("…") }`), and what they make of one, each run
    # on what the one before it answered. A scoped model's emit overrides
    # both.
    def self._default_scoped?
      false
    end

    def self._apply_default_scopes(relation)
      relation
    end

    # The default scope as the end of a join's ON clause (`" AND …"`, or
    # nothing), for a scope whose values are read as the query is built:
    # Rails' association join narrows by it too, and not by a current scope
    # (`Song.where(…).scoping { … }`).
    def self._default_scope_join_sql
      ActiveRecord::Relation.new(self).drop_inherited_scope!.join_scope_sql
    end

    # Whether a class-level read has to go through the Relation, the one
    # place that applies a default scope (or not, inside `unscoped { }`)
    # and a current scope (`rel.scoping { … }` of this model), as every
    # Rails class-level query starts from `all`.
    def self._read_through_relation?
      _default_scoped? || !_default_scope_where.empty? || !ActiveRecord::Relation.current_scope_for(self).nil?
    end

    # A scoped model is read only through its Relation: these class
    # forms answer from it rather than from the model's whole-table
    # adapter primitives, which base.rb's defaults use.
    def self.count
      return all.count if _read_through_relation?
      _adapter_count
    end

    def self.last
      return all.last if _read_through_relation?
      _adapter_last
    end

    def self.destroy_all
      return all.destroy_all if _read_through_relation?
      records = _adapter_all
      records.each { |r| r.destroy() }
      records
    end

    # SELECT 1 LIMIT 1. Strict targets keep COUNT in base.rb.
    def self.any?
      ActiveRecord::Relation.new(self).exists?
    end

    def self.none?
      !any?
    end

    # Rails-shape `none` fallback, same story as `where`/`all` above:
    # an empty Relation off the class. lobsters' `Search` reaches it
    # through a class-valued method (`searched_model.none`), which no
    # static lowering can resolve to one model (#132).
    def self.none
      ActiveRecord::Relation.new(self).none
    end

    # Class-side `Model.page(n)` / `Model.paginate(...)`: the same
    # page of a fresh Relation (`Relation#page` / `#paginate`).
    # Ruby-family-only for the reason `where` above is.
    def self.page(num = nil)
      ActiveRecord::Relation.new(self).page(num)
    end

    def self.paginate(num = nil, page: nil, per_page: nil)
      ActiveRecord::Relation.new(self).paginate(num, page: page, per_page: per_page)
    end

    # Class-side `Model.in_batches`, and a bare `in_batches` in a class method: `Relation#in_batches` off a fresh Relation.
    def self.in_batches(of: 1000, order: nil)
      relation = ActiveRecord::Relation.new(self)
      yield relation if block_given?
      relation
    end

    # Rails-shape `first` fallback, same story as `where`/`all` above:
    # spec/dynamic call sites reach the class method directly
    # (`Category.first` in lobsters' specs); lowered call sites don't
    # land here. `last` lives in base.rb over `_adapter_last` — this
    # one is ruby-family-only because Relation#first already carries
    # the ORDER BY <pk> ASC LIMIT 1 shape.
    def self.first
      ActiveRecord::Relation.new(self).first
    end

    # Not left to the lowerings: they re-root only the class-side shapes they recognize, and Rails' `Querying` hands every one of these to `all`.
    def self.delete_by(conditions)
      all.delete_by(conditions)
    end

    def self.destroy_by(conditions)
      all.destroy_by(conditions)
    end

    def self.distinct(value = true)
      all.distinct(value)
    end

    def self.optimizer_hints(*hints)
      all.optimizer_hints(*hints)
    end

    def self.eager_load(*names)
      all.eager_load(*names)
    end

    def self.excluding(*records)
      all.excluding(*records)
    end

    def self.find_each(order: :asc)
      all.find_each(order: order) { |record| yield record }
    end

    def self.find_in_batches(batch_size: 1000, order: :asc)
      all.find_in_batches(batch_size: batch_size, order: order) { |batch| yield batch }
    end

    def self.first_or_initialize
      all.first_or_initialize
    end

    def self.first!
      all.first!
    end

    def self.last!
      all.last!
    end

    def self.take!
      all.take!
    end

    def self.second!
      all.second!
    end

    def self.third!
      all.third!
    end

    def self.fourth!
      all.fourth!
    end

    def self.fifth!
      all.fifth!
    end

    def self.second_to_last!
      all.second_to_last!
    end

    def self.third_to_last!
      all.third_to_last!
    end

    def self.reselect(*specs)
      all.reselect(*specs)
    end

    def self.annotate(*comments)
      all.annotate(*comments)
    end

    def self.from(source, subquery_name = nil)
      all.from(source, subquery_name)
    end

    def self.group(*parts)
      all.group(*parts)
    end

    def self.having(condition, *args)
      all.having(condition, *args)
    end

    def self.ids
      all.ids
    end

    def self.includes(*names)
      all.includes(*names)
    end

    def self.joins(*specs)
      all.joins(*specs)
    end

    def self.left_joins(*specs)
      all.left_joins(*specs)
    end

    def self.left_outer_joins(*specs)
      all.left_outer_joins(*specs)
    end

    def self.limit(n)
      all.limit(n)
    end

    def self.many?
      all.many?
    end

    def self.maximum(expr)
      all.maximum(expr)
    end

    def self.merge(other)
      all.merge(other)
    end

    def self.minimum(expr)
      all.minimum(expr)
    end

    def self.offset(n)
      all.offset(n)
    end

    def self.one?
      all.one?
    end

    def self.or(other)
      all.or(other)
    end

    def self.order(*parts)
      all.order(*parts)
    end

    def self.in_order_of(column, values, filter: true)
      all.in_order_of(column, values, filter: filter)
    end

    def self.pick(*cols)
      all.pick(*cols)
    end

    def self.pluck(*cols)
      all.pluck(*cols)
    end

    def self.preload(*names)
      all.preload(*names)
    end

    def self.references(*names)
      all.references(*names)
    end

    def self.reorder(*parts)
      all.reorder(*parts)
    end

    def self.select(*specs)
      all.select(*specs)
    end

    def self.sum(expr)
      all.sum(expr)
    end

    # `Model.sum(:col)` on an integer column (the lowering picks it).
    def self.sum_integer(expr)
      all.sum_integer(expr)
    end

    def self.average(expr)
      all.average(expr)
    end

    def self.second
      all.second
    end

    def self.third
      all.third
    end

    def self.fourth
      all.fourth
    end

    def self.fifth
      all.fifth
    end

    def self.take_n(n)
      all.take_n(n)
    end

    def self.sum_decimal(expr)
      all.sum_decimal(expr)
    end

    def self.touch_all(name = nil)
      all.touch_all(name)
    end

    def self.unscope(where: nil)
      all.unscope(where: where)
    end

    def self.update_all(updates)
      all.update_all(updates)
    end

    def self.with_recursive(ctes)
      all.with_recursive(ctes)
    end

    def self.without(*records)
      all.without(*records)
    end

    # Like Relation#take, leave the order to the database.
    def self.take
      ActiveRecord::Relation.new(self).take
    end

    # The Relation load path's Hash fallback for a hand-written model
    # (one with its own `instantiate` and no lowerer-emitted
    # `_hydrate_all`): the adapter's rows through `instantiate`, which
    # is what `Relation#to_a` did for every model before the typed
    # path. Ruby-family-only because `select_rows` is — the strict
    # targets' adapter contract stops at `all`/`find`/`count`, and
    # their models always carry the emitted override.
    def self._hydrate_all(sql)
      records = []
      # Through a local, as `Relation#load_records` explains.
      adapter = ActiveRecord.adapter
      adapter.each_row(sql) { |row| records << instantiate(row) }
      records
    end

    # The rows a SQL statement answers, as records. An Array is the statement and the values of its `?` or `:name`.
    def self.find_by_sql(sql)
      text = sql.is_a?(Array) ? ActiveRecord::Relation.new(self, false).substitute_binds(sql[0].to_s, sql.drop(1)) : sql.to_s
      records = []
      adapter = ActiveRecord.adapter
      adapter.each_row(text) { |row| records << instantiate(row) }
      records.each { |record| yield record } if block_given?
      records
    end

    # base.rb's hook as a relation calls it: `_query` is that relation,
    # which an eager load among the specs asks for its rows.
    def self.preload_associations(_records, _specs, _query = nil)
    end

    # base.rb's `_adapter_all` / `_adapter_find_by_id` defaults, for the
    # same hand-written models: the adapter's `all` / `find` queries,
    # each row yielded to `instantiate` rather than taken from the Array
    # `all`/`find` build (on Spinel that row reached every model's
    # `<Model>Row.from_raw` boxed). Lowerer-emitted models override both.
    def self._adapter_all
      records = []
      adapter = ActiveRecord.adapter
      adapter.each_row("SELECT * FROM #{table_name}") { |row| records << instantiate(row) }
      records
    end

    def self._adapter_find_by_id(id)
      found = nil
      adapter = ActiveRecord.adapter
      adapter.each_row("SELECT * FROM #{table_name} WHERE id = #{Db.escape_int(id)} LIMIT 1") { |row| found = instantiate(row) }
      found
    end

    # A plucked value as the record would hold it (`Relation#pluck`). A
    # model with a stored PostgreSQL array column overrides this to decode
    # that column's JSON text (`lower::array_columns`); every other value
    # is what the row held.
    def self.decode_plucked(column, value)
      value
    end

    # The value a bulk write (`update_all`, `insert_all`, `upsert_all`)
    # gives a column, as a record's save would store it. A model with a
    # stored PostgreSQL array column overrides this to encode that
    # column's Array (`ArrayColumn.dump`: JSON on SQLite, the array
    # literal on PostgreSQL), and one with an hstore column that column's
    # Hash; every other value, an Array into a json column included, is
    # written as given.
    def self.encode_written(column, value)
      value
    end

    # One value of a bulk write as SQL: an Array or a Hash through `encode_written`
    # first, SQL (`Arel.sql`) as given, any other through the column's
    # type and the adapter's quoting.
    def self._written_sql(column, value)
      return value.to_s if value.is_a?(Arel::Nodes::SqlLiteral)
      value = encode_written(column, value) if value.is_a?(Array) || value.is_a?(Hash)
      scale = schema_decimal_scales[column.to_sym]
      return ActiveRecord.adapter.escape_value(ActiveSupport.cast_decimal_to_scale(value, scale)) unless scale.nil? || value.nil?
      return _written_text_sql(column.to_sym, value) if value.is_a?(String)
      ActiveRecord.adapter.escape_value(_cast_written(column.to_sym, value))
    end

    # A value that is not text as the column's type casts it: 3.9 is 3 for an integer, 5 true for a boolean, a time its
    # day for a date. A record stays itself (its key is written), and so does what a json column encodes. An integer
    # column, an enum's or one `attribute` declares included, has nil for a Hash.
    def self._cast_written(column, value)
      return value if value.nil? || value.is_a?(Base)
      return nil if value.is_a?(Hash) && schema_column_types[column] == :integer
      if schema_enum_columns.include?(column)
        return value.is_a?(Symbol) ? _enum_where_value(column.to_s, value) : value
      end
      return ActiveSupport.cast_boolean(value) if schema_boolean_columns.include?(column)
      return _in_integer_range(column, value) if value.is_a?(Integer)
      return ActiveSupport.cast_bigint(value) if schema_integer_query_limits.key?(column)
      type = schema_column_types[column]
      return value.strftime("%Y-%m-%d") if type == :date && value.is_a?(Time)
      return value unless value == true || value == false
      return ActiveSupport.cast_float(value) if type == :float
      return value unless type == :string || type == :text
      schema_coded_columns.include?(column) || schema_json_coder_columns.include?(column) ? value : ActiveSupport.cast_string(value)
    end

    # What was sent (`update_all(article_id: params[:to])`) as Rails casts
    # it for an enum, a boolean or an integer column: "2-a-slug" is 2, "a"
    # is 0 and a blank nil. One the column can't hold is left for the
    # database to refuse. A text for an enum that stores text is written as
    # given: it may be the stored one already, which `lower::enum_symbols`
    # writes for a literal label.
    def self._written_text_sql(column, text)
      adapter = ActiveRecord.adapter
      if schema_enum_columns.include?(column)
        # A mapping that stores text writes the text as given: a literal
        # label is already its stored value here (`lower::enum_symbols`
        # writes that for a raw write), and reading it as a label again
        # casts it twice — to nil, so `NULL`, where the stored text is
        # another label's name.
        type = schema_column_types[column]
        return adapter.escape_value(text) if type == :string || type == :text || type == :uuid
        return adapter.escape_value(_enum_where_value(column.to_s, text))
      end
      return adapter.escape_value(ActiveSupport.cast_boolean(text)) if schema_boolean_columns.include?(column)
      return adapter.escape_value(_cast_other_text(column, text)) unless schema_integer_query_limits.key?(column)
      cast = IntegerKeyCast.parse(text)
      return adapter.escape_value(_in_integer_range(column, cast.value)) if cast.valid
      return adapter.escape_value(nil) if ActiveSupport.blank?(text)
      text.to_i == 0 ? adapter.escape_value(0) : adapter.escape_value(_in_integer_range(column, text.to_i))
    end

    # Not left to the database: SQLite keeps a number past eight bytes as a float.
    def self._in_integer_range(column, value)
      limit = schema_integer_query_limits[column]
      limit.nil? ? value : _within_bytes(value, limit)
    end

    # Not by the column's name: a save checks an enum's and a reference's stored number too, which conditions cast their own way.
    def self._within_bytes(value, limit)
      return value unless value.is_a?(Integer)
      return value if value.bit_length < limit * 8
      type = Db.adapter_name == "postgresql" ? "ActiveModel::Type::Integer" : "ActiveRecord::ConnectionAdapters::SQLite3Adapter::SQLite3Integer"
      raise ActiveModel::RangeError, "#{value} is out of range for #{type} with limit #{limit} bytes"
    end

    # A text for a column of neither text, number nor flag: a float reads its number, and a blank is no value.
    def self._cast_other_text(column, text)
      type = schema_column_types[column]
      return ActiveSupport.cast_float(text) if type == :float
      return nil if (type == :date || type == :datetime || type == :time) && ActiveSupport.blank?(text)
      return ActiveSupport.cast_db_time(text) if type == :datetime
      return _cast_date_text(text) if type == :date
      text
    end

    # Not through Date: a Spinel tree carries it only for an app that reads one.
    def self._cast_date_text(text)
      return text if text.match?(/\A\d{4}-\d\d-\d\d\z/) && _civil_date?(text)
      parts = text.match(/\A\s*(\d{4,})[-\/.](\d\d?)[-\/.](\d\d?)(?!\d)/)
      parts = text.match(/\A\s*(\d{4})(\d\d)(\d\d)(?!\d)/) if parts.nil?
      unless parts.nil?
        day = "#{parts[1]}-#{parts[2].to_s.rjust(2, "0")}-#{parts[3].to_s.rjust(2, "0")}"
        return _civil_date?(day) ? day : nil
      end
      ActiveSupport.civil_date_from_text(text)
    end

    def self._civil_date?(text)
      year = text[0, text.length - 6].to_i
      month = text[-5, 2].to_i
      day = text[-2, 2].to_i
      return false if month < 1 || month > 12 || day < 1
      leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
      days = month == 2 ? (leap ? 29 : 28) : ([4, 6, 9, 11].include?(month) ? 30 : 31)
      day <= days
    end

    # Not in base.rb: a block here would put one on every strict target's runtime.
    # A block that answers false ends the chain, as Rails' own `after_*` of these four ask `value != false`.
    # Only a `before_*` halts by `throw :abort`: one from the block or an `after_*` is its caller's to catch.
    def _run_save_callbacks
      return false if _halted_by_abort { before_save }
      result = block_given? ? yield : true
      after_save unless result == false
      result
    end

    def _run_create_callbacks
      return false if _halted_by_abort { before_create }
      result = block_given? ? yield : true
      after_create unless result == false
      result
    end

    def _run_update_callbacks
      return false if _halted_by_abort { before_update }
      result = block_given? ? yield : true
      after_update unless result == false
      result
    end

    def _run_destroy_callbacks
      return false if _halted_by_abort { before_destroy }
      result = block_given? ? yield : true
      after_destroy unless result == false
      result
    end

    def _run_validation_callbacks
      return false if _halted_by_abort { before_validation }
      result = block_given? ? yield : true
      after_validation
      result
    end

    # Rails' `update_attribute`: one writer, then save WITHOUT
    # validations (validation callbacks skipped too) — save callbacks
    # still run. Specs use it to construct records a validation would
    # reject (lobsters' username-change history), so validating here
    # would break exactly the sites that reach for it. Enters save's
    # extracted post-validation half directly.
    def update_attribute(name, value)
      _verify_readonly_attribute(name.to_s) if _readonly_attributes?
      _assign_mass_attribute(name.to_s, value)
      save_after_validation
    end

    # `update_attribute`, raising where a callback halts the save. nil where one raises `ActiveRecord::Rollback`, which
    # the transaction takes.
    def update_attribute!(name, value)
      _assign_mass_attribute(name.to_s, value)
      @_save_halted = false
      saved = false
      refused = false
      begin
        self.class.transaction do
          _autosave_belongs_to
          saved = create_or_update
          refused = !saved
          raise ActiveRecord::Rollback unless saved
        end
      ensure
        _take_late_defaults unless saved
      end
      raise RecordNotSaved.new("Failed to save the record", self) if refused
      saved ? true : nil
    end

    # Rails' `save` runs inside a transaction (`with_transaction_
    # returning_status`): the row write, the callbacks and every write
    # they make (autosaved associations, an `after_save` that inserts
    # an index row) land together, or an exception from any of them
    # rolls them all back and propagates. A `false` from validation
    # rolls back what `before_validation` wrote. Inside an open
    # transaction the save joins it. The body is base.rb's `save`,
    # restated here rather than wrapped because `transaction` is a
    # ruby-family method the strict targets' base does not have.
    def save(validate: true, context: nil)
      status = false
      @_save_halted = false
      begin
        self.class.transaction do
          begin
            ok = validate ? (context.nil? ? valid? : valid?(context)) : true
            # A new belongs_to target is saved for a valid record alone: Rails does it in before_save.
            _autosave_belongs_to if ok
            status = ok ? create_or_update : false
          rescue ActiveRecord::RecordInvalid
            # Rails' save answers false for a RecordInvalid raised inside its transaction (an associated record's save
            # after the owner's), rolled back. Not one an after_commit raises: the transaction has committed by then.
            status = false
          end
          raise ActiveRecord::Rollback unless status
        end
      ensure
        # Rails puts the attributes back as they were, which runs the defaults still waiting, where a callback raises
        # too: after the rollback, which would undo what a default writes.
        _take_late_defaults unless status
      end
      status
    end

    # Rails' persistence hook inside `save`'s transaction so models and
    # concerns overriding `def create_or_update(...)` (e.g. rescuing
    # `ActiveRecord::RecordNotUnique`) intercept inserts and updates.
    def create_or_update
      _perform_create_or_update
    end

    # base.rb's body, frozen as Rails answers `errors.full_messages_for`, empty or not.
    def error_full_messages_for(attribute)
      out = []
      error_details.each { |error| out << error.full_message if error.attribute == attribute }
      out.freeze
    end

    # base.rb's body with before_validation able to halt it, as Rails'
    # can: the validations and after_validation are skipped and the
    # record is invalid with no errors. Rails clears the errors ahead
    # of that hook, so a halt also drops the previous run's.
    def validation_context
      @validation_context
    end

    def valid?(context = nil)
      current_context = @validation_context
      begin
        @validation_context = context || (new_record? ? :create : :update)
        @errors = []
        @error_details = []
        return false if _halted_by_abort { before_validation }
        validate
        ok = @errors.empty?
        after_validation
        ok
      ensure
        @validation_context = current_context
      end
    end

    def invalid?(context = nil)
      !(context.nil? ? valid? : valid?(context))
    end

    def validate!(context = nil)
      raise RecordInvalid, self unless (context.nil? ? valid? : valid?(context))
      true
    end

    def save!(validate: true, context: nil)
      return self if (validate && context.nil? ? save : save(validate: validate, context: context))
      raise RecordNotSaved.new("Failed to save the record", self) if @_save_halted
      raise RecordInvalid, self
    end

    # Validation-skipping entry point (targeted by `save(validate: false)`
    # lowering and `update_attribute`): runs `create_or_update` inside a
    # transaction and rescues `ActiveRecord::RecordInvalid => false`, matching
    # Rails 8.1 `ActiveRecord::Persistence#save(validate: false)`.
    def save_after_validation
      status = false
      @_save_halted = false
      begin
        self.class.transaction do
          begin
            _autosave_belongs_to
            status = create_or_update
          rescue ActiveRecord::RecordInvalid
            status = false
          end
          raise ActiveRecord::Rollback unless status
        end
      ensure
        _take_late_defaults unless status
      end
      status
    end

    # Validation-skipping bang entry point (`save!(validate: false)`): runs
    # `create_or_update` inside a transaction, lets `RecordInvalid` raised by
    # an override propagate (rolling back), and raises `RecordNotSaved` for any
    # falsy persistence result, matching Rails 8.1 `ActiveRecord::Persistence#save!`.
    def save_after_validation!
      @_save_halted = false
      status = false
      begin
        self.class.transaction do
          _autosave_belongs_to
          status = create_or_update
          raise ActiveRecord::Rollback unless status
        end
      ensure
        _take_late_defaults unless status
      end
      raise RecordNotSaved.new("Failed to save the record", self) unless status
      self
    end

    # base.rb's body with each before_* hook able to halt the save, as
    # Rails' before callbacks can; an after_* hook's `throw :abort` is not
    # caught, as in Rails, where it escapes as UncaughtThrowError.
    def _perform_create_or_update
      _raise_readonly_record_error if readonly?
      # Rails asks whether the record is destroyed inside the save's callbacks, and writes nothing then.
      if _halted_by_abort { before_save } || destroyed?
        @_save_halted = true
        return false
      end
      was_new = new_record?
      if was_new
        if _halted_by_abort { before_create }
          @_save_halted = true
          return false
        end
        fill_timestamps(true) if stamps_timestamps?
        _settle_held_columns
        @__id_before_insert = @id
        inserted_key = _adapter_insert
        self.id = inserted_key unless self.class.primary_key.nil?
        @persisted = true
        _enlist_write(0)
        __track_saved_changes(was_new)
        after_create
      else
        if _halted_by_abort { before_update }
          @_save_halted = true
          return false
        end
        # Rails stamps `updated_at` only when the save writes something
        # (`should_record_timestamps?`), and with nothing pending the
        # UPDATE itself is skipped.
        fill_timestamps(false) if stamps_timestamps? && has_changes_to_save?
        _adapter_update
        _enlist_write(1)
        __track_saved_changes(was_new)
        after_update
      end
      after_save
      true
    end

    # The write is enlisted as soon as it's made, ahead of the after_*
    # hooks, as Rails adds the record to the transaction before the
    # save's callbacks: an exception one of them raises rolls the write
    # back, and the record is put back too (`_rollback_enlisted`), a
    # create a new record again. Its commit callbacks still wait for the
    # COMMIT. `save` always runs inside a transaction (its own, at
    # least), so the write is always enlisted here.
    def _enlist_write(kind)
      # The Dirty baseline before this transaction's first write of the
      # record, which a rollback puts back: its changes are pending again,
      # as Rails' `restore_transaction_record_state` leaves them.
      unless @__rollback_saved
        @__rollback_saved = true
        @__rollback_baseline = _dirty_baseline
        @__rollback_unloaded_writes = @__unloaded_writes
      end
      _enlist_or_run(kind)
    end

    # A write that runs no callbacks (`update_column`, `update_columns`,
    # `touch_written`) moves the Dirty baseline too, so a ROLLBACK has to
    # put it back, or the rolled-back value would read as saved and the
    # next partial save would skip it. Inside an Active Record transaction
    # the record is enlisted for that alone (kind 4): the COMMIT runs no
    # callback for it. The guard sees only Active Record transactions. A
    # `raw_connection.transaction` is the driver's own and Active Record
    # does not see it, so a rollback there leaves the baseline where Rails
    # leaves it: Rails' `update_columns` clears the change and never
    # enlists the record.
    def _enlist_direct_write
      return nil if Db._txn_depth == 0
      unless @__rollback_saved
        @__rollback_saved = true
        @__rollback_baseline = _dirty_baseline
        @__rollback_unloaded_writes = @__unloaded_writes
      end
      Db._txn_records << ActiveRecord::EnlistedRecord.new(self, 4)
      nil
    end

    # The transaction that enlisted the record ended: nothing to put back.
    def _forget_rollback_state
      @__rollback_saved = false
      @__rollback_baseline = nil
      @__rollback_unloaded_writes = nil
      nil
    end

    # Save `record`, created through this record's has_many `name`, and
    # answer whether it was. A model with a has_many `through:` a join
    # answers it (generated): that list saves the join's row too.
    def _save_in_list(name, record, bang)
      record.save! if bang
      bang || record.save
    end

    # Give `record`, made through this record's has_many `name`, the key and the type of this one. A model that holds what is
    # started on a list answers it (generated).
    def _own_in_list(name, record)
      nil
    end

    # Hold `record`, started through this record's has_many `name` or `given` to it, for its own save, and answer whether it
    # is held. A model that holds one answers it (generated).
    def _start_in_list(name, record, given)
      false
    end

    # Let go of what was started on this record's has_many `name`, which is read again. A model that holds any answers it
    # (generated).
    def _drop_started(name)
      nil
    end

    # What this record holds of its has_many `name` and has not saved, for the relation that reads the list. A model with one
    # that runs `through:` a join answers it (generated); a list of the target's own rows adds its own.
    def _waiting_in_list(name)
      []
    end

    # Whether this record's has_many `name` runs `through:` a join. A model with one answers it (generated), as it does the
    # next.
    def _joins_list?(name)
      false
    end

    # Delete the rows that join `records`, whose saved ones have `ids`, to this record's list `name`; how many went. `how` is
    # the call: `:delete`, which the list's `dependent:` decides, `:destroy`, `:delete_all` or `:destroy_all`.
    def _leave_list(name, records, ids, how)
      0
    end

    # Rails' `replace` on a list that runs `through:` a join: the records of `current` that `wanted` leaves out go, those it
    # adds come after, and the rows of the others stay as they are. The list as it is then. All the rows of a record go at
    # once, so one that was there more often than it is wanted is added again.
    def _replace_list(name, current, wanted)
      gone = _left_out(current, wanted)
      rest = _without(current, gone)
      added = _left_out(wanted, rest)
      ids = []
      gone.each { |record| ids << record._primary_key_value unless record.new_record? }
      self.class.transaction do
        _leave_list(name, gone, ids, :delete) if gone.length > 0
        added.each { |record| _save_in_list(name, record, true) }
      end
      given = {}
      wanted.each { |record| given[record._primary_key_value] ||= record unless record.new_record? }
      kept = rest.map { |record| record.new_record? ? record : given[record._primary_key_value] }
      kept + added
    end

    # The records of `list` without one for each of `others`. By their keys, as the next: a list may have thousands.
    def _left_out(list, others)
      spare = {}
      started = []
      others.each do |record|
        if record.new_record?
          started << record
        else
          spare[record._primary_key_value] = (spare[record._primary_key_value] || 0) + 1
        end
      end
      left = []
      list.each do |record|
        if record.new_record?
          left << record unless started.include?(record)
        elsif (spare[record._primary_key_value] || 0) > 0
          spare[record._primary_key_value] -= 1
        else
          left << record
        end
      end
      left
    end

    # The records of `list` without any of `others`.
    def _without(list, others)
      off = {}
      started = []
      others.each do |record|
        if record.new_record?
          started << record
        else
          off[record._primary_key_value] = true
        end
      end
      list.reject { |record| record.new_record? ? started.include?(record) : off.key?(record._primary_key_value) }
    end

    # `destroy` in a transaction too, for the same reason: a dependent
    # cascade or an `after_destroy` write that raises undoes the delete.
    # base.rb's body, restated as `save` is.
    def destroy
      _raise_readonly_record_error if readonly?
      return self unless persisted?
      halted = false
      self.class.transaction do
        halted = _halted_by_abort { before_destroy }
        raise ActiveRecord::Rollback if halted
        _adapter_delete
        @persisted = false
        @destroyed = true
        # Enlisted before after_destroy, as Rails adds the record to the
        # transaction before its callbacks: a raise (or a killed thread)
        # in the callback rolls back, and the rollback restores this
        # record's persisted state with the row. In a transaction opened
        # beneath ActiveRecord (depth 0) nothing is enlisted and the commit
        # callbacks run at once, so there they still wait for after_destroy.
        owned = Db._txn_depth > 0
        _destroy_committed if owned
        after_destroy
        _destroy_committed unless owned
      end
      halted ? false : self
    end

    def destroy!
      return self if destroy
      raise RecordNotDestroyed.new("Failed to destroy #{self.class.name} with id=#{id}", self)
    end

    def _halted_by_abort
      done = false
      catch(:abort) do
        yield
        done = true
      end
      _around_exits unless done
      !done
    end

    # A model with an `around_save` and the like (`ingest::around_callbacks`): what follows the `yield` of each one the
    # save had entered, which Rails runs when a later callback stops it too.
    def _around_exits
      nil
    end

    # Records a `dependent: :restrict_with_error` message on `:base`.
    # Lives on the Ruby/JRuby/Spinel connection reopen (not shared `base.rb`)
    # because strict targets report `dependent: :restrict_with_error` instead
    # of emitting Ruby `throw(:abort)` / `ErrorDetail`. The CRuby overlay
    # overrides this to resolve current-locale I18n and `human_attribute_name`.
    def _restrict_dependent_destroy_error(_assoc_name, kind, human_record)
      has_one = kind == "has_one"
      prefix = has_one ? "Cannot delete record because a dependent " : "Cannot delete record because dependent "
      suffix = has_one ? " exists" : " exist"
      msg = prefix + human_record + suffix
      @errors << msg
      @error_details << ErrorDetail.new("base", has_one ? "restrict_dependent_destroy.has_one" : "restrict_dependent_destroy.has_many", msg, msg, true, false)
      nil
    end

    # Rails' `touch` runs in a transaction too, and is an update as far
    # as the commit callbacks are concerned: `after_update_commit` and
    # `after_commit` fire for it (campfire's `Message::Searchable`
    # guards its index rewrite because boosts touch the message). The
    # bodies are base.rb's, restated for the transaction.
    def touch
      # Not a child's touch: Rails passes over a parent that is not there.
      _raise_unless_touchable unless @__touch_unnoted
      _raise_readonly_record_error if readonly?
      pending = changes_to_save["updated_at"]
      before = pending.nil? ? attributes["updated_at"] : pending[0]
      self.class.transaction do
        fill_timestamps(false)
        _adapter_touch
        _note_touched
        _note_touch_saved(before) unless @__touch_unnoted
        # Enlisted ahead of after_touch, as destroy is ahead of after_destroy.
        owned = Db._txn_depth > 0
        _save_committed(false) if owned
        after_touch
        _save_committed(false) unless owned
      end
      true
    end

    def _raise_unless_touchable
      return nil if persisted?
      raise ActiveRecordError, "Cannot touch on a new or destroyed record object. Consider using persisted?, new_record?, or destroyed? before touching."
    end

    # `touch(*names, time:)`: each column and `updated_at`, at one time; nil is now.
    def touch_at(names, time)
      _raise_unless_touchable
      _raise_readonly_record_error if readonly?
      stamp = time.nil? ? ActiveSupport.db_now : ActiveSupport.cast_db_time(time).to_s
      columns = names.flatten.map { |name| self.class._resolve_attribute_alias(name.to_s) }
      columns.each do |name|
        known = self.class.schema_columns.any? { |column| column.to_s == name }
        raise ActiveModel::MissingAttributeError, "can't write unknown attribute `#{name}`" unless known
        self[name] = stamp
      end
      # Nothing to write, a lock's version included.
      return true if columns.empty? && self.class.schema_columns.none? { |column| column == :updated_at || column == :updated_on }
      @__touch_time = stamp
      touch_written(columns)
    ensure
      @__touch_time = nil
    end

    # Not every pending column: `names` and `updated_at` alone, as Rails' touch writes. Another change stays pending.
    def touch_written(names)
      _raise_readonly_record_error if readonly?
      self.class.transaction do
        _enlist_direct_write
        fill_timestamps(false)
        at = @__touch_time
        # Not left for `touch_at` to clear: an after_touch callback that touches again is at a time of its own.
        @__touch_time = nil
        self[:updated_at] = at if !at.nil? && self.class.schema_columns.include?(:updated_at)
        lock = self.class._lock_column
        written = names.map { |name| self.class._resolve_attribute_alias(name) }
        written.push("updated_at") if self.class.schema_columns.include?(:updated_at) && !written.include?("updated_at")
        written.push(lock) unless lock == ""
        previous = _dirty_baseline
        @__write_only = written
        begin
          # Not `_adapter_update` of a locked model, which takes named columns for an `update_columns` and leaves the version.
          lock == "" ? _adapter_update : _move_lock("touch") { _adapter_update_row }
        ensure
          @__write_only = nil
        end
        changed = changes_to_save.select { |name, _pair| written.include?(name) }
        if _dirty_baseline.nil?
          _note_touched
        else
          # Not cleared out of the list a rollback puts back, which an `update_columns` does: Rails owes a touch again.
          owed = @__unloaded_writes
          @__unloaded_writes = owed.dup unless owed.nil?
          written.each { |name| clear_attribute_change(name) }
          @__forced_changes = nil
          # Not `previously_new_record?`, which a touch leaves as it was.
          unless @__touch_unnoted
            @saved_changes = changed
            @__before_last_save = previous
          end
        end
        after_touch
        _save_committed(false)
      end
      true
    end

    # The touch is the last save now: `saved_changes` is its timestamp alone, not what the save before it wrote.
    def _note_touch_saved(before)
      return nil unless self.class.schema_columns.include?(:updated_at)

      current = attributes
      changes = {}
      now = current["updated_at"]
      # Written again with the same value, as under a frozen clock: no change.
      changes["updated_at"] = [before, now] if before != now
      @saved_changes = changes
      @__before_last_save = _dirty_baseline
      nil
    end

    # The touch a `belongs_to …, touch:` makes: Rails still answers the last save's changes after it. By way of `touch`
    # itself, which a model may override.
    def _touch_unnoted
      @__touch_unnoted = true
      touch
    ensure
      @__touch_unnoted = false
    end

    def touch_written_for_child(names)
      @__touch_unnoted = true
      touch_written(names)
    ensure
      @__touch_unnoted = false
    end

    # The timestamp a touch wrote is saved, not pending: Rails clears
    # the touched attribute's change, so `changed?` stays false after a
    # rich text touches its record. Other pending changes stay pending,
    # but every `<col>_will_change!` mark ends: Rails' touch runs
    # `changes_applied` and writes back only the values that differ. A
    # model without `updated_at` writes nothing and keeps its marks, as
    # Rails' touch returns early with no timestamp to write.
    # Kept beside the snapshot rather than written into it: the snapshot
    # IS the Hash `attributes` built, and a write into it widens every
    # model's `attributes` literal to one value type (Spinel then types
    # `Article#attributes` as a poly hash its String-valued slot refuses).
    def _note_touched
      current = attributes
      @__touched_updated_at = current["updated_at"]
      cols = self.class.schema_columns
      @__forced_changes = nil if cols.include?(:updated_at)
      nil
    end

    # The record a `belongs_to …, touch: true` touches when it was handed
    # over as an object rather than found from the key: Action Text's
    # `has_rich_text` sets it on the rich text it reads or builds, as
    # Rails' `inverse_of: :record` does (emit::ruby::library::
    # apply_rich_text_record_touch). `_touch_owner` runs from the
    # holder's `after_save` / `after_destroy`.
    def _adopt_touch_owner(owner)
      @__touch_owner = owner
      nil
    end

    def _touch_owner
      owner = @__touch_owner
      owner.touch_later if !owner.nil? && owner.persisted?
      nil
    end

    # Rails' `touch_later`, which `belongs_to …, touch: true` calls.
    # Inside a transaction the touch waits for the outermost COMMIT and
    # is written once per record: a message's rich text and the message
    # itself both touch the room, and Rails stamps the room once.
    # Waiting also keeps the UPDATE out of the middle of the save, which
    # holds SQLite's one write lock. Outside a transaction it is `touch`.
    def touch_later
      return _touch_unnoted if Db._txn_depth == 0
      records = Db._txn_records
      already = records.any? { |entry| entry.kind == 3 && entry.record.equal?(self) }
      records << ActiveRecord::EnlistedRecord.new(self, 3) unless already
      true
    end

    # Just before the outermost COMMIT: each record a `touch_later`
    # enlisted is touched, once. A touch fires `after_touch`, which can
    # defer its own parent's touch (Boost -> Message -> Room), so the
    # walk goes on until no deferred touch is left. The touch joins the
    # still-open transaction and enlists as an update, so its commit
    # callbacks run after the COMMIT with everyone else's.
    def self._flush_deferred_touches
      _flush_deferred_touches_from(0)
    end

    # The deferred touches enlisted at and after `from`: the outermost
    # COMMIT's (0), or a savepoint's that runs its own commit callbacks.
    def self._flush_deferred_touches_from(from)
      touched = []
      i = from
      while i < Db._txn_records.length
        entry = Db._txn_records[i]
        i += 1
        next unless entry.kind == 3
        record = entry.record
        next if touched.any? { |other| other.equal?(record) }
        touched << record
        record._touch_unnoted
      end
      _run_before_commits_from(from)
      nil
    end

    # Rails' `before_commit`, still inside the transaction: once for each record it wrote that has one, told what
    # happened to it as the commit callbacks are. What one of them writes joins the transaction and is not gone through
    # again. A `throw :abort` ends that record's, and an exception the whole transaction.
    def self._run_before_commits_from(from)
      waiting = []
      i = from
      while i < Db._txn_records.length
        entry = Db._txn_records[i]
        i += 1
        next if entry.kind > 2 || !entry.record._before_commits?
        waiting << entry.record unless waiting.any? { |other| other.equal?(entry.record) }
      end
      waiting.each do |record|
        kind = -1
        Db._txn_records.each do |other|
          next if other.kind > 2 || !other.record.equal?(record)
          kind = other.kind if kind == -1 || other.kind == 2 || (other.kind == 0 && kind == 1)
        end
        record._halted_by_abort { record._before_commit(kind) }
      end
      nil
    end

    # A model with a `before_commit` answers both itself (`ingest::before_commit`).
    def _before_commits?
      false
    end

    def _before_commit(_kind)
      nil
    end

    # The commit callbacks wait for the COMMIT: outside a transaction
    # they run now; inside one they are enlisted and run after the
    # outermost COMMIT (`_commit_enlisted`), or are dropped by a
    # ROLLBACK (`_rollback_enlisted`). Rails defers them the same way,
    # so an `after_create_commit` that enqueues a job never queues one
    # for a row a rollback removed.
    def _save_committed(was_new)
      _enlist_or_run(was_new ? 0 : 1)
    end

    def _destroy_committed
      _enlist_or_run(2)
    end

    # Outside a transaction the commit callbacks run now. Inside one the
    # write is enlisted until the outermost COMMIT. Save and destroy
    # share this `Db` walk; only the callback kind differs.
    def _enlist_or_run(kind)
      if Db._txn_depth == 0
        # Beneath a transaction the app opened on the raw connection, whose COMMIT is not seen here.
        _halted_by_abort { _before_commit(kind) } if _before_commits?
        _run_commit_callbacks(kind)
      else
        Db._txn_records << ActiveRecord::EnlistedRecord.new(self, kind)
      end
      nil
    end

    def _run_commit_callbacks(kind)
      # Committed: a later rollback has nothing of this one to put back.
      _forget_rollback_state
      if kind == 2
        after_destroy_commit
      else
        if kind == 0
          after_create_commit
        else
          after_update_commit
        end
        after_save_commit
      end
      after_commit
      nil
    end

    # The outermost COMMIT landed: each enlisted record's callbacks run
    # once, as Rails' `committed!` runs once for a record the
    # transaction wrote more than once. A create stays a create through
    # later updates; a destroyed record reports the destroy.
    def self._commit_enlisted
      _commit_enlisted_from(0)
    end

    # The writes enlisted at and after `from`, dropped from the list.
    # nil when that range is empty. Commit and rollback both start here.
    def self._take_enlisted(from)
      records = Db._txn_records
      return nil if records.length <= from
      held = records[from, records.length - from]
      records.pop while records.length > from
      held
    end

    # Run commit callbacks for the writes enlisted at and after `from`.
    # Writes enlisted earlier stay for the parent transaction. Called
    # for the outermost COMMIT (`from` 0) and for a savepoint whose
    # parent is not joinable.
    def self._commit_enlisted_from(from)
      held = _take_enlisted(from)
      return nil if held.nil?
      seen = []
      held.each do |entry|
        # A deferred touch is not a write; its touch enlisted one.
        next if entry.kind == 3
        record = entry.record
        next if seen.any? { |other| other.equal?(record) }
        seen << record
        # -1 until a save or destroy is found: a record enlisted only for
        # a callback-free write (kind 4) runs no commit callback, but its
        # rollback state is done with all the same.
        kind = -1
        held.each do |other|
          next unless other.record.equal?(record)
          next if other.kind == 3 || other.kind == 4
          kind = other.kind if kind == -1 || other.kind == 2 || (other.kind == 0 && kind == 1)
        end
        if kind == -1
          record._forget_rollback_state
        else
          record._run_commit_callbacks(kind)
        end
      end
      nil
    end

    # A ROLLBACK (to the savepoint whose mark is `from`, or of the
    # whole transaction for 0) undid the writes enlisted since: their
    # commit callbacks are dropped, and each record is put back the way
    # the database now has it -- a create is a new record again, a
    # destroy persisted again -- as Rails' `rolledback!` restores them.
    def self._rollback_enlisted(from)
      undone = _take_enlisted(from)
      return nil if undone.nil?
      # Rails' `rollback_records`: each record's after_rollback (once) and then its restore; once a callback raises,
      # the rest are restored without theirs, and the error propagates.
      # In the order of each record's first callback-bearing entry, as before: an `update_column` (kind 4) runs no
      # callback, so it doesn't move its record ahead; records it alone enlisted come after, to be restored.
      records = []
      undone.each { |entry| records << entry.record if entry.kind != 4 && !records.any? { |r| r.equal?(entry.record) } }
      undone.each { |entry| records << entry.record unless records.any? { |r| r.equal?(entry.record) } }
      failure = nil
      started = 0
      begin
        records.each do |record|
          started += 1
          failure = record._rolled_back(_kinds_of(undone, record), failure.nil?) || failure
        end
      ensure
        # Not left half restored when a callback leaves by `throw`: Rails' `rollback_records` restores the rest too.
        records.drop(started).each { |record| record._restore_kinds(_kinds_of(undone, record)) }
      end
      raise failure unless failure.nil?
      nil
    end

    def self._kinds_of(undone, record)
      kinds = []
      undone.each { |entry| kinds << entry.kind if entry.record.equal?(record) }
      kinds
    end

    # Rails' `rolledback!` for one record of a rollback: its after_rollback once (not when only `update_column`'s
    # entries, kind 4, enlisted it, which run no callback), before any of its entries puts its state back, and then
    # every entry restored even when the callback raises. Answers the callback's error, for the rollback to raise once
    # every record is restored. The rollback's own work (dropping its after_commit work, the hooks) runs before this, so
    # a raising callback leaves nothing of the rolled-back transaction for a later COMMIT.
    def _rolled_back(kinds, run_callback)
      failure = nil
      begin
        if run_callback && kinds.any? { |kind| kind != 4 }
          begin
            after_rollback
          rescue Exception => e
            failure = e
          end
        end
      ensure
        _restore_kinds(kinds)
      end
      failure
    end

    def _restore_kinds(kinds)
      kinds.each { |kind| _restore_after_rollback(kind) }
      nil
    end

    # A rolled-back create gets back the id it had before the insert, as
    # Rails puts back the pre-save nil, so it reads as unsaved again (its
    # held associations among them).
    def _restore_after_rollback(kind)
      if kind == 0
        @persisted = false
        @id = @__id_before_insert
      elsif kind == 2
        @persisted = true
        @destroyed = false
      end
      # A rolled-back save is no last save: `<col>_previously_was` answers
      # nil for a column it did not change, as Rails does. A callback-free
      # write (kind 4) is no save, and leaves the answer.
      _forget_before_last_save unless kind == 3 || kind == 4
      if @__rollback_saved
        @__last_saved_attributes = @__rollback_baseline
        _clear_lazy_dirty
        # A partial row's assigned left-out columns are pending again too.
        @__unloaded_writes = @__rollback_unloaded_writes
        @__forced_changes = nil
        _forget_rollback_state
      end
      nil
    end

    # Saved-change tracking (ActiveModel::Dirty subset) — the real
    # implementation behind base.rb's compile-surface stubs; see the
    # note there for why the diff is ruby-family-only. The snapshot
    # from the previous save (nil for a fresh instance, so a create
    # reports every attribute as [nil, value] — Rails' shape) diffs
    # against the post-write attributes; `save` calls this between the
    # row write and the after_* hooks, so callbacks observe the
    # finished save, matching Rails. A record hydrated from the DB has
    # no baseline yet, so its FIRST update over-reports;
    # baseline-at-hydration is future work.
    def __track_saved_changes(was_new)
      previous = _dirty_baseline
      current = attributes
      forced = @__forced_changes
      changes = {}
      current.each do |key, value|
        prev = previous.nil? ? nil : previous[key]
        changes[key] = [prev, value] if prev != value || (!forced.nil? && forced.include?(key))
      end
      @__before_last_save = previous
      @__last_saved_attributes = _attributes_snapshot
      _reread_held_columns
      _clear_lazy_dirty
      @__touched_updated_at = nil
      @__unloaded_writes = nil
      @__forced_changes = nil
      @saved_changes = changes
      @id_previously_changed = was_new
      nil
    end

    # Rails' `changes` and `saved_changes` hold what the readers answer; the diff itself compares the stored text.
    def saved_changes
      pairs = @saved_changes
      return {} if pairs.nil?
      return @__saved_changes_cast if pairs.equal?(@__saved_changes_of) && !@__saved_changes_cast.nil?
      cast = _cast_dirty_pairs(pairs)
      # Kept: `saved_change_to_x?` asks once for each callback of the save. Not on a record the app froze since.
      unless frozen?
        @__saved_changes_of = pairs
        @__saved_changes_cast = cast
      end
      cast
    end

    def changes
      _cast_dirty_pairs(changes_to_save)
    end

    def _cast_dirty_pairs(pairs)
      out = {}
      pairs.each do |name, pair|
        out[name] = pair[0].is_a?(String) || pair[1].is_a?(String) ? [_cast_dirty_temporal(name, pair[0]), _cast_dirty_temporal(name, pair[1])] : pair
      end
      out
    end

    # A temporal column's stored text as its reader answers it. Dates too on CRuby (active_record_bang.rb): Spinel ships
    # `parse_db_date` only with an app that has such a column.
    def _cast_dirty_temporal(name, value)
      return value unless value.is_a?(String) && self.class.schema_time_columns.include?(name.to_sym)
      ActiveSupport.present_db(ActiveSupport.parse_db_time(value))
    end

    # The Dirty baseline for a record that came from the DB. Without
    # it `__track_saved_changes` diffs the first update against a nil
    # snapshot and reports every column as `[nil, value]` — so
    # `<col>_previously_was` answered nil for all of them, which is how
    # campfire's `involvement_previously_was.inquiry.invisible?` found
    # this. The note above ("baseline-at-hydration is future work") is
    # what this closes.
    # The real value half: slot 0 of the `[prev, value]` pair. Bound to
    # a local before the nil test and the index, the same precaution
    # `saved_change_to_attribute?` documents. Ruby-family only — see
    # base.rb's stub for why the indexing cannot live there.
    #
    # A column the last save did not change has no pair, and Rails
    # answers the value it held before that save. The Getting Started
    # store reads `inventory_count_previously_was.zero?` in an
    # after_update_commit, on every update of a product. A record with
    # no save yet (new, or hydrated) answers nil, as Rails does.
    #
    # The value comes from the baseline the last save replaced
    # (`__track_saved_changes` keeps it), not from the present baseline.
    # The save put a new snapshot in its place, and a direct write after
    # it (`update_column`) moves a copy of that snapshot
    # (`clear_attribute_change`), so the old one stays as it was and
    # Dirty compares none of its values. Only a rollback of the save
    # makes it the baseline again, and that drops it here
    # (`_restore_after_rollback`), as Rails answers nil then.
    #
    # An Array or a String goes out as a copy, from the pair too: until the
    # transaction of the save ends, the replaced baseline is also the one
    # a rollback puts back, and a caller that appended to the answer
    # would change what Dirty compares after that rollback.
    def attribute_previously_was(name)
      pair = saved_changes[name]
      before = _before_last_save
      value = pair.nil? ? (before.nil? ? nil : before[name]) : pair[0]
      value.is_a?(Array) || value.is_a?(String) ? _cast_dirty_temporal(name, value.dup) : value
    end

    # The baseline the last save replaced; nil with no save yet, and
    # after a rollback of the save. A method, so that its signature gives
    # the read a type.
    def _before_last_save
      @__before_last_save
    end

    def _forget_before_last_save
      @__before_last_save = nil
      # Rails answers no changes for a save or a touch that was rolled back.
      @saved_changes = nil
      nil
    end

    # The Dirty baseline: `attributes` with each Array value copied.
    # `attributes` hands back the record's own Array for an array
    # column, so a baseline holding it would follow `labels << "z"` and
    # the append would never read as pending; partial writes would
    # then leave it out of the UPDATE. A JSON column decodes a fresh
    # value on every read, so it needs no copy.
    def _attributes_snapshot
      snap = {}
      attributes.each do |key, value|
        snap[key] = value.is_a?(Array) ? value.dup : value
      end
      snap
    end

    NO_TYPED_STORE_STORED = {}.freeze

    # A model with a typed_store column defines its own: the text each such column held as loaded.
    def _typed_store_stored
      NO_TYPED_STORE_STORED
    end

    # A model with a JSON column defines its own; an update reaches it through `attributes`, which Dirty reads.
    def _settle_held_columns
      nil
    end

    # A model with an `attribute` default run at its first read defines its own: each not run yet, run now.
    def _take_late_defaults
      nil
    end

    # A model with an hstore column defines its own: once saved, a value set in place reads as the row has it.
    def _reread_held_columns
      nil
    end

    def _dirty_baseline
      @__last_saved_attributes
    end

    def _clear_lazy_dirty
      nil
    end

    def _note_hydrated
      # (the text a typed_store column was loaded with, which the snapshot's settled value is not)
      # Read before the snapshot: `attributes` settles a typed_store column.
      stored = _typed_store_stored
      snap = _attributes_snapshot
      # A model with no typed_store column hands back one frozen empty Hash: nothing to merge, no third Hash per row.
      @__last_saved_attributes = stored.empty? ? snap : snap.merge(stored)
      _clear_lazy_dirty
      @__touched_updated_at = nil
      @__unloaded_writes = nil
      nil
    end

    # Rails' `reload` (activerecord attribute_methods/dirty.rb) drops both mutation trackers: the row just read is
    # the baseline, nothing is pending, the last save's changes and every `<col>_will_change!` mark are gone, and
    # every column is loaded again.
    # Rails' `dup` (Core#initialize_dup): a new record without the original's primary key, timestamps or
    # associations, every attribute it carries pending; not Object#dup's copy, whose save rewrote the original's row.
    # Not one reset: `after_initialize` runs with the key cleared but the source's persistence and timestamps, as Rails'.
    def initialize_dup(other)
      super
      _detach_for_dup
      _clear_key_for_dup
      after_initialize
      @persisted = false
      @destroyed = false
      # Not the last save's changes: Rails' copy keeps them (`saved_changes`, `attribute_previously_was`).
      @__last_saved_attributes = nil
      _clear_lazy_dirty
      @__touched_updated_at = nil
      # Not the original's rollback snapshot: a rollback of the copy's first save would put the original's state back.
      @__rollback_saved = false
      @__rollback_baseline = nil
      @__rollback_unloaded_writes = nil
      _hold_lock(0) unless self.class._lock_column == ""
      _clear_for_dup
      nil
    end

    # Not the other's own Arrays: Rails' `becomes` copies the errors, and clearing one record's leaves the other's.
    def _take_errors(other)
      @errors = other.errors.to_a.dup
      @error_details = other.error_details.dup
      nil
    end

    def _note_reloaded
      @__marked_for_destruction = false
      _note_hydrated
      @saved_changes = nil
      @id_previously_changed = false
      @__forced_changes = nil
      @__unloaded_columns = nil
      nil
    end

    # The row's unselected schema columns — see base.rb's empty stub.
    # Rails answers `has_attribute?(col)` false for a column a partial
    # `select` left out, and lobsters' Token guard
    # (`if new_record? || has_attribute?(:token)`) is exactly that test:
    # a `User.select(*attrs)` without `token` must not mint one. Nothing
    # is recorded when the row carries every column, so the common path
    # allocates nothing.
    # The primary key is never noted: Rails keeps it among a partial row's
    # attributes (`has_attribute?(:id)` true, `id` in `as_json`), reading nil.
    def _note_unloaded(row)
      missing = []
      primary_key = self.class.primary_key
      self.class.schema_columns.each { |c| missing << c unless row.key?(c.to_s) || c.to_s == primary_key }
      @__unloaded_columns = missing unless missing.empty?
      nil
    end

    # What `saved_change_to_id?(from: nil)` asks (`lower::dirty_predicate_kwargs`): nil after the save that gave the id.
    def id_previously_was
      id_previously_changed? ? nil : id
    end

    def saved_change_to_id
      saved_changes["id"]
    end

    def has_attribute?(name)
      return true if self.class.schema_attribute_api_names.include?(name)
      return false unless self.class.schema_columns.include?(name)
      unloaded = @__unloaded_columns
      unloaded.nil? || !unloaded.include?(name)
    end

    # Rails' generated reader raises for a column the row's `select` left
    # out (attribute_methods/read.rb, `missing_attribute`); each generated
    # reader calls this first when the row noted any (`lower::missing_attribute`).
    def _missing_attribute(name)
      unloaded = @__unloaded_columns
      return nil if unloaded.nil? || !unloaded.include?(name)
      raise ActiveModel::MissingAttributeError, "missing attribute '#{name}' for #{self.class.name}"
    end

    # Assigning a column the row's `select` left out loads it: Rails'
    # writer replaces the uninitialized attribute with the assigned one
    # (attribute_set.rb, `write_from_user`), so the column then reads,
    # answers `has_attribute?` true and serializes. Each generated column
    # writer calls this first when the row noted any
    # (`lower::missing_attribute`).
    # The assignment is also a write the next save owes the row, so the
    # column is named in `@__unloaded_writes` until a save records it.
    # Rails marks the attribute changed as it writes it
    # (`@mutations_from_database`), so `changed` reports the assignment even
    # when it is nil — and nil IS the unloaded column's baseline, so the
    # diff in `changes_to_save` alone reads the assignment as no change and
    # `_columns_to_write` dropped it: the row kept the value the partial
    # `select` never showed the record.
    def _note_loaded(name)
      unloaded = @__unloaded_columns
      return nil if unloaded.nil?
      return nil unless unloaded.include?(name)
      unloaded.delete(name)
      @__unloaded_columns = nil if unloaded.empty?
      wrote = @__unloaded_writes
      key = name.to_s
      if wrote.nil?
        @__unloaded_writes = [key]
      else
        wrote.push(key) unless wrote.include?(key)
      end
      nil
    end

    # The pending diff: current attributes against the baseline the
    # last save (or hydration) left, in the same `[prev, value]` shape
    # as `saved_changes`. `save` runs validations and before_* hooks
    # BEFORE `__track_saved_changes` moves the baseline, so they see
    # what is about to be written, and after_* hooks see nothing
    # pending — Rails' order (`changes_applied` precedes the after
    # callbacks).
    #
    # A new record has no baseline, so every non-nil attribute reads as
    # pending. Rails compares against the column default instead, so a
    # column still holding its default (a `karma` of 0) over-reports
    # here; nil-default columns, which is what validations guard on,
    # agree.
    def changes_to_save
      previous = _dirty_baseline
      touched = @__touched_updated_at
      forced = @__forced_changes
      changes = {}
      attributes.each do |key, value|
        prev = previous.nil? ? nil : previous[key]
        prev = touched if key == "updated_at" && !touched.nil?
        changes[key] = [prev, value] if prev != value || (!forced.nil? && forced.include?(key))
      end
      changes
    end

    # Rails' `changes_applied` moves what is pending, so a column a touch
    # already wrote (`updated_at`) is not among the last save's changes, as
    # it is not pending; base.rb's diff against the baseline would list it.
    def changes_applied
      pending = changes_to_save
      __track_saved_changes(false)
      @saved_changes = pending
      nil
    end

    # Rails' `<col>_will_change!` (ActiveModel::Dirty#attribute_will_change!):
    # the column is pending even though its value equals the baseline, so
    # `changes_to_save` answers `[value, value]` for it and the next save
    # writes it. The mark lasts until a save, a touch, `clear_<col>_change`,
    # `restore_<col>!` or a rollback drops it, as Rails' forced change lasts
    # until its mutation tracker is replaced or forgets the attribute.
    def attribute_will_change!(name)
      key = name.to_s
      forced = @__forced_changes
      if forced.nil?
        @__forced_changes = [key]
      else
        forced.push(key) unless forced.include?(key)
      end
      nil
    end

    def _forget_forced_change(key)
      forced = @__forced_changes
      forced.delete(key) unless forced.nil?
      nil
    end

    # Rails' `merge_target_lists`: the rows an association query answered,
    # with a record the association already held (one created or built
    # through it) standing in for its row, and the held records the query
    # did not answer and that are not persisted (unsaved or destroyed
    # ones, as Rails' `memory.reject(&:persisted?)`) after them. An owner
    # not saved yet, whose `primary_key:` column finds rows, has given no
    # row its key: every record it holds and the query did not answer is
    # one it was given since. The held object is kept —
    # it is what the target answers — and takes the row's value of every
    # attribute it has not changed, keeping the changes it has.
    def _merge_target(rows, held)
      return rows if held.nil? || held.empty?
      merged = []
      rows.each do |row|
        found = nil
        held.each { |h| found = h if !h.new_record? && h.id == row.id }
        if found.nil?
          merged << row
        else
          found._take_unchanged_attributes(row)
          merged << found
        end
      end
      held = _left_out(held, merged) if new_record?
      held.each { |h| merged << h if new_record? || !h.persisted? }
      merged
    end

    # The attribute half of `_merge_target`: each attribute `row` carries
    # that this record has not changed, written through the column
    # indexer, as Rails' `_write_attribute(name, record[name])` writes it.
    def _take_unchanged_attributes(row)
      # The row's values, which an `attr_readonly` column takes as well.
      @__taking_row = true if _readonly_attributes?
      begin
        row.attributes.each do |name, value|
          next if attribute_changed?(name)
          self[name.to_sym] = value
        end
      ensure
        @__taking_row = false if _readonly_attributes?
      end
      self
    end

    def _writes_named_columns?
      !@__write_only.nil?
    end

    # The columns the emitted `_adapter_update` writes, as Rails' partial
    # updates choose them: the ones with a pending change, among them a
    # column the row's `select` left out that has been assigned since — a
    # write the record owes the row even where the unloaded baseline makes
    # the diff call it no change (see `_note_loaded`). A record with
    # no Dirty baseline (one this runtime didn't load or save) writes
    # every column, so nothing it holds is skipped; `update_columns`
    # names its own.
    def _columns_to_write
      only = @__write_only
      return only unless only.nil?
      return attributes.keys if _dirty_baseline.nil?
      columns = changes_to_save.keys
      # `record["alias"] = value` gets past the guard on an `attr_readonly` column in Rails too, and the UPDATE leaves it out.
      columns -= self.class.readonly_attributes if _readonly_attributes?
      wrote = @__unloaded_writes
      return columns if wrote.nil?
      wrote.each { |name| columns.push(name) unless columns.include?(name) }
      columns
    end

    # Rails' `<col>_was`: the value before the pending change, or the
    # current value when nothing is pending. Both halves are the
    # `attributes` form, so a datetime column answers its raw stored
    # text, as `attribute_previously_was` already does.
    def attribute_was(name)
      pair = changes_to_save[name]
      _cast_dirty_temporal(name, pair.nil? ? attributes[name] : pair[0])
    end

    # Rails' `attribute_change`: the pending `[old, new]` pair, or nil. A copy of an Array or String baseline, as
    # `attribute_previously_was` hands out: a caller appending to it would change what Dirty compares and a rollback
    # restores.
    def attribute_change(name)
      pair = changes_to_save[name.to_s]
      return nil if pair.nil?
      old = pair[0]
      [_cast_dirty_temporal(name, old.is_a?(Array) || old.is_a?(String) ? old.dup : old), _cast_dirty_temporal(name, pair[1])]
    end

    # Rails' `attribute_before_last_save`: the value as the last save found it, whether or not that save changed it
    # (`attribute_previously_was`'s read), nil with no save yet.
    def attribute_before_last_save(name)
      attribute_previously_was(name.to_s)
    end

    # Rails' `changed_attributes`: each pending column with its value
    # before the change, in the same `attributes` form as `attribute_was`.
    # An Array goes out as a copy, as in `attribute_previously_was`: the
    # pair holds the baseline's own Array, and a caller that appended to
    # the answer would change what Dirty compares.
    def changed_attributes
      originals = {}
      changes_to_save.each do |name, pair|
        original = pair[0]
        originals[name] = original.is_a?(Array) ? original.dup : _cast_dirty_temporal(name, original)
      end
      originals
    end

    # Rails' `clear_<col>_change`: the column's current value becomes its
    # baseline, so it is no longer pending. Other columns stay as they were.
    def clear_attribute_change(name)
      baseline = _dirty_baseline
      baseline = baseline.nil? ? {} : baseline.dup
      baseline[name] = _attributes_snapshot[name]
      @__last_saved_attributes = baseline
      _clear_lazy_dirty
      @__touched_updated_at = nil if name == "updated_at"
      wrote = @__unloaded_writes
      wrote.delete(name) unless wrote.nil?
      forced = @__forced_changes
      forced.delete(name) unless forced.nil?
      nil
    end

    # ActiveModel's `clear_attribute_changes`: each named column's pending change forgotten, as `clear_<col>_change` forgets one.
    def clear_attribute_changes(names)
      names.each { |name| clear_attribute_change(name.to_s) }
      nil
    end

    # Rails' `restore_<col>!`: a pending change is written back to its
    # original value and cleared.
    def restore_attribute!(name)
      if attribute_changed?(name)
        __send__("#{name}=", attribute_was(name))
        clear_attribute_change(name)
      end
      nil
    end

    # Rails' `restore_attributes(attributes = changed)`: every pending change
    # (or only the named attributes, when given) written back, as
    # `restore_attribute!` writes one, answering the supplied selector (or the
    # initial pending names when called with no argument). A write to a column
    # the row's `select` left out is pending too, though the diff may not show
    # it (nil over the unloaded nil): restoring it drops the write and leaves
    # the column unloaded again right after that attribute finishes, so a later
    # writer that raises or re-writes an already-restored column sees the live
    # unloaded state and a writer's `clear_attribute_changes` is never undone.
    def restore_attributes(attributes = nil)
      if attributes.nil?
        names = changes_to_save.keys
        wrote = @__unloaded_writes
        unless wrote.nil?
          wrote.each { |name| names.push(name) unless names.include?(name) }
        end
        names.each { |name| _restore_attribute_and_unloaded(name) }
        names
      else
        attributes.each { |attr| _restore_attribute_and_unloaded(attr.to_s) }
        attributes
      end
    end

    def _restore_attribute_and_unloaded(name)
      wrote = @__unloaded_writes
      was_unloaded = !wrote.nil? && wrote.include?(name)
      restore_attribute!(name)
      if was_unloaded
        live = @__unloaded_writes
        unless live.nil?
          live.delete(name)
          @__unloaded_writes = nil if live.empty?
        end
        unloaded = @__unloaded_columns
        if unloaded.nil?
          @__unloaded_columns = [name.to_sym]
        else
          column = name.to_sym
          unloaded.push(column) unless unloaded.include?(column)
        end
      end
      nil
    end

    # ---- cache_key / cache_version / cache_key_with_version ---------
    #
    # Lives HERE, not base.rb, for the same reason as the rest of this
    # file (see the class comment above): base.rb is transpiled into
    # every strict target's runtime, and `self[:updated_at]` below
    # compiles to whatever each target represents an untyped value as
    # (Rust: `serde_json::Value`), which has no `.to_i` — roundhouse
    # #1034's compare(rust)/compare-extra(kotlin,swift)/smoke(rust)/
    # smoke-extra(swift) all failed to compile their OWN runtime
    # library over this before it moved here. No real_blog app code on
    # a strict target calls `Base#cache_key_with_version` (ActiveRecord
    # there is base.rb's bare validation/errors surface, not a
    # queryable model), so moving it out costs strict targets nothing
    # they had.
    #
    # Placed at the END of this reopen, after every other method,
    # simply because this is where the rebase onto main landed it —
    # this block originally sat right after `_pend_preload`/
    # `_await_preload`, a deferred-preload mechanism main removed
    # (replaced by `Relation#preload_associations`/`_preload_<assoc>`)
    # between this PR's fork point and the rebase. The first rebase
    # attempt's conflict resolution wrongly kept `_pend_preload`/
    # `_await_preload` (their diff hunk's "ours" side was empty, which
    # read as "nothing to merge" rather than "main deleted this"), which
    # left `ActiveRecord::PendingPreload` referenced with no class
    # anywhere left to declare it — confirmed by grepping the whole
    # tree, `.rb`/`.rbs`/`.rs` alike, for `PendingPreload` and finding
    # only this file. That orphaned pair is gone now; nothing else in
    # the tree ever called them.
    #
    # Rails' `ActiveRecord::Integration` (`active_record/integration.rb`):
    # a single record's half of the same fragment-cache key Relation's
    # `cache_key_with_version` (`relation.rb`) answers for a collection.
    # A jbuilder `cache!` key naming one record — `json.cache!([
    # current_account, @widget]) do … end`, `current_account` a
    # `helper_method` answering a record — calls this the same way an
    # app controller or view does, and `cache!`'s `key` is a plain
    # positional parameter (jbuilder 2.15.1's `jbuilder_template.rb`),
    # so it is evaluated whether or not the controller is caching.
    #
    # Exact Rails parity except the timestamp rendering (see below):
    # `id` and `table_name` are real facts here, not a digest over SQL
    # text the way Relation's collection key has to approximate, so
    # there is nothing to trade off on the key/version SHAPE itself —
    # only on how the updated_at TIMESTAMP inside it is written.
    #
    # Rails always takes the `cache_versioning = true` shape (the
    # default since Rails 5.2; this runtime never models it as
    # configurable), under which `cache_key` carries no timestamp at
    # all and `cache_version` carries it alone:
    #   new record       cache_key "<table>/new",   cache_version nil
    #   saved record      cache_key "<table>/<id>",
    #                      cache_version "<updated_at>" (nil without an
    #                      updated_at column)
    #   cache_key_with_version   "<key>-<version>", or just <key> when
    #                      <version> is nil (an unsaved record, or no
    #                      updated_at column)
    def cache_key
      tbl = self.class.table_name
      return "#{tbl}/new" if new_record?
      rid = id
      "#{tbl}/#{rid}"
    end

    # Reads `updated_at` through `self[:updated_at]`, not the bare
    # per-model-synthesized `updated_at` reader: that reader is not a
    # method Base itself declares (every concrete model synthesizes its
    # own), so a bare call from this body has no declared return type
    # to seed from and came back an unresolved type variable in the
    # hand-RBS-typed `every_runtime_method_body_is_fully_typed` gate,
    # which allows the declared `Untyped` gradual escape but not a true
    # inference gap.
    #
    # `[]` is the established escape for exactly this (`fill_timestamps`,
    # base.rb, writes `self[:updated_at] = now` for the identical
    # reason, the write side of this same problem). Base's own `[]` is
    # typed `Str` in the catalog — a known, already-accepted
    # approximation ("Imprecise for non-string columns (`article[:id]`
    # is actually Int), but matches the existing declared shape",
    # `catalog/mod.rs`) for the STATIC type only: the CONCRETE per-model
    # `[]` the lowerer synthesizes (`model_to_library/schema.rs`)
    # answers the REAL column value through a `case` on the attribute
    # name, declared `Untyped` there: the Ruby family's answers the Time
    # its reader does, a strict target's the raw stored text.
    #
    # Parse it with `ActiveSupport.parse_db_time` BEFORE calling `to_f`
    # (roundhouse #1034, CodeRabbit): a raw timestamp string's `to_f`
    # parses only its leading digits — `"2026-10-19 14:17:00".to_f` is
    # `2026.0`, the year alone, because `String#to_f` stops at the first
    # byte that cannot continue a float literal and `-` after 4 digits
    # does not qualify as a continuation. Every update within the same
    # YEAR then answered the identical `cache_version`, not merely the
    # same SECOND the first fix (below) addressed for the already-parsed
    # `Time` `Relation#compute_cache_version` aggregates through `MAX()`.
    #
    # `parsed.to_f` (seconds with a fractional part), not Rails'
    # `to_fs(:usec)` string — the same tradeoff `Relation#
    # compute_cache_version` documents, and the same fix (roundhouse
    # #1034, CodeRabbit: `to_i` truncated to whole seconds, so two
    # updates inside the same second answered the same
    # `cache_key_with_version`). `Time#to_f` is confirmed directly
    # against the installed Spinel compiler.
    def cache_version
      return nil unless has_attribute?(:updated_at)
      ts = self[:updated_at]
      return nil if ts.nil?
      return ts.to_f.to_s unless ts.is_a?(String)
      parsed = ActiveSupport.parse_db_time(ts)
      parsed.nil? ? nil : parsed.to_f.to_s
    end

    def cache_key_with_version
      version = cache_version
      version.nil? ? cache_key : "#{cache_key}-#{version}"
    end
  end
end

module ActiveRecord
  module ConnectionAdapters
    # Rails' connection handler, with the one call a request's end makes of it. This runtime leases a connection only
    # for a request or a `with_connection` block and gives it back itself, so there is none to return here; the query
    # cache goes off for the rest of the request, as each pool's `disable_query_cache!` turns it off in Rails.
    class ConnectionHandler
      def self.shared
        @shared ||= ConnectionHandler.new
      end

      # nil, not the pools Rails' `each` hands back: this runtime has no pool objects to answer with.
      def clear_active_connections!(role = nil)
        # Not before the databases open (`connection_slot` -2): the Spinel Db keeps its replay cache on a connection,
        # which it has none of yet; the CRuby one keeps it on the fiber, which this turns off with or without a lease.
        return nil if Db.connection_slot(true) == -2
        Db.query_cache_end if Db.query_cache_enabled?
        nil
      end
    end
  end
end
