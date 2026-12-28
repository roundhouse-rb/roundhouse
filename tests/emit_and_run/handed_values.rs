//! Values handed to a model method, a route helper or a partial, whose emitted type or keys were another's.

use super::emit_and_run;

const SEARCH: &str = r#"
  def self.draft(attributes)
    attributes.merge(position: 3)[:title]
  end

  def self.search(options)
    forced = options.merge(scope: "forced")
    kept = options.except(:admin)
    picked = options.slice(:scope, :missing)
    [
      forced[:scope], forced["scope"], forced.key?(:admin), kept.key?(:admin), kept.key?("admin"), kept[:scope],
      picked.key?(:scope), picked.key?(:missing), options.values_at(:scope, :missing), options.dig(:filter, :state),
      options.reverse_merge(scope: "default", page: "1")[:scope], options.reverse_merge(scope: "default", page: "1")[:page]
    ].inspect
  end
"#;

const EXPECTED: &str = r#"["forced", "forced", true, false, false, "published", true, false, ["published", nil], "open", "published", "1"]"#;

fn search() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("app/models/article.rb", "  validates :title, presence: true\n", &format!("  validates :title, presence: true\n{SEARCH}"))
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"search\", to: \"searches#show\"\n")
        .write(
            "app/controllers/searches_controller.rb",
            "class SearchesController < ApplicationController\n  def show\n    Article.draft(draft_params) if params[:article]\n    render plain: Article.search(params)\n  end\n\n  private\n\n  def draft_params\n    params.require(:article).permit(:title)\n  end\nend\n",
        )
        .write(
            "test/controllers/searches_controller_test.rb",
            &format!(
                "require \"test_helper\"\n\nclass SearchesControllerTest < ActionDispatch::IntegrationTest\n  test \"keys\" do\n    \
                 get \"/search?scope=published&admin=1&filter[state]=open\"\n    assert_equal {EXPECTED:?}, response.body\n  end\nend\n"
            ),
        )
}

/// `params.merge(admin: false)` left the request's "admin" beside it, and `except(:admin)` removed nothing (#1658).
#[test]
fn a_symbol_names_the_requests_key_on_params_a_model_is_handed() {
    search().run_test("test/controllers/searches_controller_test.rb").assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_symbol_names_the_requests_key_on_params_a_model_is_handed_on_spinel() {
    let script = format!(
        "options = {{ \"scope\" => \"published\", \"admin\" => \"1\", \"filter\" => {{ \"state\" => \"open\" }} }}\n\
         got = Article.search(options)\nraise got unless got == {EXPECTED:?}\nraise \"draft\" unless Article.draft(SearchesArticleParams.from_raw({{ \"article\" => {{ \"title\" => \"T\" }} }})) == \"T\"\nputs \"keys passed\"\n"
    );
    let run = search().run_spinel(&script);
    run.assert_passes();
    assert!(run.stdout.contains("keys passed"), "{}", run.stdout);
}

/// The permitted params themselves: `merge` answered NoMethodError where only the model merged them.
#[test]
fn a_model_merges_into_the_permitted_params_it_is_handed() {
    let model = "\n  def self.search(attributes)\n    [attributes.merge(position: 3)[:title], attributes.merge(title: \"mine\")[:title], attributes[:title]].inspect\n  end\n";
    searching(model, "  def show\n    render plain: Article.search(params.require(:article).permit(:title))\n  end\n", "")
        .write(
            "test/controllers/searches_controller_test.rb",
            "require \"test_helper\"\n\nclass SearchesControllerTest < ActionDispatch::IntegrationTest\n  test \"merge\" do\n    get \"/search?article[title]=theirs\"\n    assert_equal '[\"theirs\", \"mine\", \"theirs\"]', response.body\n  end\nend\n",
        )
        .run_test("test/controllers/searches_controller_test.rb")
        .assert_passes();
}

/// What the controller merged stays when the model merges again: Rails' answers are 3 and "mine".
#[test]
fn a_second_merge_keeps_what_the_first_wrote() {
    let model = "\n  def self.search(attributes)\n    more = attributes.merge(extra: 1)\n    [more[\"position\"], attributes.merge(position: \"mine\")[\"position\"], more[\"title\"]].inspect\n  end\n";
    searching(model, "  def show\n    render plain: Article.search(params.require(:article).permit(:title).merge(position: 3))\n  end\n", "")
        .write(
            "test/controllers/searches_controller_test.rb",
            "require \"test_helper\"\n\nclass SearchesControllerTest < ActionDispatch::IntegrationTest\n  test \"merge\" do\n    get \"/search?article[title]=theirs\"\n    assert_equal '[3, \"mine\", \"theirs\"]', response.body\n  end\nend\n",
        )
        .run_test("test/controllers/searches_controller_test.rb")
        .assert_passes();
}

/// `Article.search` (and what `model` adds beside it) over the params of `GET /search`, called as `action` writes it.
fn searching(model: &str, action: &str, expected: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("app/models/article.rb", "  validates :title, presence: true\n", &format!("  validates :title, presence: true\n{model}"))
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"search\", to: \"searches#show\"\n")
        .write("app/controllers/searches_controller.rb", &format!("class SearchesController < ApplicationController\n{action}end\n"))
        .write(
            "test/controllers/searches_controller_test.rb",
            &format!(
                "require \"test_helper\"\n\nclass SearchesControllerTest < ActionDispatch::IntegrationTest\n  test \"keys\" do\n    \
                 get \"/search?scope=published&admin=1&filter[state]=open\"\n    assert_equal {expected:?}, response.body\n  end\nend\n"
            ),
        )
}

fn answers(model: &str, action: &str, expected: &str) {
    searching(model, action, expected).run_test("test/controllers/searches_controller_test.rb").assert_passes();
}

const FINDER: &str = r#"
  def self.search(options)
    Finder.new(options).run
  end

  class Finder
    def initialize(options)
      @options = options
    end

    def run
      forced = @options.merge(admin: "0")
      kept = @options.except(:admin)
      picked = @options.slice(:scope, :missing)
      [
        forced[:admin], forced["admin"], forced.keys.size, kept.key?("admin"), kept[:scope], picked.key?("scope"), picked.keys.size,
        @options.values_at(:scope, :missing), @options.dig(:filter, :state), handed_on
      ].inspect
    end

    def handed_on
      held = @options
      [held.except(:admin).key?("admin"), Article.without_admin(@options)]
    end
  end

  def self.without_admin(attributes)
    attributes.except(:admin).key?("admin")
  end
"#;

const FOUND: &str = r#"["0", "0", 3, false, "published", true, 1, ["published", nil], "open", [false, false]]"#;

/// An object that keeps the params it is handed left the request's "admin" in `@options.except(:admin)` (#1658).
#[test]
fn a_symbol_names_the_requests_key_on_params_an_object_keeps() {
    answers(FINDER, "  def show\n    render plain: Article.search(params)\n  end\n", FOUND);
}

/// The params reach the model through an ivar a `before_action` sets, the controller's own or its superclass's.
#[test]
fn a_symbol_names_the_requests_key_on_params_a_controller_keeps() {
    let show = "  before_action :set_filter\n\n  def show\n    render plain: Article.search(@filter)\n  end\n";
    let set = "\n  private\n\n  def set_filter\n    @filter = params\n  end\n";
    answers(FINDER, &format!("{show}{set}"), FOUND);
    searching(FINDER, show, FOUND)
        .edit("app/controllers/application_controller.rb", "  stale_when_importmap_changes\n", &format!("  stale_when_importmap_changes\n{set}"))
        .run_test("test/controllers/searches_controller_test.rb")
        .assert_passes();
}

const EITHER: &str = r#"
  def self.search(options)
    [
      options[:scope], options.fetch(:scope), options.fetch(:missing, "d"), options.key?(:scope), options.has_key?(:missing),
      options.except(:scope).key?(:scope)
    ].inspect
  end
"#;

const EITHER_SHOW: &str = "  def show\n    render plain: Article.search(params) + Article.search({ scope: \"s\" })\n  end\n";

const EITHER_FOUND: &str = r#"["published", "published", "d", true, false, false]["s", "s", "d", true, false, false]"#;

/// One caller hands the request's params and another a Symbol-keyed Hash: `key?` answered false and `fetch` raised.
#[test]
fn a_symbol_names_either_key_where_callers_hand_params_or_a_hash() {
    answers(EITHER, EITHER_SHOW, EITHER_FOUND);
}

const REQUEST: &str = r#"{ "scope" => "published", "admin" => "1", "filter" => { "state" => "open" } }"#;

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_symbol_names_the_requests_key_on_params_an_object_keeps_on_spinel() {
    let script = format!("got = Article.search({REQUEST})\nraise got unless got == {FOUND:?}\nputs \"kept passed\"\n");
    let run = searching(FINDER, "  def show\n    render plain: Article.search(params)\n  end\n", FOUND).run_spinel(&script);
    run.assert_passes();
    assert!(run.stdout.contains("kept passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_symbol_names_either_key_where_callers_hand_params_or_a_hash_on_spinel() {
    let script = format!(
        "got = Article.search({REQUEST}) + Article.search({{ scope: \"s\" }})\nraise got unless got == {EITHER_FOUND:?}\nputs \"either passed\"\n"
    );
    let run = searching(EITHER, EITHER_SHOW, EITHER_FOUND).run_spinel(&script);
    run.assert_passes();
    assert!(run.stdout.contains("either passed"), "{}", run.stdout);
}

/// Both at once: an object kept either.
#[test]
fn a_symbol_names_either_key_on_an_ivar_holding_params_or_a_hash() {
    let model = r#"
  def self.search(options)
    Finder.new(options).run
  end

  class Finder
    def initialize(options)
      @options = options
    end

    def run
      [@options[:scope], @options.fetch(:scope), @options.key?(:scope), @options.merge(scope: "m")[:scope], @options.except(:scope).key?(:scope)].inspect
    end
  end
"#;
    answers(
        model,
        "  def show\n    render plain: Article.search(params) + Article.search({ scope: \"s\" })\n  end\n",
        r#"["published", "published", true, "m", false]["s", "s", true, "m", false]"#,
    );
}

/// `comments/_card` handed a collection of articles declared a `Comment`, and answered 500 on Spinel (#1594).
#[test]
fn a_partial_is_declared_with_the_record_it_is_handed() {
    let (emitted, errors) = emit_and_run::real_blog()
        .write("app/views/comments/_card.html.erb", "<b><%= card.title %></b>\n")
        .edit(
            "app/views/articles/index.html.erb",
            "<% content_for :title, \"Articles\" %>",
            "<% content_for :title, \"Articles\" %>\n<%= render partial: \"comments/card\", collection: @articles %>",
        )
        .emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:?}");
    let rbs = std::fs::read_to_string(emitted.join("app/views/comments/_card.rbs")).expect("partial sidecar");
    assert!(rbs.contains("Article card"), "{rbs}");
    let own = std::fs::read_to_string(emitted.join("app/views/comments/_comment.rbs")).expect("partial sidecar");
    assert!(own.contains("Comment comment"), "{own}");
}

/// An overriding reader that calls `super` answers the column's type, so a route helper's query option converts it (#1618).
#[test]
fn an_overriding_reader_has_the_columns_type_in_a_query_option() {
    let (emitted, errors) = emit_and_run::real_blog()
        .edit(
            "app/models/comment.rb",
            "  belongs_to :article\n",
            "  belongs_to :article\n\n  def article_id\n    super\n  end\n\n  def page_path\n    Rails.application.routes.url_helpers.articles_path(page: article_id)\n  end\n",
        )
        .emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:?}");
    let model = std::fs::read_to_string(emitted.join("app/models/comment.rb")).expect("comment.rb");
    assert!(model.contains("articles_path(page: self.article_id.to_s)") || model.contains("articles_path(page: article_id.to_s)") || model.contains("articles_path(page: (route_segment_0 = self.article_id"), "{model}");
}

/// `association(:x)` on a record nothing types reads the runtime's proxy, which took every association for rich text
/// on a model whose `respond_to_missing?` answers any predicate.
#[test]
fn an_untyped_records_association_answers_whether_it_is_loaded() {
    let run = emit_and_run::real_blog()
        .edit(
            "app/models/comment.rb",
            "  belongs_to :article\n",
            "  belongs_to :article\n\n  def method_missing(name, *args)\n    name.to_s.end_with?(\"?\") ? false : super\n  end\n\n  def respond_to_missing?(name, include_private = false)\n    name.to_s.end_with?(\"?\") || super\n  end\n\n  def self.probe(record, name)\n    [record.association(name).loaded?, record.association(name).target&.id]\n  end\n",
        )
        .run_ruby(
            r#"article = Article.new(title: "Title", body: "A body long enough")
article.save
comment = Comment.new(article_id: article.id, commenter: "c", body: "b")
comment.save
comment = Comment.find(comment.id)
before = Comment.probe(comment, :article)
comment.article
got = [before, Comment.probe(comment, :article)]
raise "got #{got.inspect}" unless got == [[false, nil], [true, article.id]]
puts "association passed"
"#,
        );
    run.assert_passes();
    assert!(run.stdout.contains("association passed"), "{}", run.stdout);
}

/// A `permit` result holds Symbols, which a plain `merge` finds: it stays one where no call hands the request's own
/// params. Spinel refuses the keyed merge on a typed Hash (campfire's `FirstRun`).
#[test]
fn a_merge_on_permitted_params_stays_a_merge() {
    let (emitted, errors) = emit_and_run::real_blog()
        .edit("app/models/article.rb", "  validates :title, presence: true\n", "  validates :title, presence: true\n\n  def self.start(attributes)\n    new(attributes.merge(body: \"A body long enough\"))\n  end\n")
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  post \"start\", to: \"starts#create\"\n")
        .write(
            "app/controllers/starts_controller.rb",
            "class StartsController < ApplicationController\n  def create\n    Article.start(start_params).save\n    head :ok\n  end\n\n  private\n\n  def start_params\n    params.require(:article).permit(:title)\n  end\nend\n",
        )
        .emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:?}");
    let model = std::fs::read_to_string(emitted.join("app/models/article.rb")).expect("article.rb");
    assert!(!model.contains("indifferent_merge"), "{model}");
}

/// `Model.create!` over a permit chain written in the action called a factory only a `<x>_params` helper asked for.
#[test]
fn creating_over_an_inline_permit_chain_has_its_factory() {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  post \"drafts\", to: \"drafts#create\"\n  post \"soft\", to: \"drafts#soft\"\n")
        .write(
            "app/controllers/drafts_controller.rb",
            "class DraftsController < ApplicationController\n  def create\n    article = Article.create!(params.require(:article).permit(:title, :body))\n    render plain: article.title\n  end\n\n  def soft\n    article = Article.create(params.require(:article).permit(:title, :body))\n    render plain: article.persisted?.to_s\n  end\nend\n",
        )
        .write(
            "test/controllers/drafts_controller_test.rb",
            "require \"test_helper\"\n\nclass DraftsControllerTest < ActionDispatch::IntegrationTest\n  test \"create\" do\n    post \"/drafts\", params: { article: { title: \"T\", body: \"A body long enough\", id: 99 } }\n    assert_equal \"T\", response.body\n    assert_not_equal 99, Article.order(:id).last.id\n    post \"/soft\", params: { article: { title: \"\", body: \"b\" } }\n    assert_equal \"false\", response.body\n  end\nend\n",
        )
        .run_test("test/controllers/drafts_controller_test.rb")
        .assert_passes();
}

/// A splat may hold no default, which the call finding either key takes as an argument of its own.
#[test]
fn a_fetch_whose_default_is_splatted_reads_the_hash_beside_params() {
    let model = "\n  def self.search(options, rest)\n    options.fetch(:scope, *rest)\n  end\n";
    let show = "  def show\n    return render(plain: Article.search(params, [])) if params[:whole]\n    \
                render plain: Article.search({ scope: \"s\" }, []) + Article.search({ scope: \"s\" }, [\"d\"])\n  end\n";
    answers(model, show, "ss");
}

/// A Symbol misses a String key in a program's own Hash, whoever else hands the method params.
#[test]
fn a_symbol_misses_the_string_key_of_a_hash_beside_params() {
    let model = "\n  def self.search(options)\n    [options.key?(:scope), options.has_key?(:scope), options.fetch(:scope, \"d\")].inspect\n  end\n";
    let show = "  def show\n    return render(plain: Article.search(params)) if params[:whole]\n    \
                render plain: Article.search({ \"scope\" => \"s\" })\n  end\n";
    answers(model, show, r#"[false, false, "d"]"#);
}
