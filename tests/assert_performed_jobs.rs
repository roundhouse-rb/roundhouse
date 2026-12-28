//! `ActiveJob::TestHelper#assert_performed_jobs` and `#assert_no_performed_jobs`,
//! including nested `perform_enqueued_jobs` blocks and `only:` / `except:` filters.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn assert_performed_jobs_counts_jobs_including_nested_perform_enqueued_jobs() {
    emit_and_run::real_blog()
        .write(
            "app/jobs/sweep_job.rb",
            r#"class SweepJob < ApplicationJob
  def perform(remaining)
    SweepJob.perform_later(remaining - 1) if remaining > 0
  end
end
"#,
        )
        .write(
            "app/jobs/other_job.rb",
            r#"class OtherJob < ApplicationJob
  def perform
  end
end
"#,
        )
        .write(
            "test/models/sweep_job_test.rb",
            r#"require "test_helper"

class SweepJobTest < ActiveSupport::TestCase
  include ActiveJob::TestHelper

  test "counts follow-up jobs performed inside nested perform_enqueued_jobs" do
    assert_performed_jobs 2, only: SweepJob do
      perform_enqueued_jobs(only: SweepJob) do
        SweepJob.perform_later(1)
      end
    end

    assert_no_performed_jobs only: OtherJob do
      SweepJob.perform_later(0)
    end

    assert_performed_jobs 1, except: OtherJob do
      SweepJob.perform_later(0)
      OtherJob.perform_later
    end
  end
end
"#,
        )
        .run_test("test/models/sweep_job_test.rb")
        .assert_passes();
}
