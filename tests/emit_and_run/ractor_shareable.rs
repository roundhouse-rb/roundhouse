//! Ruby 4.0's Ractor idioms in an app that never starts a Ractor.
//!
//! CRuby keeps `Ractor.make_shareable(value)` and `define_method(name,
//! &Ractor.shareable_proc { … })` as written, so the emitted program is as
//! shareable as its source: the value deep-frozen, the method callable
//! from another Ractor. Every other target reads them
//! as `value.freeze` and `define_method(name) { … }`, which it supports as
//! it supports the source written that way. A model's
//! `NAME = Ractor.make_shareable([...])` folds into the validation reading
//! it as `NAME = [...].freeze` does. Any other use of `Ractor` stays
//! reported (docs/data/ruby-and-erb.md).

use super::emit_and_run;

const WIDGET: &str = r##"class Widget
  STATUS_ICONS = Ractor.make_shareable({ "draft" => "pencil", "live" => "check" })
  NAMES = Ractor.make_shareable([:a, :b, { c: [:d] }])
  FALLBACK = Ractor.make_shareable(->(r) { r.to_s })

  class_attribute :kinds, default: Ractor.make_shareable(%w[a b c])
  class_attribute :parsers, default: {}
  class_attribute :_callback

  def self.register_parser(key, value)
    self.parsers = Ractor.make_shareable(parsers.merge(key => value))
  end

  def self.on_render(method_or_callable = nil, &block)
    self._callback = Ractor.make_shareable(method_or_callable || block)
  end

  register_parser :json, "j"
  on_render { |w| "rendered #{w.name}" }

  attr_reader :name

  def initialize(name)
    @name = name
  end

  def render = self.class._callback.call(self)
end
"##;

const NOTIFIER: &str = r##"module Notifier
  def self.config=(value)
    @config = Ractor.make_shareable(value)
  end

  def self.config
    @config
  end
end
"##;

const WIDGET_TEST: &str = r##"require "test_helper"

class WidgetTest < ActiveSupport::TestCase
  test "make_shareable answers its value, deep-frozen and shareable" do
    assert_equal "pencil", Widget::STATUS_ICONS["draft"]
    assert_equal({ c: [:d] }, Widget::NAMES[2])
    assert_equal "5", Widget::FALLBACK.call(5)
    assert_equal %w[a b c], Widget.kinds
    assert_equal({ json: "j" }, Widget.parsers)
    assert_equal "rendered n", Widget.new("n").render
    Notifier.config = { level: +"info" }
    assert_equal({ level: "info" }, Notifier.config)
    values = [Widget::STATUS_ICONS, Widget::NAMES, Widget::FALLBACK, Widget.kinds, Widget.parsers, Widget._callback, Notifier.config]
    assert_equal [true] * 7, values.map { |v| Ractor.shareable?(v) }
    nested = [Widget::STATUS_ICONS["draft"], Widget::NAMES[2], Widget::NAMES[2][:c], Widget.kinds[0], Notifier.config[:level]]
    assert_equal [true] * 5, nested.map(&:frozen?)
  end

  test "a model's make_shareable list constant folds into its validation" do
    assert_equal false, Article.new(title: "admin", body: "a body long enough").valid?
    assert_equal true, Article.new(title: "news", body: "a body long enough").valid?
  end
end
"##;

const LABELS: &str = "  LABELS = Ractor.make_shareable(%w[draft live])\n";
const INDEX_LABELS: &str = "    @labels = Ractor.make_shareable(LABELS.map(&:upcase))\n";

/// A controller constant, and an index action that runs the call (`articles_controller_test` gets the index).
fn controller_labels(app: emit_and_run::Overlay, rewrite: fn(&str) -> String) -> emit_and_run::Overlay {
    let controller = "app/controllers/articles_controller.rb";
    let class = "class ArticlesController < ApplicationController\n";
    let index = "  def index\n";
    app.edit(controller, class, &format!("{class}{}", rewrite(LABELS)))
        .edit(controller, index, &format!("{index}{}", rewrite(INDEX_LABELS)))
}

fn make_shareable_app() -> emit_and_run::Overlay {
    let app = emit_and_run::real_blog()
        .write("app/models/widget.rb", WIDGET)
        .write("app/models/notifier.rb", NOTIFIER)
        .write("test/models/widget_test.rb", WIDGET_TEST)
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            "  RESERVED = Ractor.make_shareable(%w[admin root])\n  validates :title, presence: true, exclusion: { in: RESERVED }\n",
        );
    controller_labels(app, str::to_string)
}

/// The source with each `Ractor` idiom written as what the other targets read it as:
/// `Ractor.make_shareable(x)` as `(x).freeze`, `define_method(n, &Ractor.shareable_proc { … })` as `define_method(n) { … }`.
fn plain(source: &str) -> String {
    let mut out = String::new();
    let mut rest = source;
    while let Some(at) = rest.find("Ractor.make_shareable(") {
        out.push_str(&rest[..at]);
        let inner = &rest[at + "Ractor.make_shareable(".len()..];
        let mut depth = 1;
        let end = inner.char_indices().find(|&(_, c)| {
            depth += match c { '(' => 1, ')' => -1, _ => 0 };
            depth == 0
        }).expect("balanced call").0;
        out.push_str(&format!("({}).freeze", &inner[..end]));
        rest = &inner[end + 1..];
    }
    out.push_str(rest);
    out.lines()
        .map(|line| match line.split_once(", &Ractor.shareable_proc {") {
            Some((call, block)) => format!("{call}) {{{}", block.strip_suffix(')').expect("one-line wrapped block")),
            None => line.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

fn emitted(run_dir: &std::path::Path, file: &str) -> String {
    std::fs::read_to_string(run_dir.join(file)).expect("emitted file")
}

/// On Spinel and JRuby, which have no `Ractor`, the app reports what its plain twin reports, and its output calls no `Ractor`.
/// (The strict targets do not carry these plain classes at all.)
fn assert_lowered_like_plain(app: impl Fn() -> emit_and_run::Overlay, twin: impl Fn() -> emit_and_run::Overlay, files: &[&str]) {
    use roundhouse::project::BuildTarget;
    let messages = |errors: Vec<String>| -> Vec<String> {
        let mut out: Vec<String> = errors.iter().map(|e| e.split_once("}: ").map_or(e.clone(), |(_, m)| m.to_string())).collect();
        out.sort();
        out
    };
    for target in [BuildTarget::Spinel, BuildTarget::Jruby] {
        let (tree, errors) = app().emit(target);
        let (_twin_tree, twin_errors) = twin().emit(target);
        assert_eq!(messages(errors), messages(twin_errors), "{target:?}");
        for file in files {
            let text = emitted(&tree, file);
            assert!(!text.contains("Ractor"), "{file} calls Ractor on {target:?}:\n{text}");
        }
    }
}

#[test]
fn ractor_make_shareable_is_kept_on_ruby() {
    let run = make_shareable_app().run_tests(&["test/models/widget_test.rb", "test/controllers/articles_controller_test.rb"]);
    run.assert_passes();
    let widget = emitted(&run.emitted, "app/models/widget.rb");
    assert!(widget.contains("NAMES = Ractor.make_shareable([:a, :b, { c: [:d] }])"), "{widget}");
    let controller = emitted(&run.emitted, "app/controllers/articles_controller.rb");
    assert!(controller.contains("LABELS = Ractor.make_shareable(%w[draft live])"), "{controller}");
    assert!(controller.contains("@labels = Ractor.make_shareable(ArticlesController::LABELS.map { |x| x.upcase })"), "{controller}");
}

#[test]
fn ractor_make_shareable_is_freeze_on_other_targets() {
    let twin = || {
        let app = emit_and_run::real_blog()
            .write("app/models/widget.rb", &plain(WIDGET))
            .write("app/models/notifier.rb", &plain(NOTIFIER))
            .write("test/models/widget_test.rb", WIDGET_TEST)
            .edit(
                "app/models/article.rb",
                "  validates :title, presence: true\n",
                "  RESERVED = %w[admin root].freeze\n  validates :title, presence: true, exclusion: { in: RESERVED }\n",
            );
        controller_labels(app, plain)
    };
    assert_lowered_like_plain(
        make_shareable_app,
        twin,
        &["app/models/widget.rb", "app/models/notifier.rb", "app/models/article.rb", "app/controllers/articles_controller.rb"],
    );
}

const GADGET: &str = r##"class Gadget
  FLAGS = %i[pinned archived].freeze

  def initialize(name, flags = [])
    @name = name
    @title = nil
    @flags = flags
  end

  [:name, :title].each do |attr|
    ivar = :"@#{attr}"
    define_method(:"#{attr}?", &Ractor.shareable_proc { instance_variable_get(ivar).present? })
  end

  FLAGS.each do |flag|
    define_method(:"#{flag}?", &Ractor.shareable_proc { @flags.include?(flag) })
  end

  def self.shout(key)
    define_method(key, &Ractor.shareable_proc { |suffix = "!"| "#{key.to_s.upcase}#{suffix}" })
  end

  def self.typed(key)
    define_method(key, &Ractor.shareable_proc { |type = Article| type.name })
  end

  def self.forward(key)
    define_method(key, &Ractor.shareable_proc { |*args, **kwargs| [args, kwargs] })
  end

  shout :hello
  typed :kind
  forward :pass
end
"##;

const GADGET_TEST: &str = r##"require "test_helper"

class GadgetTest < ActiveSupport::TestCase
  test "define_method with a shareable_proc defines its block's method" do
    gadget = Gadget.new("n", [:pinned])
    assert_equal [true, false], [gadget.name?, gadget.title?]
    assert_equal [true, false], [gadget.pinned?, gadget.archived?]
    assert_equal ["HELLO!", "HELLO?"], [gadget.hello, gadget.hello("?")]
    assert_equal ["Article", "String"], [gadget.kind, gadget.kind(String)]
    assert_equal [[1, 2], { a: 3 }], gadget.pass(1, 2, a: 3)
  end

  test "a method defined from a shareable_proc runs in another Ractor" do
    assert_equal true, Ractor.new { Gadget.new("n").name? }.value
  end

  test "a shareable_proc's super reaches the method it overrides" do
    assert_equal "padded", Article.new(title: "  padded  ").title
  end
end
"##;

const ARTICLE_WRITER: &str = "  %i[title].each do |name|\n    define_method(:\"#{name}=\", &Ractor.shareable_proc { |value| super(value.to_s.strip) })\n  end\n\n";

fn define_method_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("app/models/gadget.rb", GADGET)
        .write("test/models/gadget_test.rb", GADGET_TEST)
        .edit("app/models/article.rb", "  validates :title, presence: true\n", &format!("{ARTICLE_WRITER}  validates :title, presence: true\n"))
}

#[test]
fn define_method_with_a_shareable_proc_is_kept_on_ruby() {
    let run = define_method_app().run_test("test/models/gadget_test.rb");
    run.assert_passes();
    let gadget = emitted(&run.emitted, "app/models/gadget.rb");
    // The loop over a literal list stays the loop it is, the wrapper with it; the one over `FLAGS` unrolls into `def`s.
    assert!(gadget.contains("&Ractor.shareable_proc {"), "{gadget}");
    assert!(gadget.contains("def pinned?"), "{gadget}");
}

#[test]
fn define_method_with_a_shareable_proc_is_its_block_on_other_targets() {
    let twin = || emit_and_run::real_blog()
        .write("app/models/gadget.rb", &plain(GADGET))
        .write("test/models/gadget_test.rb", GADGET_TEST)
        .edit("app/models/article.rb", "  validates :title, presence: true\n", &format!("{}  validates :title, presence: true\n", plain(ARTICLE_WRITER)));
    assert_lowered_like_plain(define_method_app, twin, &["app/models/gadget.rb", "app/models/article.rb"]);
}

/// A strict target emits a model that uses both idioms as it emits the model written without them.
#[test]
fn ractor_idioms_are_lowered_on_typescript() {
    use roundhouse::project::BuildTarget;
    let article = |reserved: &str, writer: &str| {
        let edited = format!("  RESERVED = {reserved}\n{writer}  validates :title, presence: true, exclusion: {{ in: RESERVED }}\n");
        emit_and_run::real_blog().edit("app/models/article.rb", "  validates :title, presence: true\n", &edited)
    };
    let (tree, errors) = article("Ractor.make_shareable(%w[admin root])", ARTICLE_WRITER).emit(BuildTarget::Typescript);
    let (twin, twin_errors) = article("%w[admin root].freeze", &plain(ARTICLE_WRITER)).emit(BuildTarget::Typescript);
    assert!(errors.is_empty() && twin_errors.is_empty(), "{errors:#?}\n{twin_errors:#?}");
    assert_eq!(emitted(&tree, "app/models/article.ts"), emitted(&twin, "app/models/article.ts"));
}

#[test]
fn other_ractor_uses_stay_reported() {
    let errors = emit_and_run::real_blog()
        .write(
            "app/models/worker.rb",
            r#"class Worker
  def self.job = Ractor.shareable_proc { 1 }
  def self.spawn = Ractor.new { 1 }
  def self.doubled(list) = list.map(&Ractor.shareable_proc { |x| x * 2 })
  def self.copied(value) = Ractor.make_shareable(value, copy: true)
  def self.single = define_singleton_method(:one, &Ractor.shareable_proc { 1 })
end
"#,
        )
        .check_errors();
    let ractor: Vec<_> = errors.iter().filter(|e| e.contains("constant not supported (all targets): Ractor")).collect();
    assert_eq!(ractor.len(), 5, "{errors:#?}");
}
