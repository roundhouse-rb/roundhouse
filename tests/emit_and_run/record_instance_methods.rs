//! Rails' own methods on a record: the per-column Dirty ones where only a controller or a view asks them,
//! `<col>_previous_change`, `invalid?`, and `increment!` / `decrement!`. The answers are ActiveRecord 8.1.4.1's.

use super::emit_and_run;

const COUNTER: &str = r##"class Counter
  def self.bump(comment)
    comment.increment!(:votes)
    comment.increment!(:votes, 4)
    comment.decrement!(:votes, 2)
  end

  def self.weigh(comment)
    comment.increment!(:weight, 0.5)
  end
end
"##;

const TEST: &str = r##"require "test_helper"

class CounterTest < ActiveSupport::TestCase
  setup do
    article = Article.create!(title: "First one", body: "long enough body")
    @comment = article.comments.create!(commenter: "ann", body: "x")
  end

  test "increment! moves the row's own value and leaves other changes pending" do
    assert_nil @comment.votes
    Comment.find(@comment.id).update_columns(votes: 10)
    @comment.commenter = "pending"
    Counter.bump(@comment)
    assert_equal 3, @comment.votes
    assert_equal ["commenter"], @comment.changed
    stored = Comment.find(@comment.id)
    assert_equal 13, stored.votes
    assert_equal "ann", stored.commenter
  end

  test "increment! refuses a record that is not saved" do
    assert_raises(ActiveRecord::ActiveRecordError) { Comment.new.increment!(:votes) }
  end

  test "increment! by a fraction" do
    Counter.weigh(@comment)
    Counter.weigh(@comment)
    Counter.weigh(@comment)
    assert_equal 1.5, Comment.find(@comment.id).weight
  end

  test "invalid? is the opposite of valid? and fills the errors" do
    article = Article.new(title: "", body: "")
    assert article.invalid?
    assert_not_empty article.errors
    article.title = "A title"
    article.body = "long enough body"
    assert_not article.invalid?
    assert_empty article.errors
  end

  test "previous_change is the last save's pair" do
    assert_equal [nil, "ann"], @comment.commenter_previous_change
    @comment.update!(commenter: "bob")
    assert_equal ["ann", "bob"], @comment.commenter_previous_change
    @comment.update!(body: "y")
    assert_nil @comment.commenter_previous_change
  end
end
"##;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("db/schema.rb", "    t.string \"commenter\"", "    t.integer \"votes\"\n    t.float \"weight\"\n    t.string \"commenter\"")
        .write("app/models/counter.rb", COUNTER)
        .write("test/models/counter_test.rb", TEST)
}

#[test]
fn records_answer_rails_own_methods() {
    let errors = app().check_errors();
    assert!(errors.is_empty(), "{errors:#?}");
    app().run_test("test/models/counter_test.rb").assert_passes();
}

/// `title_changed?` in the action and `body_was` in the view alone, which no model body names.
#[test]
fn a_controller_and_a_view_may_be_the_only_ones_to_ask() {
    let overlay = || {
        emit_and_run::real_blog()
            .edit("app/controllers/articles_controller.rb", "  def show\n  end", "  def show\n    kept = @article.title\n    @article.title = \"Another\"\n    @asked = [@article.title_changed?, @article.will_save_change_to_body?]\n    @article.title = kept\n  end")
            .edit("app/views/articles/show.html.erb", "<h2", "<p id=\"asked\"><%= @asked.join(\",\") %>|<%= @article.title_was %></p>\n<h2")
            .edit(
                "test/controllers/articles_controller_test.rb",
                "    assert_select \"h2\", \"Comments\"\n",
                "    assert_select \"h2\", \"Comments\"\n    assert_select \"#asked\", \"true,false|#{@article.title}\"\n",
            )
    };
    let (_, errors) = overlay().emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    overlay().run_test("test/controllers/articles_controller_test.rb").assert_passes();
}

#[test]
fn a_strict_target_reports_a_bare_increment() {
    let (_, errors) = app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.iter().any(|e| e.contains("ActiveRecord::Base#increment!")), "{errors:#?}");
}

/// A filter's condition may be the only one to ask (`if: -> { ... }`).
#[test]
fn a_filter_condition_may_be_the_only_one_to_ask() {
    let overlay = || {
        emit_and_run::real_blog()
            .edit("app/controllers/articles_controller.rb", "  # GET /articles/1 or /articles/1.json\n", "  before_action :note_asked, only: :show, if: -> { @article.body_previous_change.nil? }\n\n  def note_asked\n    @asked = \"no change yet\"\n  end\n\n  # GET /articles/1 or /articles/1.json\n")
            .edit("app/views/articles/show.html.erb", "<h2", "<p id=\"asked\"><%= @asked %></p>\n<h2")
            .edit(
                "test/controllers/articles_controller_test.rb",
                "    assert_select \"h2\", \"Comments\"\n",
                "    assert_select \"h2\", \"Comments\"\n    assert_select \"#asked\", \"no change yet\"\n",
            )
    };
    overlay().run_test("test/controllers/articles_controller_test.rb").assert_passes();
}

/// The app's own `decrement!` is its method on every target; Rails' `increment!` beside it is still reported.
#[test]
fn a_strict_target_takes_the_apps_own_method_of_the_name() {
    let (_, errors) = emit_and_run::real_blog()
        .write("app/models/stock.rb", "class Stock\n  attr_reader :left\n\n  def initialize(left)\n    @left = left\n  end\n\n  def decrement!(by)\n    @left = @left - by\n    self\n  end\n\n  def self.sold\n    Stock.new(3).decrement!(1).left\n  end\nend\n")
        .emit(roundhouse::project::BuildTarget::Rust);
    assert!(!errors.iter().any(|e| e.contains("ActiveRecord::Base#increment!")), "{errors:#?}");
}

const SPINEL: &str = r##"article = Article.new
article.title = "First one"
article.body = "long enough body"
raise "invalid" if article.invalid?
article.save
c = Comment.new
c.article_id = article.id
c.commenter = "ann"
c.body = "x"
c.save
Counter.bump(c)
raise "votes #{c.votes.inspect}" unless c.votes == 3 && Comment.find(c.id).votes == 3
Counter.weigh(c)
raise "weight" unless Comment.find(c.id).weight == 0.5
raise "blank is valid" unless Article.new.invalid?
puts "record methods passed"
"##;

#[test]
#[ignore = "requires the Spinel toolchain"]
fn records_answer_rails_own_methods_on_spinel() {
    let run = app().run_spinel_with_db(SPINEL);
    run.assert_passes();
    assert!(run.stdout.contains("record methods passed"), "{}", run.stdout);
}
