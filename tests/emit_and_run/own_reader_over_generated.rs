//! A class's own `def` of a name its `Struct.new(…)`, `T::Struct`, `Dry::Struct` or `Dry::Initializer` declaration also
//! defines a reader for: the class's own, written later, is the one a call reaches.

use super::emit_and_run;

#[test]
fn the_classs_own_def_wins_over_the_generated_reader() {
    for (name, source, call) in [
        ("Struct", "class Gauge\n  Pair = Struct.new(:a, :b) do\n    def a = 42\n    def sum = a + b\n  end\n  def self.run = [Pair.new(1, 2).a, Pair.new(1, 2).sum]\nend\n", "Gauge.run == [42, 44]"),
        ("T::Struct", "class Gauge < T::Struct\n  const :a, Integer\n  const :b, Integer\n  def a = 42\nend\n", "Gauge.new(a: 1, b: 2).then { |g| [g.a, g.b] } == [42, 2]"),
        ("Dry::Struct", "module Types\n  include Dry.Types()\nend\nclass Gauge < Dry::Struct\n  attribute :a, Types::Integer\n  def a = 42\nend\n", "Gauge.new(a: 1).a == 42"),
        ("Dry::Initializer", "class Gauge\n  extend Dry::Initializer\n  option :a\n  def a = 42\nend\n", "Gauge.new(a: 1).a == 42"),
    ] {
        emit_and_run::empty_app()
            .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
            .write("db/schema.rb", "ActiveRecord::Schema.define do\nend\n")
            .write("app/services/gauge.rb", source)
            .run_ruby(&format!("raise {name:?} unless {call}\n"))
            .assert_passes();
    }
}
