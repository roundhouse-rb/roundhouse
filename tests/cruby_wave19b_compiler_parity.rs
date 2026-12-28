//! End-to-end CRuby & compiler regression tests for Wave 19b:
//! 1. Controller-only concerns seed ActionController request/params types so
//!    `ListSearch.from_params(params)` called from controllers + concerns lowers
//!    Symbol reads through `Params.indifferent_read` (works on both String- and
//!    Symbol-keyed hashes).
//! 2. Test helpers with context-bound keyword defaults (`token: @token`) or
//!    splatted call sites (`beat(x, **opts)`) keep Ruby keywords, while pure
//!    `**fields` helpers clear `ERASED_KEYWORD_SPLAT` for positional Hash calls.
//! 3. Block-form `link_to` / `content_tag` capture buffers return `ViewHelpers.raw(_cap)`
//!    so CRuby does not double-escape HTML inside block links.
//! 4. Lexxy `rich_text_area` with an explicit untyped/nilable `value:` uses
//!    `ActionText.lexxy_editor_value(v.to_s)` instead of calling `body_before_type_cast`
//!    on `nil` or a plain `String`.
//! 5. Controller actions with responding helpers and early `return` still run
//!    the `performed?`-guarded implicit render before returning.
//! 6. `X = Struct.new(...) do def ... end end` and `X = Data.define(...) do ... end`
//!    inside test classes lift into `inner_classes` without hitting `NESTED_DEF`.
//! 7. `def self.model_name; ActiveModel::Name.new(self, nil, "Literal"); end`
//!    drives `App::model_param_key` (forms emit `literal[...]` names).
//! 8. `self.ignored_columns += [...]` omits ignored columns from that model's
//!    `column_names`, accessors, and SQL without affecting STI siblings.
//! 9. View `present?` / `blank?` on model-typed or association-named locals
//!    (`draft.present?`, `judge.present?`) lowers to `nil?` instead of `(x || "").empty?`.
//! 10. `record.reload.update!(a: 1, b: 2)` binds `record.reload` once rather than
//!     re-running `.reload` per attribute write.
//! 11. `redirect { |_params, request| LegacyPaths.location(request) }` ingests and
//!     lowers cleanly into the redirect controller.
//! 12. `helpers.pluralize` and `ActionController::Base.helpers.pluralize` route
//!     to `Inflector.pluralize_formatted[_with]`.
//! 13. Record-form `<Resource>Params#[]=` (including `.tap { |p| p[:k] = ... }`)
//!     and `#values_at` are synthesized on demand.
//! 14. CRuby project emit carries `db/schema.rb`, `docs/`, `bin/`, `script/`
//!     (with canonical containment and secret filtering) plus `require_relative`
//!     shims for compiled `app/` services.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;

use roundhouse::emit::ruby;
use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::project::{self, BuildTarget};

const SCHEMA: &str = r#"
ActiveRecord::Schema[8.1].define(version: 2026_01_01_000001) do
  create_table "articles", force: :cascade do |t|
    t.string "legacy_col"
    t.string "title"
    t.string "body"
    t.integer "author_id"
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end

  create_table "authors", force: :cascade do |t|
    t.string "name"
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end
end
"#;

const ROUTES: &str = r#"
Rails.application.routes.draw do
  get "*legacy_path", to: redirect { |_params, request| LegacyPaths.location(request) }, constraints: LegacyPaths, format: false
  get "/ensure_return", to: "articles#ensure_return"
  resources :articles, only: [:index, :show, :create, :update]
  resources :authors, only: [:index]
end
"#;

const GEMFILE_LOCK: &str = r#"GEM
  remote: https://rubygems.org/
  specs:
    lexxy (0.1.0)
    rails (8.1.3)

PLATFORMS
  ruby

DEPENDENCIES
  lexxy
  rails
"#;

fn make_tree(extra: &[(&str, &str)]) -> HashMap<PathBuf, Vec<u8>> {
    let mut tree: HashMap<PathBuf, Vec<u8>> = HashMap::new();
    tree.insert(PathBuf::from("db/schema.rb"), SCHEMA.as_bytes().to_vec());
    tree.insert(PathBuf::from("config/routes.rb"), ROUTES.as_bytes().to_vec());
    tree.insert(PathBuf::from("Gemfile.lock"), GEMFILE_LOCK.as_bytes().to_vec());
    tree.insert(
        PathBuf::from("app/models/application_record.rb"),
        b"class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n".to_vec(),
    );
    tree.insert(
        PathBuf::from("app/models/author.rb"),
        b"class Author < ApplicationRecord\n  has_many :articles\nend\n".to_vec(),
    );
    tree.insert(
        PathBuf::from("app/models/article.rb"),
        br#"class Article < ApplicationRecord
  self.ignored_columns += %w[legacy_col]
  belongs_to :author, optional: true

  def touch_both!(t, b)
    reload.update!(title: t, body: b)
  end

  def reload_present?
    reload.present?
  end

  def self.find_aligned(t)
    find_by(title: t)
  end
end
"#
        .to_vec(),
    );
    tree.insert(
        PathBuf::from("app/models/article_form.rb"),
        br#"class ArticleForm
  def self.model_name
    ActiveModel::Name.new(self, nil, "Article")
  end

  def title
    "Draft"
  end

  def persisted?
    false
  end
end
"#
        .to_vec(),
    );
    tree.insert(
        PathBuf::from("app/models/list_search.rb"),
        br#"class ListSearch
  attr_reader :query

  def self.from_params(params)
    new(params[:q].is_a?(String) ? params[:q] : nil)
  end

  def initialize(query)
    @query = query
  end
end
"#
        .to_vec(),
    );
    tree.insert(
        PathBuf::from("app/models/legacy_paths.rb"),
        br#"module LegacyPaths
  def self.matches?(request)
    request.path == "/antigo"
  end

  def self.location(request)
    qs = request.query_string
    qs.empty? ? "/articles" : "/articles?#{qs}"
  end
end
"#
        .to_vec(),
    );
    tree.insert(
        PathBuf::from("app/services/tool_helper.rb"),
        b"module ToolHelper\n  def self.greeting\n    'hello'\n  end\nend\n".to_vec(),
    );
    tree.insert(
        PathBuf::from("app/controllers/concerns/shared_search.rb"),
        br#"module SharedSearch
  extend ActiveSupport::Concern

  private

  def load_search
    @search = ListSearch.from_params(params)
  end
end
"#
        .to_vec(),
    );
    tree.insert(
        PathBuf::from("app/controllers/application_controller.rb"),
        br#"class ApplicationController < ActionController::Base
  private

  def render_helper_error
    render plain: "helper error", status: :unprocessable_entity
  end
end
"#
        .to_vec(),
    );
    tree.insert(
        PathBuf::from("app/controllers/authors_controller.rb"),
        br#"class AuthorsController < ApplicationController
  include SharedSearch

  def index
    load_search
    render plain: @search.query.to_s
  end
end
"#
        .to_vec(),
    );
    tree.insert(
        PathBuf::from("app/controllers/articles_controller.rb"),
        br##"class ArticlesController < ApplicationController
  include SharedSearch

  def index
    load_search
    @articles = Article.all
    @form = ArticleForm.new
    @draft = Article.first
    @template_html = nil
    return if params[:early] == "1"
    @extra = "normal"
  end

  def show
    @article = Article.find(params[:id])
    render plain: helpers.pluralize(2, "item")
  end

  def create
    p = article_params
    t, b = p.values_at(:title, :body)
    render plain: "#{t}|#{b}"
  end

  def update
    p = update_params
    render plain: "#{p[:title]}|#{p[:body]}"
  end

  def ensure_return
    begin
      return
    ensure
      finish_ensure_response
    end
  end

  private

  def finish_ensure_response
    head :accepted
  end

  def article_params
    params.expect(article: [:title, :body])
  end

  def update_params
    params.expect(article: [:title, :body]).tap { |it| it[:title] = "patched:#{it[:title]}" }
  end
end
"##
        .to_vec(),
    );
    tree.insert(
        PathBuf::from("app/views/articles/index.html.erb"),
        br#"<p class="q"><%= @search.query %></p>
<p class="extra"><%= @extra %></p>
<% draft = @draft %>
<% if draft.present? %><span class="has-draft">yes</span><% end %>
<%= link_to "/articles", class: ["nav-opt", "is-active"], data: { turbo_frame: "_top" } do %><span class="icon">OK</span><% end %>
<%= form_with model: @form, url: articles_path do |f| %>
  <%= f.text_field :title %>
  <%= f.rich_text_area :body, value: @template_html %>
<% end %>
"#
        .to_vec(),
    );
    tree.insert(
        PathBuf::from("app/views/articles/_nav_link.html.erb"),
        br#"<%# locals: (dest:) -%>
<%= link_to dest.path, class: ["nav-opt", "is-#{dest.kind}"], aria: { selected: "false" } do %><span class="icon">OK</span><% end %>
"#
        .to_vec(),
    );
    tree.insert(
        PathBuf::from("test/models/article_wave19b_test.rb"),
        br##"require "test_helper"

class ArticleWave19bTest < ActiveSupport::TestCase
  FakeRow = Struct.new(:title, :count, keyword_init: true) do
    def label
      "#{title}:#{count}"
    end
  end

  FakeData = Data.define(:name) do
    def shout
      name.upcase
    end
  end

  setup do
    @default_token = "tok-1"
  end

  test "struct and data blocks plus keyword helpers work" do
    row = FakeRow.new(title: "hi", count: 3)
    assert_equal "hi:3", row.label
    assert_equal "OK", FakeData.new(name: "ok").shout

    assert_equal "tok-1:alice", headers(act_as: "alice")
    opts = { token: "tok-2", act_as: "bob" }
    assert_equal "tok-2:bob", headers(**opts)

    assert_equal "c1:a:r1", beat("c1", **build_opts)
    assert_equal "x=1", flat_kw(**{ x: 1 })
    assert_equal [1, 3], pick(a: 1, b: 3)
  end

  private

  def pick(a: @default_token, b: 2)
    [a, b]
  end

  def headers(token: @default_token, act_as: nil)
    "#{token}:#{act_as}"
  end

  def beat(container, sessions: [], report: nil)
    "#{container}:#{sessions.join(',')}:#{report}"
  end

  def build_opts
    { sessions: ["a"], report: "r1" }
  end

  def flat_kw(**fields)
    fields.map { |k, v| "#{k}=#{v}" }.join(",")
  end
end
"##
        .to_vec(),
    );
    tree.insert(
        PathBuf::from("test/models/article_wave19b_child_test.rb"),
        br##"require "test_helper"

class ArticleWave19bChildTest < ArticleWave19bTest
  private

  def pick(a: 1, b: 2)
    [a, b]
  end
end
"##
        .to_vec(),
    );
    for (k, v) in extra {
        tree.insert(PathBuf::from(k), v.as_bytes().to_vec());
    }
    tree
}

#[test]
fn wave19b_compiler_parity_compiles_and_runs_under_cruby() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let base_dir = std::env::temp_dir().join(format!(
        "roundhouse_wave19b_{}_{}",
        std::process::id(),
        unique
    ));
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(base_dir.clone());
    let src_dir = base_dir.join("src");
    let out_dir = base_dir.join("out");
    let tree = make_tree(&[]);
    for (rel, bytes) in &tree {
        let full = src_dir.join(rel);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, bytes).unwrap();
    }
    // Add docs/, bin/, script/ + secret files to verify verbatim copy & secret exclusion.
    std::fs::create_dir_all(src_dir.join("docs/credentials")).unwrap();
    std::fs::write(src_dir.join("docs/api_token_guide.md"), "# Token Guide\n").unwrap();
    std::fs::write(src_dir.join("docs/secret.key"), "DO_NOT_COPY").unwrap();
    std::fs::write(src_dir.join("docs/credentials/account.json"), "{\"secret\":true}").unwrap();
    std::fs::create_dir_all(src_dir.join("bin")).unwrap();
    std::fs::write(src_dir.join("bin/my_check"), "#!/usr/bin/env ruby\nputs 'check-ok'\n").unwrap();
    std::fs::write(src_dir.join("bin/my_token_dump"), "DO_NOT_COPY").unwrap();
    std::fs::create_dir_all(src_dir.join("script")).unwrap();
    std::fs::write(
        src_dir.join("script/run_tool"),
        "#!/usr/bin/env ruby\nrequire_relative \"../app/services/tool_helper\"\nputs ToolHelper.greeting\n",
    )
    .unwrap();

    let mut app = ingest_app_from_tree(tree).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);

    // 1. ListSearch.from_params lowered Symbol read via Params.indifferent_read.
    let lib_files = ruby::emit_library(&app);
    let list_search = lib_files
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("list_search.rb"))
        .expect("list_search.rb")
        .content
        .clone();
    assert!(
        list_search.contains("Params.indifferent_read(params, :q)"),
        "expected Params.indifferent_read in ListSearch.from_params:\n{list_search}"
    );

    // 2. Emit full CRuby project tree and verify model lowering, verbatim copies, shims, and execution.
    let files = project::target_files(&app, &src_dir, BuildTarget::Ruby)
        .expect("target_files");
    project::write_to_dir(&files, &out_dir).expect("write_to_dir");

    let article_rb = std::fs::read_to_string(out_dir.join("app/models/article.rb"))
        .expect("app/models/article.rb");
    assert_eq!(
        article_rb.matches(".reload").count(),
        2,
        "touch_both! + reload_present? must each evaluate reload once:\n{article_rb}"
    );
    assert!(
        !article_rb.contains(".present?"),
        "record.reload.present? must lower to nil? check without dynamic present?:\n{article_rb}"
    );
    assert!(
        !article_rb.contains("def legacy_col"),
        "ignored_columns must omit legacy_col accessor:\n{article_rb}"
    );

    assert!(out_dir.join("db/schema.rb").is_file(), "db/schema.rb carried");
    assert!(out_dir.join("docs/api_token_guide.md").is_file(), ".md doc carried even with token in name");
    assert!(!out_dir.join("docs/secret.key").exists(), ".key file must never be carried");
    assert!(!out_dir.join("docs/credentials/account.json").exists(), "secret-named dir must never be traversed");
    assert!(out_dir.join("bin/my_check").is_file(), "bin script carried");
    assert!(!out_dir.join("bin/my_token_dump").exists(), "credential-named bin script excluded");
    assert!(out_dir.join("script/run_tool").is_file(), "script carried");
    assert!(out_dir.join("app/services/tool_helper.rb").is_file(), "require_relative shim emitted");

    // 4. Verify view lowering details in emitted articles/index.rb.
    let index_view = std::fs::read_to_string(out_dir.join("app/views/articles/index.rb"))
        .expect("articles/index.rb");
    assert!(
        index_view.contains(r#"name=\"article[title]\""#),
        "ArticleForm explicit model_name should emit article[title]:\n{index_view}"
    );
    assert!(
        !index_view.contains("body_before_type_cast"),
        "untyped explicit value: on lexxy editor must not call body_before_type_cast:\n{index_view}"
    );
    let nav_view = std::fs::read_to_string(out_dir.join("app/views/articles/_nav_link.rb"))
        .expect("articles/_nav_link.rb");
    assert!(
        nav_view.contains("ActionView::ViewHelpers.raw(_cap)"),
        "block-form link_to capture must be marked raw:\n{nav_view}"
    );
    assert!(
        !index_view.contains("(draft || \"\").empty?"),
        "model-typed local draft.present? must lower to nil? check:\n{index_view}"
    );

    // 5. Run standalone script using require_relative shim.
    let tool_out = Command::new("ruby")
        .arg(out_dir.join("script/run_tool"))
        .output()
        .expect("run script/run_tool");
    assert!(
        tool_out.status.success() && String::from_utf8_lossy(&tool_out.stdout).trim() == "hello",
        "script/run_tool failed: stdout={} stderr={}",
        String::from_utf8_lossy(&tool_out.stdout),
        String::from_utf8_lossy(&tool_out.stderr),
    );

    // 6. Run the emitted test file (Struct/Data blocks + keyword/splat test helpers).
    let test_out = Command::new("ruby")
        .current_dir(&out_dir)
        .args(["-I.", "-Itest", "test/models/article_wave19b_test.rb"])
        .output()
        .expect("run emitted test");
    assert!(
        test_out.status.success(),
        "article_wave19b_test.rb failed:\nstdout:\n{}\nstderr:\n{}\n--- emitted test ---\n{}",
        String::from_utf8_lossy(&test_out.stdout),
        String::from_utf8_lossy(&test_out.stderr),
        std::fs::read_to_string(out_dir.join("test/models/article_wave19b_test.rb")).unwrap_or_default(),
    );
    let child_out = Command::new("ruby")
        .current_dir(&out_dir)
        .args(["-I.", "-Itest", "test/models/article_wave19b_child_test.rb"])
        .output()
        .expect("run emitted child test");
    assert!(
        child_out.status.success(),
        "article_wave19b_child_test.rb failed:\nstdout:\n{}\nstderr:\n{}\n--- emitted child test ---\n{}",
        String::from_utf8_lossy(&child_out.stdout),
        String::from_utf8_lossy(&child_out.stderr),
        std::fs::read_to_string(out_dir.join("test/models/article_wave19b_child_test.rb")).unwrap_or_default(),
    );

    // 7. Run live CRuby assertions for:
    //    - ListSearch.from_params (String-keyed AND Symbol-keyed)
    //    - Article.column_names excludes ignored `legacy_col`
    //    - Article#touch_both! reloads once & saves both title + body
    //    - Early `return` in ArticlesController#index renders the template with raw block link_to & lexxy nil value
    //    - LegacyPaths redirect route returns 301 /articles?x=1
    //    - helpers.pluralize returns "2 items"
    //    - Params#values_at & Params#[]= inside .tap
    let probe = r##"
require_relative "boot"
require_relative "main"
require_relative "test/test_helper"

a = Article.create!(title: "old", body: "old-b")
raise "ignored col leaked: #{Article.column_names.inspect}" if Article.column_names.include?("legacy_col")
raise "ignored reader exists" if a.respond_to?(:legacy_col)
a.touch_both!("new-t", "new-b")
a.reload
raise "reload.update! lost write: #{a.title.inspect} #{a.body.inspect}" unless a.title == "new-t" && a.body == "new-b"
raise "reload.present? failed" unless a.reload_present? == true
aligned = Article.find_aligned("new-t")
raise "Arel projection shifted past ignored legacy_col: #{aligned&.title.inspect} #{aligned&.body.inspect}" unless aligned && aligned.title == "new-t" && aligned.body == "new-b"
author = Author.create!(name: "Ada")
a.update!(author_id: author.id)
preloaded = Author.includes(:articles).where(id: author.id).first.articles.first
raise "Preload projection shifted past ignored legacy_col: #{preloaded&.title.inspect} #{preloaded&.body.inspect}" unless preloaded && preloaded.title == "new-t" && preloaded.body == "new-b"

raise "ListSearch String key" unless ListSearch.from_params({ "q" => "abc" }).query == "abc"
raise "ListSearch Symbol key" unless ListSearch.from_params({ q: "xyz" }).query == "xyz"

t = ActionDispatch::IntegrationTest.new
t.get("/articles?q=findme&early=1")
raise "early return status=#{t.response.status}" unless t.response.status == 200
body = t.response.body
raise "search missing: #{body}" unless body.include?("<p class=\"q\">findme</p>")
raise "early return ran extra: #{body}" unless body.include?("<p class=\"extra\"></p>")
raise "draft.present? failed: #{body}" unless body.include?("has-draft")
raise "block link_to escaped html: #{body}" unless body.include?("<span class=\"icon\">OK</span>") && !body.include?("&lt;span")
raise "form model_name failed: #{body}" unless body.include?("name=\"article[title]\"")

t.get("/antigo?k=1")
loc = t.response.location || t.response.headers["location"] || t.response.headers["Location"]
raise "legacy redirect status=#{t.response.status} loc=#{loc.inspect} headers=#{t.response.headers.inspect}" unless t.response.status == 301 && loc.to_s.end_with?("/articles?k=1")

t.get("/articles/#{a.id}")
raise "pluralize failed: #{t.response.body.inspect}" unless t.response.status == 200 && t.response.body == "2 items"

t.post("/articles", params: { article: { title: "T1", body: "B1" } })
raise "values_at failed: #{t.response.body.inspect}" unless t.response.status == 200 && t.response.body == "T1|B1"

t.patch("/articles/#{a.id}", params: { article: { title: "T2", body: "B2" } })
raise "[]= in tap failed: #{t.response.body.inspect}" unless t.response.status == 200 && t.response.body == "patched:T2|B2"

t.get("/ensure_return")
raise "ensure_return status=#{t.response.status}" unless t.response.status == 202

puts "WAVE19B_ALL_OK"
"##;
    let probe_path = out_dir.join("_wave19b_probe.rb");
    std::fs::write(&probe_path, probe).unwrap();
    let probe_out = Command::new("ruby")
        .current_dir(&out_dir)
        .args(["-I.", "-Itest", "_wave19b_probe.rb"])
        .output()
        .expect("run wave19b probe");
    assert!(
        probe_out.status.success()
            && String::from_utf8_lossy(&probe_out.stdout).contains("WAVE19B_ALL_OK"),
        "wave19b probe failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&probe_out.stdout),
        String::from_utf8_lossy(&probe_out.stderr),
    );
}

#[test]
fn wave19b_unpermitted_tap_write_does_not_silently_discard() {
    let mut tree = make_tree(&[]);
    tree.insert(
        PathBuf::from("app/controllers/articles_controller.rb"),
        br##"class ArticlesController < ApplicationController
  def update
    p = params.require(:article).permit(:title).tap { |it| it[:source] = "web" }
    render plain: p[:title].to_s
  end
end
"##
        .to_vec(),
    );
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);
    let (controllers, diags) = roundhouse::emit::diagnostics::scope(|| ruby::emit_lowered_controllers_with_layout(&app));
    let ctrl_src = controllers
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("articles_controller.rb"))
        .expect("articles_controller.rb")
        .content
        .clone();
    assert!(
        !ctrl_src.contains("def []=("),
        "unpermitted key write inside tap must not synthesize silently-discarding []=:\n{ctrl_src}"
    );
    assert!(
        ctrl_src.contains("it.source_provided = true") && ctrl_src.contains("it.source = \"web\"") && diags.is_empty(),
        "an unpermitted key written inside tap must reach the record: {diags:?}\n{ctrl_src}"
    );
}
