//! The CRuby overlay's job drain (`active_job_cruby.rb`): once
//! `config.ru` calls `ActiveJob.drain_in_background!`, a lowered
//! `perform_later` queues its work and returns, and a drain thread in
//! the same process runs it under its own Db lease. Checked: the caller
//! returns before a slow job finishes; every job enqueued from many
//! threads runs exactly once, off the callers' threads; a forked child
//! starts its own drain (threads do not survive fork); and the test
//! log stops growing while serving. Before any registration, jobs run
//! inline as the emitted test harness expects.

use std::path::{Path, PathBuf};
use std::process::Command;

#[test]
fn queued_jobs_run_on_a_drain_thread_per_process() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
LEASES = []
module Db
  def self.with_connection
    LEASES << Thread.current
    yield
  end
end
require_relative "runtime/ruby/active_job"
require_relative "runtime/spinel/thread_state"
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/active_job_cruby"

def wait_for(secs = 5)
  t0 = Time.now
  until yield
    raise "timed out" if Time.now - t0 > secs
    sleep 0.005
  end
end

raise "drain registered before serving" if ActiveJob.drain_registered
ActiveJob.record_performed("Before")
raise "test log not recorded" unless ActiveJob.performed == ["Before"]

ActiveJob.drain_in_background!
raise "drain not registered" unless ActiveJob.drain_registered

# The caller returns before a slow job finishes.
done = Queue.new
t0 = Time.now
ActiveJob.enqueue(-> { sleep 0.3; done << Thread.current; nil })
raise "enqueue blocked #{Time.now - t0}s" if Time.now - t0 > 0.1
ran_on = done.pop
raise "job ran on the caller's thread" if ran_on == Thread.current
raise "job ran outside a Db lease" unless LEASES.include?(ran_on)

# Many enqueuing threads: each job runs once, all on the drain thread.
seen = Queue.new
callers = 8.times.map do |t|
  Thread.new { 50.times { |i| ActiveJob.enqueue(-> { seen << [t, i, Thread.current]; nil }) } }
end
callers.each(&:join)
wait_for { seen.size == 400 }
sleep 0.05
raise "extra runs: #{seen.size}" unless seen.size == 400
got = []
got << seen.pop until seen.empty?
raise "duplicate or missing" unless got.map { |t, i, _| [t, i] }.uniq.size == 400
raise "ran on more than one thread" unless got.map(&:last).uniq == [ran_on]

# A raising job is one lost job, not a lost drain.
ActiveJob.enqueue(-> { raise "boom" })
after = Queue.new
ActiveJob.enqueue(-> { after << :ok; nil })
raise "drain died after a raise" unless after.pop == :ok

# Each job starts with an empty broadcast log: the drain thread is never
# a request, so nothing else would clear what its jobs broadcast.
sizes = Queue.new
3.times { ActiveJob.enqueue(-> { Broadcasts.log_append({ html: "x" }); sizes << Broadcasts.log.length; nil }) }
got_sizes = 3.times.map { sizes.pop }
raise "broadcast log grew across jobs: #{got_sizes.inspect}" unless got_sizes == [1, 1, 1]

# Serving: the test log no longer grows.
ActiveJob.record_performed("While serving")
raise "log grew while serving" unless ActiveJob.performed == ["Before"]

# A forked child (a Puma worker) drains in its own thread.
r, w = IO.pipe
pid = fork do
  r.close
  q = Queue.new
  ActiveJob.enqueue(-> { q << Process.pid; nil })
  w.puts(q.pop == Process.pid ? "child ok" : "child wrong")
  w.close
  exit!(0)
end
w.close
line = nil
th = Thread.new { line = r.gets }
th.join(5) or raise "child drain never ran"
Process.wait(pid)
raise "child: #{line.inspect}" unless line&.strip == "child ok"
puts "ALL OK"
"##;
    let out = Command::new("ruby")
        .arg("-e")
        .arg(script)
        .current_dir(root)
        .output()
        .expect("ruby is on PATH");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stdout.contains("ALL OK"),
        "job drain failed\n=== stdout ===\n{stdout}\n=== stderr ===\n{stderr}"
    );
    assert!(out.status.success(), "driver exited {:?}", out.status.code());
}

/// Payload jobs (`lower::job_payload`) take the same drain: enqueued
/// from many threads, each runs exactly once, in FIFO order with the
/// Proc jobs around it, and a forked child drains its own. The job
/// registry here is a hand-written stand-in for the generated one.
#[test]
fn payload_jobs_run_on_the_same_drain() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
require "json"
require "securerandom"
require "time"
module Db
  def self.with_connection
    yield
  end
end
require_relative "runtime/ruby/active_job"
require_relative "runtime/spinel/active_job_serialization"
require_relative "runtime/spinel/job_registry"
require_relative "runtime/spinel/thread_state"
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/active_job_cruby"

RAN = Queue.new
module JobRegistry
  def self.perform(job_class, args, job_data = nil)
    return false unless job_class == "CountJob"
    RAN << [ActiveJob::Arguments.int_at(args, 0), ActiveJob::Arguments.str_at(args, 1), Thread.current]
    true
  end
end

def payload(n, tag)
  ActiveJob::Payload.build("CountJob", "default",
    ActiveJob::Arguments.list([ActiveJob::Arguments.int(n), ActiveJob::Arguments.str(tag)]))
end

def wait_for(secs = 5)
  t0 = Time.now
  until yield
    raise "timed out" if Time.now - t0 > secs
    sleep 0.005
  end
end

ActiveJob.drain_in_background!

callers = 8.times.map do |t|
  Thread.new { 50.times { |i| ActiveJob.enqueue_payload(payload(t * 100 + i, "t#{t}")) } }
end
callers.each(&:join)
wait_for { RAN.size == 400 }
sleep 0.05
raise "extra runs: #{RAN.size}" unless RAN.size == 400
got = []
got << RAN.pop until RAN.empty?
raise "duplicate or missing" unless got.map(&:first).uniq.size == 400
raise "ran on the caller" if got.map(&:last).include?(Thread.current)
raise "argument lost" unless got.all? { |n, tag, _| tag == "t#{n / 100}" }

# FIFO across the two kinds.
ORDER_SEEN = Queue.new
module JobRegistry
  def self.perform(job_class, args, job_data = nil)
    return false unless job_class == "CountJob"
    ORDER_SEEN << "j#{ActiveJob::Arguments.int_at(args, 0)}"
    true
  end
end
ActiveJob.enqueue(-> { sleep 0.05; ORDER_SEEN << "p1"; nil })
ActiveJob.enqueue_payload(payload(2, "x"))
ActiveJob.enqueue(-> { ORDER_SEEN << "p3"; nil })
ActiveJob.enqueue_payload(payload(4, "x"))
seen = 4.times.map { ORDER_SEEN.pop }
raise "order #{seen.inspect}" unless seen == ["p1", "j2", "p3", "j4"]

# An unknown class and a raising payload are lost jobs, not a lost drain.
ActiveJob.enqueue_payload(ActiveJob::Payload.build("NopeJob", "default", "[]"))
ActiveJob.enqueue_payload(ActiveJob::Payload.build("CountJob", "default", "[{}]"))
after = Queue.new
ActiveJob.enqueue(-> { after << :ok; nil })
raise "drain died" unless after.pop == :ok

# A forked child drains payloads in its own thread.
r, w = IO.pipe
pid = fork do
  r.close
  q = Queue.new
  module JobRegistry
    def self.perform(job_class, args, job_data = nil)
      Q_CHILD << Process.pid
      true
    end
  end
  Q_CHILD = q
  ActiveJob.enqueue_payload(payload(1, "child"))
  w.puts(q.pop == Process.pid ? "child ok" : "child wrong")
  w.close
  exit!(0)
end
w.close
line = nil
th = Thread.new { line = r.gets }
th.join(5) or raise "child drain never ran"
Process.wait(pid)
raise "child: #{line.inspect}" unless line&.strip == "child ok"
puts "ALL OK"
"##;
    let out = Command::new("ruby")
        .arg("-e")
        .arg(script)
        .current_dir(root)
        .output()
        .expect("ruby is on PATH");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stdout.contains("ALL OK"),
        "payload drain failed\n=== stdout ===\n{stdout}\n=== stderr ===\n{stderr}"
    );
    assert!(out.status.success(), "driver exited {:?}", out.status.code());
}

/// A server can run the drain itself (falcon.rb makes it a task on the
/// worker's event loop): `start_drainer` hands the runner the drain loop
/// instead of starting a thread, later enqueues use that drain, and a
/// forked child, where no runner was given, falls back to a thread.
#[test]
fn a_server_supplied_runner_hosts_the_drain() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
module Db
  def self.with_connection
    yield
  end
end
require_relative "runtime/ruby/active_job"
require_relative "runtime/spinel/thread_state"
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/active_job_cruby"

ActiveJob.drain_in_background!
host = nil
ActiveJob.start_drainer { |work| host = Thread.new { Thread.current.name = "runner"; work.call } }
raise "runner was not given the drain" unless host
threads_before = Thread.list.size
ran = Queue.new
5.times { |i| ActiveJob.enqueue(-> { ran << [i, Thread.current.name]; nil }) }
got = 5.times.map { ran.pop }
raise "jobs did not run on the runner: #{got.inspect}" unless got.map(&:last).uniq == ["runner"]
raise "jobs out of order: #{got.inspect}" unless got.map(&:first) == [0, 1, 2, 3, 4]
raise "enqueue started another drain" unless Thread.list.size == threads_before
second = false
ActiveJob.start_drainer { |_| second = true }
raise "a second start_drainer replaced the drain" if second

r, w = IO.pipe
pid = fork do
  r.close
  q = Queue.new
  ActiveJob.enqueue(-> { q << Thread.current.name; nil })
  w.puts(q.pop == "runner" ? "child used the parent's runner" : "child ok")
  w.close
  exit!(0)
end
w.close
line = nil
th = Thread.new { line = r.gets }
th.join(5) or raise "child drain never ran"
Process.wait(pid)
raise "child: #{line.inspect}" unless line&.strip == "child ok"
puts "ALL OK"
"##;
    let out = Command::new("ruby")
        .arg("-e")
        .arg(script)
        .current_dir(root)
        .output()
        .expect("ruby is on PATH");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stdout.contains("ALL OK"),
        "runner-hosted drain failed\n=== stdout ===\n{stdout}\n=== stderr ===\n{stderr}"
    );
    assert!(out.status.success(), "driver exited {:?}", out.status.code());
}

/// A thread started inside a request does not use the request's query
/// cache (the CRuby shim, `runtime/spinel/db_cruby.rb`). Fiber storage is
/// copied into a thread started from a fiber, so the drain thread, which
/// the first job a request enqueues starts, held that request's cache Hash
/// for the life of the process: each job's read was answered from it, and
/// only the drain thread's own writes emptied it. Rails keeps the query
/// cache per thread. With the real shim on a scratch SQLite file: a thread
/// the request starts has no cache on, and a job drained after another
/// connection changed a row reads the new value. A write is another matter:
/// one made by a fiber or a thread the request starts still empties the
/// cache the request reads through, as it did before.
#[test]
fn a_thread_a_request_starts_does_not_read_its_query_cache() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
module ActiveRecord
  class ActiveRecordError < StandardError
  end
  class StatementInvalid < ActiveRecordError
  end
end
require_relative "runtime/ruby/active_record/connection_pool"
require_relative "runtime/spinel/db_cruby"
require_relative "runtime/ruby/active_job"
require_relative "runtime/spinel/thread_state"
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/active_job_cruby"

path = ARGV[0]
Db.configure(path)
Db.with_connection do
  Db.exec("CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT)")
  Db.exec("INSERT INTO notes (id, body) VALUES (1, 'old')")
end

def read_body
  stmt = Db.prepare("SELECT body FROM notes WHERE id = 1")
  Db.step?(stmt) ? Db.column_text(stmt, 0) : nil
ensure
  Db.finalize(stmt) if stmt
end

ActiveJob.drain_in_background!
seen = Queue.new

# A request, as `Main.dispatch_core` runs one: its query cache on; it reads
# the row, starts a thread, and enqueues the first job, which starts the
# drain thread.
Db.query_cache_begin
in_request = Db.with_connection { read_body }
started_inside = Thread.new { Db.query_cache_enabled? }.value
ActiveJob.enqueue(-> { seen << read_body; nil })
first = seen.pop(timeout: 10) || raise("the first job answered nothing")
# A write is not asked who owns the cache: a fiber and a thread the request
# starts still empty the cache the request reads through.
Fiber.new { Db.with_connection { Db.exec("UPDATE notes SET body = 'mid' WHERE id = 1") } }.resume
after_fiber = Db.with_connection { read_body }
Thread.new { Db.with_connection { Db.exec("UPDATE notes SET body = 'late' WHERE id = 1") } }.join
after_thread = Db.with_connection { read_body }
Db.query_cache_end

# Another request's thread changes the row on its own connection.
Thread.new { Db.with_connection { Db.exec("UPDATE notes SET body = 'new' WHERE id = 1") } }.join

ActiveJob.enqueue(-> { seen << read_body; nil })
second = seen.pop(timeout: 10) || raise("the job after the change answered nothing")
puts "PROBE in_request=#{in_request} started_inside_cache=#{started_inside} first=#{first} second=#{second} " \
     "after_fiber=#{after_fiber} after_thread=#{after_thread}"
raise "a thread started inside the request has its query cache on" if started_inside
raise "the first job read #{first.inspect}, want 'old'" unless first == "old"
raise "after a fiber's write the request read #{after_fiber.inspect}, want 'mid'" unless after_fiber == "mid"
raise "after a thread's write the request read #{after_thread.inspect}, want 'late'" unless after_thread == "late"
raise "a job after the change read #{second.inspect}, want 'new'" unless second == "new"
puts "ALL OK"
"##;
    let base = option_env!("CARGO_TARGET_TMPDIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("roundhouse-job-qcache-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("notes.sqlite3");
    let _ = std::fs::remove_file(&db);
    let out = Command::new("ruby")
        .arg("-e")
        .arg(script)
        .arg(&db)
        .current_dir(root)
        .output()
        .expect("ruby is on PATH");
    let _ = std::fs::remove_dir_all(&dir);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stdout.contains("ALL OK"),
        "query cache across threads\n=== stdout ===\n{stdout}\n=== stderr ===\n{stderr}"
    );
    assert!(out.status.success(), "driver exited {:?}", out.status.code());
}

/// A job does not run inside the transaction its drain thread was started
/// in (the CRuby shim, `runtime/spinel/db_cruby.rb`). The first enqueue of
/// a process starts the drain thread. When that enqueue ran inside a
/// transaction (an `after_create` callback's `perform_later`, for a job
/// that does not ask to wait for the commit), the thread copied the
/// transaction's depth with the rest of the fiber storage, and every job
/// after it ran at depth 1 on a connection with no transaction open. With
/// the real shim on a scratch SQLite file: the first job and a later one
/// both run at depth 0.
#[test]
fn a_job_does_not_run_inside_the_transaction_that_started_the_drain() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
module ActiveRecord
  class ActiveRecordError < StandardError
  end
  class StatementInvalid < ActiveRecordError
  end
end
require_relative "runtime/ruby/active_record/connection_pool"
require_relative "runtime/spinel/db_cruby"
require_relative "runtime/ruby/active_job"
require_relative "runtime/spinel/thread_state"
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/active_job_cruby"

path = ARGV[0]
Db.configure(path)
Db.with_connection { Db.exec("CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT)") }

ActiveJob.drain_in_background!
seen = Queue.new

# A request that enqueues its first job from inside its transaction, as
# `ActiveRecord::Base.transaction` opens one (connection.rb): the enqueue
# starts the drain thread there.
Db.with_connection do
  Db.exec("BEGIN")
  Db._txn_depth = 1
  Db.exec("INSERT INTO notes (id, body) VALUES (1, 'request')")
  ActiveJob.enqueue(-> { seen << Db._txn_depth; nil })
  Db._txn_depth = 0
  Db.exec("COMMIT")
end
first = seen.pop(timeout: 10) || raise("the job enqueued inside the transaction answered nothing")

ActiveJob.enqueue(-> { seen << Db._txn_depth; nil })
later = seen.pop(timeout: 10) || raise("the later job answered nothing")
puts "PROBE first_job_depth=#{first} later_job_depth=#{later}"
raise "the first job ran at transaction depth #{first}, want 0" unless first == 0
raise "a later job ran at transaction depth #{later}, want 0" unless later == 0
puts "ALL OK"
"##;
    let base = option_env!("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("roundhouse-job-txn-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("notes.sqlite3");
    let _ = std::fs::remove_file(&db);
    let out = Command::new("ruby")
        .arg("-e")
        .arg(script)
        .arg(&db)
        .current_dir(root)
        .output()
        .expect("ruby is on PATH");
    let _ = std::fs::remove_dir_all(&dir);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stdout.contains("ALL OK"),
        "transaction depth across threads\n=== stdout ===\n{stdout}\n=== stderr ===\n{stderr}"
    );
    assert!(
        out.status.success(),
        "driver exited {:?}",
        out.status.code()
    );
}
