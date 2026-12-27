//! Parameters some caller passes a value the analysis cannot type (#1652): a keyword, a `**rest`, an element of an Array, a
//! method a subclass overrides, one named by a Symbol, and one reached through another method or a `super`.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/models/slot_probe.rb",
            r##"class SlotProbe
  attr_reader :name

  def initialize(name:)
    @name = name
  end

  def self.named(value:) = "#{value}!"
  def self.defaulted(first, value: nil) = "#{first} #{value}"
  def self.gathered(first, **rest) = "#{first} #{rest[:x]}"
  def self.listed(values) = values.join(",")
  def self.sent(value:) = "#{value}?"
  def self.relay(value:) = reached(value: value)
  def self.reached(value:) = "#{value}."
  def self.yielded(value:) = "#{value};"
  def self.always(value:) = "#{value}"
  def self.always_listed(values) = values.join("-")
  def self.maybe(value:) = "#{value}/"

  def self.typed
    [named(value: "a"), defaulted("a", value: "b"), gathered("a", x: "b"), listed(["a", "b"]), sent(value: "a"),
     relay(value: "a"), reached(value: "b"), yielded(value: "a"), always(value: "a"), always_listed(["a"]), always_listed([]),
     maybe(value: "a"), maybe(value: nil), SlotProbe.new(name: "a").name]
  end

  def self.untyped(json)
    n = json["n"]
    [named(value: n), defaulted("a", value: n), gathered("a", x: n), listed([n, n]), public_send(:sent, value: n),
     relay(value: n), [n].map { |v| yielded(value: v) }.first, SlotProbe.new(name: n).name]
  end
end
"##,
        )
        .write("app/models/base_label.rb", "class BaseLabel\n  def label(value:) = \"base #{value}\"\n  def run = label(value: \"a\")\nend\n")
        .write(
            "app/models/child_label.rb",
            "class ChildLabel < BaseLabel\n  def label(value:) = \"child #{value}\"\n  def go(json) = [label(value: json[\"n\"]), label(value: \"b\")]\nend\n",
        )
        .write(
            "app/models/up_probe.rb",
            r##"class UpProbe
  attr_reader :name

  def initialize(name:) = @name = name
  def given(value) = "up #{value}"
  def bare(value:) = "up #{value}"
  def kept(value) = "up #{value}"
  def run = [given("a"), bare(value: "a"), kept("a"), UpProbe.new(name: "a").name]
end
"##,
        )
        .write(
            "app/models/down_probe.rb",
            r##"class DownProbe < UpProbe
  def initialize(json) = super(name: json["n"])
  def given(value) = super(value)
  def bare(value:) = super
  def kept(value) = super(value)
  def go(json) = [given(json["n"]), bare(value: json["n"]), kept("b"), name]
end
"##,
        )
}

pub const SCRIPT: &str = r##"
def check(name, got, want)
  raise "#{name}: #{got.inspect}" unless got == want
end
json = { "n" => 5 }
check "typed", SlotProbe.typed.map { |v| v.to_s }.join(" "), "a! a b a b a,b a? a. b. a; a a  a/ / a"
check "untyped", SlotProbe.untyped(json).map { |v| v.to_s }.join(" "), "5! a 5 a 5 5,5 5? 5. 5; 5"
check "base", BaseLabel.new.run, "base a"
check "child", ChildLabel.new.go(json).join(" "), "child 5 child b"
check "up", UpProbe.new(name: "a").run.join(" "), "up a up a up a a"
check "down", DownProbe.new(json).go(json).join(" "), "up 5 up 5 up b 5"
puts "untyped arguments passed"
"##;
