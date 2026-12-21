//! Wave 21b CRuby compiler/ingest/lower/emit parity regressions (`--target ruby`).
//!
//! Covers:
//! 1. `super(*args, &block)` and `super(&block)` block forwarding.
//! 2. Post-rest multi-write coercion (`first, *, last = expr`) on non-literal RHS.
//! 3. `lower::inquiry` leaving standard Numeric/Enumerable/Object predicates and
//!    dynamic hash subscript reads (`h[:sent].positive?`) intact when not an inquirer.
//! 4. `lower_assert_raises` popping Minitest's trailing failure-message argument.
//! 5. `before_validation ..., on: %i[create update]` running on both create & update.
//! 6. `respond_to?` constant folding respecting dynamic subclasses of `StandardError`.
//! 7. `Current.set(attrs) { ... }` runtime method emitted on CRuby for `CurrentAttributes`.
//! 8. `config.filter_parameters += [..., ->(_k, _v) { ... }]` preserving sibling literals.
//! 9. `validates ..., exclusion: { in: RESERVED_KEYS }` where `RESERVED_KEYS` uses splat.
//! 10. `identified_by :current_email` synthesized as `attr_accessor`.
//! 11. Concern `included do rescue_from ... end` spliced into including controllers.
//! 12. Controller-body `allow_browser` (including multiple declarations) enforced on CRuby.
//! 13. Non-null columns without schema default starting as `nil` on CRuby so
//!     `before_validation` `self.position ||= ...` runs cleanly.
//! 14. `relation_ivar_materialize` skipping intermediate `@ivar = @ivar.where(...)` chains.
//! 15. `.includes(:article).references(:article).order("articles.title")` joining unaliased
//!     `LEFT OUTER JOIN articles` so `articles.title` resolves.
//! 16. `normalize_trailing_kwargs` keeping kwargs unbraced on methods with optional/keyword
//!     params ending in `extra: {}`, `blank` not folding `person.present?` to `false` in the
//!     `else` of `person.is_a?(Article)`, and `RouteHelpers` exposing included public instance
//!     methods + Array/extra query params on CRuby.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

const WAVE21B_CONCERN: &str = r##"module Wave21bRescueConcern
  extend ActiveSupport::Concern

  included do
    rescue_from ActiveRecord::RecordNotFound, with: :render_concern_not_found
  end

  private

  def render_concern_not_found
    render plain: "concern-404", status: :not_found
  end
end
"##;

const WAVE21B_CONTROLLER: &str = r##"class Wave21bController < ApplicationController
  include Wave21bRescueConcern

  allow_browser versions: :modern
  allow_browser versions: { safari: 17.2 }, block: -> { next }
  allow_browser versions: { chrome: 123, firefox: 125 }

  def show
    @article = Article.find(params[:id])
    render plain: "found:#{@article.title}"
  end

  def chained
    @comments = Comment.where(article_id: params[:id].to_i)
    @comments = @comments.where(commenter: params[:commenter]) if params[:commenter].present?
    @comments = @comments.order(:id).to_a
    render plain: @comments.map(&:commenter).join(",")
  end
end
"##;

const WAVE21B_CURRENT: &str = r##"class Wave21bCurrent < ActiveSupport::CurrentAttributes
  attribute :actor
end
"##;

const WAVE21B_SUPPORT: &str = r##"class Wave21bParent
  def wrap(*args, &block)
    block ? block.call(args.join("-")) : args.join("-")
  end
end

class Wave21bChild < Wave21bParent
  def wrap(*args, &block)
    super(*args, &block)
  end
end

class Wave21bConnection
  identified_by :current_email
end

class Wave21bLookup
  include Rails.application.routes.url_helpers

  def self.for(item)
    if item.is_a?(Article)
      item.title
    else
      item.present? ? "str:#{item}" : "blank"
    end
  end

  def resolve_route(sym)
    public_send(sym)
  end
end

class Wave21bCatalog
  BASE = %w[alpha beta].freeze
end
"##;

const WAVE21B_ITEM: &str = r##"class Wave21bItem < ApplicationRecord
  RESERVED = [*Wave21bCatalog::BASE, "reserved"].freeze

  validates :code, exclusion: { in: RESERVED }
  validates :rank, presence: true
  before_validation :assign_defaults, on: %i[create update]

  private

  def assign_defaults
    self.position ||= (Wave21bItem.maximum(:position) || 0) + 1
    self.rank ||= self.position * 10
    self.color_key ||= "blue"
  end
end
"##;

const WAVE21B_TEST: &str = r##"require "test_helper"

class Wave21bTest < ActionDispatch::IntegrationTest
  class CodedError < StandardError
    def code
      :boom
    end
  end

  def helper_with_extra(list, state: "ok", note: nil, extra: {})
    { count: list.size, state: state, note: note, extra: extra }
  end

  def inspect_error(err)
    err.respond_to?(:code) ? err.code : :none
  end

  test "wave21b compiler parity" do
    # 1. super(*args, &block)
    child = Wave21bChild.new
    assert_equal "a-b!", child.wrap("a", "b") { |s| "#{s}!" }

    # 2. post-rest multi-write coercion on non-literal RHS
    src = %w[first mid1 mid2 last]
    head, *, tail = src
    assert_equal "first", head
    assert_equal "last", tail

    # 3. inquiry does not corrupt numeric/hash-subscript predicates
    row = { label: "ok", sent: 2, empty_count: 0 }
    assert row[:sent].positive?
    assert row[:empty_count].zero?

    # 4. assert_raises trailing failure message argument
    msg = "expected argument error"
    err = assert_raises(ArgumentError, msg) { raise ArgumentError, "bad" }
    assert_equal "bad", err.message

    # 5 & 9 & 13. before_validation on: %i[create update], exclusion splat const,
    # and non-null no-default columns starting nil so ||= runs
    bad = Wave21bItem.new(code: "reserved")
    assert_not bad.valid?
    i1 = Wave21bItem.create!(code: "ok1")
    i2 = Wave21bItem.create!(code: "ok2")
    assert_equal 1, i1.position
    assert_equal 2, i2.position
    assert_equal 10, i1.rank
    assert_equal 20, i2.rank
    assert_equal "blue", i1.color_key
    i1.update!(color_key: nil)
    assert_equal "blue", i1.reload.color_key

    # 6. respond_to? on StandardError subclass
    assert_equal :boom, inspect_error(CodedError.new("x"))

    # 7. Current.set runtime method on CRuby (dynamic dispatch bypasses inline lowering)
    Wave21bCurrent.actor = "outer"
    seen = nil
    Wave21bCurrent.public_send(:set, actor: "inner") { seen = Wave21bCurrent.actor }
    assert_equal "inner", seen
    assert_equal "outer", Wave21bCurrent.actor

    # 8. filter_parameters keeps sibling literals alongside lambda
    filters = Rails.application.config_filter_parameters
    assert_includes filters, "secret_token"
    assert_includes filters, /\Aenv\z/

    # 10. identified_by synthesizes attr_accessor
    conn = Wave21bConnection.new
    conn.current_email = "ana@example.com"
    assert_equal "ana@example.com", conn.current_email

    # 11. concern included do rescue_from ... end
    get "/wave21b/999999"
    assert_response :not_found
    assert_equal "concern-404", response.body

    # 12. controller-body allow_browser (both :modern and stricter floor)
    a = Article.create!(title: "Modern Title", body: "Long enough body text here")
    get "/wave21b/#{a.id}", headers: { "User-Agent" => "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/121.0.0.0 Safari/537.36" }
    assert_response :not_acceptable
    get "/wave21b/#{a.id}", headers: { "User-Agent" => "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36" }
    assert_response :ok
    assert_equal "found:Modern Title", response.body

    # 14. relation_ivar_materialize preserves chained @comments = @comments.where(...)
    Comment.create!(article: a, commenter: "ana", body: "hello")
    Comment.create!(article: a, commenter: "bia", body: "world")
    get "/wave21b/#{a.id}/chained", params: { commenter: "ana" }
    assert_response :ok
    assert_equal "ana", response.body

    # 15. includes(:article).references(:article).order("articles.title")
    ordered = Comment.includes(:article).references(:article).order("articles.title", :id).to_a
    assert ordered.size >= 2

    # 16a. normalize_trailing_kwargs keeps kwargs on helper with extra: {}
    res = helper_with_extra([1, 2], state: "error", note: "stop")
    assert_equal({ count: 2, state: "error", note: "stop", extra: {} }, res)

    # 16b. blank.rs does not fold person.present? in else of is_a?(Article)
    assert_equal "Modern Title", Wave21bLookup.for(a)
    assert_equal "str:ana@example.com", Wave21bLookup.for("ana@example.com")
    assert_equal "blank", Wave21bLookup.for(nil)

    # 16c. RouteHelpers include + public_send + Array & extra query params
    lookup = Wave21bLookup.new
    assert_equal "/articles", lookup.resolve_route(:articles_path)
    assert_equal "/articles?loop%5B%5D=1&loop%5B%5D=2", articles_path(loop: [1, 2])
    assert_equal "/articles?loop=1", articles_path(loop: 1)
    assert_equal "/articles?dynamic_tag=dev", articles_path(dynamic_tag: "dev")
  end
end
"##;

#[test]
fn cruby_wave21b_compiler_parity() {
    emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"articles\", force: :cascade do |t|\n",
            "  create_table \"wave21b_items\", force: :cascade do |t|\n    t.string \"code\", null: false\n    t.integer \"position\", null: false\n    t.integer \"rank\", null: false\n    t.string \"color_key\", null: false\n  end\n\n  create_table \"articles\", force: :cascade do |t|\n",
        )
        .write(
            "config/initializers/filter_parameter_logging.rb",
            "Rails.application.config.filter_parameters += [:secret_token, /\\Aenv\\z/, ->(_k, v) { v }]\n",
        )
        .write("app/controllers/concerns/wave21b_rescue_concern.rb", WAVE21B_CONCERN)
        .write("app/controllers/wave21b_controller.rb", WAVE21B_CONTROLLER)
        .write("app/models/wave21b_current.rb", WAVE21B_CURRENT)
        .write("app/models/wave21b_support.rb", WAVE21B_SUPPORT)
        .write("app/models/wave21b_item.rb", WAVE21B_ITEM)
        .write("test/models/wave21b_test.rb", WAVE21B_TEST)
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"/wave21b/:id\", to: \"wave21b#show\"\n  get \"/wave21b/:id/chained\", to: \"wave21b#chained\"\n",
        )
        .run_test("test/models/wave21b_test.rb")
        .assert_passes();
}
