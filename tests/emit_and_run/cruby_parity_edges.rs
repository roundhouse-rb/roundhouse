//! Edges of the CRuby runtime beside Rails 8.1.4.1: `includes` over a join that is not the association's own, the order
//! of a job's callbacks, keys a query string repeats, and a secondary database's table named inside a value.

use super::emit_and_run::real_blog;

const JOB: &str = r####"class LoggedJob < ApplicationJob
  LOG = []
  queue_as :mailers

  before_perform { LOG << :first }
  after_perform { LOG << :after_first }
  around_perform :wrapped
  before_perform { LOG << :late }
  before_perform(prepend: true) { LOG << :ahead }
  after_perform { LOG << :after_late }

  def perform
    LOG << :perform
  end

  private

  def wrapped
    LOG << :in
    yield
    LOG << :out
  end
end
"####;

const NESTED_JOB: &str = r####"class NestedJob < ApplicationJob
  SEEN = []
  self.queue_adapter = :inline
  before_enqueue { arguments.first["value"] << " new" }

  def perform(options)
    SEEN << options["value"]
  end
end
"####;

const NOTE: &str = r####"class Note < ApplicationRecord
  self.filter_attributes += [:word, /secret/]
  belongs_to :article, optional: true
end
"####;

const SCRIPT: &str = r####"require "stringio"
one = Article.create!(title: "one", body: "a body long enough to pass")
two = Article.create!(title: "two", body: "a body long enough to pass")
Note.create!(article_id: one.id, word: "a")
Note.create!(article_id: two.id, word: "b")
titles = ->(notes) { notes.order(:id).map { |note| [note.word, note.article&.title] } }
all = [["a", "one"], ["b", "two"]]
{
  "own" => Note.includes(:article).joins(:article),
  "alias" => Note.includes(:article).joins("JOIN articles written ON written.id = notes.article_id"),
  "condition" => Note.includes(:article).joins("LEFT JOIN articles ON articles.id = notes.article_id AND articles.title = 'one'"),
}.each { |name, notes| raise "#{name}: #{titles.call(notes).inspect}" unless titles.call(notes) == all }

nested = NestedJob.new({ "value" => +"old" })
nested.serialize
nested.enqueue
raise NestedJob::SEEN.inspect unless NestedJob::SEEN == ["old new"]

raise Note.filter_attributes.inspect unless Note.filter_attributes.last(2) == [:word, /secret/]

LoggedJob.perform_now
order = [:ahead, :first, :in, :late, :perform, :after_late, :out, :after_first]
raise LoggedJob::LOG.inspect unless LoggedJob::LOG == order
raise "the queue" unless LoggedJob.new.serialize["queue_name"] == "mailers"

{ "a[]=1&a=2" => 200, "a[x]=2&a=1" => 200, "a&a[b]=1" => 200, "a=1&a[x]=2" => 400, "a=%zz" => 400 }.each do |query, want|
  status, = Main.run_rack(
    "REQUEST_METHOD" => "GET",
    "PATH_INFO" => "/articles",
    "QUERY_STRING" => query,
    "HTTP_HOST" => "localhost",
    "rack.input" => StringIO.new("")
  )
  raise "#{query}: #{status}" unless status == want
end

elsewhere = Object.new
Db.register_secondary_pool(elsewhere, ["events"])
begin
  raise "a value" unless Db._active_secondary_pool("INSERT INTO notes (word) VALUES ('it''s from events')").nil?
  raise "a table" unless Db._active_secondary_pool("SELECT * FROM events WHERE word = 'x'").equal?(elsewhere)
ensure
  Db.unregister_secondary_pool(elsewhere)
end
puts "EDGES_OK"
"####;

#[test]
fn the_cruby_runtime_answers_these_edges_as_rails_does() {
    let run = real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"articles\"",
            "  create_table \"notes\", force: :cascade do |t|\n    t.integer \"article_id\"\n    t.string \"word\"\n  end\n\n  create_table \"articles\"",
        )
        .write("app/models/note.rb", NOTE)
        .write("app/jobs/logged_job.rb", JOB)
        .write("app/jobs/nested_job.rb", NESTED_JOB)
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("EDGES_OK"), "{}", run.stdout);
}
