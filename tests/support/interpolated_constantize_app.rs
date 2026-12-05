//! A name built from literal parts around an interpolation (mission_control-jobs'
//! `"SolidQueue::#{solid_queue_status.capitalize}Execution".safe_constantize`), its class's relation run through
//! helpers another caller also hands a relation of another model.
//! Shared by `emit_and_run::interpolated_constantize` (ruby) and `spinel_toolchain::interpolated_constantize`.

use super::emit_and_run;

const FINDER: &str = "class CommentFinder\n  def initialize(status)\n    @status = status.to_s\n  end\n\n  def jobs\n    @status == \"finished\" ? order_finished(finished_jobs) : order_executions(executions).map(&:article).compact\n  end\n\n  private\n\n  def executions\n    execution_class_by_status\n      .then { |executions| include_execution_association(executions) }\n      .then { |executions| limit(executions) }\n      .then { |executions| offset(executions) }\n  end\n\n  def finished_jobs\n    Article.all\n      .then { |jobs| limit(jobs) }\n      .then { |jobs| offset(jobs) }\n  end\n\n  def order_finished(jobs)\n    jobs.order(id: :desc)\n  end\n\n  def order_executions(executions)\n    executions.order(id: :asc)\n  end\n\n  def execution_class_by_status\n    if @status.present? && @status != \"finished\"\n      \"#{@status.capitalize}Comment\".safe_constantize\n    else\n      raise ArgumentError, \"Status not supported\"\n    end\n  end\n\n  def include_execution_association(executions)\n    @status.present? ? executions.includes(:article) : executions\n  end\n\n  def limit(executions_or_jobs)\n    @status.present? ? executions_or_jobs.limit(2) : executions_or_jobs\n  end\n\n  def offset(executions_or_jobs)\n    @status.present? ? executions_or_jobs.offset(1) : executions_or_jobs\n  end\nend\n";

pub const SCRIPT: &str = "a = Article.create!(title: \"Hello\", body: \"A body long enough\")\nComment.create!(article: a, commenter: \"me\", body: \"A comment\")\nComment.create!(article: a, commenter: \"you\", body: \"Another comment\")\ngot = CommentFinder.new(\"first\").jobs.map(&:title)\nraise \"got #{got.inspect}\" unless got == [\"Hello\"]\nraise \"finished\" unless CommentFinder.new(\"finished\").jobs.to_a.empty?\nputs \"interpolated constantize passed\"\n";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("app/models/first_comment.rb", "class FirstComment < Comment\nend\n")
        .write("app/models/second_comment.rb", "class SecondComment < Comment\nend\n")
        .write("app/models/comment_finder.rb", FINDER)
}
