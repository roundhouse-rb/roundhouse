//! `a&.b` calls `b` when `a` is `false`, as Ruby's safe navigation guards
//! only `nil`; a `nil` receiver still answers `nil`, and the receiver is
//! evaluated once (#620). The expected values are ActiveRecord 8.1.4's
//! answers. Shared by `emit_and_run::safe_navigation_on_false` (ruby) and
//! `spinel_toolchain::safe_navigation_on_false`.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##)
        .write("app/models/lamp.rb", r##"class Lamp < ApplicationRecord
  def state_word
    lit&.to_s
  end

  def label
    lit&.to_s || "unset"
  end

  def both
    lit && lit.to_s
  end
end
"##)
        .write("app/models/tally.rb", r##"class Tally
  def initialize(value)
    @value = value
    @steps = []
  end

  def steps
    @steps
  end

  def value
    @steps << "value"
    @value
  end

  def arg(given)
    @steps << "arg"
    given
  end

  def word
    value&.to_s
  end

  def size
    value&.to_s&.length
  end

  def same
    value&.==(arg(false))
  end

  def flipped
    value&.!
  end

  def mapped
    value&.then { |v| "<#{v}>" }
  end

  def branch
    if value&.nil?
      "nil"
    else
      "not nil"
    end
  end

  def written
    (__safe_nav_flag = @value) && __safe_nav_flag.to_s
  end

  def held
    word = @value&.to_s
    word = "gone" if word.nil?
    word
  end
end
"##)
        .write("app/models/nobody.rb", r##"class Nobody
  def nil?
    true
  end

  def to_s
    "nobody"
  end
end
"##)
        .write("app/models/probe.rb", r##"module Probe
  def self.check(label, ok)
    raise "#{label} differs from Rails" unless ok
  end

  def self.run
    # Rails: "false", "true", nil
    check("false receiver", Lamp.new(lit: false).state_word == "false")
    check("true receiver", Lamp.new(lit: true).state_word == "true")
    check("nil receiver", Lamp.new(lit: nil).state_word.nil?)
    off = Lamp.create!(lit: false)
    # Rails: "false"
    check("loaded false receiver", Lamp.find(off.id).state_word == "false")
    # Rails: "false", "unset"
    check("false receiver before ||", Lamp.new(lit: false).label == "false")
    check("nil receiver before ||", Lamp.new(lit: nil).label == "unset")
    # Rails: false. `a && a.b` is not `a&.b`.
    check("a written &&", Lamp.new(lit: false).both == false)
    # Rails: "false", 5, true, true, "<false>", "not nil", "false"
    check("effectful false receiver", Tally.new(false).word == "false")
    check("chain", Tally.new(false).size == 5)
    check("operator", Tally.new(false).same == true)
    check("!", Tally.new(false).flipped == true)
    check("block", Tally.new(false).mapped == "<false>")
    check("condition", Tally.new(false).branch == "not nil")
    check("ivar", Tally.new(false).held == "false")
    # Rails: nil for each, and "gone"
    check("nil chain", Tally.new(nil).size.nil?)
    check("nil operator", Tally.new(nil).same.nil?)
    check("nil block", Tally.new(nil).mapped.nil?)
    check("nil ivar", Tally.new(nil).held == "gone")
    # Rails: "nobody", since `&.` does not ask `nil?`, and false
    check("an object that says it is nil", Tally.new(Nobody.new).word == "nobody")
    check("a written && on a local so named", Tally.new(false).written == false)
    # Rails: ["value", "arg"] and ["value"]
    tally = Tally.new(false)
    tally.same
    check("the receiver once, then the argument", tally.steps == ["value", "arg"])
    tally = Tally.new(nil)
    tally.same
    check("no argument on nil", tally.steps == ["value"])
  end
end
"##)
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
  create_table "lamps", force: :cascade do |t|
    t.boolean "lit"
  end
end
"##)
}

pub const SCRIPT: &str = "Probe.run\nputs \"probe passed\"\n";
