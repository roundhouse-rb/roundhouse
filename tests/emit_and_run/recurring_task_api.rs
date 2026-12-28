//! `SolidQueue.schedule_recurring_task` and `SolidQueue.unschedule_recurring_task`
//! (issue #649's `widget.rb`) write and remove the gem's own record. The
//! expected answers are solid_queue 1.7.2's under Rails 8.1.4.

use super::emit_and_run;
use super::solid_queue_worker_contract as solid_queue_worker;

const WIDGET: &str = r##"class Widget < ApplicationRecord
  def task_key = "widget:#{id}"

  def schedule_tick!
    return if SolidQueue::RecurringTask.dynamic.exists?(key: task_key)

    SolidQueue.schedule_recurring_task(task_key, class: "WidgetTickJob", args: [id], schedule: "every hour")
  end

  def unschedule_tick! = SolidQueue.unschedule_recurring_task(task_key)

  def tick_failed?
    SolidQueue::Job.includes(:failed_execution).find_by(active_job_id: "widget-#{id}")&.failed_execution.present?
  end
end
"##;

const TICK: &str = "class WidgetTickJob < ApplicationJob\n  def perform(widget_id)\n    Widget.find_by(id: widget_id)&.touch\n  end\nend\n";

/// Not fugit itself, which brings tzinfo into the build: what RecurringTask asks of it.
const FUGIT: &str = r##"module Fugit
  class Cron
    attr_reader :original, :zone

    def initialize(original)
      @original = original
      @zone = nil
    end

    def to_cron_s
      "0 * * * *"
    end

    def next_time(from = Time.now)
      Time.at((from.to_i / 3600 + 1) * 3600)
    end

    def previous_time(from = Time.now)
      Time.at(from.to_i / 3600 * 3600)
    end
  end

  def self.parse(text, multi: nil)
    text.start_with?("every ") ? Cron.new(text) : nil
  end
end
"##;

fn app() -> emit_and_run::Overlay {
    let lock = std::fs::read_to_string(roundhouse::fixtures::real_blog().join("Gemfile.lock")).unwrap();
    let fugit = lock.lines().find_map(|l| l.strip_prefix("    fugit (")).and_then(|v| v.strip_suffix(')')).expect("the fixture locks fugit").to_string();
    solid_queue_worker::app()
        .write(&format!("vendor/bundle/ruby/3.4.0/gems/fugit-{fugit}/lib/fugit.rb"), FUGIT)
        .edit("db/schema.rb", "  add_foreign_key", "  create_table \"widgets\", force: :cascade do |t|\n    t.timestamps\n  end\n\n  add_foreign_key")
        .write("app/models/widget.rb", WIDGET)
        .write("app/jobs/widget_tick_job.rb", TICK)
}

const SCRIPT: &str = r##"def show(l, v)
  puts l + ": " + v.inspect
end
ActiveJob.register_drain
w = Widget.create!
w.schedule_tick!
w.schedule_tick!
show "count", SolidQueue::RecurringTask.dynamic.count
t = SolidQueue::RecurringTask.last
show "task", [t.key, t.schedule, t.command, t.class_name, t.arguments, t.queue_name, t.priority, t.static, t.description]
show "failed", w.tick_failed?
r = w.unschedule_tick!
show "unsched", [r.class.name, r.key, r.destroyed?]
show "after", SolidQueue::RecurringTask.dynamic.count
begin
  w.unschedule_tick!
rescue ActiveRecord::RecordNotFound => e
  show "missing", e.class.name
end
w.schedule_tick!
t = SolidQueue::RecurringTask.last
j = t.enqueue(at: Time.now)
show "fired", [j.class.name, j.successfully_enqueued?, SolidQueue::Job.last.arguments["arguments"], SolidQueue::Job.count]
show "again", t.enqueue(at: Time.at(1_800_000_000)).successfully_enqueued?
show "dup", t.enqueue(at: Time.at(1_800_000_000))
show "drain", ActiveJob.drain
show "finished", [SolidQueue::Job.where.not(finished_at: nil).count, SolidQueue::FailedExecution.count]
"##;

const EXPECTED: &str = r##"count: 1
task: ["widget:1", "every hour", nil, "WidgetTickJob", [1], nil, nil, false, nil]
failed: false
unsched: ["SolidQueue::RecurringTask", "widget:1", true]
after: 0
missing: "ActiveRecord::RecordNotFound"
fired: ["WidgetTickJob", true, [1], 1]
again: true
dup: false
drain: 2
finished: [2, 0]
"##;

#[test]
fn a_dynamic_recurring_task_is_scheduled_once_and_removed_on_ruby() {
    // CRuby loads the gem itself, from the first of `RUBYLIB` that has it.
    let lib = super::scratch::dir("recurring_task_api_fugit");
    std::fs::write(lib.join("fugit.rb"), FUGIT).unwrap();
    let run = app().run_ruby_env(SCRIPT, &[("RAILS_ENV", "production"), ("RUBYLIB", lib.to_str().unwrap())]);
    run.assert_passes();
    assert!(run.stdout.contains(EXPECTED), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_dynamic_recurring_task_is_scheduled_once_and_removed_on_spinel() {
    let run = app().run_spinel_with_db_env(SCRIPT, &[("RAILS_ENV", "production")]);
    run.assert_passes();
    assert!(run.stdout.contains(EXPECTED), "{}", run.stdout);
}

/// The two calls alone, with no `SolidQueue::` anywhere in the app, still bring the gem's records in.
#[test]
fn an_app_that_only_schedules_carries_the_records() {
    let only = WIDGET.replace("    return if SolidQueue::RecurringTask.dynamic.exists?(key: task_key)\n\n", "").replace("    SolidQueue::Job.includes(:failed_execution).find_by(active_job_id: \"widget-#{id}\")&.failed_execution.present?\n", "    false\n");
    assert!(!only.contains("SolidQueue::"), "{only}");
    let errors = app().remove("app/models/queue_stats.rb").write("app/models/widget.rb", &only).check_errors();
    assert!(errors.is_empty(), "{errors:#?}");
}

#[test]
fn a_task_a_scheduler_would_poll_for_is_ledgered() {
    let polled = "production:\n  scheduler:\n    dynamic_tasks_enabled: true\n";
    let ledgered = |queue: &str| app().write("config/queue.yml", queue).ingest_warnings().iter().filter(|w| w.contains("no solid_queue scheduler runs")).count();
    assert_eq!([ledgered(polled), ledgered("production:\n  scheduler:\n    dynamic_tasks_enabled: false\n")], [1, 0]);
}

/// Without the gem's source the constant is refused, as before.
#[test]
fn without_the_gem_the_call_stays_refused() {
    let errors = app()
        .edit("config/environments/production.rb", "config.active_job.queue_adapter = :solid_queue", "config.active_job.queue_adapter = :async")
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("schedule_recurring_task") || e.contains("SolidQueue")), "{errors:#?}");
}
