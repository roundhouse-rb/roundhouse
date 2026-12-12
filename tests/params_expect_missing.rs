//! A missing or malformed strong-params resource refuses the request
//! the way Rails does, on the ruby family: the typed factory is handed
//! `Params.expect_present(@params, …)` or `Params.require_present(@params,
//! …)`, by the source form. The strict targets have no exception control
//! flow and hand-written `Params` primitives, so their factory call keeps
//! `@params` (ledgered in docs/pipeline/runtime.md). Behavior against
//! Rails is pinned in `emit_and_run.rs`.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::project::{target_files, BuildTarget};

const SCHEMA: &str = "ActiveRecord::Schema.define(version: 1) do\n  \
    create_table :articles do |t|\n    t.string :title\n    t.text :body\n  end\nend\n";

fn controller_for(target: BuildTarget, helper_body: &str) -> String {
    emit_controller(
        target,
        format!(
            "class ArticlesController < ApplicationController\n  def create\n    @article = Article.new(article_params)\n    @article.save\n    head :created\n  end\n\n  private\n\n  def article_params\n    {helper_body}\n  end\nend\n"
        ),
    )
}

fn emit_controller(target: BuildTarget, controller: String) -> String {
    let mut tree: HashMap<PathBuf, Vec<u8>> = HashMap::new();
    tree.insert(PathBuf::from("db/schema.rb"), SCHEMA.as_bytes().to_vec());
    tree.insert(PathBuf::from("app/models/article.rb"), b"class Article < ApplicationRecord\nend\n".to_vec());
    tree.insert(
        PathBuf::from("config/routes.rb"),
        b"Rails.application.routes.draw do\n  resources :articles, only: :create\nend\n".to_vec(),
    );
    tree.insert(PathBuf::from("app/controllers/articles_controller.rb"), controller.into_bytes());
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);
    let files = target_files(&app, Path::new("fixtures/tiny-blog"), target).expect("emit");
    files
        .into_iter()
        .filter(|(p, _)| p.contains("articles_controller"))
        .map(|(_, c)| c)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn expect_is_guarded_by_its_own_refusal_on_the_ruby_family() {
    for target in [BuildTarget::Ruby, BuildTarget::Spinel] {
        let src = controller_for(target, "params.expect(article: [ :title, :body ])");
        assert!(
            src.contains(r#"ArticleParams.from_raw(Params.expect_present(@params, "article", ["title", "body"], [], [], []))"#),
            "{target:?}:\n{src}"
        );
    }
}

#[test]
fn require_permit_is_guarded_by_the_laxer_refusal() {
    let src = controller_for(BuildTarget::Ruby, "params.require(:article).permit(:title, :body)");
    assert!(
        src.contains(r#"ArticleParams.from_raw(Params.require_present(@params, "article"))"#),
        "{src}"
    );
}

#[test]
fn strict_targets_keep_the_unguarded_factory() {
    // Crystal stands in for every target outside the ruby family.
    let src = controller_for(BuildTarget::Crystal, "params.expect(article: [ :title, :body ])");
    assert!(!src.contains("expect_present"), "{src}");
    assert!(!src.contains("require_present"), "{src}");
    assert!(src.contains("from_raw"), "{src}");
}

/// Each nested key of an `expect` filter is passed by the kind of value
/// its filter takes, as Rails' `expect` checks it: `tags: []` an array of
/// scalars, `settings: [:theme]` and `prefs: {}` a hash, `items: [[:name]]`
/// an array of hashes.
#[test]
fn expect_passes_nested_keys_by_the_value_their_filter_takes() {
    let src = controller_for(
        BuildTarget::Ruby,
        "params.expect(article: [ :title, settings: [ :theme ], tags: [], items: [ [ :name ] ], prefs: {} ])",
    );
    assert!(
        src.contains(r#"Params.expect_present(@params, "article", ["title"], ["tags"], ["settings", "prefs"], ["items"])"#),
        "{src}"
    );
}

/// A bare-Symbol filter value is a one-key list: Rails wraps it
/// (`Array.wrap` in `permit_hash`), so `expect(article: :title)` lowers
/// like `expect(article: [:title])` instead of keeping `@params.expect`.
#[test]
fn expect_with_a_bare_symbol_filter_is_a_one_key_list() {
    for target in [BuildTarget::Ruby, BuildTarget::Spinel] {
        let src = controller_for(target, "params.expect(article: :title)");
        assert!(
            src.contains(r#"ArticleParams.from_raw(Params.expect_present(@params, "article", ["title"], [], [], []))"#),
            "{target:?}:\n{src}"
        );
        assert!(!src.contains("@params.expect("), "{target:?}:\n{src}");
    }
}

/// The same filter written as a statement, the guard-only spelling: the
/// action refuses a missing resource instead of calling `Hash#expect`.
#[test]
fn statement_expect_with_a_bare_symbol_filter_keeps_the_refusal() {
    let src = emit_controller(
        BuildTarget::Spinel,
        "class ArticlesController < ApplicationController\n  def create\n    params.expect(article: :title)\n    head :created\n  end\nend\n".to_string(),
    );
    assert!(
        src.contains(r#"Params.expect_present(@params, "article", ["title"], [], [], [])"#),
        "{src}"
    );
    assert!(!src.contains("@params.expect("), "{src}");
}

#[test]
fn expect_with_supported_nested_hash_filters_lowers_and_runs() {
    let controller = r#"class ProfilesController < ApplicationController
  def update
    given = params.expect(profile: [:title, { settings: [:theme], prefs: {} }])
    single = params.expect(article: :title).to_h
    render json: {
      hash: given.to_h,
      has_key: given.key?("title"),
      nested: given[:settings].to_h,
      prefs: given[:prefs].to_h,
      single: single,
    }
  end

  def show
    render json: { id: params.expect(:id) }
  end
end
"#;
    let overlay = || {
        emit_and_run::empty_app()
            .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n")
            .write(
                "config/routes.rb",
                "Rails.application.routes.draw do\n  patch '/profile', to: 'profiles#update'\n  get '/profile/:id', to: 'profiles#show'\nend\n",
            )
            .write(
                "app/controllers/application_controller.rb",
                "class ApplicationController < ActionController::API\nend\n",
            )
            .write("app/controllers/profiles_controller.rb", controller)
    };

    let (emitted, errors) = overlay().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "Spinel emit errors: {errors:?}");
    let emitted_src = std::fs::read_to_string(emitted.join("app/controllers/profiles_controller.rb"))
        .expect("profiles_controller.rb");
    assert!(emitted_src.contains("Params.expect_present("), "{emitted_src}");
    assert!(!emitted_src.contains("@params.expect("), "{emitted_src}");

    overlay()
        .run_ruby(
            r##"require "json"
require "stringio"
payload = JSON.generate({
  "profile" => {
    "title" => "Ada",
    "ignored" => "drop",
    "settings" => { "theme" => "dark", "secret" => "nope" },
    "prefs" => { "layout" => "compact", "nested" => { "a" => 1 } },
  },
  "article" => { "title" => "Hello", "extra" => "x" },
})
status, _, body = Main.run_rack(
  "REQUEST_METHOD" => "PATCH",
  "PATH_INFO" => "/profile",
  "QUERY_STRING" => "",
  "CONTENT_TYPE" => "application/json",
  "CONTENT_LENGTH" => payload.bytesize.to_s,
  "rack.input" => StringIO.new(payload),
)
parsed = JSON.parse(body.join)
raise "status=#{status} parsed=#{parsed.inspect}" unless status == 200
raise "hash=#{parsed["hash"].inspect}" unless parsed["hash"] == {
  "title" => "Ada",
  "settings" => { "theme" => "dark" },
  "prefs" => { "layout" => "compact", "nested" => { "a" => 1 } },
}
raise "has_key" unless parsed["has_key"] == true
raise "nested=#{parsed["nested"].inspect}" unless parsed["nested"] == { "theme" => "dark" }
raise "prefs=#{parsed["prefs"].inspect}" unless parsed["prefs"] == { "layout" => "compact", "nested" => { "a" => 1 } }
raise "single=#{parsed["single"].inspect}" unless parsed["single"] == { "title" => "Hello" }

# Absent optional nested hashes yield nil -> .to_h == {}
minimal = JSON.generate({
  "profile" => { "title" => "Grace" },
  "article" => { "title" => "World" },
})
status2, _, body2 = Main.run_rack(
  "REQUEST_METHOD" => "PATCH",
  "PATH_INFO" => "/profile",
  "QUERY_STRING" => "",
  "CONTENT_TYPE" => "application/json",
  "CONTENT_LENGTH" => minimal.bytesize.to_s,
  "rack.input" => StringIO.new(minimal),
)
parsed2 = JSON.parse(body2.join)
raise "status2=#{status2} parsed2=#{parsed2.inspect}" unless status2 == 200
raise "nested2=#{parsed2["nested"].inspect}" unless parsed2["nested"] == {}
raise "prefs2=#{parsed2["prefs"].inspect}" unless parsed2["prefs"] == {}

# Missing required profile resource refuses with 400
bad = JSON.generate({ "article" => { "title" => "Only" } })
status3, _, _ = Main.run_rack(
  "REQUEST_METHOD" => "PATCH",
  "PATH_INFO" => "/profile",
  "QUERY_STRING" => "",
  "CONTENT_TYPE" => "application/json",
  "CONTENT_LENGTH" => bad.bytesize.to_s,
  "rack.input" => StringIO.new(bad),
)
raise "expected 400 got #{status3}" unless status3 == 400
puts "PASS"
"##,
        )
        .assert_passes();
}

#[test]
fn expect_with_unlowered_dynamic_or_nested_double_array_filters_keeps_source_error() {
    use roundhouse::analyze::Analyzer;

    for (label, body, expected_method) in [
        (
            "dynamic constant filter",
            "given = params.expect(profile: [:title, { settings: [:theme], dynamic: KEYS }])\n    given.to_h",
            "to_h",
        ),
        (
            "whole-resource empty hash filter",
            "given = params.expect(article: {})\n    given.to_h",
            "to_h",
        ),
        (
            "nested double-array filter",
            "items = params.expect(items: [[:name, { settings: [:theme] }]])\n    items.key?(\"name\")",
            "key?",
        ),
    ] {
        let controller = format!(
            "class ProfilesController < ActionController::Base\n  KEYS = [:a, :b].freeze\n  def update\n    {body}\n  end\n  def show\n    params.expect(:id)\n  end\nend\n"
        );
        let tree: HashMap<PathBuf, Vec<u8>> = [
            ("db/schema.rb", "ActiveRecord::Schema.define do\nend\n"),
            ("app/controllers/profiles_controller.rb", controller.as_str()),
        ]
        .into_iter()
        .map(|(p, s)| (PathBuf::from(p), s.as_bytes().to_vec()))
        .collect();
        let mut app = roundhouse::ingest::ingest_app_from_tree(tree).unwrap();
        let mut analyzer = Analyzer::new(&app);
        analyzer.analyze(&mut app);
        let diags = roundhouse::analyze::diagnose(&app);
        let errors: Vec<_> = diags
            .iter()
            .filter(|d| d.severity == roundhouse::diagnostic::Severity::Error)
            .map(|d| d.message.clone())
            .collect();
        assert!(
            errors.iter().any(|m| m.contains(expected_method) && m.contains("String")),
            "{label}: expected source error mentioning `{expected_method}` on String, got: {errors:?}"
        );
        let show = app.controllers[0].actions().find(|a| a.name.as_str() == "show").unwrap();
        assert_eq!(show.body.ty, Some(roundhouse::ty::Ty::Str), "{label}: scalar params.expect(:id) stays String");
    }
}
