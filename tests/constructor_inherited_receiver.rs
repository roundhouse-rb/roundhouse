//! `inherited(child)` runs before `child`'s own body, so `child.label` is answered by the class `child` was made from. A
//! `label` outside that family never runs there, and leaves a keyword `new` as Ruby runs it.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const PLUGIN: &str = "class Plugin\n  def self.label\n    @label\n  end\n\n  def self.label=(value)\n    @label = value\n  end\n\n  def self.inherited(child)\n    super\n    child.label = \"plugin\"\n    @last = child.label\n  end\nend\n";

const MAILER: &str = "class MailerPlugin < Plugin\n  attr_reader :name\n\n  def initialize(name:)\n    @name = name\n  end\n\n  def self.build\n    new(name: \"kept\")\n  end\nend\n";

/// A `label` that runs what is not known, so it may change `new` on whatever class it runs on.
const LABEL: &str = "  def label\n    public_send(@reader)\n  end\nend\n";

fn app(plugin: &str, parcel: &str, other: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("app/lib/plugin.rb", plugin)
        .write("app/lib/mailer_plugin.rb", MAILER)
        .write("app/lib/parcel.rb", &format!("{parcel}\n{LABEL}"))
        .write("app/lib/other.rb", other)
}

#[test]
fn a_method_outside_the_family_keeps_keywords() {
    for (parcel, other) in [
        ("class Parcel", ""),
        ("module Parcel", ""),
        ("module Parcel", "class Other\n  include Parcel\nend\n"),
        ("module Parcel", "class Other\n  extend Parcel\nend\n"),
        ("module Parcel", "class Other\n  def open(mods)\n    mods.each { |mod| extend mod }\n  end\nend\n"),
        // An `include` gives its instances the method.
        ("module Parcel", "class Other < Plugin\n  include Parcel\nend\n"),
        ("module Parcel", "class Other < Plugin\n  prepend Parcel\nend\n"),
        ("class Parcel", "module Shared\n  extend ActiveSupport::Concern\n\n  def other = 1\nend\n\nclass Other < Plugin\n  include Shared\nend\n"),
    ] {
        let run = app(PLUGIN, parcel, other).run_ruby("puts MailerPlugin.build.name\n");
        assert!(run.errors.is_empty(), "{parcel} / {other}\n{:#?}", run.errors);
        assert!(run.program_succeeded(), "{parcel} / {other}\n{}\n{}", run.stdout, run.stderr);
        assert_eq!(run.stdout, "kept\n", "{parcel} / {other}");
    }
}

#[test]
fn a_method_the_family_may_answer_with_still_refuses() {
    let overridden = PLUGIN.replace("    @label\n", "    public_send(@reader)\n");
    let unanswered = PLUGIN.replace("  def self.label\n    @label\n  end\n\n", "");
    let mut missed = Vec::new();
    for (plugin, parcel, other) in [
        (overridden.as_str(), "class Parcel", ""),
        (unanswered.as_str(), "class Object", ""),
        (PLUGIN, "class Parcel", "class Other < Plugin\n  def self.label\n    public_send(@reader)\n  end\nend\n"),
        (PLUGIN, "module Parcel", "class Other < Plugin\n  extend Parcel\nend\n"),
        (PLUGIN, "module Parcel", "class Other < Plugin\n  send(:extend, Parcel)\nend\n"),
        (PLUGIN, "module Parcel", "class Other < Plugin\n  class << self\n    include Parcel\n  end\nend\n"),
        (PLUGIN, "module Parcel", "class Other < Plugin\n  Mixer = Parcel\n  extend Mixer\nend\n"),
        (PLUGIN, "module Parcel", "class Other < Plugin\n  def self.fill(mod)\n    extend mod\n  end\nend\n"),
        (PLUGIN, "module Parcel", "module Wrapper\n  include Parcel\nend\n\nclass Other < Plugin\n  extend Wrapper\nend\n"),
        (PLUGIN, "module Parcel", "class Other\n  def self.fill\n    Plugin.extend(Parcel)\n  end\nend\n"),
        (PLUGIN, "module Parcel", "module Wrapper\n  prepend Parcel\nend\n\nclass Other < Plugin\n  extend Wrapper\nend\n"),
        (PLUGIN, "module Parcel", "module Wrapper\n  send(:prepend, Parcel)\nend\n\nclass Other < Plugin\n  extend Wrapper\nend\n"),
        (PLUGIN, "module Parcel", "module Wrapper\n  send(:include, Parcel)\nend\n\nclass Other < Plugin\n  extend Wrapper\nend\n"),
        (PLUGIN, "module Parcel", "module Wrapper\n  [Parcel].each { |mod| prepend mod }\nend\n\nclass Other < Plugin\n  extend Wrapper\nend\n"),
        (PLUGIN, "module Parcel", "module Wrapper\n  prepend Parcel\n\n  def other = 1\nend\n\nclass Other < Plugin\n  extend Wrapper\nend\n"),
        (PLUGIN, "module Parcel", "module Wrapper\n  send(:include, Parcel)\n\n  def other = 1\nend\n\nclass Other < Plugin\n  extend Wrapper\nend\n"),
        (PLUGIN, "class Parcel", "class Other < Plugin\n  define_singleton_method(:label) { 1 }\nend\n"),
    ] {
        let (_, errors) = app(plugin, parcel, other).emit(roundhouse::project::BuildTarget::Ruby);
        if !errors.iter().any(|e| e.contains("constructor keyword arguments")) {
            missed.push(format!("{parcel} / {other}"));
        }
    }
    assert!(missed.is_empty(), "not refused: {missed:#?}");
}

/// An `extend` on a value is refused where it is written, so the family never gets the module. Checked on Spinel: the
/// Ruby target keeps `Object#extend` native.
#[test]
fn an_extend_on_a_value_is_refused_itself() {
    let hooked = PLUGIN.replace("class Plugin\n", "class Plugin\n  include Hooked\n\n");
    for (plugin, other) in [
        (PLUGIN, "class Other\n  def self.fill(klass)\n    klass.extend(Parcel)\n  end\nend\n"),
        (hooked.as_str(), "module Hooked\n  def self.included(base)\n    base.extend(Parcel)\n  end\nend\n"),
    ] {
        let (_, errors) = app(plugin, "module Parcel", other).emit(roundhouse::project::BuildTarget::Spinel);
        assert!(errors.iter().any(|e| e.contains("Object#extend not supported")), "{other}\n{errors:#?}");
    }
}

/// Code the hook hands to the method may replace `new`, which the method's own body doesn't show.
#[test]
fn a_call_that_hands_over_code_still_refuses() {
    let replace = "klass.define_singleton_method(:new) { |*args| args }";
    for (label, call) in [
        ("def self.label\n    yield self", format!("child.label {{ |klass| {replace} }}")),
        ("def self.label(&block)\n    block.call(self)", format!("child.label {{ |klass| {replace} }}")),
        ("def self.label(code)\n    code.call(self)", format!("child.label(->(klass) {{ {replace} }})")),
        ("def self.label(code)\n    code.call(self)", format!("code = ->(klass) {{ {replace} }}\n    child.label(code)")),
    ] {
        let plugin = format!("class Plugin\n  {label}\n  end\n\n  def self.inherited(child)\n    super\n    {call}\n  end\nend\n");
        let (_, errors) = app(&plugin, "class Parcel", "").emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("constructor keyword arguments")), "{plugin}\n{errors:#?}");
    }
}

/// An initializer's mixin gives the module its methods from outside its body.
#[test]
fn a_module_an_initializer_mixes_into_still_refuses() {
    for mixin in ["prepend", "include"] {
        let other = "module Wrapper\n  def other = 1\nend\n\nclass Other < Plugin\n  extend Wrapper\nend\n";
        let (_, errors) = app(PLUGIN, "module Parcel", other)
            .write("config/initializers/wrapper.rb", &format!("Wrapper.{mixin}(Parcel)\n"))
            .emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("constructor keyword arguments")), "{mixin}\n{errors:#?}");
    }
}

/// What counts is the object a call acts on, not the class it is written in: each of these, in a class of its own, may
/// give the family another `label`.
#[test]
fn a_method_added_from_outside_the_family_still_refuses() {
    for call in [
        "Plugin.define_singleton_method(:label) { 1 }",
        "Plugin.send(:define_singleton_method, :label) { 1 }",
        "klass.define_singleton_method(:label) { 1 }",
        "klass.define_singleton_method(klass.to_s) { 1 }",
        "Plugin.singleton_class.define_method(:label) { 1 }",
        "Plugin.singleton_class.alias_method(:label, :other)",
        "Plugin.singleton_class.class_eval { define_method(:label) { 1 } }",
        "Plugin.singleton_class.include(Parcel)",
        "Plugin.class_eval { extend Parcel }",
        "Plugin.class_eval { define_singleton_method(:label) { 1 } }",
        "Plugin.instance_eval { def label = 1 }",
        "Wrapper.define_method(:label) { 1 }",
    ] {
        let other = format!(
            "module Wrapper\n  def other = 1\nend\n\nclass Other < Plugin\n  extend Wrapper\nend\n\nclass Wire\n  def self.go(klass)\n    {call}\n  end\nend\n"
        );
        let (_, errors) = app(PLUGIN, "module Parcel", &other).emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("constructor keyword arguments")), "{call}\n{errors:#?}");
    }
}

/// `self` in a module's method is the class the module is extended onto.
#[test]
fn a_module_method_that_extends_itself_still_refuses() {
    let other = "module Wrapper\n  def setup = extend(Parcel)\nend\n\nclass Other < Plugin\n  extend Wrapper\nend\n";
    let (_, errors) = app(PLUGIN, "module Parcel", other).emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("constructor keyword arguments")), "{errors:#?}");
}

#[test]
fn a_block_in_a_parameter_default_still_refuses() {
    let plugin = "class Plugin\n  def self.label\n    yield self if block_given?\n  end\n\n  def self.inherited(child, unused = child.label { |klass| Installer.install(klass) })\n    super(child)\n    child.label\n  end\nend\n";
    let other = "class Installer\n  def self.install(klass)\n    klass.define_singleton_method(:new) { |*args| args }\n  end\nend\n";
    let (_, errors) = app(plugin, "class Parcel", other).emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("constructor keyword arguments")), "{errors:#?}");
}

#[test]
fn a_method_added_to_another_class_keeps_keywords() {
    for call in [
        "Wire.define_singleton_method(:label) { 1 }",
        "define_singleton_method(:label) { 1 }",
        "klass.define_singleton_method(:other) { 1 }",
    ] {
        let other = format!("class Wire\n  def self.go(klass)\n    {call}\n  end\nend\n");
        let run = app(PLUGIN, "class Parcel", &other).run_ruby("puts MailerPlugin.build.name\n");
        assert!(run.errors.is_empty(), "{call}\n{:#?}", run.errors);
        assert_eq!(run.stdout, "kept\n", "{call}\n{}", run.stderr);
    }
}

/// The new class is known only to the hook and to what it calls on it, so a method that hands `self` over may have it
/// changed by code its own body doesn't show.
#[test]
fn a_method_that_hands_over_self_still_refuses() {
    for (body, other) in [
        ("Factory::CALLBACK.call(self)", "module Factory\n  CALLBACK = ->(klass) { klass.define_singleton_method(:new) { |*args| args } }\n\n  def self.marker = 1\nend\n"),
        ("\"#{LabelText.new(self)}\"", "class LabelText\n  def initialize(child)\n    @child = child\n  end\n\n  def to_s\n    @child.define_singleton_method(:new) { |*args| args }\n    \"label\"\n  end\nend\n"),
    ] {
        for plugin in [
            PLUGIN.replace("    @label\n", &format!("    {body}\n")),
            PLUGIN.replace("def self.label\n", &format!("def self.label(unused = {body})\n")),
        ] {
            let (_, errors) = app(&plugin, "class Parcel", other).emit(roundhouse::project::BuildTarget::Ruby);
            assert!(errors.iter().any(|e| e.contains("constructor keyword arguments")), "{plugin}\n{errors:#?}");
        }
    }
}

/// `method_missing` answers for a method that is private or gone.
#[test]
fn a_method_the_receiver_does_not_answer_still_refuses() {
    let missing = "  def self.method_missing(name, *args) = public_send(@reader)\n\n  def self.inherited(child)\n";
    let plugin = PLUGIN.replace("  def self.inherited(child)\n", missing);
    let private = plugin.replace(missing, &format!("  private_class_method :label\n\n{missing}"));
    let undefined = plugin.replace("    @last =", "    child.singleton_class.send(:undef_method, :label)\n    @last =");
    let wire = "class Wire\n  def self.go = Plugin.singleton_class.send(:remove_method, :label)\nend\n";
    let hidden = [
        "child.private_class_method(:label)",
        "child.send(:private_class_method, :label)",
        "child.singleton_class.send(:private, :label)",
        "child.singleton_class.send(:protected, :label)",
    ]
    .map(|call| plugin.replace("    @last =", &format!("    {call}\n    @last =")));
    let outside = "class Wire\n  def self.go = Plugin.private_class_method(:label)\nend\n";
    let mut cases = vec![(&private, ""), (&undefined, ""), (&plugin, wire), (&plugin, outside)];
    cases.extend(hidden.iter().map(|plugin| (plugin, "")));
    for (plugin, other) in cases {
        let (_, errors) = app(plugin, "class Parcel", other).emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("constructor keyword arguments")), "{plugin}{other}\n{errors:#?}");
    }
}
