//! A model's predicate called by a name built when it runs (mission_control-jobs'
//! `job.public_send("#{solid_queue_status}?")`, the status an inquiry String read from a constant Hash).
//! Shared by `emit_and_run::built_predicate_send` (ruby) and `spinel_toolchain::built_predicate_send`.

use super::emit_and_run;

const MATCHER: &str = "class StatusMatcher\n  STATUS_MAP = { pending: :ready, failed: :failed }\n\n  def initialize(status)\n    @status = status\n  end\n\n  def matches?(article)\n    solid_status.blank? || article.public_send(\"#{solid_status}?\")\n  end\n\n  private\n\n  def solid_status\n    STATUS_MAP[@status].to_s.inquiry\n  end\nend\n";

pub const SCRIPT: &str = "a = Article.new(title: \"Ready\", body: \"A body long enough\")\nb = Article.new(title: \"Failed one\", body: \"A body long enough\")\ngot = [StatusMatcher.new(:pending).matches?(a), StatusMatcher.new(:failed).matches?(a), StatusMatcher.new(:failed).matches?(b), StatusMatcher.new(:other).matches?(b)]\nraise \"got #{got.inspect}\" unless got == [true, false, true, true]\nrefused = begin\n  a.public_send(\"#{\"secret\"}?\")\n  false\nrescue NoMethodError\n  true\nend\nraise \"private\" unless refused\nputs \"built predicate passed\"\n";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            "  validates :title, presence: true\n\n  def ready?\n    !failed?\n  end\n\n  def failed?\n    title.start_with?(\"Failed\")\n  end\n\n  private\n\n  def secret?\n    true\n  end\n\n  public\n",
        )
        .write("app/models/status_matcher.rb", MATCHER)
}
