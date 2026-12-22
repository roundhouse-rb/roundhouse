//! A keyword default that is an Array or Hash of literals reads the same in the wrapper `perform_later` repeats as in
//! `perform`, a fresh one per call either way, so the job gets its wrapper. ActiveJob 8.1.4 prints `LINES` for the
//! same calls. Shared by `emit_and_run::job_keywords` (ruby) and `spinel_toolchain::job_literal_defaults`.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/jobs/batch_job.rb",
            "class BatchJob < ApplicationJob\n  def perform(ids: [], tags: { \"a\" => 1 })\n    puts \"batch ids=#{ids.inspect} tags=#{tags.inspect}\"\n  end\nend\n",
        )
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            "  validates :title, presence: true\n\n  def self.enqueue_batches\n    BatchJob.perform_later\n    BatchJob.perform_later(ids: [1, 2])\n  end\n",
        )
}

pub const SCRIPT: &str = "ActiveJob.register_drain\nArticle.enqueue_batches\nActiveJob.drain\nputs \"batch passed\"\n";

pub const LINES: [&str; 3] = ["batch ids=[] tags={\"a\" => 1}", "batch ids=[1, 2] tags={\"a\" => 1}", "batch passed"];
