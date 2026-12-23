//! `params.expect(:title)` answers what was sent under a key that names no
//! record. Every one-symbol `expect` was read as a record's id
//! (`….to_i`), so the title below became "0". Only a scalar is expected: a
//! Hash or an Array under the key is a bad request, as is nothing at all.
//! What takes it casts it, a condition on another table as well, also when
//! a local or a method holds it in between. The tests pass unchanged in the
//! generated blog on Rails 8.1 (`bin/rails test`).

use super::emit_and_run;

const FILE: &str = "test/controllers/renamings_controller_test.rb";

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "    t.string \"commenter\"\n",
            "    t.string \"commenter\"\n    t.string \"mail_id\"\n    t.integer \"note_id\"\n",
        )
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  patch \"/renaming\", to: \"renamings#update\"\n  get \"/renaming\", to: \"renamings#show\"\n  get \"/renaming/by_title\", to: \"renamings#by_title\"\n  post \"/renaming\", to: \"renamings#move\"\n  post \"/renaming/all\", to: \"renamings#move_all\"\n  post \"/renaming/by_id\", to: \"renamings#move_by_id\"\n  post \"/renaming/either\", to: \"renamings#move_either\"\n",
        )
        .write(
            "app/controllers/renamings_controller.rb",
            r##"class RenamingsController < ApplicationController
  before_action(only: :update) { response.headers["X-Reason"] = params.expect(:reason) }
  before_action(only: :by_title) { @article = Article.find_by!(title: params.expect(:title)) }
  before_action :note_the_title, only: :by_title, if: -> { Article.exists?(title: params.expect(:title)) }

  def show
    key = params.expect(:article)
    title = params.expect(:title)
    comments = Comment.where(article_id: key).count
    render plain: "#{Article.find(key).title}, #{comments}, #{Article.find_by(title: title)&.id == Article.find(key).id}"
  end

  def update
    article = Article.find(params.expect(:article))
    article.update!(title: params.expect(:title))
    render plain: "renamed to #{params.expect(:title)}"
  end

  def by_title = render(plain: "#{@article.id} #{@noted}")

  def move
    Comment.where(commenter: "Ann").update_all(article_id: params.expect(:to), body: params.expect(:comment), mail_id: params.expect(:mail))
    now = Time.current
    Comment.insert_all([{ article_id: params.expect(:to), commenter: "Bob", body: params.expect(:comment), mail_id: params.expect(:mail), created_at: now, updated_at: now }])
    there = Article.joins(:comments).where(comments: { article_id: [ params.expect(:to) ], body: params.expect(:comment), mail_id: params.expect(:mail) })
    there = there.where("comments.article_id" => params.expect(:to))
    render plain: there.pluck(:title).join(", ")
  end

  def move_by_id
    Comment.where(commenter: "Ann").update_all(note_id: params.expect(:note_id), article_id: params.expect(:article_id))
    render plain: Comment.order(:id).pluck(:commenter, :article_id, :note_id).inspect
  end

  def move_either
    Comment.where(commenter: "Ann").update_all(article_id: params[:swap] == "yes" ? params.expect(:article_id) : params.expect(:note_id))
    render plain: Comment.order(:id).pluck(:commenter, :article_id).inspect
  end

  def move_all
    to = params.expect(:to)
    Comment.where(commenter: "Ann").update_all("article_id" => to)
    Comment.where(commenter: "Bob").update_all(article_id: target)
    @there = params.expect(:to)
    render plain: "#{Article.find(to).title}, #{Article.joins(:comments).where(comments: { article_id: @there }).count}"
  end

  private

  def target = @target ||= params.expect(:to)
  def note_the_title = @noted = "noted"
end
"##,
        )
        .write(
            FILE,
            r##"require "test_helper"

class RenamingsControllerTest < ActionDispatch::IntegrationTest
  test "an expected value is what was sent" do
    article = Article.order(:id).last
    patch "/renaming", params: { article: article.id, title: "A new title", reason: "typo" }
    assert_response :success
    assert_equal "typo", response.headers["X-Reason"]
    assert_equal "renamed to A new title", response.body
    assert_equal "A new title", Article.find(article.id).title
  end

  test "a local that a record is found by holds its id" do
    article = Article.order(:id).last
    article.comments.create!(commenter: "Ann", body: "Nice")
    [ article.id.to_s, "#{article.id}-a-slug" ].each do |key|
      get "/renaming", params: { article: key, title: article.title }
      assert_response :success
      assert_equal "#{article.title}, #{article.comments.count}, true", response.body
    end
  end

  test "a filter finds a record by a String as an action does" do
    article = Article.order(:id).last
    get "/renaming/by_title", params: { title: article.title }
    assert_response :success
    assert_equal "#{article.id} noted", response.body
  end

  test "a foreign key is an id on another table and in a bulk write, and a text beside it is not" do
    from, to = Article.order(:id).first(2)
    [ to.id.to_s, "#{to.id}-a-slug" ].each do |key|
      Comment.delete_all
      from.comments.create!(commenter: "Ann", body: "Nice")
      post "/renaming", params: { to: key, comment: "Moved", mail: "m-42" }
      assert_response :success
      assert_equal "#{to.title}, #{to.title}", response.body
      moved = Comment.order(:id).pluck(:commenter, :article_id, :body, :mail_id)
      assert_equal [ [ "Ann", to.id, "Moved", "m-42" ], [ "Bob", to.id, "Moved", "m-42" ] ], moved
    end
  end

  test "so it is when a local, an instance variable or a method holds it" do
    from, to = Article.order(:id).first(2)
    [ to.id.to_s, "#{to.id}-a-slug" ].each do |key|
      Comment.delete_all
      from.comments.create!(commenter: "Ann", body: "Nice")
      from.comments.create!(commenter: "Bob", body: "Nicer")
      post "/renaming/all", params: { to: key }
      assert_response :success
      assert_equal "#{to.title}, 2", response.body
      assert_equal [ to.id, to.id ], Comment.pluck(:article_id)
    end
  end

  test "a bulk write, a condition or a find without one is a bad request" do
    comment = Article.order(:id).first.comments.create!(commenter: "Ann", body: "Nice")
    post "/renaming", params: { comment: "Moved", mail: "m-42" }
    assert_response :bad_request
    assert_equal comment.article_id, Comment.find(comment.id).article_id
    get "/renaming/by_title"
    assert_response :bad_request
    get "/renaming", params: { title: "A title" }
    assert_response :bad_request
  end

  test "a key that names an id is required where a bulk write would store it" do
    from, to = Article.order(:id).first(2)
    Comment.delete_all
    kept = from.comments.create!(commenter: "Ann", body: "Nice", note_id: 7)
    [ {}, { note_id: { a: "b" } }, { note_id: [ "9" ] } ].each do |sent|
      post "/renaming/by_id", params: { article_id: to.id.to_s, **sent }
      assert_response :bad_request
      still = Comment.find(kept.id)
      assert_equal [ from.id, 7 ], [ still.article_id, still.note_id ]
    end
    post "/renaming/by_id", params: { article_id: "#{to.id}-a-slug", note_id: "9" }
    assert_response :success
    assert_equal [ [ "Ann", to.id, 9 ] ], Comment.order(:id).pluck(:commenter, :article_id, :note_id)
  end

  test "a key a condition picks stands where the condition stands" do
    from, to = Article.order(:id).first(2)
    Comment.delete_all
    kept = from.comments.create!(commenter: "Ann", body: "Nice")
    [ { swap: "yes" }, { swap: "no" }, { swap: "yes", article_id: { a: "b" } } ].each do |sent|
      post "/renaming/either", params: sent
      assert_response :bad_request
      assert_equal from.id, Comment.find(kept.id).article_id
    end
    post "/renaming/either", params: { swap: "yes", article_id: "#{to.id}-a-slug" }
    assert_response :success
    assert_equal [ [ "Ann", to.id ] ], Comment.order(:id).pluck(:commenter, :article_id)
    post "/renaming/either", params: { swap: "no", note_id: from.id.to_s }
    assert_response :success
    assert_equal [ [ "Ann", from.id ] ], Comment.order(:id).pluck(:commenter, :article_id)
  end

  test "one that was not sent, or is no scalar, is a bad request" do
    article = Article.order(:id).last
    [ {}, { title: { a: "b" } }, { title: [ "a" ] } ].each do |sent|
      patch "/renaming", params: { article: article.id, reason: "typo", **sent }
      assert_response :bad_request
      assert_equal article.title, Article.find(article.id).title
    end
  end
end
"##,
        )
}

#[test]
fn an_expected_value_is_what_was_sent() {
    app().run_test(FILE).assert_passes();
}

const SEARCHES: &str = "test/controllers/searches_controller_test.rb";

/// What was sent goes to an enum, a boolean, a SQL condition, a status and a String key.
fn searches() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "    t.string \"commenter\"\n",
            "    t.string \"commenter\"\n    t.integer \"votes\"\n    t.integer \"mood\", default: 0, null: false\n    t.boolean \"pinned\", default: false, null: false\n    t.string \"state\"\n",
        )
        .edit(
            "db/schema.rb",
            "  add_foreign_key \"comments\", \"articles\"\n",
            "  create_table \"passes\", primary_key: \"code\", id: :string, force: :cascade do |t|\n    t.string \"label\"\n  end\n\n  create_table \"slugs\", primary_key: \"code\", id: :string, force: :cascade do |t|\n    t.string \"label\"\n  end\n\n  add_foreign_key \"comments\", \"articles\"\n",
        )
        .edit(
            "app/models/comment.rb",
            "  belongs_to :article\n",
            "  belongs_to :article\n  has_many :replies, class_name: \"Reply\", foreign_key: :article_id\n  enum :mood, { glad: 0, sad: 1 }\n  enum :state, { nothing: nil, weird: \"nothing\", plain: \"p\" }\n",
        )
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  scope :said_on, ->(id) { joins(:comments).where(comments: { article_id: id }) }\n",
        )
        .write(
            "app/controllers/titles_controller.rb",
            "class TitlesController < ApplicationController\n  def show = render(plain: asked)\n\n  private\n\n  def asked = params.expect(:title)\nend\n",
        )
        .write("app/models/pass.rb", "class Pass < ApplicationRecord\n  self.primary_key = \"code\"\nend\n")
        .write("app/models/slug.rb", "class Slug < ApplicationRecord\nend\n")
        .write(
            "app/models/reply.rb",
            "class Reply < ApplicationRecord\n  self.table_name = \"comments\"\n  enum :commenter, { ann: \"a\", bob: \"b\" }\nend\n",
        )
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/search\", to: \"searches#index\"\n  patch \"/search\", to: \"searches#update\"\n  get \"/search/pass\", to: \"searches#pass\"\n  get \"/search/slug\", to: \"searches#slug\"\n  get \"/search/title\", to: \"titles#show\"\n  get \"/search/articles\", to: \"searches#articles\"\n  get \"/search/ways\", to: \"searches#ways\"\n  get \"/search/held\", to: \"searches#held\"\n  get \"/search/elsewhere\", to: \"searches#elsewhere\"\n  get \"/search/session\", to: \"searches#session_text\"\n  get \"/search/qualified\", to: \"searches#qualified\"\n",
        )
        .edit(
            "app/controllers/application_controller.rb",
            "  stale_when_importmap_changes\n",
            "  stale_when_importmap_changes\n\n  private\n\n  def wanted = asked\n\n  def asked\n    sent = params.expect(:to)\n    sent\n  end\n",
        )
        .write(
            "app/controllers/searches_controller.rb",
            r##"class SearchesController < ApplicationController
  attr_reader :kept

  def articles
    here = { pinned: params.expect(:pinned), mood: params.expect(:mood), votes: params.expect(:votes) }
    either = Article.joins(:comments).where("comments.mood" => [ params.expect(:mood), "none" ])
    found = Article.joins(:comments).where(comments: { pinned: params.expect(:pinned), mood: params.expect(:mood), votes: params.expect(:votes) })
    render plain: [ found.pluck(:title), either.count, Comment.where(here).count ].inspect
  end

  def ways
    @kept = params.expect(:to)
    titles = [ returned, rescued, kept, renamed ].map { |key| key.to_i }
    found = [
      Article.joins(:comments).where(comments: { article_id: returned }),
      Article.joins(:comments).where(comments: { article_id: rescued }),
      Article.joins(:comments).where(comments: { article_id: kept }),
      Article.joins(:comments).where(comments: { article_id: renamed })
    ]
    render plain: "#{titles.uniq.size} #{found.map(&:count)}"
  end

  def held
    @pinned = params.expect(:pinned)
    mood = params.expect(:mood)
    to = params.expect(:to)
    found = Article.joins(:comments).where(comments: { pinned: @pinned, mood: mood })
    counts = [ Comment.where(article: to), Comment.joins(:article).where(article: { id: to }), Comment.where.not(article_id: to) ].map(&:count)
    render plain: [ found.pluck(:title), counts, Article.exists?(to), Article.find_by(id: to)&.id, @pinned.length, mood.present? ].inspect
  end

  def elsewhere
    there = { comments: { article_id: params.expect(:to) } }
    rated = { comments: { votes: params[:votes] } }
    found = [
      Article.said_on(params.expect(:to)),
      Article.joins(:comments).where(there),
      Comment.joins(:article).where(articles: { id: params.expect(:to) }),
      Article.joins(:comments).where(rated),
      Article.joins(:comments).where.not(rated),
      Article.joins(:comments).where(comments: { votes: [ params[:votes] ] })
    ].map(&:count)
    Comment.increment_counter(:votes, params.expect(:comment))
    render plain: found.inspect
  end

  def session_text = render(plain: params.expect(:session_id))

  def qualified
    who = params.expect(:who)
    counted = Comment.where("comments.commenter" => who).count
    Comment.where(commenter: who).update_all(state: :weird)
    stored = Comment.where(commenter: who).where("comments.state IS NOT NULL").count
    render plain: [ counted, stored ].inspect
  end

  def index
    comments = Comment.where(mood: params.expect(:mood), pinned: params.expect(:pinned)).where("comments.pinned" => params.expect(:pinned))
    comments = comments.where("comments.mood" => params.expect(:mood)).where("comments.mood" => [ params.expect(:mood), nil ])
    articles = Article.where("title = ?", params.expect(:title)).or(Article.where("title = :title", title: params.expect(:title)))
    render plain: "#{comments.pluck(:commenter)} #{articles.count}", status: params.expect(:code)
  end

  def update
    changes = { mood: params.expect(:mood), pinned: params.expect(:pinned), article_id: wanted }
    Comment.where(commenter: "Ann").update_all(changes)
    render plain: Article.joins(:comments).where(comments: { article_id: wanted }).pluck(:title).join(", ")
  end

  def slug
    found = ::Slug.find(params.expect(:id))
    through = Slug.all.find(params.expect(:id))
    render plain: "#{found.label} #{through.label}"
  end

  def pass
    label = Pass.find(params.expect(:id)).label
    case label
    when params.expect(:but) then head(:no_content)
    else render(plain: label)
    end
  end

  private

  def returned
    return params.expect(:to) if params[:to].present?
    0
  end

  def rescued
    params.expect(:to)
  rescue ActionController::ParameterMissing
    0
  end

  def named = params.expect(:to)
  alias_method :renamed, :named
end
"##,
        )
        .write(
            SEARCHES,
            r##"require "test_helper"

class SearchesControllerTest < ActionDispatch::IntegrationTest
  setup do
    Comment.delete_all
    @from, @to = Article.order(:id).first(2)
    @from.comments.create!(commenter: "Ann", body: "Nice", mood: "glad", pinned: false)
    @from.comments.create!(commenter: "Bob", body: "Nicer", mood: "sad", pinned: true)
  end

  test "a label, a boolean, a bind and a status are read as Rails reads them" do
    get "/search", params: { mood: "sad", pinned: "true", title: @from.title, code: "203" }
    assert_response 203
    assert_equal "[\"Bob\"] 1", response.body
    get "/search", params: { mood: "glad", pinned: "false", title: "none", code: "200" }
    assert_equal "[\"Ann\"] 0", response.body
    get "/search", params: { mood: "1-a-slug", pinned: "true", title: "none", code: "200" }
    assert_equal "[\"Bob\"] 0", response.body
  end

  test "so are those of another table" do
    Comment.where(commenter: "Ann").update_all(votes: 5)
    Comment.where(commenter: "Bob").update_all(votes: 0, article_id: @to.id)
    get "/search/articles", params: { pinned: "false", mood: "glad", votes: "5 stars" }
    assert_equal "[[\"#{@from.title}\"], 1, 1]", response.body
    get "/search/articles", params: { pinned: "true", mood: "sad", votes: "0" }
    assert_equal "[[\"#{@to.title}\"], 1, 1]", response.body
    get "/search/articles", params: { pinned: "false", mood: "sad", votes: "0" }
    assert_equal "[[], 1, 0]", response.body
  end

  test "so is one that is held first" do
    Comment.where(commenter: "Bob").update_all(article_id: @to.id)
    get "/search/held", params: { pinned: "false", mood: "glad", to: "#{@from.id}-a-slug" }
    assert_equal "[[\"#{@from.title}\"], [1, 1, 1], true, #{@from.id}, 5, true]", response.body
    get "/search/held", params: { pinned: "true", mood: "sad", to: "0" }
    assert_equal "[[\"#{@to.title}\"], [0, 0, 2], false, nil, 4, true]", response.body
  end

  test "a scope, a Hash that is held and a counter cast it too" do
    ann = Comment.find_by!(commenter: "Ann")
    ann.update!(votes: 0)
    get "/search/elsewhere", params: { to: "#{@from.id}-a-slug", votes: "0", comment: "#{ann.id}-ann" }
    assert_equal "[2, 2, 2, 1, 0, 1]", response.body
    assert_equal 1, ann.reload.votes
    [ "", "none" ].each do |votes|
      get "/search/elsewhere", params: { to: "#{@from.id}-a-slug", votes: votes, comment: "none" }
      assert_equal "[2, 2, 2, 0, 0, 0]", response.body, votes
    end
    assert_equal 1, ann.reload.votes
  end

  test "an id is one there however a method answers it" do
    get "/search/ways", params: { to: "#{@from.id}-a-slug" }
    assert_equal "1 [2, 2, 2, 2]", response.body
  end

  test "a key naming this model's own table is cast by this model, and a stored label is written" do
    @from.comments.create!(commenter: "ann", body: "Nicest", mood: "glad", pinned: false)
    get "/search/qualified", params: { who: "ann" }
    assert_equal "[1, 1]", response.body
  end

  test "a key that ends as an id but is no column is what was sent" do
    get "/search/session", params: { session_id: "cs_12" }
    assert_equal "cs_12", response.body
    get "/search/session"
    assert_response :bad_request
  end

  test "a method that replaces the parent's answers its own" do
    get "/search/title", params: { title: "Monday" }
    assert_equal "Monday", response.body
  end

  test "a bulk write casts them by the column" do
    patch "/search", params: { mood: "sad", pinned: "true", to: "#{@to.id}-a-slug" }
    assert_response :success
    assert_equal @to.title, response.body
    ann = Comment.find_by!(commenter: "Ann")
    assert_equal [ "sad", true, @to.id ], [ ann.mood, ann.pinned, ann.article_id ]
    assert_equal 2, Comment.where(pinned: true).count
  end

  test "a bulk write reads a text for an integer as Rails does" do
    [ [ "5-a-slug", 5 ], [ "1e2", 1 ], [ "none", 0 ], [ " ", nil ] ].each do |text, votes|
      Comment.update_all(votes: text)
      assert_equal [ votes, votes ], Comment.pluck(:votes), text
    end
  end

  test "a record with a String key is found by what was sent" do
    pass = Pass.new(label: "Monday")
    pass.id = "7-mon"
    pass.save!
    get "/search/pass", params: { id: "7-mon", but: "Friday" }
    assert_equal "Monday", response.body
    get "/search/pass", params: { id: "7-mon", but: "Monday" }
    assert_response :no_content
  end

  test "a String key the schema declares is one too, rooted or through a relation" do
    slug = Slug.new(label: "Tuesday")
    slug.id = "8-tue"
    slug.save!
    get "/search/slug", params: { id: "8-tue" }
    assert_response :success
    assert_equal "Tuesday Tuesday", response.body
    get "/search/slug"
    assert_response :bad_request
  end
end
"##,
        )
}

#[test]
fn it_is_cast_by_the_column_it_goes_to() {
    searches().run_test(SEARCHES).assert_passes();
}

/// The other runtimes have no `ParameterMissing`: there the key is read as before.
#[test]
fn a_target_without_the_exception_reads_it_as_an_id() {
    let (emitted, errors) = emit_and_run::real_blog()
        .edit(
            "app/controllers/articles_controller.rb",
            "  # GET /articles/new\n",
            "  def rename\n    article = Article.find(params.expect(:article))\n    article.update(title: params.expect(:title))\n    redirect_to article\n  end\n\n  # GET /articles/new\n",
        )
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  patch \"/rename\", to: \"articles#rename\"\n")
        .emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let controller = std::fs::read_to_string(emitted.join("src/controllers/articles_controller.rs")).unwrap();
    assert!(controller.contains("fn rename") && !controller.contains("require_key"), "{controller}");
}

const KEYS: &str = "test/controllers/keys_controller_test.rb";

/// A schema that keys a table on a String `id`: `:id` is then the text that
/// was sent, wherever the action reads it, a local in between included.
fn string_id() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  add_foreign_key \"comments\", \"articles\"\n",
            "  create_table \"tickets\", id: :string, force: :cascade do |t|\n    t.string \"label\"\n  end\n\n  add_foreign_key \"comments\", \"articles\"\n",
        )
        .write("app/models/ticket.rb", "class Ticket < ApplicationRecord\nend\n")
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/key\", to: \"keys#show\"\n  get \"/key/held\", to: \"keys#held\"\n",
        )
        .write(
            "app/controllers/keys_controller.rb",
            r##"class KeysController < ApplicationController
  def show = render(plain: Ticket.find(params.expect(:id)).label)

  def held
    key = params.expect(:id)
    render plain: "#{Ticket.find(key).label} #{Ticket.where(id: key).count}"
  end
end
"##,
        )
        .write(
            KEYS,
            r##"require "test_helper"

class KeysControllerTest < ActionDispatch::IntegrationTest
  setup { Ticket.create!(id: "t-9", label: "Ninth") }

  test "a String `id` the schema declares is the text that was sent" do
    get "/key", params: { id: "t-9" }
    assert_response :success
    assert_equal "Ninth", response.body
    get "/key/held", params: { id: "t-9" }
    assert_response :success
    assert_equal "Ninth 1", response.body
  end

  test "and a request without it is a bad request there too" do
    [ "/key", "/key/held" ].each do |path|
      get path
      assert_response :bad_request
      get path, params: { id: { a: "b" } }
      assert_response :bad_request
    end
  end
end
"##,
        )
}

#[test]
fn a_string_id_the_schema_declares_is_what_was_sent() {
    string_id().run_test(KEYS).assert_passes();
}
