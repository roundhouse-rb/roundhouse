# A transaction on the JDBC shim takes the write lock when it begins, as
# the CRuby and Spinel shims do and as Rails 8's SQLite adapter does. On
# a database file in WAL, as an app runs it:
#   jruby tests/support/jruby_transaction_begin.rb
raise "JRuby required" unless RUBY_ENGINE == "jruby"
require_relative "../../runtime/ruby/active_record/errors"
require_relative "../../runtime/spinel/db_jruby"
require "tmpdir"

module JrubyTransactionBegin
  # How long a transaction that holds the lock gives the other one, once
  # that one is at its BEGIN, to finish. One that began deferred finishes
  # or fails well inside it; one that waits for the lock at its BEGIN is
  # still waiting when it ends.
  GRACE = 2
  # How long a thread may take to say it is ready.
  READY = 10

  class << self
    def check(label, condition)
      raise label unless condition
      @checks += 1
    end

    def count
      stmt = Db.prepare("SELECT COUNT(*) FROM begin_rows")
      Db.step?(stmt)
      n = Db.column_int(stmt, 0)
      Db.finalize(stmt)
      n
    end

    # "wrote", or the error that stopped the transaction.
    def transaction_outcome
      Db.exec("BEGIN")
      yield
      Db.exec("COMMIT")
      "wrote"
    rescue ActiveRecord::StatementInvalid => e
      Db.exec("ROLLBACK") if Db.current_dbh.in_txn
      "#{e.class.name}: #{e.message}"
    end

    # What `thread` sent when it was ready. A thread that ends or fails
    # before that is reported, not waited for: its error is raised here, or
    # what it answered is named.
    def ready(queue, thread, who)
      sent = queue.pop(timeout: READY)
      return sent unless sent.nil?
      raise "#{who} was not ready after #{READY} s" if thread.alive?
      raise "#{who} ended before it was ready: #{thread.value.inspect}"
    end

    # Inside a transaction that holds the lock or a read: the other one is
    # at its BEGIN while this one is open, then has GRACE to finish. Without
    # that the two would not overlap and the check would prove nothing.
    def let_the_other_begin(begins, done)
      raise "the other transaction never reached its BEGIN" if begins.pop(timeout: READY).nil?
      done.pop(timeout: GRACE)
    end

    # Lets a thread that waits on these queues go and waits for it to end:
    # whatever stopped the check, no thread is left holding a connection
    # when the database closes.
    def let_go(thread, *queues)
      queues.each { |queue| queue << true }
      thread.join
    rescue StandardError
      nil
    end

    def busy_timeout_ms(ms)
      Db.instance_variable_get(:@all).each do |conn|
        st = conn.raw.create_statement
        st.execute("PRAGMA busy_timeout=#{ms}")
        st.close
      end
    end

    # One transaction reads; another reads, writes and commits; the first
    # then writes. With the lock taken at the first write, the first one's
    # read is stale by then and its write fails at once.
    def a_transaction_that_read_first_still_writes
      has_read = Queue.new
      other_begins = Queue.new
      other_done = Queue.new
      first = Thread.new do
        Db.with_connection do
          transaction_outcome do
            count
            has_read << Db.current_dbh
            let_the_other_begin(other_begins, other_done)
            Db.exec("INSERT INTO begin_rows (body) VALUES ('read first')")
          end
        end
      end
      first_conn = nil
      other_conn = nil
      outcomes = nil
      begin
        first_conn = ready(has_read, first, "the transaction that reads first")
        other = Thread.new do
          Db.with_connection do
            other_conn = Db.current_dbh
            other_begins << true
            outcome = transaction_outcome do
              count
              Db.exec("INSERT INTO begin_rows (body) VALUES ('the other')")
            end
            other_done << true
            outcome
          end
        end
        outcomes = [first.value, other.value]
      ensure
        let_go(first, other_begins, other_done)
      end
      check("the two transactions hold one connection", !first_conn.equal?(other_conn))
      check("a transaction that read before another wrote: #{outcomes[0]}", outcomes[0] == "wrote")
      check("the transaction that wrote beside it: #{outcomes[1]}", outcomes[1] == "wrote")
      check("the two rows are not both there", count == 2)
    end

    # One transaction holds the write lock; another reads and then
    # writes. With the lock taken at the first write, SQLite does not let
    # a connection that has read wait for it.
    def a_transaction_waits_for_the_one_that_holds_the_lock
      Db.exec("DELETE FROM begin_rows")
      holds = Queue.new
      waiter_begins = Queue.new
      waiter_done = Queue.new
      holder = Thread.new do
        Db.with_connection do
          transaction_outcome do
            Db.exec("INSERT INTO begin_rows (body) VALUES ('holder')")
            holds << Db.current_dbh
            let_the_other_begin(waiter_begins, waiter_done)
          end
        end
      end
      holder_conn = nil
      waiter_conn = nil
      outcomes = nil
      begin
        holder_conn = ready(holds, holder, "the transaction that holds the lock")
        waiter = Thread.new do
          Db.with_connection do
            waiter_conn = Db.current_dbh
            waiter_begins << true
            outcome = transaction_outcome do
              count
              Db.exec("INSERT INTO begin_rows (body) VALUES ('waiter')")
            end
            waiter_done << true
            outcome
          end
        end
        outcomes = [holder.value, waiter.value]
      ensure
        let_go(holder, waiter_begins, waiter_done)
      end
      check("the two transactions hold one connection", !holder_conn.equal?(waiter_conn))
      check("the transaction that holds the lock: #{outcomes[0]}", outcomes[0] == "wrote")
      check("a transaction that reads, then writes behind another: #{outcomes[1]}", outcomes[1] == "wrote")
      check("the two rows are not both there", count == 2)
    end

    # A mode the caller names goes out as written: two deferred
    # transactions are open at once, neither waiting for the other.
    def a_mode_the_caller_names_is_kept
      opened = Queue.new
      close = Queue.new
      first = Thread.new do
        Db.with_connection do
          Db.exec("BEGIN DEFERRED TRANSACTION")
          opened << Db.current_dbh.in_txn
          close.pop
          Db.exec("ROLLBACK")
        end
      end
      begin
        check("a transaction begun with its own mode is not seen as open", ready(opened, first, "the first deferred transaction"))
        outcome = Thread.new do
          Db.with_connection do
            begin
              Db.exec("BEGIN DEFERRED TRANSACTION")
              Db.exec("ROLLBACK")
              "opened"
            rescue ActiveRecord::StatementInvalid => e
              "#{e.class.name}: #{e.message}"
            end
          end
        end.value
      ensure
        close << true
        first.join
      end
      check("a second deferred transaction beside an open one: #{outcome}", outcome == "opened")
    end

    # A bare BEGIN is one however it is spaced or cased: the lock is taken,
    # and a write on another connection waits for it and times out.
    def a_bare_begin_is_one_however_it_is_written
      [" begin ", "BEGIN TRANSACTION"].each do |written|
        holds = Queue.new
        release = Queue.new
        holder = Thread.new do
          Db.with_connection do
            Db.exec(written)
            holds << true
            release.pop
            Db.exec("ROLLBACK")
          end
        end
        outcome = nil
        begin
          ready(holds, holder, "the transaction begun with '#{written}'")
          outcome = Thread.new do
            Db.with_connection do
              begin
                Db.exec("INSERT INTO begin_rows (body) VALUES ('beside')")
                "wrote"
              rescue ActiveRecord::StatementTimeout
                "waited"
              end
            end
          end.value
        ensure
          let_go(holder, release)
        end
        check("a write beside a transaction begun with '#{written}' #{outcome}", outcome == "waited")
      end
    end

    # The wait is SQLite's busy timeout. When it passes, the BEGIN raises
    # and leaves nothing behind: no open transaction on a leased
    # connection, no connection pinned outside a lease.
    def a_begin_that_times_out_leaves_nothing_behind
      holds = Queue.new
      release = Queue.new
      holder = Thread.new do
        Db.with_connection do
          Db.exec("BEGIN")
          holds << true
          release.pop
          Db.exec("ROLLBACK")
        end
      end
      begin
        ready(holds, holder, "the transaction that holds the lock")
        timed_out_begins
      ensure
        release << true
        holder.join
      end
    end

    def timed_out_begins
      free_before = Db.instance_variable_get(:@free).size
      leased = Thread.new do
        Db.with_connection do
          conn = Db.current_dbh
          error = begin
            Db.exec("BEGIN")
            nil
          rescue ActiveRecord::StatementTimeout => e
            e
          end
          [error, conn.in_txn, count]
        end
      end.value
      check("a BEGIN behind a writer raises no StatementTimeout", leased[0].is_a?(ActiveRecord::StatementTimeout))
      check("a BEGIN that timed out left its connection in a transaction", !leased[1])
      check("the connection of a BEGIN that timed out no longer reads", leased[2] == 2)
      unleased = Thread.new do
        error = begin
          Db.exec("BEGIN")
          nil
        rescue ActiveRecord::StatementTimeout => e
          e
        end
        [error, Fiber[:db_txn_pin] == true, Fiber[:db_handle], Db.with_connection { count }]
      end.value
      check("a BEGIN outside a lease behind a writer raises no StatementTimeout", unleased[0].is_a?(ActiveRecord::StatementTimeout))
      check("a BEGIN outside a lease that timed out left its connection pinned", !unleased[1] && unleased[2].nil?)
      check("the thread of a BEGIN that timed out no longer reads", unleased[3] == 2)
      check("a BEGIN that timed out kept a connection", Db.instance_variable_get(:@free).size == free_before)
    end

    def run
      @checks = 0
      Dir.mktmpdir("jruby_transaction_begin") do |dir|
        Db.configure(File.join(dir, "begin.sqlite3"), pool_size: 4)
        begin
          Db.exec("CREATE TABLE begin_rows (id INTEGER PRIMARY KEY, body TEXT NOT NULL)")
          a_transaction_that_read_first_still_writes
          a_transaction_waits_for_the_one_that_holds_the_lock
          busy_timeout_ms(300)
          a_mode_the_caller_names_is_kept
          a_bare_begin_is_one_however_it_is_written
          a_begin_that_times_out_leaves_nothing_behind
          puts "jruby: a transaction takes the write lock when it begins (#{@checks} assertions) passed"
        ensure
          Db.close
        end
      end
    end
  end
end

JrubyTransactionBegin.run
