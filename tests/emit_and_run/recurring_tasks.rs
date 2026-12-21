use super::emit_and_run;

/// Solid Queue's recurring tasks (`config/recurring.yml`) run in process:
/// the server starts them (`Rails.application.start_recurring_tasks`)
/// and each enqueues its job whenever its schedule comes round, on the
/// multiples of its period, as Solid Queue's cron line fires. Before,
/// no task ran at all: auction-rails' sweep for auctions whose own close
/// job was lost never ran.
#[test]
fn a_recurring_task_enqueues_its_job_each_time_it_comes_round() {
    app().run_test(TEST).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_recurring_task_enqueues_its_job_each_time_it_comes_round_on_spinel() {
    app().run_spin_test("test/recurring_tasks_test.rb").assert_passes();
}

// The emit writes every test file under `test/models/`.
const TEST: &str = "test/models/recurring_tasks_test.rb";

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/jobs/tick_job.rb",
            r##"class TickJob < ApplicationJob
  def perform(mark)
    article = Article.order(:id).first
    article.update!(title: article.title + mark)
  end
end
"##,
        )
        .write(
            "config/recurring.yml",
            r##"test:
  tick:
    class: TickJob
    queue: default
    args: [ "+" ]
    schedule: every 30 seconds
production:
  tock:
    class: TickJob
    args: "-"
    schedule: every hour
"##,
        )
        .write(
            TEST,
            r##"require "test_helper"

class RecurringTasksTest < ActiveSupport::TestCase
  test "a recurring task enqueues its job each time it comes round" do
    article = Article.order(:id).first
    title = article.title
    # Leave the test adapter for the queue the server drains.
    ActiveJob.run_enqueued
    ActiveJob.register_drain
    # From the start of a 30-second period (within its first second), so
    # each travel below crosses exactly one of the task's times.
    now = Time.now
    base = now + (30 - now.to_i % 30)
    travel_to base do
      Rails.application.start_recurring_tasks
      assert_equal 0, ActiveJob.promote_due
    end
    travel_to base + 31 do
      assert_equal 1, ActiveJob.promote_due
      assert_equal 1, ActiveJob.drain
    end
    assert_equal title + "+", article.reload.title
    # It came round again, 30 seconds on, and only the test section's task ran.
    travel_to base + 61 do
      assert_equal 1, ActiveJob.promote_due
      assert_equal 1, ActiveJob.drain
    end
    assert_equal title + "++", article.reload.title
    # A drain that comes late fires once, and skips the times it missed.
    travel_to base + 300 do
      assert_equal 1, ActiveJob.promote_due
      assert_equal 1, ActiveJob.drain
      assert_equal 0, ActiveJob.promote_due
    end
    assert_equal title + "+++", article.reload.title
    # Recurring tasks wait on no queue.
    ActiveJob.clear_queue("")
    ActiveJob.enqueue_without_running
  end
end
"##,
        )
}
