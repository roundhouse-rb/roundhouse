//! `class << self; delegate :on, to: Gate; end`, called from outside the class in every shape Rails' forwarder hands on.
//! Expected values: Rails 8.1.4.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("app/models/gate.rb", GATE).write("app/models/flags.rb", FLAGS).write("app/models/panel.rb", PANEL)
}

const GATE: &str = r##"module Gate
  def self.on(name) = "on #{name}"
  def self.on?(name, actor = nil) = "#{name} #{actor.inspect}"
  def self.each_name = yield("a")
  def self.set(name, value: 0) = "#{name}=#{value}"
  def self.reset = "reset"
end
"##;

const FLAGS: &str = r##"module Flags
  class << self
    delegate :on, :on?, :each_name, :set, :reset, to: Gate

    def on_for?(name, actor) = on?(name, actor)
  end
end
"##;

const PANEL: &str = r##"class Panel
  def self.all
    [
      Flags.on(:x), Flags.on?(:x), Flags.on?(:x, 1), Flags.on_for?(:x, 2), Flags.each_name { |name| name * 2 },
      Flags.set(:v, value: 3), Flags.set(:v), Flags.reset
    ]
  end
end
"##;

pub const SCRIPT: &str = r##"got = Panel.all
want = ["on x", "x nil", "x 1", "x 2", "aa", "v=3", "v=0", "reset"]
raise got.inspect unless got == want
puts "class side delegate passed"
"##;
