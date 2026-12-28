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

/// A form whose options only the run knows is multipart when its builder writes a file field, `multipart: false` beside
/// it or not.
#[test]
fn a_form_with_splatted_options_and_a_file_field_is_multipart() {
    let view = r#"<% plain = { url: "/x" } %>
<% off = { url: "/x", multipart: false } %>
<%= form_with(**plain) do |f| %><%= f.file_field :a %><% end %>
<%= form_with(**off) do |f| %><%= f.file_field :a %><% end %>
<%= form_with(**plain) do |f| %><%= f.text_field :a %><% end %>
<%= form_with(**off) do |f| %><%= f.text_field :a %><% end %>
"#;
    let test = r#"require "test_helper"

class ArticlesControllerTest < ActionDispatch::IntegrationTest
  test "only the forms with a file field are multipart" do
    get articles_url
    forms = response.body.scan(/<form[^>]*>/).last(4)
    assert_equal [true, true, false, false], forms.map { |form| form.include?("multipart/form-data") }
  end
end
"#;
    real_blog()
        .write("app/views/articles/index.html.erb", view)
        .write("test/controllers/articles_controller_test.rb", test)
        .run_test("test/controllers/articles_controller_test.rb")
        .assert_passes();
}

/// A value of a column `filter_attributes` names stays out of the SQL log wherever Rails binds it: in the conditions of
/// a DELETE and of an UPDATE too, whatever their form.
#[test]
fn a_filtered_columns_value_stays_out_of_the_conditions_in_the_log() {
    real_blog()
        .run_ruby(
            r##"
require "stringio"
LOG = StringIO.new
# Not the default format: its clock (`07:18:04.770042`) can hold the digits looked for below.
ActiveRecord::Base.logger = Logger.new(LOG, formatter: ->(_level, _time, _name, text) { "#{text}\n" })
ActiveRecord::Base.filter_attributes = [:title, :article_id]

def logged
  LOG.truncate(0)
  LOG.rewind
  yield
  LOG.string.dup
end

forms = {
  "eq" => { title: "s3cret" },
  "quote" => { title: "s3cret's" },
  "in" => { title: ["s3cret", "other s3cret"] },
  "in with nil" => { title: ["s3cret", nil] },
  "beside another" => { body: "shown", title: "s3cret" }
}
forms.each do |name, conditions|
  [logged { Article.where(conditions).delete_all }, logged { Article.where(conditions).update_all(body: "x") }].each do |text|
    raise "#{name}: #{text}" if text.include?("s3cret") || !text.include?("[FILTERED]")
    raise "#{name}: #{text}" if conditions.key?(:body) && !text.include?("'shown'")
  end
end
text = logged { Article.where.not(title: "s3cret").delete_all }
raise text if text.include?("s3cret")
[77001.., 77001..77002, 77001...77002, [77001, 77002]].each do |ids|
  text = logged { Comment.where(article_id: ids).delete_all }
  # Not the whole line: its time may hold the digits (07:18:04.770042).
  raise "#{ids}: #{text}" if text[text.index("DELETE")..].include?("7700") || !text.include?("[FILTERED]")
end

# A String that only reads like a condition is another column's value, and shown.
text = logged { Article.where(body: %("title" = 5)).delete_all }
raise text if !text.include?(%("title" = 5)) || text.include?("[FILTERED]")
"##,
        )
        .assert_passes();
}

/// `raw_connection.transaction(:immediate)` queues with this process's writers from its BEGIN to its end, as a
/// `transaction` does. It let go of the queue with SQLite's write lock in hand, and a connection the app opened itself
/// could then keep it from ever committing.
#[test]
fn a_raw_immediate_transaction_holds_the_writers_queue_until_it_ends() {
    real_blog()
        .run_ruby(
            r##"
connection = ActiveRecord::Base.connection
raw = connection.raw_connection
held = []
[:immediate, :exclusive].each do |mode|
  raw.transaction(mode) { held << Db.permit_owned?; connection.execute("UPDATE articles SET title = title"); held << Db.permit_owned? }
  held << Db.permit_owned?
end
raise held.inspect unless held == [true, true, false, true, true, false]

begin
  raw.transaction(:immediate) { raise ArgumentError, "stop" }
rescue ArgumentError => e
  raise "still held" if Db.permit_owned? || e.message != "stop"
end
raw.transaction(:deferred) { raise "a read needs no queue" if Db.permit_owned? }

# Left early, with a COMMIT that a deferred foreign key refuses.
1.times do
  raw.transaction(:immediate) do
    connection.execute("PRAGMA defer_foreign_keys = ON")
    connection.execute("INSERT INTO comments (article_id, commenter, body, created_at, updated_at) VALUES (999, 'a', 'b', '2026-01-01', '2026-01-01')")
    break
  end
end
raise "still held after a refused COMMIT" if Db.permit_owned? || raw.transaction_active?

# Ended by another way than the `transaction` that began it.
["COMMIT", "ROLLBACK"].each do |ending|
  Db.exec("BEGIN IMMEDIATE")
  raise "not held" unless Db.permit_owned?
  raw.execute("SELECT 1")
  raise "let go too early" unless Db.permit_owned?
  raw.execute(ending)
  raise "still held after a raw #{ending}" if Db.permit_owned?
end
connection.execute("CREATE UNIQUE INDEX only_one ON articles (title)")
connection.execute("INSERT INTO articles (title, body, created_at, updated_at) VALUES ('one', 'b', '2026-01-01', '2026-01-01')")
Db.exec("BEGIN IMMEDIATE")
raise "not held" unless Db.permit_owned?
begin
  Db.exec("INSERT OR ROLLBACK INTO articles (title, body, created_at, updated_at) VALUES ('one', 'b', '2026-01-01', '2026-01-01')")
  raise "stored twice"
rescue ActiveRecord::StatementInvalid
  raise "still held after OR ROLLBACK" if Db.permit_owned?
end
"##,
        )
        .assert_passes();
}
