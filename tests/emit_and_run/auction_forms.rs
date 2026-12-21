//! auction-rails' form flow, overlaid on the blog: a concern holding the
//! form's field list as a frozen constant that `params.expect` names (and
//! whose module name is the one `<Resource>Params` would take), a
//! has_many :through `tag_ids` posted from check boxes, a form partial that
//! marks itself submitted `if action_name == "create"`, `button_to` with
//! `params:` and `form:`, a live check that calls `record.validate` and
//! answers `as: :turbo_stream`, a record built on a helper's association,
//! a missing record answered 404 (`show_exceptions = :rescuable`), record
//! ordering, `Time#change`, `broadcasts(stream)`, a `datetime_local_field`
//! whose `value:` reads a String attribute, and `Time.find_zone("UTC")`
//! called on directly.

use super::emit_and_run;

const FILE: &str = "test/controllers/drafts_controller_test.rb";

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  add_foreign_key \"comments\", \"articles\"\n",
            "  create_table \"tags\", force: :cascade do |t|\n    t.string \"name\"\n  end\n\n  create_table \"taggings\", force: :cascade do |t|\n    t.integer \"article_id\", null: false\n    t.integer \"tag_id\", null: false\n  end\n\n  add_foreign_key \"comments\", \"articles\"\n",
        )
        .edit(
            "app/models/article.rb",
            "  has_many :comments, dependent: :destroy\n",
            "  has_many :comments, dependent: :destroy\n  has_many :taggings, dependent: :destroy\n  has_many :tags, through: :taggings\n  attribute :publish_local, :string\n\n  before_validation :strip_title\n\n  def strip_title\n    self.title = title.to_s.strip\n  end\n\n  def publish_at\n    Time.find_zone(\"UTC\").iso8601(publish_local)\n  end\n",
        )
        .write("app/models/tag.rb", "class Tag < ApplicationRecord\n  has_many :taggings\nend\n")
        .write("app/models/tagging.rb", "class Tagging < ApplicationRecord\n  belongs_to :article\n  belongs_to :tag\nend\n")
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  resources :drafts, only: %i[ new create ]\n  namespace :drafts do\n    resource :check, only: :create\n  end\n  post \"/articles/:article_id/notes\", to: \"notes#create\", as: :article_notes\n",
        )
        .write(
            "app/controllers/concerns/article_params.rb",
            "module ArticleParams\n  FIELDS = [ :title, :body, :publish_local, { tag_ids: [] } ].freeze\n\n  private\n    def draft_params\n      params.expect(article: FIELDS)\n    end\nend\n",
        )
        .write(
            "app/controllers/drafts_controller.rb",
            "class DraftsController < ApplicationController\n  include ArticleParams\n\n  def new\n    @article = Article.new\n  end\n\n  def create\n    @article = Article.new(draft_params)\n    if @article.save\n      redirect_to article_path(@article)\n    else\n      render :new, status: :unprocessable_content\n    end\n  end\nend\n",
        )
        .write(
            "app/controllers/drafts/checks_controller.rb",
            "class Drafts::ChecksController < ApplicationController\n  include ArticleParams\n\n  def create\n    @article = Article.new(draft_params)\n    @article.validate\n  end\nend\n",
        )
        .write(
            "app/controllers/notes_controller.rb",
            "class NotesController < ApplicationController\n  def create\n    @comment = current_article.comments.build(note_params)\n    @comment.save!\n    redirect_to article_path(current_article)\n  end\n\n  private\n    def current_article\n      @current_article ||= Article.find(params.expect(:article_id))\n    end\n\n    def note_params\n      params.expect(comment: [ :commenter, :body ])\n    end\nend\n",
        )
        .write(
            "app/views/drafts/new.html.erb",
            "<%= render \"form\", article: @article %>\n<%= button_to \"Quick draft\", drafts_path, params: { article: { title: \"Quick\", body: \"Quick body text\", tag_ids: [ 2, 1 ] } }, form: { data: { turbo: false }, class: \"quick\" } %>\n<img\nsrc=\"/install-edge.png\" alt=\"edge\">\n<span data-disabled=\"1\">x</span>\n<input title=\"a value\" value=\"abc\"><button type=\"button\"\u{c}disabled>off</button>\n",
        )
        .write(
            "app/views/drafts/_form.html.erb",
            "<%= form_with model: article, url: drafts_path, data: { submitted: (true if action_name == \"create\") } do |form| %>\n  <%= form.text_field :title %>\n  <%= form.text_area :body %>\n  <%= form.datetime_local_field :publish_local, value: article.publish_local %>\n  <%= form.collection_check_boxes :tag_ids, Tag.order(:name), :id, :name %>\n  <%= form.submit %>\n<% end %>\n",
        )
        .write(
            "app/views/drafts/checks/create.turbo_stream.erb",
            "<%= turbo_stream.replace \"draft_errors\" do %><p id=\"draft_errors\"><%= @article.errors.full_messages.to_sentence %>|<%= @article.title %>|</p><% end %>\n",
        )
        .write(
            FILE,
            r##"require "test_helper"

class DraftsControllerTest < ActionDispatch::IntegrationTest
  setup do
    @red = Tag.create!(name: "red")
    @blue = Tag.create!(name: "blue")
  end

  test "the form posts tag ids through the concern's field list" do
    post drafts_url, params: { article: { title: "Tagged", body: "A body long enough", tag_ids: [ "", @red.id, @blue.id ] } }
    article = Article.find_by!(title: "Tagged")
    assert_redirected_to article_url(article)
    assert_equal [ @red, @blue ].sort, article.tags.sort
    # The concern keeps its name; the params class takes another.
    assert_equal :title, ArticleParams::FIELDS.first
  end

  test "an invalid draft re-renders the form marked as submitted" do
    post drafts_url, params: { article: { title: "", body: "short" } }
    assert_response :unprocessable_content
    assert_select "form[data-submitted]"
    get new_draft_url
    assert_select "form[data-submitted]", 0
  end

  test "button_to sends its params as hidden inputs and its form options on the form" do
    get new_draft_url
    assert_select "form.quick[data-turbo=false]"
    assert_match 'name="article[title]" value="Quick"', response.body
    assert_match(/name="article\[tag_ids\]\[\]" value="2".*name="article\[tag_ids\]\[\]" value="1"/m, response.body)
    assert_select "[action$='/drafts']"
    assert_select "form.quick[action$='/drafts']"
    # A name after any whitespace, and only a whole one.
    assert_select "[src*='install-edge']"
    # Whole names after any HTML whitespace (form feed too), and never a
    # word inside another attribute's quoted value.
    assert_select "[disabled]"
    assert_select "button[disabled]"
    assert_select "span[disabled]", 0
    assert_select "input[value='abc']"
    assert_select "form.quick button[params]", 0
  end

  test "a datetime-local field writes a String value as given and a nil one not at all" do
    get new_draft_url
    assert_select "input[type=datetime-local][name='article[publish_local]']"
    assert_select "input[type=datetime-local][value]", 0
    post drafts_url, params: { article: { title: "", body: "short", publish_local: "2026-01-02T03:04" } }
    assert_select "input[type=datetime-local][value='2026-01-02T03:04']"
  end

  test "a named zone reads a local time" do
    article = Article.new(publish_local: "2026-01-02T03:04")
    assert_equal Time.utc(2026, 1, 2, 3, 4), article.publish_at
  end

  test "a live check validates as Rails does and answers as a stream" do
    post drafts_check_url, params: { article: { title: "  Padded  ", body: "short" } }, as: :turbo_stream
    assert_response :success
    assert_equal "text/vnd.turbo-stream.html", response.media_type
    assert_select "turbo-stream[action=replace][target=draft_errors]"
    assert_match "Body is too short (minimum is 10 characters)|Padded|", response.body
  end

  test "a record built on a helper's association" do
    article = Article.create!(title: "Noted", body: "A body long enough")
    assert_difference(-> { article.comments.count }, 1) do
      post article_notes_url(article), params: { comment: { commenter: "Ann", body: "Hi" } }
    end
    assert_redirected_to article_url(article)
  end

  test "a missing record answers 404" do
    get "/articles/999999"
    assert_response :not_found
  end

  test "times change with Rails' cascade" do
    t = Time.utc(2026, 1, 2, 3, 4, 5)
    assert_equal Time.utc(2026, 1, 2, 3, 0, 0), t.change(min: 0)
    assert_equal Time.utc(2026, 1, 2, 3, 4, 0), t.change(sec: 0)
    assert_equal Time.utc(2027, 1, 2, 3, 4, 5), t.change(year: 2027)
  end

  test "broadcasts lists what a stream was sent" do
    assert_difference(-> { broadcasts("articles").size }, 1) do
      perform_enqueued_jobs { Article.create!(title: "Loud", body: "A body long enough") }
    end
  end
end
"##,
        )
}

#[test]
fn auction_form_flow_runs() {
    app().run_test(FILE).assert_passes();
}

/// The fold reads only a list whose value is certain: frozen, defined
/// once, and named by a reference that one scope answers. A folded filter
/// lowers to a params class; each of these stays the constant reference.
#[test]
fn an_uncertain_filter_constant_is_not_folded() {
    let modules = "module Frozen\n  LIST = [ :title ].freeze\nend\n\n\
module Unfrozen\n  LIST = [ :title ]\nend\n\n\
module Shared\n  LIST = [ :title, :body ].freeze\nend\n\n\
module Drafts\n  module Shared\n    LIST = [ :title ].freeze\n  end\nend\n";
    let controller = "class Drafts::FieldsController < ApplicationController\n  def create\n    @frozen = params.expect(article: Frozen::LIST)\n    @unfrozen = params.expect(article: Unfrozen::LIST)\n    @shared = params.expect(article: Shared::LIST)\n    @rooted = params.expect(article: ::Shared::LIST)\n    head :ok\n  end\nend\n";
    let (emitted, _errors) = emit_and_run::real_blog()
        .write("app/controllers/concerns/fields.rb", modules)
        .write("app/controllers/drafts/fields_controller.rb", controller)
        .emit(roundhouse::project::BuildTarget::Ruby);
    let out = std::fs::read_to_string(emitted.join("app/controllers/drafts/fields_controller.rb")).unwrap();
    let line = |ivar: &str| out.lines().find(|l| l.trim_start().starts_with(ivar)).unwrap_or_default().to_string();
    assert!(line("@frozen =").contains("expect_present"), "{out}");
    assert!(line("@unfrozen =").contains("Unfrozen::LIST"), "{out}");
    assert!(line("@shared =").contains("Shared::LIST"), "{out}");
    assert!(line("@rooted =").contains("[\"title\", \"body\"]"), "{out}");
}
