use super::emit_and_run;

/// `set(wait:/wait_until:).perform_later` schedules the job for its time,
/// as Rails' queue adapters do with `enqueue_at`. The in-process queue
/// held no time and ran it as soon as it drained, so a job rescheduling
/// itself for later (auction-rails' `CloseAuctionJob`) ran early again
/// and again; and `self.class.set(...)`, its way of naming itself, was
/// neither folded nor defined.
///
/// Under the `:test` adapter (an `ActiveJob::TestCase`, which had no
/// harness) the job is held with its time: `assert_enqueued_with(at:)`
/// matches it within a second, as Rails does, and `perform_enqueued_jobs`
/// runs it.
#[test]
fn a_scheduled_job_is_held_with_its_time_under_the_test_adapter() {
    app().run_test(TEST_ADAPTER).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_scheduled_job_is_held_with_its_time_under_the_test_adapter_on_spinel() {
    app().run_spin_test("test/title_stamp_job_test.rb").assert_passes();
}

/// The queue the server drains holds a scheduled job until it is due,
/// then runs it, as `Main.job_loop` and the CRuby drain thread do: they
/// release what is due (`ActiveJob.promote_due`) and drain.
#[test]
fn the_in_process_queue_runs_a_scheduled_job_once_it_is_due() {
    app().run_test(QUEUE).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn the_in_process_queue_runs_a_scheduled_job_once_it_is_due_on_spinel() {
    app().run_spin_test("test/scheduled_queue_test.rb").assert_passes();
}

// The emit writes every test file under `test/models/`.
const TEST_ADAPTER: &str = "test/models/title_stamp_job_test.rb";
const QUEUE: &str = "test/models/scheduled_queue_test.rb";

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/jobs/title_stamp_job.rb",
            r##"class TitleStampJob < ApplicationJob
  def perform(article)
    due = article.created_at + 1.hour
    if due.future?
      self.class.set(wait_until: due).perform_later(article)
    else
      article.update!(title: article.title + " (stamped)")
    end
  end
end
"##,
        )
        .write(
            TEST_ADAPTER,
            r##"require "test_helper"

class TitleStampJobTest < ActiveJob::TestCase
  test "run early, the job reschedules itself for its time" do
    article = articles(:one)
    assert_enqueued_with(job: TitleStampJob, at: article.created_at + 1.hour) do
      TitleStampJob.perform_now(article)
    end
    assert_not article.reload.title.end_with?("(stamped)")
  end

  test "a job the block's own run reschedules matches its time" do
    article = articles(:one)
    due = article.created_at + 1.hour
    TitleStampJob.set(wait_until: due).perform_later(article)
    # Running the held job removes it, and it holds itself again: the
    # match must not be read off the shifted held list.
    assert_enqueued_with(job: TitleStampJob, at: due) do
      perform_enqueued_jobs(only: TitleStampJob)
    end
  end

  test "a block that clears the held jobs still matches what it holds after" do
    article = articles(:one)
    TitleStampJob.set(wait: 2.hours).perform_later(article)
    due = 1.hour.from_now
    assert_enqueued_with(job: TitleStampJob, at: due) do
      clear_enqueued_jobs
      TitleStampJob.set(wait_until: due).perform_later(article)
    end
  end

  test "a job already performed does not match a blockless at:" do
    article = articles(:one)
    due = 1.hour.from_now
    TitleStampJob.set(wait_until: due).perform_later(article)
    travel_to 2.hours.from_now do
      perform_enqueued_jobs(only: TitleStampJob)
    end
    missed = false
    begin
      assert_enqueued_with(job: TitleStampJob, at: due)
    rescue Exception => e
      missed = e.message.include?("enqueued at")
    end
    assert missed
  end

  test "an at: a minute off is not the job's time" do
    missed = false
    begin
      assert_enqueued_with(job: TitleStampJob, at: 1.hour.from_now + 60) do
        TitleStampJob.set(wait: 1.hour).perform_later(articles(:one))
      end
    rescue Exception => e
      # The assertion's failure, not another error raised inside it.
      missed = e.message.include?("enqueued")
    end
    assert missed
  end

  test "a held scheduled job runs when the test performs it" do
    article = articles(:one)
    TitleStampJob.set(wait_until: 1.hour.from_now).perform_later(article)
    assert_not article.reload.title.end_with?("(stamped)")
    travel_to 2.hours.from_now do
      perform_enqueued_jobs(only: TitleStampJob)
    end
    assert article.reload.title.end_with?("(stamped)")
  end
end
"##,
        )
        .write(
            QUEUE,
            r##"require "test_helper"

class ScheduledQueueTest < ActiveSupport::TestCase
  test "a scheduled job waits for its time, then runs" do
    article = articles(:one)
    # Leave the test adapter for the queue the server drains.
    ActiveJob.run_enqueued
    ActiveJob.register_drain
    TitleStampJob.set(wait_until: 1.hour.from_now).perform_later(article)
    ActiveJob.promote_due
    ActiveJob.drain
    assert_not article.reload.title.end_with?("(stamped)")
    travel_to 2.hours.from_now do
      assert_equal 1, ActiveJob.promote_due
      assert_equal 1, ActiveJob.drain
    end
    assert article.reload.title.end_with?("(stamped)")
    ActiveJob.enqueue_without_running
  end
end
"##,
        )
}
