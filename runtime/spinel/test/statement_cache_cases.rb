# frozen_string_literal: true
# Shared by the emitted runtime suite and tests/param_binds.rs, which runs
# this contract on CRuby and compiles it with Spinel. No app fixture needed.
class StatementCacheTest
  def expect_row(label, stmt, expected)
    raise label + ": cursor ended early" if !Db.step?(stmt)
    actual = Db.column_int(stmt, 0)
    raise label + ": expected " + expected.to_s + ", got " + actual.to_s if actual != expected
  end

  def test_nested_identical_sql
    Db.with_connection do
      Db.query_cache_begin
      sql = "SELECT column1 FROM (VALUES (1), (2), (3)) ORDER BY column1"
      outer = Db.prepare(sql)
      expect_row("identical outer first", outer, 1)
      inner = Db.prepare(sql)
      expect_row("identical inner first", inner, 1)
      expect_row("identical inner second", inner, 2)
      Db.finalize(inner)
      expect_row("identical outer resumed", outer, 2)
      expect_row("identical outer last", outer, 3)
      Db.finalize(outer)
      # The nested captures must not mix their prefixes. Also exercises
      # promotion past the first published (partial) capture.
      replay = Db.prepare(sql)
      expect_row("identical replay first", replay, 1)
      expect_row("identical replay second", replay, 2)
      expect_row("identical replay last", replay, 3)
      raise "identical replay has extra rows" if Db.step?(replay)
      Db.finalize(replay)
      Db.query_cache_end
    end
  end

  def test_nested_bound_sql
    Db.with_connection do
      sql = "SELECT column1 FROM (VALUES (1), (2), (3)) WHERE column1 >= ? ORDER BY column1"
      outer = Db.prepare(sql)
      Db.bind_int(outer, 1, 1)
      expect_row("bound outer first", outer, 1)
      inner = Db.prepare(sql)
      Db.bind_int(inner, 1, 3)
      expect_row("bound inner", inner, 3)
      Db.finalize(inner)
      expect_row("bound outer resumed", outer, 2)
      expect_row("bound outer last", outer, 3)
      Db.finalize(outer)
    end
  end

  def test_checkout_before_step
    Db.with_connection do
      # sqlite3_stmt_busy is false until step; ownership starts at prepare.
      outer = Db.prepare("SELECT ? AS held_bind")
      Db.bind_int(outer, 1, 11)
      inner = Db.prepare("SELECT ? AS held_bind")
      Db.bind_int(inner, 1, 29)
      expect_row("unstepped inner", inner, 29)
      Db.finalize(inner)
      expect_row("unstepped outer", outer, 11)
      Db.finalize(outer)
    end
  end

  def test_raise_then_reuse
    Db.with_connection do
      sql = "SELECT column1, COALESCE(?, -99) FROM (VALUES (1), (2), (3)) WHERE column1 >= ?"
      begin
        abandoned = Db.prepare(sql)
        Db.bind_int(abandoned, 1, 73)
        Db.bind_int(abandoned, 2, 1)
        expect_row("raise first", abandoned, 1)
        raise "hydration failed"
      rescue RuntimeError => e
        raise e if e.message != "hydration failed"
      end
      # A rescued exception is indistinguishable from an intentionally
      # paused cursor: it still owns its statement until the lease ends.
      reused = Db.prepare(sql)
      Db.bind_int(reused, 2, 2)
      expect_row("reuse after raise", reused, 2)
      raise "reuse retained a stale bind" if Db.column_int(reused, 1) != -99
      Db.finalize(reused)
    end
  end

  def test_checkout_until_finalize
    Db.with_connection do
      outer = Db.prepare("SELECT ? AS done_but_owned")
      Db.bind_int(outer, 1, 17)
      expect_row("done outer", outer, 17)
      raise "done outer has extra rows" if Db.step?(outer)
      inner = Db.prepare("SELECT ? AS done_but_owned")
      Db.bind_int(inner, 1, 31)
      expect_row("done inner", inner, 31)
      # Finalize order need not be LIFO, and DONE does not release ownership.
      Db.finalize(outer)
      raise "finalizing outer reset the inner cursor" if Db.step?(inner)
      Db.finalize(inner)
    end
  end

  def test_non_lifo_finalize
    Db.with_connection do
      sql = "SELECT column1 FROM (VALUES (1), (2), (3)) WHERE column1 >= ?"
      outer = Db.prepare(sql)
      Db.bind_int(outer, 1, 1)
      inner = Db.prepare(sql)
      Db.bind_int(inner, 1, 2)
      expect_row("non-LIFO outer", outer, 1)
      expect_row("non-LIFO inner", inner, 2)
      Db.finalize(outer)
      reused = Db.prepare(sql)
      Db.bind_int(reused, 1, 1)
      expect_row("non-LIFO reused first", reused, 1)
      Db.finalize(inner)
      expect_row("non-LIFO reused resumed", reused, 2)
      Db.finalize(reused)
    end
  end

  def test_lease_cleans_abandoned_cursors
    Db.exec("CREATE TABLE cache_lease_rows (id INTEGER)")
    Db.exec("INSERT INTO cache_lease_rows VALUES (1), (2), (3)")
    begin
      Db.with_connection do
        sql = "SELECT id FROM cache_lease_rows WHERE id >= ?"
        outer = Db.prepare(sql)
        Db.bind_int(outer, 1, 1)
        expect_row("abandoned cached", outer, 1)
        inner = Db.prepare(sql)
        Db.bind_int(inner, 1, 2)
        expect_row("abandoned transient", inner, 2)
        raise "request failed"
      end
    rescue RuntimeError => e
      raise e if e.message != "request failed"
    end
    # An abandoned cursor, even on another pooled connection, prevents
    # DROP TABLE in the gate's shared in-memory database.
    Db.exec("DROP TABLE cache_lease_rows")
    Db.exec("CREATE TABLE cache_lease_rows (id INTEGER)")
    Db.exec("INSERT INTO cache_lease_rows VALUES (3)")
    Db.with_connection do
      stmt = Db.prepare("SELECT id FROM cache_lease_rows WHERE id >= ?")
      Db.bind_int(stmt, 1, 3)
      expect_row("next lease", stmt, 3)
      Db.finalize(stmt)
    end
    Db.exec("DROP TABLE cache_lease_rows")
  end

  def test_overlapping_replay_promotions
    Db.with_connection do
      Db.query_cache_begin
      sql = "SELECT column1 FROM (VALUES (10), (20), (30)) ORDER BY column1"
      seed = Db.prepare(sql)
      expect_row("replay seed", seed, 10)
      Db.finalize(seed)
      outer = Db.prepare(sql)
      expect_row("replay outer prefix", outer, 10)
      expect_row("replay outer promoted", outer, 20)
      inner = Db.prepare(sql)
      expect_row("replay inner prefix", inner, 10)
      expect_row("replay inner promoted", inner, 20)
      Db.finalize(inner)
      expect_row("replay outer resumed", outer, 30)
      Db.finalize(outer)
      Db.query_cache_end
    end
  end

  def test_lease_cleans_abandoned_replay
    Db.exec("CREATE TABLE cache_replay_rows (id INTEGER)")
    Db.exec("INSERT INTO cache_replay_rows VALUES (1), (2), (3)")
    begin
      Db.with_connection do
        Db.query_cache_begin
        sql = "SELECT id FROM cache_replay_rows ORDER BY id"
        seed = Db.prepare(sql)
        expect_row("abandoned replay seed", seed, 1)
        Db.finalize(seed)
        outer = Db.prepare(sql)
        expect_row("abandoned replay prefix", outer, 1)
        expect_row("abandoned replay promotion", outer, 2)
        inner = Db.prepare(sql)
        expect_row("abandoned inner replay prefix", inner, 1)
        expect_row("abandoned inner replay promotion", inner, 2)
        raise "replay failed"
      end
    rescue RuntimeError => e
      raise e if e.message != "replay failed"
    end
    # The lease end dropped both abandoned replays' cursors (#2441).
    Db.with_connection do
      raise "abandoned replay cursors kept" if Db.qc_cursor_count != 0
    end
    Db.query_cache_end
    Db.exec("DROP TABLE cache_replay_rows")
  end

  def read_bound(sql, value, expected)
    stmt = Db.prepare(sql)
    Db.bind_int(stmt, 1, value)
    expect_row("bound scalar", stmt, expected)
    raise "scalar has extra rows" if Db.step?(stmt)
    Db.finalize(stmt)
  end

  def test_uncached_bind_and_step_errors
    Db.with_connection do
      Db.query_cache_end
      failed = false
      stmt = Db.prepare("SELECT column1 FROM (VALUES (10), (11), (20)) WHERE column1 >= ?")
      Db.bind_int(stmt, 1, 10)
      expect_row("real cursor before misuse", stmt, 10)
      begin
        Db.bind_int(stmt, 1, 20)
      rescue StandardError
        failed = true
      end
      raise "real SQLITE_MISUSE was ignored" if !failed
      stmt = Db.prepare("SELECT column1 FROM (VALUES (10), (11), (20)) WHERE column1 >= ?")
      Db.bind_int(stmt, 1, 20)
      expect_row("next owner after real misuse", stmt, 20)
      Db.finalize(stmt)
      failed = false
      stmt = Db.prepare("SELECT abs(-9223372036854775808)")
      begin
        Db.step?(stmt)
      rescue StandardError
        failed = true
      end
      raise "uncached step error became EOF" if !failed
      read_bound("SELECT ? AS usable_after_error", 31, 31)
    end
  end

  def test_finalize_after_bind_error
    Db.with_connection do
      sql = "SELECT COALESCE(?, -99) AS bind_error_ownership"
      old = Db.prepare(sql)
      current = nil
      begin
        failed = false
        begin
          Db.bind_int(old, 2, 1)
        rescue StandardError
          failed = true
        end
        raise "invalid bind was ignored" if !failed
        current = Db.prepare(sql)
        Db.bind_int(current, 1, 73)
      ensure
        # The caller still owns old after rescuing its driver error.
        # Its raw pointer must not identify the new checkout as well.
        Db.finalize(old)
      end
      expect_row("finalize after bind error preserves new reader", current, 73)
      Db.finalize(current)
    end
  end

  def test_finalize_after_step_error
    Db.with_connection do
      sql = "SELECT CASE WHEN ? = 0 THEN abs(-9223372036854775808) ELSE COALESCE(?, -99) END"
      old = Db.prepare(sql)
      current = nil
      begin
        Db.bind_int(old, 1, 0)
        failed = false
        begin
          Db.step?(old)
        rescue StandardError
          failed = true
        end
        raise "integer overflow was ignored" if !failed
        current = Db.prepare(sql)
        Db.bind_int(current, 1, 1)
        Db.bind_int(current, 2, 73)
      ensure
        Db.finalize(old)
      end
      expect_row("finalize after step error preserves new reader", current, 73)
      Db.finalize(current)
    end
  end

  # A replay still inside a partial capture when a write runs keeps the
  # rows its read had: Rails' read holds them, and the write only empties
  # the cache for the next read (#2475). With the cache on, and with the
  # write in a block the cache is off for (`ActiveRecord::Base.uncached`).
  def write_crosses_partial_replay(label, cache_off)
    Db.exec("CREATE TABLE qc_write_rows (id INTEGER)")
    Db.exec("INSERT INTO qc_write_rows VALUES (1), (2), (3)")
    Db.with_connection do
      Db.query_cache_begin
      sql = "SELECT id FROM qc_write_rows ORDER BY id"
      seed = Db.prepare(sql)
      expect_row(label + " seed", seed, 1)
      Db.finalize(seed)
      replay = Db.prepare(sql)
      expect_row(label + " replay prefix", replay, 1)
      Db.query_cache_end if cache_off
      Db.exec("DELETE FROM qc_write_rows WHERE id = 2")
      Db.query_cache_begin if cache_off
      expect_row(label + " replay keeps the deleted row", replay, 2)
      expect_row(label + " replay last", replay, 3)
      raise label + " replay has extra rows" if Db.step?(replay)
      Db.finalize(replay)
      fresh = Db.prepare(sql)
      expect_row(label + " fresh first", fresh, 1)
      expect_row(label + " fresh after the delete", fresh, 3)
      raise label + " fresh read has extra rows" if Db.step?(fresh)
      Db.finalize(fresh)
      Db.query_cache_end
    end
    Db.exec("DROP TABLE qc_write_rows")
  end

  def test_write_keeps_partial_replay_rows
    write_crosses_partial_replay("cache-on write", false)
  end

  def test_uncached_write_keeps_partial_replay_rows
    write_crosses_partial_replay("cache-off write", true)
  end

  # A read a write crossed is not cached: its rows come from both sides of
  # the write, and Rails' cache, emptied by the write, never holds them.
  def test_capture_crossed_by_write_is_not_cached
    Db.exec("CREATE TABLE qc_crossed_rows (id INTEGER)")
    Db.exec("INSERT INTO qc_crossed_rows VALUES (1), (2), (3)")
    Db.with_connection do
      Db.query_cache_begin
      sql = "SELECT id FROM qc_crossed_rows ORDER BY id"
      seed = Db.prepare(sql)
      expect_row("crossed seed", seed, 1)
      Db.exec("DELETE FROM qc_crossed_rows WHERE id = 1")
      Db.finalize(seed)
      after = Db.prepare(sql)
      expect_row("crossed read first", after, 2)
      expect_row("crossed read last", after, 3)
      raise "crossed read has extra rows" if Db.step?(after)
      Db.finalize(after)
      Db.query_cache_end
    end
    Db.exec("DROP TABLE qc_crossed_rows")
  end

  # A completion that fails (here `abs` overflows on the row past the
  # saved prefix) raises ActiveRecord's error and stops the write; the
  # replays after it stay partial and are read before the retried write.
  # A failing completion at the cache's end still turns the cache off.
  def test_failed_completion_keeps_later_replays
    Db.exec("CREATE TABLE qc_fail_rows (id INTEGER PRIMARY KEY, value INTEGER)")
    Db.exec("INSERT INTO qc_fail_rows VALUES (1, 1), (2, -9223372036854775808)")
    Db.exec("CREATE TABLE qc_later_rows (id INTEGER)")
    Db.exec("INSERT INTO qc_later_rows VALUES (1), (2), (3)")
    Db.with_connection do
      Db.query_cache_begin
      failing = "SELECT abs(value) FROM qc_fail_rows ORDER BY id"
      later = "SELECT id FROM qc_later_rows ORDER BY id"
      [failing, later].each do |sql|
        seed = Db.prepare(sql)
        expect_row("failed completion seed", seed, 1)
        Db.finalize(seed)
      end
      a = Db.prepare(failing)
      expect_row("failing replay prefix", a, 1)
      b = Db.prepare(later)
      expect_row("later replay prefix", b, 1)
      raised = false
      begin
        Db.exec("DELETE FROM qc_later_rows WHERE id = 1")
      rescue ActiveRecord::StatementInvalid
        raised = true
      ensure
        Db.finalize(a)
      end
      raise "a failing completion did not raise StatementInvalid" if !raised
      Db.exec("DELETE FROM qc_later_rows WHERE id = 1")
      expect_row("later replay keeps its second row", b, 2)
      expect_row("later replay last row", b, 3)
      raise "later replay has extra rows" if Db.step?(b)
      Db.finalize(b)
      Db.query_cache_end
      Db.query_cache_begin
      seed = Db.prepare(failing)
      expect_row("failing seed at the cache end", seed, 1)
      Db.finalize(seed)
      a = Db.prepare(failing)
      expect_row("failing replay prefix at the cache end", a, 1)
      raised = false
      begin
        Db.query_cache_end
      rescue ActiveRecord::StatementInvalid
        raised = true
      end
      raise "a failing completion at the cache end did not raise" if !raised
      raise "the cache stayed on after a failing completion" if Db.query_cache_enabled?
      Db.finalize(a)
    end
    Db.exec("DROP TABLE qc_fail_rows")
    Db.exec("DROP TABLE qc_later_rows")
  end

  # A ROLLBACK ends the transaction even when a partial replay cannot read
  # its rows first; that replay then refuses to re-run past its prefix.
  # The overflowing value exists only inside the transaction, so a replay
  # that re-ran after the ROLLBACK would answer a row instead of raising.
  def rollback_runs_when_completion_fails(rollback_sql)
    Db.exec("CREATE TABLE qc_rollback_rows (id INTEGER PRIMARY KEY, value INTEGER)")
    Db.exec("INSERT INTO qc_rollback_rows VALUES (1, 1), (2, 2)")
    Db.with_connection do
      Db.query_cache_begin
      sql = "SELECT abs(value) FROM qc_rollback_rows ORDER BY id"
      Db.exec("BEGIN")
      Db.exec("UPDATE qc_rollback_rows SET value = -9223372036854775808 WHERE id = 2")
      seed = Db.prepare(sql)
      expect_row("rollback seed", seed, 1)
      Db.finalize(seed)
      replay = Db.prepare(sql)
      expect_row("rollback replay prefix", replay, 1)
      Db.exec(rollback_sql)
      refused = false
      begin
        Db.step?(replay)
      rescue StandardError => e
        raise e if !e.message.include?("no longer defined")
        refused = true
      ensure
        Db.finalize(replay)
      end
      raise "a replay that could not complete before the ROLLBACK re-ran" if !refused
      after = Db.prepare("SELECT value FROM qc_rollback_rows WHERE id = 2")
      expect_row("the ROLLBACK ran", after, 2)
      Db.finalize(after)
      Db.exec("BEGIN")
      Db.exec("ROLLBACK")
      Db.query_cache_end
    end
    Db.exec("DROP TABLE qc_rollback_rows")
  end

  def test_rollback_runs_when_completion_fails
    rollback_runs_when_completion_fails("ROLLBACK")
    rollback_runs_when_completion_fails("  rollback")
    rollback_runs_when_completion_fails("/* cleanup */ ROLLBACK")
  end

  # A completion reads at most QC_COMPLETE_ROWS rows for a replay; past them
  # the replay goes on from the open statement. A write crosses that
  # statement, so the replay raises once it needs it; with no write it
  # answers every row.
  def test_completion_is_bounded
    Db.exec("CREATE TABLE qc_bounded_rows (id INTEGER PRIMARY KEY)")
    Db.exec("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 300) INSERT INTO qc_bounded_rows SELECT i FROM n")
    Db.exec("CREATE TABLE qc_bounded_other (id INTEGER)")
    sql = "SELECT id FROM qc_bounded_rows ORDER BY id"
    [true, false].each do |write|
      Db.with_connection do
        Db.query_cache_begin
        seed = Db.prepare(sql)
        expect_row("bounded seed", seed, 1)
        Db.finalize(seed)
        replay = Db.prepare(sql)
        expect_row("bounded replay prefix", replay, 1)
        if write
          Db.exec("INSERT INTO qc_bounded_other VALUES (1)")
        else
          Db.query_cache_end
        end
        n = 1
        refused = false
        begin
          while Db.step?(replay)
            n += 1
            raise "bounded replay row #{n}" if Db.column_int(replay, 0) != n
          end
        rescue StandardError => e
          raise e if !write || !e.message.include?("no longer defined")
          refused = true
        ensure
          Db.finalize(replay)
        end
        if write
          raise "a replay crossed by a write went on past its completed rows" if !refused
          raise "completion read #{n} rows, not 256" if n != 256
        else
          raise "a replay past its completed rows stopped at #{n}" if n != 300
        end
        Db.query_cache_end if write
      end
    end
    # A replay that took over the completion's open statement still
    # refuses once a write crosses it.
    Db.with_connection do
      Db.query_cache_begin
      seed = Db.prepare(sql)
      expect_row("bounded seed", seed, 1)
      Db.finalize(seed)
      replay = Db.prepare(sql)
      expect_row("bounded replay prefix", replay, 1)
      Db.query_cache_end
      n = 1
      while n < 257
        raise "bounded replay ended at " + n.to_s if !Db.step?(replay)
        n += 1
      end
      Db.exec("INSERT INTO qc_bounded_other VALUES (2)")
      refused = false
      begin
        Db.step?(replay)
      rescue StandardError => e
        raise e if !e.message.include?("no longer defined")
        refused = true
      ensure
        Db.finalize(replay)
      end
      raise "a replay past its completed rows read on across a write" if !refused
    end
    # Restoring the cache (as `uncached` and `exec_params` do) keeps the
    # replay registered, so the write still makes it raise past its rows.
    Db.with_connection do
      Db.query_cache_begin
      seed = Db.prepare(sql)
      expect_row("restore seed", seed, 1)
      Db.finalize(seed)
      replay = Db.prepare(sql)
      expect_row("restore replay prefix", replay, 1)
      Db.query_cache_end
      Db.query_cache_begin
      Db.exec("INSERT INTO qc_bounded_other VALUES (3)")
      n = 1
      refused = false
      begin
        while Db.step?(replay)
          n += 1
        end
      rescue StandardError => e
        raise e if !e.message.include?("no longer defined")
        refused = true
      ensure
        Db.finalize(replay)
      end
      raise "a restored cache let a replay read on across a write" if !refused
      raise "restored replay stopped at " + n.to_s + ", not 256" if n != 256
      Db.query_cache_end
    end
    # A read whose literal holds a DML word is not a write: the replay keeps
    # its open statement and reads on.
    Db.with_connection do
      Db.query_cache_begin
      seed = Db.prepare(sql)
      expect_row("literal seed", seed, 1)
      Db.finalize(seed)
      replay = Db.prepare(sql)
      expect_row("literal replay prefix", replay, 1)
      Db.query_cache_end
      Db.query_cache_begin
      label = Db.prepare("WITH labels AS (SELECT 'DELETE' AS label) SELECT label FROM labels")
      raise "literal read row" if !Db.step?(label)
      Db.finalize(label)
      swap = Db.prepare("WITH t AS (SELECT REPLACE('a', 'a', 'b') AS n) SELECT n FROM t")
      raise "replace() read row" if !Db.step?(swap)
      Db.finalize(swap)
      n = 1
      while Db.step?(replay)
        n += 1
      end
      Db.finalize(replay)
      raise "a read with a DML word in a literal stopped a replay at " + n.to_s if n != 300
      Db.query_cache_end
    end
    Db.exec("DROP TABLE qc_bounded_other")
    Db.exec("DROP TABLE qc_bounded_rows")
  end

  # A write run through a prepared statement, not `Db.write`, completes the
  # partial replays first, as `Db.write` does.
  def prepared_write_completes_replay(delete_sql)
    Db.exec("CREATE TABLE qc_prepared_rows (id INTEGER PRIMARY KEY)")
    Db.exec("INSERT INTO qc_prepared_rows VALUES (1), (2), (3)")
    Db.with_connection do
      Db.query_cache_begin
      sql = "SELECT id FROM qc_prepared_rows ORDER BY id"
      seed = Db.prepare(sql)
      expect_row("prepared write seed", seed, 1)
      Db.finalize(seed)
      replay = Db.prepare(sql)
      expect_row("prepared write replay prefix", replay, 1)
      write = Db.prepare(delete_sql)
      expect_row("prepared write", write, 2)
      Db.finalize(write)
      expect_row("replay after a prepared write", replay, 2)
      expect_row("replay after a prepared write", replay, 3)
      raise "replay after a prepared write: extra row" if Db.step?(replay)
      Db.finalize(replay)
      Db.query_cache_end
    end
    Db.exec("DROP TABLE qc_prepared_rows")
  end

  def test_prepared_write_completes_replay
    prepared_write_completes_replay("DELETE FROM qc_prepared_rows WHERE id = 2 RETURNING id")
    prepared_write_completes_replay("/* import */ DELETE FROM qc_prepared_rows WHERE id = 2 RETURNING id")
    prepared_write_completes_replay("-- import\nDELETE FROM qc_prepared_rows WHERE id = 2 RETURNING id")
    prepared_write_completes_replay("WITH select1 AS (SELECT 2 AS id) DELETE FROM qc_prepared_rows WHERE id IN (SELECT id FROM select1) RETURNING id")
  end

  # A ROLLBACK run through a prepared statement completes the partial
  # replays first, as one through `Db.exec` does: the replay answers the
  # rows it read inside the transaction, not a re-run against the
  # restored table skipped by count.
  def prepared_rollback_completes_replay(rollback_sql)
    Db.exec("CREATE TABLE qc_prepared_rollback_rows (id INTEGER PRIMARY KEY)")
    Db.exec("INSERT INTO qc_prepared_rollback_rows VALUES (1), (2)")
    Db.with_connection do
      Db.query_cache_begin
      sql = "SELECT id FROM qc_prepared_rollback_rows ORDER BY id"
      start = Db.prepare("BEGIN")
      Db.step?(start)
      Db.finalize(start)
      Db.exec("INSERT INTO qc_prepared_rollback_rows VALUES (0)")
      seed = Db.prepare(sql)
      expect_row("prepared rollback seed", seed, 0)
      Db.finalize(seed)
      replay = Db.prepare(sql)
      expect_row("prepared rollback replay prefix", replay, 0)
      undo = Db.prepare(rollback_sql)
      Db.step?(undo)
      Db.finalize(undo)
      expect_row("replay after a prepared rollback", replay, 1)
      expect_row("replay after a prepared rollback", replay, 2)
      raise "replay after a prepared rollback: extra row" if Db.step?(replay)
      Db.finalize(replay)
      Db.query_cache_end
    end
    Db.exec("DROP TABLE qc_prepared_rollback_rows")
  end


  def test_prepared_rollback_completes_replay
    prepared_rollback_completes_replay("ROLLBACK")
    prepared_rollback_completes_replay("/* cleanup */ ROLLBACK")
  end

  def step_without_columns(sql)
    stmt = Db.prepare(sql)
    raise "a row from: " + sql if Db.step?(stmt)
    raise "a column from: " + sql if Db.column_count(stmt) != 0
    Db.finalize(stmt)
  end

  # A prepared statement with no result columns runs once and answers no row,
  # and a prepared BEGIN, COMMIT or ROLLBACK moves the transaction (#2492).
  def test_statement_without_result_columns
    Db.exec("CREATE TABLE no_column_rows (id INTEGER PRIMARY KEY, n INTEGER)")
    Db.with_connection do
      step_without_columns("INSERT INTO no_column_rows VALUES (1, 10)")
      step_without_columns("/* begin */ BEGIN")
      raise "a prepared BEGIN opened no transaction" if !Db.transaction_open?
      # The same SQL twice: the second runs the cached statement again.
      step_without_columns("UPDATE no_column_rows SET n = n + 1")
      step_without_columns("UPDATE no_column_rows SET n = n + 1")
      raise "changes after a prepared update" if Db.changes != 1
      step_without_columns("ROLLBACK")
      raise "a prepared ROLLBACK left the transaction open" if Db.transaction_open?
      step_without_columns("BEGIN")
      step_without_columns("UPDATE no_column_rows SET n = n + 5")
      step_without_columns("COMMIT")
      raise "a prepared COMMIT left the transaction open" if Db.transaction_open?
      kept = Db.prepare("SELECT n FROM no_column_rows")
      expect_row("rows after prepared writes", kept, 15)
      Db.finalize(kept)
      refused = false
      clash = Db.prepare("INSERT INTO no_column_rows VALUES (1, 0)")
      begin
        Db.step?(clash)
      rescue ActiveRecord::RecordNotUnique
        refused = true
      end
      raise "a prepared duplicate insert was not refused" if !refused
      step_without_columns("DELETE FROM no_column_rows")
    end
    Db.exec("DROP TABLE no_column_rows")
  end

  def run
    test_uncached_bind_and_step_errors
    test_finalize_after_bind_error
    test_finalize_after_step_error
    test_nested_identical_sql
    test_nested_bound_sql
    test_checkout_before_step
    test_checkout_until_finalize
    test_non_lifo_finalize
    test_raise_then_reuse
    test_lease_cleans_abandoned_cursors
    test_overlapping_replay_promotions
    test_lease_cleans_abandoned_replay
    test_write_keeps_partial_replay_rows
    test_uncached_write_keeps_partial_replay_rows
    test_capture_crossed_by_write_is_not_cached
    test_failed_completion_keeps_later_replays
    test_rollback_runs_when_completion_fails
    test_completion_is_bounded
    test_prepared_write_completes_replay
    test_prepared_rollback_completes_replay
    test_statement_without_result_columns
    nil
  end
end
