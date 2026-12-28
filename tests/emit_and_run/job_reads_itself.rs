//! What a queued job reads of itself in `perform`: its arguments, queue, id, attempt and time. The lines are Rails 8.1.4's.

use super::emit_and_run;

const JOB: &str = "class SelfReadingJob < ApplicationJob
  queue_as :low

  def perform(n, note: \"d\")
    SelfTrail.add([n, arguments.first, queue_name, job_id.to_s.length, executions, scheduled_at.nil?, note].inspect)
  end
end
";

const TRAIL: &str = "class SelfTrail
  LINES = []
  def self.add(line)
    LINES << line
    nil
  end

  def self.lines = LINES
end
";

const KICK: &str = "class SelfKick
  def self.go
    SelfReadingJob.perform_later(1)
    SelfReadingJob.set(queue: :high).perform_later(2, note: \"x\")
    SelfReadingJob.set(wait_until: Time.now - 5).perform_later(3)
  end
end
";

const SCRIPT: &str = r##"
ActiveJob.register_drain
SelfKick.go
ActiveJob.drain
got = SelfTrail.lines
raise got.inspect unless got == ["[1, 1, \"low\", 36, 1, true, \"d\"]", "[2, 2, \"high\", 36, 1, true, \"x\"]", "[3, 3, \"low\", 36, 1, false, \"d\"]"]
"##;

fn app(kick: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("app/jobs/self_reading_job.rb", JOB)
        .write("app/models/self_trail.rb", TRAIL)
        .write("app/models/self_kick.rb", kick)
}

#[test]
fn a_queued_job_reads_its_own_payload() {
    app(KICK).run_ruby(SCRIPT).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_queued_job_reads_its_own_payload_on_spinel() {
    app(KICK).run_spinel_with_db(SCRIPT).assert_passes();
}

/// A job whose record is gone leaves nothing of itself for the next, and one handed on by keyword or given a record reads its own.
const GONE: &str = r##"
ActiveJob.register_drain
SelfKick.records
Article.where(title: "gone").delete_all
ActiveJob.drain
got = SelfTrail.lines
raise got.inspect unless got == ["default 36", "low kept kept 36"]
"##;

fn gone() -> emit_and_run::Overlay {
    app("class SelfKick\n  def self.records\n    gone = Article.create!(title: \"gone\", body: \"long enough body\")\n    kept = Article.create!(title: \"kept\", body: \"long enough body\")\n    RecordJob.perform_later(gone)\n    HandedJob.perform_later(1)\n    RecordJob.perform_later(kept)\n  end\nend\n")
        .write("app/jobs/record_job.rb", "class RecordJob < ApplicationJob\n  queue_as :low\n  discard_on ActiveJob::DeserializationError\n\n  def perform(article)\n    SelfTrail.add([queue_name, article.title, arguments.first.title, job_id.to_s.length].join(\" \"))\n  end\nend\n")
        .write("app/jobs/handed_job.rb", "class HandedJob < ApplicationJob\n  def perform(n)\n    SelfAudit.record(job: self)\n  end\nend\n")
        .write("app/models/self_audit.rb", "class SelfAudit\n  def self.record(job:)\n    SelfTrail.add([job.queue_name, job.job_id.to_s.length].join(\" \"))\n  end\nend\n")
}

#[test]
fn a_job_that_could_not_be_read_leaves_nothing_for_the_next() {
    gone().run_ruby(GONE).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_job_that_could_not_be_read_leaves_nothing_for_the_next_on_spinel() {
    gone().run_spinel_with_db(GONE).assert_passes();
}

/// A read in another opening of the job's concern, and the job written out again.
#[test]
fn a_read_in_another_opening_counts_and_the_job_serializes_what_it_was_given() {
    app("class SelfKick\n  def self.go = OpenedJob.perform_later(7)\nend\n")
        .write("app/jobs/concerns/told.rb", "module Told\n  def plain = 1\nend\n")
        .write("lib/told_more.rb", "module Told\n  def tell = SelfTrail.add([queue_name, job_id.to_s.length, serialize[\"arguments\"]].inspect)\nend\n")
        .write("app/jobs/opened_job.rb", "class OpenedJob < ApplicationJob\n  include Told\n  queue_as :low\n  def perform(n)\n    tell\n  end\nend\n")
        .run_ruby("ActiveJob.register_drain\nSelfKick.go\nActiveJob.drain\nraise SelfTrail.lines.inspect unless SelfTrail.lines == [\"[\\\"low\\\", 36, [7]]\"]\n")
        .assert_passes();
}

/// `perform` changes its arguments and enqueues the job again: what goes is what they are now, as in Rails.
const AGAIN: &str = "ActiveJob.register_drain\nSelfKick.go\nActiveJob.drain\nraise SelfTrail.lines.inspect unless SelfTrail.lines == [\"1k\", \"2k\", \"3k\"]\n";

fn again() -> emit_and_run::Overlay {
    app("class SelfKick\n  def self.go = CountingJob.perform_later(1, note: \"k\")\nend\n")
        .write("app/jobs/counting_job.rb", "class CountingJob < ApplicationJob\n  def perform(n, note: \"d\")\n    SelfTrail.add(\"#{n}#{note}\")\n    return if n > 2\n    arguments[0] = n + 1\n    raise serialize[\"arguments\"].inspect if serialize[\"arguments\"].first != n + 1\n    enqueue\n  end\nend\n")
}

#[test]
fn a_job_enqueued_again_carries_its_changed_arguments() {
    again().run_ruby(AGAIN).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_job_enqueued_again_carries_its_changed_arguments_on_spinel() {
    again().run_spinel_with_db(AGAIN).assert_passes();
}
