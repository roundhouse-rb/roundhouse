//! Wave 21a CRuby runtime & test-overlay parity regressions (`--target ruby`).
//!
//! Covers:
//! 1. `ActiveRecord::Connection#select_rows` returning positional row arrays
//!    directly from SQLite so duplicate column names across joined tables are
//!    preserved (rather than colliding in a Hash).
//! 2. `ActionController::Base#response_body` used by test & Rack dispatchers so
//!    a controller's private `def body` helper never shadows the rendered HTTP
//!    response body.
//! 3. `Db.column_text` / `column_text_opt` restoring valid UTF-8 encoding for
//!    TEXT values stored with SQLite `X'...'` hex literals (e.g. embedded NUL
//!    bytes), plus `JsonRender.quote_json` encoding valid UTF-8 BINARY strings
//!    without `Encoding::CompatibilityError`.
//! 4. Test request dispatchers (`RequestDispatch` and `IntegrationSession`)
//!    stripping `#fragment` before splitting query strings (`?`).
//! 5. `ActiveRecord::Relation#pluck` decoding table-qualified column specs
//!    (`"articles.published"`) through the owning table's model so joined
//!    SQLite booleans return `true`/`false` instead of `1`/`0`.
//! 6. `GlobalID::Locator.use` + `UnscopedLocator` custom locator registry
//!    consulted by `GlobalID::Locator.locate`.
//! 7. `instantiation.active_record` notifications emitted when hydrating rows,
//!    and memoized `Rails.env` / `Rails.application` / `Rails.application.config`
//!    so test stubs stick.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;
#[path = "support/prerequisite.rs"]
mod prerequisite;

const WAVE21A_CONTROLLER: &str = r##"class Wave21aController < ApplicationController
  def show
    @article = Article.find(params[:id])
    render json: {
      shown: params[:shown],
      title: @article.title
    }
  end

  def create
    render json: { received: body["action"], ok: true }
  end

  private

  def body
    parsed = JSON.parse(request.raw_post)
    parsed.is_a?(Hash) ? parsed : {}
  end
end
"##;

const WAVE21A_LOCATOR: &str = r##"class Wave21aCustomLocator < GlobalID::Locator::UnscopedLocator
  def self.hits
    @hits ||= []
  end

  def locate(gid, options = {})
    self.class.hits << "#{gid.model_name}:#{gid.model_id}"
    super
  end
end
"##;

const WAVE21A_TEST: &str = r##"require "test_helper"

class Wave21aTest < ActionDispatch::IntegrationTest
  test "wave21a CRuby runtime and test overlay parity" do
    # 1. Duplicate column names in select_rows stay positional
    a1 = Article.create!(title: "Alpha", body: "body-alpha-12345", published: true)
    a2 = Article.create!(title: "Beta", body: "body-beta-12345", published: false)
    rows = ActiveRecord::Base.connection.select_rows(
      "SELECT a.title, b.title, a.id FROM articles a JOIN articles b ON b.id = #{a2.id} WHERE a.id = #{a1.id}"
    )
    assert_equal 1, rows.length
    assert_equal ["Alpha", "Beta", a1.id], rows[0]

    # 2. Controller with private `def body` still serves rendered response body
    post "/wave21a", params: { action: "approve" }.to_json, headers: { "Content-Type" => "application/json" }
    assert_response :success
    assert_equal({ "received" => "approve", "ok" => true }, JSON.parse(response.body))

    # 3. Embedded NUL in TEXT column round-trips as UTF-8 & joins cleanly in JSON
    nul_title = "Título com NUL\0 no meio"
    a_nul = Article.create!(title: nul_title, body: "body-nul-123456", published: true)
    reloaded = Article.find(a_nul.id)
    assert_equal Encoding::UTF_8, reloaded.title.encoding
    assert_equal nul_title, reloaded.title
    assert_equal "#{nul_title} · ok", [reloaded.title, "ok"].join(" · ")

    # 4. Fragment stripped before query string in integration test
    get "/wave21a/#{a_nul.id}?shown=40#card_#{a_nul.id}"
    assert_response :success
    payload = JSON.parse(response.body)
    assert_equal "40", payload["shown"]
    assert_equal nul_title, payload["title"]

    # 5. Table-qualified pluck decodes joined table booleans to true/false
    Comment.create!(article: a1, commenter: "ana", body: "hi")
    Comment.create!(article: a2, commenter: "bia", body: "yo")
    plucked = Comment.joins(:article).where(commenter: ["ana", "bia"]).order("comments.id").pluck(:commenter, "articles.published")
    assert_equal [["ana", true], ["bia", false]], plucked

    # 6. GlobalID::Locator.use custom locator is invoked by locate
    Wave21aCustomLocator.hits.clear
    GlobalID::Locator.use(GlobalID.app, Wave21aCustomLocator.new)
    begin
      located = GlobalID::Locator.locate(GlobalID.uri("Article", a1.id))
      assert_equal a1.id, located.id
      assert_equal ["Article:#{a1.id}"], Wave21aCustomLocator.hits
    ensure
      GlobalID::Locator.locators.delete(GlobalID.app.to_s.downcase)
    end

    # 7. instantiation.active_record fires for hydrated records
    events = []
    cb = ->(_name, _start, _finish, _id, payload) { events << payload }
    ActiveSupport::Notifications.subscribed(cb, "instantiation.active_record") do
      Article.where(id: [a1.id, a2.id]).to_a
      Article.find(a1.id)
    end
    total = events.select { |p| p[:class_name] == "Article" }.sum { |p| p[:record_count] }
    assert_equal 3, total

    # 8. Rails.env and Rails.application.config are memoized objects (stubbable)
    assert_same Rails.env, Rails.env
    assert_same Rails.application, Rails.application
    assert_same Rails.application.config, Rails.application.config
  end
end
"##;

#[test]
fn cruby_wave21a_runtime_overlay_parity() {
    emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "    t.string \"title\"\n    t.text \"body\"\n",
            "    t.string \"title\"\n    t.text \"body\"\n    t.boolean \"published\", default: false, null: false\n",
        )
        .write("app/controllers/wave21a_controller.rb", WAVE21A_CONTROLLER)
        .write("app/models/wave21a_custom_locator.rb", WAVE21A_LOCATOR)
        .write("test/models/wave21a_test.rb", WAVE21A_TEST)
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"/wave21a/:id\", to: \"wave21a#show\"\n  post \"/wave21a\", to: \"wave21a#create\"\n",
        )
        .run_test("test/models/wave21a_test.rb")
        .assert_passes();
}

#[test]
fn cruby_wave21a_matches_native_rails_oracle() {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let oracle_lib = manifest_dir.join("tests/support/rails_oracle.rb");
    let avail = std::process::Command::new("ruby")
        .arg("-r")
        .arg(&oracle_lib)
        .arg("-e")
        .arg(r#"puts(RailsOracle.available?("activerecord", "activesupport", globalid: ">= 1.0"))"#)
        .output()
        .expect("spawn ruby oracle check");
    if String::from_utf8_lossy(&avail.stdout).trim() != "true" {
        prerequisite::missing("Rails oracle with activerecord, activesupport, and globalid");
        return;
    }
    let script = r##"
RailsOracle.activate("activerecord", "activesupport", globalid: ">= 1.0")
require "active_record"
require "global_id"

ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Migration.verbose = false
ActiveRecord::Schema.define do
  create_table :articles do |t|
    t.string :title
    t.boolean :published, default: false, null: false
  end
  create_table :comments do |t|
    t.integer :article_id, null: false
    t.string :commenter
  end
end

class OracleArticle < ActiveRecord::Base
  self.table_name = "articles"
  has_many :comments, class_name: "OracleComment", foreign_key: :article_id
end

class OracleComment < ActiveRecord::Base
  self.table_name = "comments"
  belongs_to :article, class_name: "OracleArticle"
end

a1 = OracleArticle.create!(title: "Alpha", published: true)
a2 = OracleArticle.create!(title: "Beta", published: false)
OracleComment.create!(article: a1, commenter: "ana")
OracleComment.create!(article: a2, commenter: "bia")

dup_rows = ActiveRecord::Base.connection.select_rows(
  "SELECT a.title, b.title, a.id FROM articles a JOIN articles b ON b.id = #{a2.id} WHERE a.id = #{a1.id}"
)
plucked = OracleComment.joins(:article).order("comments.id").pluck(:commenter, "articles.published")

hits = []
GlobalID.app = "oracle"
locator_cls = Class.new(GlobalID::Locator::UnscopedLocator) do
  define_method(:locate) do |gid, options = {}|
    hits << "#{gid.model_name}:#{gid.model_id}"
    super(gid, options)
  end
end
GlobalID::Locator.use("oracle", locator_cls.new)
located = GlobalID::Locator.locate("gid://oracle/OracleArticle/#{a1.id}")

events = []
cb = ->(_n, _s, _f, _id, payload) { events << payload }
ActiveSupport::Notifications.subscribed(cb, "instantiation.active_record") do
  OracleArticle.where(id: [a1.id, a2.id]).to_a
  OracleArticle.find(a1.id)
end
total = events.select { |p| p[:class_name] == "OracleArticle" }.sum { |p| p[:record_count] }

puts dup_rows.inspect
puts plucked.inspect
puts "#{located.id}:#{hits.join(",")}"
puts total
"##;
    let out = std::process::Command::new("ruby")
        .arg("-r")
        .arg(&oracle_lib)
        .arg("-e")
        .arg(script)
        .output()
        .expect("run native Rails oracle");
    assert!(
        out.status.success(),
        "native Rails oracle failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let expected: Vec<&str> = std::str::from_utf8(&out.stdout).unwrap().lines().collect();
    assert_eq!(
        expected,
        vec![
            r#"[["Alpha", "Beta", 1]]"#,
            r#"[["ana", true], ["bia", false]]"#,
            "1:OracleArticle:1",
            "3",
        ]
    );
}
