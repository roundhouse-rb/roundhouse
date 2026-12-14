# Direct JDBC contract, including the shared varying-id/concurrency gate:
#   jruby tests/param_binds_jruby.rb
# Requires JRuby 10+ and the jdbc-sqlite3 gem.
raise "JRuby required" unless RUBY_ENGINE == "jruby"

require_relative "../runtime/ruby/active_record/errors"
require_relative "../runtime/spinel/db_jruby"
require_relative "../runtime/spinel/test/statement_cache_cases"

# This contract holds four simultaneous leases, even under a caller's pool override.
ENV["DATABASE_POOL_SIZE"] = "4"
Db.configure("file:jruby_param_binds?mode=memory&cache=shared", pool_size: 4)
begin
  StatementCacheTest.new.run
  puts "jruby: 20 statement cache ownership and error tests passed"
  require_relative "param_binds_runtime"
  require_relative "param_binds_nil"

  inline_bound_string("NUL UTF-8", "a\0b")
  inline_bound_string("NUL binary", "a\0b".b)
  abandoned = nil
  owner = nil
  begin
    Db.with_connection do
      owner = Db.current_dbh
      stmt = Db.prepare_uncached("SELECT 1 WHERE 1 IN (1, 2)")
      abandoned = stmt.pstmt
      raise "intentional uncached unwind"
    end
  rescue RuntimeError => error
    raise unless error.message == "intentional uncached unwind"
  end
  raise "uncached JDBC statement leaked on unwind" unless abandoned.is_closed
  raise "uncached JDBC ownership leaked" unless owner.open_statements.empty?
  puts "jruby: NUL writer parity and uncached lease cleanup passed"

  # A thread copies the fiber storage of the request that starts it, the
  # query cache slot included. The thread reads the database, not the
  # rows that request cached.
  Db.exec("CREATE TABLE cache_owner_rows (id INTEGER PRIMARY KEY, body TEXT NOT NULL)")
  Db.exec("INSERT INTO cache_owner_rows (id, body) VALUES (1, 'old')")
  read_body = lambda do
    stmt = Db.prepare("SELECT body FROM cache_owner_rows WHERE id = 1")
    begin
      Db.step?(stmt) ? Db.column_text(stmt, 0) : ""
    ensure
      Db.finalize(stmt)
    end
  end
  go = Queue.new
  # A thread copies its creator's storage when it starts, not when
  # `Thread.new` returns: each one here says it has started before its
  # creator changes that storage again.
  started = Queue.new
  started_inside = nil
  Db.with_connection do
    Db.query_cache_begin
    begin
      expect_text("the request's own read", "old", read_body.call)
      # A write is not asked who owns the cache: a fiber and a thread the
      # request starts still empty the cache the request reads through,
      # by `exec` and by `exec_returning`.
      Fiber.new { Db.with_connection { Db.exec("UPDATE cache_owner_rows SET body = 'mid' WHERE id = 1") } }.resume
      expect_text("the request's read after a fiber it started wrote", "mid", read_body.call)
      Thread.new do
        Db.with_connection do
          Db.finalize(Db.exec_returning("UPDATE cache_owner_rows SET body = 'late' WHERE id = 1 RETURNING id"))
        end
      end.join
      expect_text("the request's read after a thread it started wrote", "late", read_body.call)
      Db.exec("UPDATE cache_owner_rows SET body = 'old' WHERE id = 1")
      # The request caches the row again, so the thread started next copies
      # a cache that holds it: read through that copy, the row would be old.
      expect_text("the request's read once the row is old again", "old", read_body.call)
      raise "a thread started inside the request has its query cache on" if Thread.new { Db.query_cache_enabled? }.value
      started_inside = Thread.new do
        started << true
        go.pop
        Db.with_connection { read_body.call }
      end
      raise "the thread the request started did not start" if started.pop(timeout: 10).nil?
    ensure
      Db.query_cache_end
    end
  end
  Db.exec("UPDATE cache_owner_rows SET body = 'new' WHERE id = 1")
  go << true
  expect_text("a thread the request started reads the row as it is now", "new", started_inside.value)
  puts "jruby: a thread a request starts does not read the request's query cache"

  # The same copy carries the transaction state. A thread started
  # inside a request's transaction leases a connection of its own with
  # nothing open on it: it is in no transaction, and what it enlists is
  # not the request's.
  go = Queue.new
  go_below = Queue.new
  request_writes = nil
  request_work = nil
  started_inside = nil
  pins_its_own = nil
  Db.with_connection do
    Db.exec("BEGIN")
    Db._txn_depth = 1
    Db._txn_joinable_bits = 1
    request_writes = Db._txn_records
    request_work = Db._txn_callbacks
    # Whichever of the six a thread started here calls first, it reads
    # and writes a state of its own.
    first_calls = {
      "_txn_depth" => -> { Db._txn_depth == 0 },
      "_txn_depth=" => -> { Db._txn_depth = 2; Db._txn_depth == 2 },
      "_txn_joinable_bits" => -> { Db._txn_joinable_bits == 0 },
      "_txn_joinable_bits=" => -> { Db._txn_joinable_bits = 2; Db._txn_joinable_bits == 2 },
      "_txn_records" => -> { !Db._txn_records.equal?(request_writes) },
      "_txn_callbacks" => -> { !Db._txn_callbacks.equal?(request_work) },
    }
    first_calls.each do |name, call|
      raise "a thread whose first call is #{name} reads the request's transaction state" unless Thread.new(&call).value
    end
    started_inside = Thread.new do
      started << true
      go.pop
      Db.with_connection { [Db._txn_depth, Db._txn_records, Db._txn_joinable_bits, Db._txn_callbacks] }
    end
    # Another, which opens a transaction below ActiveRecord before it
    # reads the depth: that BEGIN pins a connection of its own.
    pins_its_own = Thread.new do
      started << true
      go_below.pop
      Db.exec("BEGIN")
      depth = Db._txn_depth
      Db.exec("ROLLBACK")
      depth
    end
    # Both have started, so both copied the storage of the open transaction.
    2.times { raise "a thread the transaction started did not start" if started.pop(timeout: 10).nil? }
    Db._txn_depth = 0
    Db._txn_joinable_bits = 0
    Db.exec("COMMIT")
  end
  # One started once the transaction is over still copies the two lists.
  after = Thread.new { [Db._txn_records.equal?(request_writes), Db._txn_callbacks.equal?(request_work)] }.value
  raise "a thread started after the request's transaction shares its lists" if after[0] || after[1]
  go << true
  depth, writes, bits, work = started_inside.value
  expect_int("transaction depth in a thread the request's transaction started", 0, depth)
  expect_int("joinable bits in a thread the request's transaction started", 0, bits)
  raise "a thread the request's transaction started enlists in the request's list" if writes.equal?(request_writes)
  raise "a thread the request's transaction started holds its commit work in the request's list" if work.equal?(request_work)
  go_below << true
  expect_int("transaction depth in one that pins a connection of its own", 0, pins_its_own.value)

  # A BEGIN outside a lease pins its connection (a transactional test's):
  # the threads started inside it work on that connection, in that
  # transaction. The COMMIT ends the pin, and the commit callbacks read
  # what the transaction enlisted after it.
  Db.exec("BEGIN")
  Db._txn_depth = 1
  writes = Db._txn_records
  pinned = Thread.new { [Db._txn_depth, Db._txn_records.equal?(writes)] }.value
  Db._txn_callbacks << :held_for_commit
  Db._txn_depth = 0
  Db.exec("COMMIT")
  expect_int("transaction depth in a thread a pinned transaction started", 1, pinned[0])
  raise "a thread a pinned transaction started has a list of its own" unless pinned[1]
  raise "the work held for the commit is gone after the COMMIT" unless Db._txn_callbacks.include?(:held_for_commit)
  Db._txn_callbacks.clear
  puts "jruby: a thread a request's transaction starts is not inside it"

  Db.with_connection do
    Db.query_cache_begin
    begin
      sql = "SELECT CAST(? AS TEXT) AS integer_text, ? AS flag, typeof(?) AS flag_type"
      cached = nil
      [2**40 + 123, -(2**40 + 123), 2**63 - 1, -(2**63)].each_with_index do |value, index|
        flag = index.even?
        stmt = Db.prepare(sql)
        raise "prepare executed before binding" if stmt.executed
        raise "cached PreparedStatement was not reused" if cached && !cached.equal?(stmt.pstmt)
        cached = stmt.pstmt
        Db.bind_int(stmt, 1, value)
        Db.bind_bool(stmt, 2, flag)
        Db.bind_bool(stmt, 3, flag)
        raise "binding executed the query" if stmt.executed
        # Dynamic row readers ask for metadata before fetching their first
        # row. This must execute once, after all the parameters are bound.
        expect_int("metadata column count", 3, Db.column_count(stmt))
        expect_text("metadata column name", "integer_text", Db.column_name(stmt, 0))
        rs = stmt.rs
        raise "missing integer/bool row" unless Db.step?(stmt)
        raise "metadata query executed twice" unless rs.equal?(stmt.rs)
        # column_int currently reads JDBC int, so observe the entire bound
        # 64-bit value as text rather than testing that separate read API.
        expect_text("64-bit integer bind", value.to_s, Db.column_text(stmt, 0))
        expect_int("boolean value", flag ? 1 : 0, Db.column_int(stmt, 1))
        expect_text("boolean storage type", "integer", Db.column_text(stmt, 2))
        raise "unexpected second row" if Db.step?(stmt)
        Db.finalize(stmt)
        raise "cached statement closed on finalize" if cached.is_closed
      end

      # A cached statement retains its parameters in JDBC unless cleared.
      # Check release and checkout independently, including finalize without
      # any execution, so a future missed bind cannot replay an old value.
      sql = "SELECT ? IS NULL AS cleared"
      stmt = Db.prepare(sql)
      cached = stmt.pstmt
      Db.bind_int(stmt, 1, 91)
      Db.finalize(stmt)
      rs = cached.execute_query
      raise "missing clear-on-finalize row" unless rs.next
      expect_int("finalize clears parameters", 1, rs.get_int(1))
      rs.close
      stmt = Db.prepare(sql)
      raise "clean idle reuse used a new statement" unless cached.equal?(stmt.pstmt)
      raise "missing clear-on-checkout row" unless Db.step?(stmt)
      expect_int("idle reuse keeps cleared parameters", 1, Db.column_int(stmt, 0))
      Db.finalize(stmt)

      # Partial stepping must release the ResultSet for the next bound
      # execution of the same cached SQL, even if the previous one had rows.
      sql = "SELECT id FROM bind_rows WHERE id >= ? ORDER BY id"
      [1, 17, 4, 31, 2].each do |id|
        stmt = Db.prepare(sql)
        Db.bind_int(stmt, 1, id)
        raise "missing partial cursor row" unless Db.step?(stmt)
        expect_int("partial cursor reset", id, Db.column_int(stmt, 0))
        rs = stmt.rs
        Db.finalize(stmt)
        raise "ResultSet left open on finalize" unless rs.is_closed
      end

      # Once the cache is full, bound statements remain transient and must
      # close even if the caller finalizes before the first step.
      Db::STMT_CACHE_CAP.times do |i|
        stmt = Db.prepare("SELECT #{i} AS cache_filler")
        Db.finalize(stmt)
      end
      stmt = Db.prepare("SELECT ? AS transient_value")
      raise "expected a transient statement" if stmt.cached
      Db.bind_text(stmt, 1, "discarded")
      transient = stmt.pstmt
      Db.finalize(stmt)
      raise "transient statement left open" unless transient.is_closed
      stmt = Db.prepare("SELECT ? AS transient_value")
      Db.bind_text(stmt, 1, "fresh 雪")
      raise "missing transient value" unless Db.step?(stmt)
      expect_text("transient bind", "fresh 雪", Db.column_text(stmt, 0))
      Db.finalize(stmt)
    ensure
      Db.query_cache_end
    end
  end
  puts "jruby: 64-bit integers, booleans, lazy metadata, clearing, reuse and transient closure passed"
ensure
  Db.close
end

require_relative "support/jruby_transaction_begin"

ENV["DATABASE_POOL_SIZE"] = "1"
require_relative "support/jdbc_cleanup_failures"
