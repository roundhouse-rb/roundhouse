//! The native half is `spinel_toolchain/param_selector_send.rs`.

use super::emit_and_run;
use super::param_selector_send_contract as contract;
use roundhouse::project::BuildTarget;

fn app() -> emit_and_run::Overlay {
    contract::app().edit(
        "app/models/article.rb",
        "class Article < ApplicationRecord\n",
        "class Article < ApplicationRecord\n  def self.read(article, column) = article.public_send(column)\n  def self.reads(article) = [read(article, :title), read(article, :body)]\n\n",
    )
}

#[test]
fn a_symbol_every_caller_passes_picks_the_method() {
    let model = "raise \"model\" unless Article.reads(Article.new(title: \"T\", body: \"B\")) == %w[T B]\n";
    let run = app().run_ruby(&format!("{}{model}", contract::SCRIPT));
    run.assert_passes();
    assert!(run.stdout.contains("param selector passed"), "{}", run.stdout);
}

fn emitted(app: emit_and_run::Overlay, file: &str) -> String {
    let (tree, errors) = app.emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    std::fs::read_to_string(tree.join(file)).unwrap()
}

#[test]
fn an_apps_own_module_and_model_name_the_methods() {
    let describe = emitted(app(), "app/models/describe.rb");
    for arm in ["gadget.owner\n", "gadget.maker\n", "when \"owner_name\"", "when \"maker_name\""] {
        assert!(describe.contains(arm), "{arm} missing:\n{describe}");
    }
    assert!(!describe.contains("public_send(role)") && !describe.contains("public_send(\"#{"), "{describe}");
    let article = emitted(app(), "app/models/article.rb");
    assert!(article.contains("article.title") && !article.contains("public_send(column)"), "{article}");
}

/// A call the names are not read from keeps the send, and the program answers as CRuby does.
#[test]
fn a_caller_that_hides_the_name_keeps_the_send() {
    let base = "module Describe\n  HOLDER = Describe\n\n  class Base\n    def self.via(thing, role) = Describe.direct(thing, role)\n  end\n\n  class Kid < Base\n  end\n\n  class Teller\n    attr_reader :told\n\n    def initialize(thing, role)\n      @told = Describe.direct(thing, role)\n    end\n  end\n\n  def self.direct(thing, role) = thing.public_send(role)\n  def self.known(thing) = direct(thing, :size)\nend\n";
    for (label, call, want) in [
        ("a constant holding the module", "Describe::HOLDER.direct([3, 4], :first)", "3"),
        ("a call by name", "Describe.public_send(:direct, [3, 4], :first)", "3"),
        ("a method object", "Describe.method(:direct).call([3, 4], :first)", "3"),
        ("a String", "Describe.direct([3, 4], \"first\")", "3"),
        ("new, which calls initialize", "Describe::Teller.new([3, 4], :first).told", "3"),
        ("a local rebound before it is handed on", "%i[first last].map { |role| Describe.direct([3, 4], role) }.first", "3"),
        // Read through the subclass, so the names are complete.
        ("an inherited class method", "Describe::Kid.via([3, 4], :first)", "3"),
    ] {
        emit_and_run::real_blog()
            .write("app/models/describe.rb", base)
            .edit("app/models/article.rb", "class Article < ApplicationRecord\n", &format!("class Article < ApplicationRecord\n  def self.told = {call}\n\n"))
            .run_ruby(&format!("raise \"{label}\" unless [Article.told, Describe.known([1])] == [{want}, 1]\n"))
            .assert_passes();
    }
}

/// campfire's `Page.load(ordered, :last, size)`, beside a test of a script that it runs with Kernel's `load`.
#[test]
fn a_tests_own_bare_call_hides_no_name() {
    let model = "class Article < ApplicationRecord\n  def self.load(relation, direction, size) = relation.public_send(direction, size)\n  def self.newest(size) = load(order(:id), :last, size)\n\n";
    let beside = |call: &str| {
        emitted(
            emit_and_run::real_blog()
                .edit("app/models/article.rb", "class Article < ApplicationRecord\n", model)
                .write("test/script/seed_test.rb", &format!("require \"test_helper\"\n\nclass SeedTest < ActiveSupport::TestCase\n  test \"runs\" do\n    {call}\n  end\nend\n")),
            "app/models/article.rb",
        )
    };
    let article = beside("load Rails.root.join(\"script/seed\").to_s");
    assert!(!article.contains("public_send(direction"), "{article}");
    // `self` is the class in the block, so the call is `Article.load`.
    let article = beside("Article.instance_eval { load(all, :first, 1) }");
    assert!(article.contains("public_send(direction"), "{article}");
}
