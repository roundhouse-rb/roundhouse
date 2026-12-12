//! `Model.generate_unique_secure_token(length: n)`: the analyzer knows
//! it as a String class method on every AR model, the runtime
//! `Base.generate_unique_secure_token(length)` answers it, and
//! `lower::secure_token::rewrite_node` moves the keyword to that
//! positional argument (Rails' default length for the bare call).

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::session::analyze_and_lower;

const SCHEMA: &str = "ActiveRecord::Schema.define(version: 1) do\n  create_table :oauth_applications do |t|\n    t.string :client_secret\n    t.string :name\n  end\nend\n";

fn lowered(model_body: &str) -> (Vec<String>, String) {
    let files: Vec<(String, String)> = vec![
        ("db/schema.rb".into(), SCHEMA.into()),
        (
            "app/models/application_record.rb".into(),
            "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n".into(),
        ),
        (
            "app/models/oauth_application.rb".into(),
            format!("class OauthApplication < ApplicationRecord\n{model_body}end\n"),
        ),
    ];
    let tree: HashMap<PathBuf, Vec<u8>> =
        files.into_iter().map(|(p, c)| (PathBuf::from(p), c.into_bytes())).collect();
    let mut app = ingest_app_from_tree(tree).expect("ingest tree");
    // `check` reads the app before lowering, emit after it.
    let mut checked = app.clone();
    roundhouse::analyze::Analyzer::new(&checked).analyze(&mut checked);
    let failures: Vec<String> = roundhouse::analyze::diagnose(&checked)
        .iter()
        .chain(&analyze_and_lower(&mut app))
        .filter(|d| matches!(d.code(), "send_dispatch_failed" | "unsupported"))
        .map(|d| d.message.clone())
        .collect();
    let src = roundhouse::emit::ruby::emit_lowered_models(&app)
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("models/oauth_application.rb"))
        .map(|f| f.content.clone())
        .expect("oauth_application.rb emitted");
    (failures, src)
}

#[test]
fn the_length_keyword_becomes_the_positional_argument() {
    let (failures, src) = lowered(
        "  LENGTH = 32\n\n  before_validation :set_secret\n\n  def set_secret\n    self.client_secret ||= self.class.generate_unique_secure_token(length: 48)\n  end\n\n  def self.fresh_secret = generate_unique_secure_token(length: LENGTH)\n",
    );
    assert!(failures.is_empty(), "{failures:?}");
    assert!(src.contains("self.class.generate_unique_secure_token(48)"), "{src}");
    assert!(src.contains("generate_unique_secure_token(OauthApplication::LENGTH)"), "{src}");
    assert!(!src.contains("length:"), "{src}");
}

#[test]
fn the_bare_call_takes_rails_default_length() {
    let (failures, src) = lowered(
        "  def self.fresh_secret\n    OauthApplication.generate_unique_secure_token\n  end\n",
    );
    assert!(failures.is_empty(), "{failures:?}");
    assert!(src.contains("OauthApplication.generate_unique_secure_token(24)"), "{src}");
}

/// An ActiveModel class has no generator (Rails 8.1: NoMethodError),
/// and the call is not respelled, so `check` reports it rather than
/// typing it as the runtime method's String.
#[test]
fn a_class_without_rails_generator_reports_the_call() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        ("db/schema.rb", "ActiveRecord::Schema.define(version: 1) do\nend\n"),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n"),
        (
            "app/models/invite.rb",
            "class Invite\n  include ActiveModel::Model\n  attr_accessor :email\n\n  def self.code = Invite.generate_unique_secure_token(length: 48)\nend\n",
        ),
    ]
    .into_iter()
    .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
    .collect();
    let mut app = ingest_app_from_tree(tree).expect("ingest tree");
    roundhouse::analyze::Analyzer::new(&app).analyze(&mut app);
    let failures: Vec<String> = roundhouse::analyze::diagnose(&app)
        .into_iter()
        .filter(|d| d.code() == "send_dispatch_failed")
        .map(|d| d.message)
        .collect();
    assert_eq!(failures, ["no known method `generate_unique_secure_token` on Invite"]);
}

#[test]
fn a_models_own_generator_keeps_its_spelling() {
    let (failures, src) = lowered(
        "  def self.generate_unique_secure_token(length: 24)\n    \"fixed\"\n  end\n\n  def self.fresh_secret\n    generate_unique_secure_token(length: 48)\n  end\n",
    );
    assert!(failures.is_empty(), "{failures:?}");
    assert!(src.contains("generate_unique_secure_token(length: 48)"), "{src}");
}

/// The emitted program mints tokens of the asked length through the
/// runtime method, keyword or bare, called from a model or straight
/// from a test (Rails 8.1: 48, 24, 32 and 24 characters).
#[test]
fn the_emitted_program_mints_tokens_of_the_asked_length() {
    assert_check_clean_and_passes(|| {
        emit_and_run::real_blog()
            .edit(
                "app/models/article.rb",
                "  has_many :comments, dependent: :destroy\n",
                "  has_many :comments, dependent: :destroy\n\n  def self.mint_secret(n) = generate_unique_secure_token(length: n)\n\n  def self.mint_default_secret = generate_unique_secure_token\n",
            )
            .edit(
                "test/models/article_test.rb",
                "  test \"creates an article with valid attributes\" do",
                "  test \"mints secure tokens of the asked length\" do\n    assert_equal 48, Article.mint_secret(48).length\n    assert_equal 24, Article.mint_default_secret.length\n    assert_not_equal Article.mint_secret(48), Article.mint_secret(48)\n    assert_match(/\\A[A-Za-z0-9]+\\z/, Article.mint_secret(12))\n    assert_equal 32, Article.generate_unique_secure_token(length: 32).length\n    assert_equal 24, Article.generate_unique_secure_token.length\n  end\n\n  test \"creates an article with valid attributes\" do",
            )
    });
}

/// Only the model that defines its own generator keeps it: Article's
/// keyword call reaches Article's method, and Comment, which does not
/// define one, still mints through Rails' (Rails 8.1: "own-48" and 32
/// characters).
#[test]
fn one_models_own_generator_leaves_another_models_call_to_rails() {
    assert_check_clean_and_passes(|| {
        emit_and_run::real_blog()
            .edit(
                "app/models/article.rb",
                "  has_many :comments, dependent: :destroy\n",
                "  has_many :comments, dependent: :destroy\n\n  def self.generate_unique_secure_token(length: 24) = \"own-#{length}\"\n\n  def self.own_secret = generate_unique_secure_token(length: 48)\n",
            )
            .edit(
                "app/models/comment.rb",
                "  belongs_to :article\n",
                "  belongs_to :article\n\n  def self.mint_secret = generate_unique_secure_token(length: 32)\n",
            )
            .edit(
                "test/models/article_test.rb",
                "  test \"creates an article with valid attributes\" do",
                "  test \"each model's generator answers its own calls\" do\n    assert_equal \"own-48\", Article.own_secret\n    assert_equal \"own-48\", Article.generate_unique_secure_token(length: 48)\n    assert_equal 32, Comment.mint_secret.length\n    assert_equal 32, Comment.generate_unique_secure_token(length: 32).length\n  end\n\n  test \"creates an article with valid attributes\" do",
            )
    });
}

/// A model's instance method of the name leaves its class generator
/// Rails': a call on the constant or on `self.class` still mints, and
/// the instance's receiverless and `self` calls, and a call on an
/// instance, still reach the instance method (Rails 8.1: 32 and 8
/// characters; "inst-5", "inst-6" and "inst-7").
#[test]
fn an_instance_method_of_the_name_leaves_the_class_call_to_rails() {
    assert_check_clean_and_passes(|| {
        emit_and_run::real_blog()
            .edit(
                "app/models/article.rb",
                "  has_many :comments, dependent: :destroy\n",
                "  has_many :comments, dependent: :destroy\n\n  def generate_unique_secure_token(length: 24) = \"inst-#{length}\"\n\n  def own_token = generate_unique_secure_token(length: 5)\n\n  def self_token = self.generate_unique_secure_token(length: 6)\n\n  def class_token = self.class.generate_unique_secure_token(length: 8)\n",
            )
            .edit(
                "test/models/article_test.rb",
                "  test \"creates an article with valid attributes\" do",
                "  test \"the class generator stays Rails'\" do\n    assert_equal 32, Article.generate_unique_secure_token(length: 32).length\n    assert_equal \"inst-5\", Article.new.own_token\n    assert_equal \"inst-6\", Article.new.self_token\n    assert_equal \"inst-7\", Article.new.generate_unique_secure_token(length: 7)\n    assert_equal 8, Article.new.class_token.length\n  end\n\n  test \"creates an article with valid attributes\" do",
            )
    });
}

/// A module the model `extend`s defines its class-side generator, so
/// the bare call and the call on the model keep their spelling and
/// reach the module's method (Rails 8.1: "ext" and "ext").
#[test]
fn an_extended_modules_generator_keeps_its_calls() {
    assert_check_clean_and_passes(|| {
        emit_and_run::real_blog()
            .write("app/models/token_minter.rb", "module TokenMinter\n  def generate_unique_secure_token\n    \"ext\"\n  end\nend\n")
            .edit(
                "app/models/article.rb",
                "  has_many :comments, dependent: :destroy\n",
                "  has_many :comments, dependent: :destroy\n  extend TokenMinter\n\n  def self.mint = generate_unique_secure_token\n",
            )
            .edit(
                "test/models/article_test.rb",
                "  test \"creates an article with valid attributes\" do",
                "  test \"the extended module answers\" do\n    assert_equal \"ext\", Article.mint\n    assert_equal \"ext\", Article.generate_unique_secure_token\n  end\n\n  test \"creates an article with valid attributes\" do",
            )
    });
}

/// A test's own helper of the name is the method a receiverless call
/// reaches, not Rails' generator, so its call is left as written; the
/// model's call beside it still mints (Rails 8.1: "fixed" and 32).
#[test]
fn a_test_helper_of_the_name_keeps_its_call() {
    assert_check_clean_and_passes(|| {
        emit_and_run::real_blog()
            .edit(
                "test/models/article_test.rb",
                "  test \"creates an article with valid attributes\" do",
                "  def generate_unique_secure_token\n    \"fixed\"\n  end\n\n  test \"the helper answers the receiverless call\" do\n    assert_equal \"fixed\", generate_unique_secure_token\n    assert_equal 32, Article.generate_unique_secure_token(length: 32).length\n  end\n\n  test \"creates an article with valid attributes\" do",
            )
    });
}

/// Ruby ignores a block on the call: the length still moves to the
/// argument, and the block stays where it was written.
#[test]
fn a_block_on_the_call_leaves_the_length_to_move() {
    let (failures, src) = lowered(
        "  def self.fresh_secret\n    OauthApplication.generate_unique_secure_token(length: 32) { \"ignored\" }\n  end\n",
    );
    assert!(failures.is_empty(), "{failures:?}");
    assert!(src.contains("OauthApplication.generate_unique_secure_token(32) {"), "{src}");
}

/// The emitted program mints through Rails' generator from a parameter
/// holding a class (typed `Class[Comment]` when one model is handed in,
/// a union of class objects when two are), from a ternary picking one
/// of two models, from a call carrying a block, and from a test
/// helper's parameter default and a test's constant, call sites like
/// its body (Rails 8.1: 32, 32 and 12 characters; 32 and 32; 32; 32,
/// and the given value when one is passed; 32).
#[test]
fn the_emitted_program_mints_from_class_parameters_blocks_and_test_roots() {
    assert_check_clean_and_passes(|| {
        emit_and_run::real_blog()
            .edit(
                "app/models/article.rb",
                "  has_many :comments, dependent: :destroy\n",
                "  has_many :comments, dependent: :destroy\n\n  def self.mint_with(klass) = klass.generate_unique_secure_token(length: 32)\n\n  def self.mint_for(klass) = klass.generate_unique_secure_token(length: 12)\n\n  def self.comment_secret = mint_with(Comment)\n\n  def self.article_secret = mint_with(Article)\n\n  def self.short_comment_secret = mint_for(Comment)\n\n  def self.either_secret(flag) = (flag ? Article : Comment).generate_unique_secure_token(length: 32)\n",
            )
            .edit(
                "test/models/article_test.rb",
                "  test \"creates an article with valid attributes\" do",
                concat!(
                    "  test \"a class held in a parameter mints a token\" do\n    assert_equal 32, Article.comment_secret.length\n    assert_equal 32, Article.article_secret.length\n    assert_equal 12, Article.short_comment_secret.length\n  end\n\n  test \"a ternary picking a model mints a token\" do\n    assert_equal 32, Article.either_secret(true).length\n    assert_equal 32, Article.either_secret(false).length\n  end\n\n",
                    "  test \"a block on the call is ignored\" do\n    assert_equal 32, Article.generate_unique_secure_token(length: 32) { \"ignored\" }.length\n  end\n\n",
                    "  def token(value = Article.generate_unique_secure_token(length: 32))\n    value\n  end\n\n  test \"the helper's default mints a token\" do\n    assert_equal 32, token.length\n    assert_equal \"given\", token(\"given\")\n  end\n\n",
                    "  TOKEN = Article.generate_unique_secure_token(length: 32)\n\n  test \"a constant mints a token\" do\n    assert_equal 32, TOKEN.length\n  end\n\n",
                    "  test \"creates an article with valid attributes\" do",
                ),
            )
    });
}

/// A parameter only a test hands a model stays untyped, so the call
/// can't be shown to reach Rails' generator and keeps its keyword, which
/// the runtime's positional length would take as a Hash.
#[test]
fn a_call_on_an_untyped_receiver_is_reported() {
    assert_check_and_emit_report_the_call(|| {
        emit_and_run::real_blog()
            .edit(
                "app/models/article.rb",
                "  has_many :comments, dependent: :destroy\n",
                "  has_many :comments, dependent: :destroy\n\n  def self.mint_with(klass) = klass.generate_unique_secure_token(length: 32)\n",
            )
            .edit(
                "test/models/article_test.rb",
                "  test \"creates an article with valid attributes\" do",
                "  test \"a class handed in from a test mints a token\" do\n    assert_equal 32, Article.mint_with(Comment).length\n  end\n\n  test \"creates an article with valid attributes\" do",
            )
    });
}

/// A parameter handed both a model with its own generator and one whose
/// generator is Rails' can't take one spelling for both.
#[test]
fn a_call_on_a_receiver_holding_both_generators_is_reported() {
    assert_check_and_emit_report_the_call(|| {
        emit_and_run::real_blog().edit(
            "app/models/article.rb",
            "  has_many :comments, dependent: :destroy\n",
            "  has_many :comments, dependent: :destroy\n\n  def self.generate_unique_secure_token(length: 24) = \"own-#{length}\"\n\n  def self.mint_with(klass) = klass.generate_unique_secure_token(length: 32)\n\n  def self.own_secret = mint_with(Article)\n\n  def self.comment_secret = mint_with(Comment)\n",
        )
    });
}

/// A double-splatted Hash is keywords the rewrite cannot move to the
/// positional length, whether the call names its model or is sent to
/// the model whose body holds it.
#[test]
fn a_double_splatted_call_is_reported() {
    for def in [
        "  def self.mint_with(opts) = Article.generate_unique_secure_token(**opts)\n",
        "  def self.mint_with(opts) = generate_unique_secure_token(**opts)\n",
    ] {
        assert_check_and_emit_report_the_call(|| {
            emit_and_run::real_blog().edit(
                "app/models/article.rb",
                "  has_many :comments, dependent: :destroy\n",
                &format!("  has_many :comments, dependent: :destroy\n\n{def}\n  def self.secret = mint_with({{ length: 32 }})\n"),
            )
        });
    }
}

/// The rewrite reaches model, controller, view and test bodies; a
/// route's `direct` helper is emitted as written, so even a lone
/// `length:` there would reach the runtime's positional length as a
/// Hash.
#[test]
fn a_call_in_a_root_the_rewrite_does_not_reach_is_reported() {
    assert_check_and_emit_report_the_call(|| {
        emit_and_run::real_blog().edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n\n  direct :invite do\n    \"/invites/#{Article.generate_unique_secure_token(length: 32)}\"\n  end\n",
        )
    });
}

/// A module nothing includes never runs its `included` hook, so an untyped receiver's keyword call there is a warning.
#[test]
fn a_call_in_a_hook_nothing_calls_is_a_warning() {
    let app = || {
        emit_and_run::real_blog().write(
            "app/models/concerns/tokenized.rb",
            "module Tokenized\n  def self.included(base)\n    base.generate_unique_secure_token(length: 32)\n  end\nend\n",
        )
    };
    let errors = app().check_errors();
    assert!(!errors.iter().any(|e| e.contains("generate_unique_secure_token keywords")), "check: {errors:?}");
    let (_tree, errors) = app().emit(roundhouse::build_target::BuildTarget::Ruby);
    assert!(!errors.iter().any(|e| e.contains("generate_unique_secure_token keywords")), "emit: {errors:?}");
}

/// A module included as a later argument of one `include` runs its hook, so the call there is still reported.
#[test]
fn a_call_in_the_hook_of_a_later_included_module_is_reported() {
    for include in ["include Other, Tokenized", "self.include Tokenized"] {
        assert_check_and_emit_report_the_call(|| {
        emit_and_run::real_blog()
            .write("app/models/concerns/other.rb", "module Other\nend\n")
            .write(
                "app/models/concerns/tokenized.rb",
                "module Tokenized\n  def self.included(base)\n    base.generate_unique_secure_token(length: 32)\n  end\nend\n",
            )
            .edit("app/models/article.rb", "  has_many :comments, dependent: :destroy\n", &format!("  {include}\n  has_many :comments, dependent: :destroy\n"))
        });
    }
}

fn assert_check_and_emit_report_the_call(app: impl Fn() -> emit_and_run::Overlay) {
    let reported = |errors: &[String]| errors.iter().any(|e| e.contains("generate_unique_secure_token keywords not supported"));
    let errors = app().check_errors();
    assert!(reported(&errors), "check: {errors:?}");
    let (_tree, errors) = app().emit(roundhouse::build_target::BuildTarget::Ruby);
    assert!(reported(&errors), "emit: {errors:?}");
}

/// `check`, before lowering, reports nothing for the overlay, and the
/// emitted program passes.
fn assert_check_clean_and_passes(app: impl Fn() -> emit_and_run::Overlay) {
    let errors = app().check_errors();
    assert!(errors.is_empty(), "check: {errors:?}");
    app().run_test("test/models/article_test.rb").assert_passes();
}

/// No strict runtime has `SecureRandom`, so the generator lives in the Ruby family's `connection.rb`: a strict target
/// reports each call that may reach it, and its runtime, which every app's tree carries, compiles without it.
#[test]
fn a_strict_target_reports_the_generator_its_runtime_lacks() {
    let overlay = || {
        emit_and_run::real_blog().edit(
            "app/models/article.rb",
            "  has_many :comments, dependent: :destroy\n",
            "  has_many :comments, dependent: :destroy\n\n  def self.mint_secret = generate_unique_secure_token(length: 32)\n",
        )
    };
    let (_, errors) = overlay().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.iter().any(|e| e.contains("generate_unique_secure_token")), "{errors:?}");
    let (emitted, _) = emit_and_run::real_blog().emit(roundhouse::project::BuildTarget::Rust);
    let base = std::fs::read_to_string(emitted.join("src/active_record_base.rs")).expect("the Rust runtime's Base");
    assert!(!base.contains("SecureRandom"), "the strict runtime calls SecureRandom");
}
