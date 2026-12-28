//! `throw :abort` in a `before_enqueue` written inside an `around_enqueue`
//! skips the enqueue and the `after`s, and the `around` still finishes, as
//! ActiveSupport runs a chain (Rails 8.1.4 answers the same trail).

use super::emit_and_run;

const JOB: &str = "class AbortJob < ApplicationJob\n  TRAIL = []\n  before_enqueue { TRAIL << \"first\" }\n  around_enqueue { |_job, chain| TRAIL << \"in\"; chain.call; TRAIL << \"out\" }\n  after_enqueue { TRAIL << \"after\" }\n  before_enqueue { throw :abort if arguments.first == 0 }\n\n  def perform(n)\n    TRAIL << \"ran #{n}\"\n  end\nend\n";

#[test]
fn an_around_enqueue_finishes_when_a_later_callback_aborts() {
    let run = emit_and_run::real_blog()
        .write("app/jobs/abort_job.rb", JOB)
        .write("app/models/aborts.rb", "class Aborts\n  def self.go(n = 0)\n    AbortJob.perform_later(n)\n  end\nend\n")
        .run_ruby(
            "Aborts.go(0)\naborted = AbortJob::TRAIL.dup\nAbortJob::TRAIL.clear\nAborts.go(1)\ngot = [aborted, AbortJob::TRAIL]\nraise got.inspect unless got == [%w[first in out], [\"first\", \"in\", \"ran 1\", \"after\", \"out\"]]\nputs \"abort passed\"\n",
        );
    run.assert_passes();
    assert!(run.stdout.contains("abort passed"), "{}", run.stdout);
}
