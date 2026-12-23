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
         got = Article.search(options)\nraise got unless got == {EXPECTED:?}\nraise \"draft\" unless Article.draft({{ title: \"T\" }}) == \"T\"\nputs \"keys passed\"\n"
    );
    let run = search().run_spinel(&script);
    run.assert_passes();
    assert!(run.stdout.contains("keys passed"), "{}", run.stdout);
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
    assert!(model.contains("articles_path(page: self.article_id.to_s)") || model.contains("articles_path(page: article_id.to_s)"), "{model}");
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
