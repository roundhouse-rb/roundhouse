//! auction-rails' ConcurrencyTest surface, overlaid onto real-blog: a test
//! class body that reaches into a model (`module Hooks … end` then
//! `Article.prepend(Hooks)`, and `Article.after_create { … }`), threads on
//! their own connections, a thread killed inside a transaction, and a
//! `sql.active_record` subscriber that keeps its own thread's statements,
//! and the SQL text Rails writes for an INSERT, a hash `where` with a hash
//! `order`, and an integer `sum`.
//! The test passes unchanged in the generated blog on Rails 8.1.

use super::emit_and_run;

const FILE: &str = "test/models/article_concurrency_test.rb";

fn concurrency() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "  validates :body, presence: true, length: { minimum: 10 }\n",
            "  validates :body, presence: true, length: { minimum: 10 }\n  validate :title_not_reserved\n\n  def badge\n    Badges.label\n  end\n\n  def comment_key_total\n    Comment.where(article_id: id).sum(:article_id)\n  end\n\n  private\n    def title_not_reserved\n      errors.add(:title, \"is reserved\") if title == \"Reserved\"\n    end\n",
        )
        // Six threads below each hold a connection at once; the generated
        // file's pool is `RAILS_MAX_THREADS` (5).
        .edit(
            "config/database.yml",
            "test:\n  <<: *default\n  database: storage/test.sqlite3\n",
            "test:\n  <<: *default\n  database: storage/test.sqlite3\n  max_connections: 10\n",
        )
        .write("app/models/badges.rb", "module Badges\n  def self.label\n    \"app\"\n  end\nend\n")
        .write(
            FILE,
            r##"require "test_helper"

class ArticleConcurrencyTest < ActiveSupport::TestCase
  self.use_transactional_tests = false

  module TitleHooks
    # Shadows the test class's TOKEN inside the module.
    TOKEN = "module"

    private
      def title_not_reserved
        super
        Thread.current[:checked]&.call(self)
        Thread.current[:token]&.call(TOKEN)
      end
  end
  Article.prepend(TitleHooks)
  Article.after_create { Thread.current[:created]&.call(self) }
  Article.after_save { |article| Thread.current[:saved]&.call(article) }

  Article.after_destroy { Thread.current[:destroyed]&.call(_1.title) }

  TOKEN = "hooked"
  Article.after_update do
    next if title == "Skip"
    Thread.current[:updated]&.call(TOKEN)
  end

  # Named like the app's module: the test's own, not a reopening of it.
  module Badges
    KIND = "test badge"

    def self.label
      "test"
    end
  end

  teardown do
    Thread.current[:checked] = nil
    Thread.current[:created] = nil
    Thread.current[:saved] = nil
    Thread.current[:updated] = nil
    Thread.current[:token] = nil
    Thread.current[:destroyed] = nil
  end

  def body
    "A body long enough"
  end

  test "a prepended module runs around the model's own private validation" do
    seen = []
    Thread.current[:checked] = ->(article) { seen << article.title }
    Article.create!(title: "Hooked", body: body)
    assert_equal [ "Hooked" ], seen
    assert_not Article.new(title: "Reserved", body: body).valid?
  end

  test "a hook module reads its own constant over the test class's" do
    tokens = []
    Thread.current[:token] = ->(token) { tokens << token }
    Article.new(title: "Any", body: body).valid?
    assert_equal [ "module" ], tokens
  end

  test "block callbacks run with the record, and a raise in after_create rolls the insert back" do
    saved = []
    Thread.current[:saved] = ->(article) { saved << article.title }
    Article.create!(title: "Saved", body: body)
    assert_equal [ "Saved" ], saved

    Thread.current[:created] = ->(_) { raise IOError, "client went away" }
    assert_raises(IOError) { Article.create!(title: "Doomed", body: body) }
    assert_equal 0, Article.where(title: "Doomed").count
  end

  test "a block callback reads the test class's constants and leaves early with next" do
    article = Article.create!(title: "First", body: body)
    tokens = []
    Thread.current[:updated] = ->(token) { tokens << token }
    article.update!(title: "Skip")
    article.update!(title: "Second")
    assert_equal [ "hooked" ], tokens

    destroyed = []
    Thread.current[:destroyed] = ->(title) { destroyed << title }
    article.destroy
    assert_equal [ "Second" ], destroyed
  end

  test "a module the test class declares leaves the app's module of that name alone" do
    assert_equal "test", Badges.label
    assert_equal "test badge", Badges::KIND
    assert_equal "test badge", ArticleConcurrencyTest::Badges::KIND
    assert_equal "app", Article.new.badge
  end

  test "a thread killed inside its transaction leaves no row and releases the write lock" do
    inserted = Queue.new
    thread = Thread.new do
      Thread.current[:created] = ->(_) { inserted << true; sleep }
      Rails.application.executor.wrap { Article.create!(title: "Killed", body: body) }
    end
    inserted.pop
    thread.kill
    thread.join

    assert_equal 0, Article.where(title: "Killed").count
    assert Article.create!(title: "After", body: body).persisted?
  end

  test "a sql subscriber hears each statement on the thread that ran it" do
    me = Thread.current
    mine = []
    theirs = []
    callback = ->(*args) { (Thread.current == me ? mine : theirs) << args.last[:sql] }
    ActiveSupport::Notifications.subscribed(callback, "sql.active_record") do
      Thread.new { Rails.application.executor.wrap { Article.create!(title: "Elsewhere", body: body) } }.join
      Article.create!(title: "Here", body: body)
    end

    assert_equal 1, mine.count { |sql| sql.start_with?("INSERT") }
    assert_equal 1, theirs.count { |sql| sql.start_with?("INSERT") }
    assert_includes mine, "BEGIN immediate TRANSACTION"
    assert_includes mine, "COMMIT TRANSACTION"
  end

  test "statements are written as Rails writes them" do
    article = Article.create!(title: "Sql", body: body)
    Comment.create!(article: article, commenter: "c", body: "b")
    statements = []
    callback = ->(*args) { statements << args.last[:sql] }
    ActiveSupport::Notifications.subscribed(callback, "sql.active_record") do
      Article.create!(title: "Text", body: body)
      Comment.where(article_id: article.id).order(id: :desc).to_a
      total = article.comment_key_total
      assert_equal article.id, total
      assert_kind_of Integer, total
    end

    assert statements.any? { |sql| sql.start_with?('INSERT INTO "articles" ("title", "body"') }, statements.inspect
    assert statements.any? { |sql| sql.include?('FROM "comments" WHERE "comments"."article_id" = ? ORDER BY "comments"."id" DESC') }, statements.inspect
    assert statements.any? { |sql| sql.start_with?('SELECT SUM("comments"."article_id")') }, statements.inspect
  end

  test "threads can hold as many connections as database.yml allows" do
    arrived = Queue.new
    release = Queue.new
    threads = Array.new(6) do
      Thread.new do
        Rails.application.executor.wrap do
          ActiveRecord::Base.lease_connection
          Article.count
          arrived << true
          release.pop
        end
      end
    end
    reached = Array.new(6) { arrived.pop(timeout: 10) }
    6.times { release << true }
    threads.each(&:join)
    assert_equal [ true ] * 6, reached
  end
end
"##,
        )
}

#[test]
fn auction_concurrency_surface_runs() {
    concurrency().run_test(FILE).assert_passes();
}
