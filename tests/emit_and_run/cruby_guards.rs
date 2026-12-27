//! The sanitizer's lists an app sets, writes refused on an app's only database, a raw read of an upload, and the job a
//! handler is given when its record is gone.

use super::emit_and_run::real_blog;

const SCRIPT: &str = r####"require "stringio"
require "tempfile"
html = "<section data-id=\"1\">a<b>b</b></section>"
before = ActionView::ViewHelpers.sanitize(html)
raise before unless before == "a<b>b</b>"
ActionView::Base.sanitized_allowed_tags = ["section"]
ActionView::Base.sanitized_allowed_attributes = ["data-id"]
set = ActionView::ViewHelpers.sanitize(html)
raise set unless set == "<section data-id=\"1\">ab</section>"
given = ActionView::ViewHelpers.sanitize(html, tags: ["b"])
raise given unless given == "a<b>b</b>"
ActionView::Base.sanitized_allowed_tags = nil
ActionView::Base.sanitized_allowed_attributes = nil
raise "the default lists" unless ActionView::ViewHelpers.sanitize(html) == before

article = Article.create!(title: "kept", body: "a body long enough to pass")
writes = {
  "update" => -> { article.update!(title: "changed") },
  "delete" => -> { Article.delete_all },
  "raw" => -> { Article.connection.raw_connection.execute("DELETE FROM articles") },
}
writes.each do |name, write|
  ActiveRecord::Base.while_preventing_writes do
    raise "reads" unless Article.count >= 1
    write.call
    raise "#{name} wrote"
  end
rescue ActiveRecord::ReadOnlyError
end
raise "the row" unless Article.find(article.id).title == "kept"
article.reload.update!(title: "after")

Tempfile.create("upload") do |file|
  file.write("held")
  file.flush
  upload = ActionDispatch::Http::UploadedFile.new(tempfile: file, filename: "a.txt", type: "text/plain")
  raise "to_io" unless IO.try_convert(upload).is_a?(IO)
end

mounted = ActionDispatch::Request.new({ "SCRIPT_NAME" => "/tenant", "PATH_INFO" => "" })
raise mounted.path unless mounted.path == "/tenant"

gone = Article.create!(title: "soon gone", body: "a body long enough to pass")
GreetJob.queue_adapter = :test
GreetJob.perform_later(gone)
gone.destroy
ActiveJob.perform_held([])
raise GreetJob::SEEN.inspect unless GreetJob::SEEN == [["ActiveJob::DeserializationError", false, "slow", 1]]
puts "GUARDS_OK"
"####;

const JOB: &str = r####"class GreetJob < ApplicationJob
  SEEN = []
  queue_as :slow
  discard_on(StandardError) { |job, e| SEEN << [e.class.name, job.job_id.nil?, job.queue_name, job.executions] }

  def perform(article)
    SEEN << article.title
  end
end
"####;

#[test]
fn the_cruby_runtime_keeps_these_guards() {
    let run = real_blog().write("app/jobs/greet_job.rb", JOB).run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("GUARDS_OK"), "{}", run.stdout);
}
