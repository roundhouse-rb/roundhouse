//! A job object the app enqueues itself: `ReportJob.new(1).enqueue(wait: 60)`
//! answers the job or false, places it by `set`'s options, runs the enqueue
//! callbacks, and queues what `perform_later` would. The expected lines are
//! Rails 8.1.4's for the same calls (activejob, `:solid_queue`).

use super::emit_and_run;
use roundhouse::project::BuildTarget;

const PLAIN: &str = r##"class PlainJob < ApplicationJob
  queue_as :low
  def perform(n, label: "d")
    Trail.add("p#{n}#{label}")
  end
end
"##;

const HOOKED: &str = r##"class HookedJob < ApplicationJob
  before_enqueue :b1
  around_enqueue { |job, blk| Trail.add("ar in"); blk.call; Trail.add("ar out") }
  after_enqueue { |job| Trail.add("after #{job.arguments.first} #{job.successfully_enqueued?}") }
  before_enqueue { throw :abort if arguments.first == 0 }
  before_enqueue :never, if: :off?
  def b1
    Trail.add("b1")
  end
  def never
    Trail.add("never")
  end
  def off?
    false
  end
  def perform(n)
    Trail.add("h#{n}")
  end
end
"##;

/// A subclass over its parent's callbacks, a job with its own adapter, and one enqueued after commit.
const SUB: &str = r##"class BaseHookJob < ApplicationJob
  after_enqueue -> { Trail.add("base after") }
  def perform(s, flag:, note: "n")
    Trail.add("#{self.class.name} #{s} #{flag} #{note}")
  end
end
class SubJob < BaseHookJob
  queue_as :sub
  before_enqueue(prepend: true) { |job| Trail.add("sub before #{job.queue_name}") }
  around_enqueue do |job, block|
    block.call if job.arguments.first != "skip"
  end
  def perform(s, flag:, note: "n")
    super
  end
end
class InlineJob < ApplicationJob
  self.queue_adapter = :inline
  def perform(t)
    Trail.add("inline #{t.class.name}")
  end
end
"##;

const REC: &str = r##"class RecJob < ApplicationJob
  before_enqueue :note, unless: -> { arguments.size > 1 }
  self.enqueue_after_transaction_commit = true
  def perform(article, at)
    Trail.add("rec #{article.title}")
  end
  private
  def note
    Trail.add("note")
  end
end
"##;

const KICK2: &str = r##"class Kick2
  def self.go
    a = Article.create!(title: "T", body: "long enough body")
    job = RecJob.new(a, 5)
    Article.transaction do
      job.enqueue
      Trail.add("in tx")
    end
    job
  end
  def self.subs
    [SubJob.new("a", flag: true, note: "z").enqueue, SubJob.new("skip", flag: false).enqueue]
  end
  def self.inline = InlineJob.new(Time.at(0)).enqueue
  def self.later = SubJob.set(queue: "other").perform_later("pl", flag: true)
end
"##;

const TRAIL: &str = r##"class Trail
  LOG = [""]
  def self.add(s)
    LOG << s
    nil
  end
  def self.take
    got = LOG.dup
    LOG.clear
    got
  end
end
"##;

const KICK: &str = r##"class Kick
  def self.go
    HookedJob.perform_later(1)
  end
  def self.halted
    HookedJob.perform_later(0)
  end
  def self.later
    HookedJob.set(wait: 60, queue: "z").perform_later(2)
  end
  def self.inst(n = 1)
    HookedJob.new(n).enqueue(wait: 5.minutes)
  end
  def self.job(n = 1)
    HookedJob.new(n)
  end
  def self.plain(n = 1)
    PlainJob.new(n, label: "x")
  end
  def self.plain_default(n = 1)
    PlainJob.new(n)
  end
end
"##;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("app/jobs/plain_job.rb", PLAIN)
        .write("app/jobs/hooked_job.rb", HOOKED)
        .write("app/models/trail.rb", TRAIL)
        .write("app/models/kick.rb", KICK)
        .write("app/jobs/base_hook_job.rb", SUB)
        .write("app/jobs/rec_job.rb", REC)
        .write("app/models/kick2.rb", KICK2)
}

const SCRIPT: &str = r##"def show(l, v)
  puts l + ": " + v.inspect
end
ActiveJob.register_drain
Trail.take
j = Kick.plain
show "before", [j.successfully_enqueued?, j.job_id.size, j.queue_name, j.scheduled_at, j.priority, j.executions, j.provider_job_id, j.arguments]
r = j.enqueue
show "same", r.equal?(j)
show "after", [j.successfully_enqueued?, j.enqueue_error, ActiveJob.pending_count]
id = j.job_id
j.enqueue(queue: :fast, priority: 5)
show "again", [j.job_id == id, j.queue_name, j.priority, ActiveJob::PENDING_QUEUES]
j = Kick.plain_default(2)
r = j.enqueue(wait: 60)
show "wait", [r.equal?(j), (j.scheduled_at - Time.now).round, ActiveJob::SCHEDULED_QUEUES]
j = Kick.plain_default(3)
j.enqueue(wait_until: Time.now + 3600, queue: "q")
show "wait_until", [(j.scheduled_at - Time.now).round, ActiveJob::SCHEDULED_QUEUES]
j = Kick.plain_default(3).set(queue: :s, priority: 2)
show "set", [j.enqueue.equal?(j), j.queue_name, j.priority]
show "drain", [ActiveJob.drain, Trail.take]
j = Kick.job(1)
r = j.enqueue
show "hooked", [r.equal?(j), Trail.take, ActiveJob.pending_count]
j = Kick.job(0)
r = j.enqueue
show "aborted", [r, j.successfully_enqueued?, Trail.take, ActiveJob.pending_count]
Kick.halted
show "pl aborted", [Trail.take, ActiveJob.pending_count]
Kick.go
show "pl ok", [Trail.take, ActiveJob.pending_count]
n = ActiveJob::SCHEDULED.length
Kick.later
show "pl later", [Trail.take, ActiveJob::SCHEDULED.length - n, ActiveJob::SCHEDULED_QUEUES.last]
j = Kick.job(1)
j.arguments = [0]
show "args=", [j.enqueue, j.arguments]
Trail.take
show "ran", [ActiveJob.drain, Trail.take]
ActiveJob.enqueue_without_running
j = Kick.plain(9)
show "held", [j.enqueue.equal?(j), ActiveJob::HELD_NAMES]
ActiveJob.perform_held([])
show "held ran", Trail.take
ActiveJob.run_enqueued
Kick2.inline
show "inline", [Trail.take, ActiveJob.pending_count]
j = Kick2.go
show "tx", [Trail.take, j.successfully_enqueued?, ActiveJob.pending_count]
a, b = Kick2.subs
show "subs", [a.class.name, b, Trail.take]
Kick2.later
show "later", Trail.take
show "drain", [ActiveJob.drain, Trail.take]
n = ActiveJob.pending_count
begin
  Article.transaction do
    Kick2.go
    raise ArgumentError, "back out"
  end
rescue ArgumentError
end
show "rolled back", ActiveJob.pending_count - n
"##;

/// The app's own drain thread, started by the first enqueue, would race the script for the jobs.
const NO_DRAIN_THREAD: &str = "ActiveJob.instance_variable_set(:@drain_pid, Process.pid)\nActiveJob.instance_variable_set(:@wake, Thread::Queue.new)\n";

const EXPECTED: &str = r##"before: [false, 36, "low", nil, nil, 0, nil, [1, {label: "x"}]]
same: true
after: [true, nil, 1]
again: [true, "fast", 5, ["low", "fast"]]
wait: [true, 60, ["low"]]
wait_until: [3600, ["low", "q"]]
set: [true, "s", 2]
drain: [3, ["p1x", "p1x", "p3d"]]
hooked: [true, ["b1", "ar in", "after 1 true", "ar out"], 1]
aborted: [false, false, ["b1", "ar in", "ar out"], 1]
pl aborted: [["b1", "ar in", "ar out"], 1]
pl ok: [["b1", "ar in", "after 1 true", "ar out"], 2]
pl later: [["b1", "ar in", "after 2 true", "ar out"], 1, "z"]
args=: [false, [0]]
ran: [2, ["h1", "h1"]]
held: [true, ["PlainJob"]]
held ran: ["p9x"]
inline: [["inline Time"], 0]
tx: [["in tx"], true, 1]
subs: ["SubJob", false, ["sub before sub", "base after", "sub before sub", "base after"]]
later: ["sub before other", "base after"]
drain: [3, ["rec T", "SubJob a true z", "SubJob pl true n"]]
rolled back: 0
"##;

#[test]
fn a_job_object_is_enqueued_as_rails_does_on_ruby() {
    let run = app().run_ruby(&format!("{NO_DRAIN_THREAD}{SCRIPT}"));
    run.assert_passes();
    assert!(run.stdout.contains(EXPECTED), "{}", run.stdout);
}

/// Spinel reads a payload back by the types the app's calls pass, so arguments of others are refused at the enqueue.
#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_job_object_is_enqueued_as_rails_does_on_spinel() {
    let refused = "begin\n  PlainJob.new(\"s\").enqueue\n  show \"text for a number\", \"queued\"\nrescue ActiveJob::SerializationError => e\n  show \"text for a number\", e.class.name\nend\n";
    let run = app().run_spinel_with_db(&format!("{SCRIPT}{refused}"));
    run.assert_passes();
    assert!(run.stdout.contains(EXPECTED), "{}", run.stdout);
    assert!(run.stdout.contains("text for a number: \"ActiveJob::SerializationError\""), "{}", run.stdout);
}

fn read(tree: &std::path::Path, path: &str) -> Option<String> {
    std::fs::read_to_string(tree.join(path)).ok()
}

#[test]
fn an_app_that_enqueues_no_job_object_ships_none_of_it() {
    for target in [BuildTarget::Ruby, BuildTarget::Spinel] {
        let (tree, errors) = emit_and_run::real_blog()
            .write("app/jobs/plain_job.rb", PLAIN)
            .write("app/models/trail.rb", TRAIL)
            .write("app/models/kick.rb", "class Kick\n  def self.go\n    PlainJob.perform_later(1)\n  end\nend\n")
            .emit(target);
        assert!(errors.is_empty(), "{errors:?}");
        assert!(read(&tree, "runtime/active_job_enqueue.rb").is_none());
        assert!(!read(&tree, "boot.rb").unwrap().contains("active_job_enqueue"));
    }
}

/// CRuby and JRuby replay the declarations, so the methods written from them are Spinel's alone.
#[test]
fn only_spinel_carries_the_callback_methods() {
    for (target, carried) in [(BuildTarget::Spinel, true), (BuildTarget::Ruby, false), (BuildTarget::Jruby, false)] {
        let (tree, errors) = app().emit(target);
        assert!(errors.is_empty(), "{errors:?}");
        let job = read(&tree, "app/models/hooked_job.rb").expect("hooked_job.rb");
        assert_eq!(job.contains("_run_enqueue_callbacks"), carried, "{target:?}: {job}");
        assert_eq!(job.contains("before_enqueue"), !carried, "{target:?}: {job}");
    }
}

fn messages(overlay: emit_and_run::Overlay, target: BuildTarget, needle: &str) -> Vec<String> {
    overlay.emit_with_app(target).2.into_iter().filter(|d| d.message.contains(needle)).map(|d| format!("{:?}: {}", d.severity, d.message)).collect()
}

#[test]
fn a_job_object_no_payload_carries_is_refused_on_spinel() {
    let overlay = || app().write("app/models/kick.rb", "class Kick\n  def self.go\n    PlainJob.new({ a: 1 }).enqueue\n  end\nend\n");
    let refused = messages(overlay(), BuildTarget::Spinel, "can't be written as an ActiveJob payload");
    assert!(matches!(&refused[..], [one] if one.starts_with("Error") && one.contains("PlainJob")), "{refused:?}");
    // CRuby keeps the live arguments.
    let run = overlay().run_ruby("ActiveJob.register_drain\nKick.go\nActiveJob.drain\nputs Trail::LOG.last\n");
    run.assert_passes();
    assert!(run.stdout.contains("p{a: 1}d"), "{}", run.stdout);
}

#[test]
fn a_callback_that_is_not_read_stays_ledgered() {
    let job = "class HookedJob < ApplicationJob\n  around_enqueue { |job| Trail.add(\"in\") }\n  def perform(n)\n    nil\n  end\nend\n";
    let mut dropped = app().write("app/jobs/hooked_job.rb", job).emit_warnings(BuildTarget::Spinel);
    dropped.retain(|d| d.message.contains("`around_enqueue` in the body of `HookedJob`"));
    assert_eq!(dropped.len(), 1, "{dropped:?}");
}

#[test]
fn a_strict_target_and_sidekiq_refuse_a_job_object() {
    let rust = messages(app(), BuildTarget::Rust, "ActiveJob::Base job fields");
    assert!(!rust.is_empty() && rust.iter().all(|m| m.starts_with("Error")), "{rust:?}");
    let sidekiq = app().edit("config/environments/production.rb", "  config.active_job.queue_adapter = :solid_queue\n", "  config.active_job.queue_adapter = :sidekiq\n");
    let refused = messages(sidekiq, BuildTarget::Ruby, "does not");
    assert!(refused.iter().any(|m| m.starts_with("Error") && m.contains("ActiveJob::Base#enqueue")), "{refused:?}");
}

/// A keyword whose default is nil, given and left out, and a callback a subclass names again. The answers are Rails 8.1.4's.
const NIL_KEYWORDS: &str = r##"
ActiveJob.register_drain
NilKick.go
ActiveJob.drain
got = Trail.take
raise got.inspect unless got == ["", "mark", "mark", "mark", "mark", "mark", "mark", "1 nil 3", "2 \"x\" 3", "3 nil 3", "4 nil 3", "5 \"y\" 4", "6 nil 3"]
"##;

fn nil_keywords() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("app/models/trail.rb", TRAIL)
        .write("app/jobs/marked_job.rb", "class MarkedJob < ApplicationJob\n  before_enqueue :mark\n  def mark = Trail.add(\"mark\")\n  def perform(n, note: nil, size: 3)\n    Trail.add(\"#{n} #{note.inspect} #{size}\")\n  end\nend\n")
        .write("app/jobs/again_job.rb", "class AgainJob < MarkedJob\n  before_enqueue :mark\n  def perform(n, note: nil, size: 3)\n    super\n  end\nend\n")
        .write("app/models/nil_kick.rb", "class NilKick\n  def self.go\n    AgainJob.perform_later(1)\n    AgainJob.perform_later(2, note: \"x\")\n    AgainJob.new(3).enqueue\n    AgainJob.new(4, note: nil).enqueue\n    AgainJob.new(5, note: \"y\", size: 4).enqueue\n    AgainJob.perform_later(6, note: nil)\n  end\nend\n")
}

#[test]
fn a_nil_keyword_default_and_a_callback_named_twice_are_as_in_rails() {
    nil_keywords().run_ruby(NIL_KEYWORDS).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_nil_keyword_default_and_a_callback_named_twice_are_as_in_rails_on_spinel() {
    nil_keywords().run_spinel_with_db(NIL_KEYWORDS).assert_passes();
}

#[test]
fn a_subclass_callback_that_is_not_read_is_reported_beside_its_parents() {
    let app = nil_keywords().write("app/jobs/again_job.rb", "class AgainJob < MarkedJob\n  around_enqueue { |_job| nil }\nend\n");
    let dropped = app.emit_warnings(BuildTarget::Spinel);
    assert!(dropped.iter().any(|d| d.message.contains("`around_enqueue` in the body of `AgainJob`")), "{dropped:?}");
}
