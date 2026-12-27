//! `A, B = x, y` in a class or module body whose elements call methods:
//! Ruby evaluates both before it assigns either, and writing the pairs in
//! order is the same as long as no element can look at a target. One that
//! can is refused (`gem_glob_autoload`'s `pick`).

use roundhouse::project::BuildTarget;

use super::emit_and_run;

const RULER: &str = r##"module Ruler
  BASE = 12

  def self.mark(number) = number.to_s.rjust(3, "0")
end
"##;

const PALETTE: &str = r##"module Palette
  BASE = 16

  def self.hex(number) = padded(number.to_s(BASE))

  def self.padded(digits)
    digits.rjust(2, "0").upcase
  end

  DARK, LIGHT = hex(10), hex(250)
  INCH, UNIT = Ruler::BASE, "inch"

  def self.ramp(from)
    lower = lambda { |steps| hex(from - steps * 8) }
    [ lower.(1), lower.(2), Ruler.mark(from) ]
  end

  DAWN, DUSK = ramp(200), Palette.ramp(90)

  WEIGHT, VOWELS, SHEENS = 40.kilobytes, /[aeiou]/, %w[satin matt].sort.freeze
  LAYERS, DRYING = [ 2, 3 ].sum, 3.hours
  THIN, THICK = (1..3), ((4..9).to_a)
end
"##;

const CONTROLLER: &str = r##"class HoursController < ApplicationController
  OPENS, CLOSES = 9.hours, "18:30".to_i.hours

  def self.open_for = (CLOSES - OPENS).to_i
end
"##;

const HELPER: &str = r##"module PaletteHelper
  BASE, FINISHES = [ Ruler::BASE, 2 ], %w[ gloss matt ].freeze

  def self.finish(number) = "#{FINISHES[number]} #{BASE.sum}"
end
"##;

const MODEL: &str = r##"class Article < ApplicationRecord
  LEAD_IN, OLD_AFTER = 4 * 30, 2.weeks
  MIN_TITLE, BARRED = 3, %w[none untitled].freeze

  validates :title, length: { minimum: MIN_TITLE }, exclusion: { in: BARRED }

  def self.spans = [ LEAD_IN, OLD_AFTER.to_i ]

  def lead_in = body.to_s.first(LEAD_IN)
"##;

const ASSERTIONS: &str = r##"require_relative "app/controllers/hours_controller"
def check(label, value, expected)
  raise "#{label}: #{value.inspect}" unless value == expected
end
check("two calls", [ Palette::DARK, Palette::LIGHT ], [ "0A", "FA" ])
check("another's constant", [ Palette::INCH, Palette::UNIT ], [ 12, "inch" ])
check("a lambda", [ Palette::DAWN, Palette::DUSK ], [ %w[C0 B8 200], %w[52 4A 090] ])
check("a size", [ Palette::WEIGHT, Palette::SHEENS ], [ 40_960, %w[matt satin] ])
check("a pattern", "sky blue"[Palette::VOWELS], "u")
check("a sum", [ Palette::LAYERS, Palette::DRYING.to_i ], [ 5, 10_800 ])
check("in parentheses", [ Palette::THIN.sum, Palette::THICK.size ], [ 6, 6 ])
check("a controller's", HoursController.open_for, 32_400)
check("a helper's", PaletteHelper.finish(1), "matt 14")
check("a model's", Article.spans, [ 120, 1_209_600 ])
check("a model's in use", Article.new(body: "a" * 200).lead_in.length, 120)
refused = %w[ab none abc].map { |title| Article.new(title: title, body: "a" * 20).tap(&:valid?).errors[:title] }
check("a model's validations", refused, [ [ "is too short (minimum is 3 characters)" ], [ "is reserved" ], [] ])
puts "multiple constants passed"
"##;

#[test]
fn constants_written_together_from_calls_run_as_ruby_runs_them() {
    let run = emit_and_run::real_blog()
        .write("app/models/ruler.rb", RULER)
        .write("app/models/palette.rb", PALETTE)
        .edit("app/models/article.rb", "class Article < ApplicationRecord\n", MODEL)
        .write("app/controllers/hours_controller.rb", CONTROLLER)
        .write("app/helpers/palette_helper.rb", HELPER)
        .run_ruby(ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("multiple constants passed"), "{}", run.stdout);
}

/// Each of these sees `A` undefined in Ruby, and would see it written if
/// the pairs were emitted one by one.
#[test]
fn a_constant_written_together_with_one_that_looks_at_it_stays_an_error() {
    for body in [
        "  def self.pick = peek\n  def self.peek = const_defined?(:A, false)\n  A, B = 1, pick\n",
        "  def self.pick = defined?(A) ? 1 : 2\n  A, B = 1, pick\n",
        "  A, B = 1, self.constants.size\n",
        "  A, B = 1, inherited_pick\n",
        "  base = [1, 2]\n  A, B = base.shift, base.shift\n",
        "  read = -> { defined?(A) ? 1 : 2 }\n  A, B = 0, read.call\n",
        "  first, last = %w[a z]\n  A, B = \"#{first}!\", \"#{last}!\"\n",
        "  if ENV[\"WIDE\"]\n    low = 5\n  else\n    low = 3\n  end\n  A, B = [1].map { |n| n + low }, 9\n",
        "  def self.known = defined?(A) ? 1 : 2\n  A, B = 1, Probe.known\n",
        "  class << self\n    def known = defined?(A) ? 1 : 2\n  end\n  A, B = 1, Probe.known\n",
        "  module_function\n\n  def known = defined?(A) ? 1 : 2\n  A, B = 1, Probe.known\n",
        "  def self.format(n) = \"#{n} at #{A}\"\n  A, B = 1, format(2)\n",
    ] {
        let (_tree, errors) = emit_and_run::real_blog()
            .write("app/models/probe.rb", &format!("module Probe\n{body}  def self.both = [A, B]\nend\n"))
            .emit(BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("Probe::A") || e.contains("Probe::B")), "{body}: {errors:#?}");
    }
}

/// What an element reaches is a superclass's method, or an instance's, or
/// a class or lambda of the body's own: any of them may read the constant
/// that stands above this one in Ruby, while none is written here.
#[test]
fn a_constant_written_together_with_one_that_reads_the_one_above_it_stays_an_error() {
    const SHEET: &str = r##"class Sheet
  A = 10

  def self.weight = self::A * 3
  def self.format(number) = number * self::A

  def weight = self.class::A * 3
end
"##;
    for body in [
        "  A, B = 5, Probe.weight\n",
        "  A, B = 5, Probe.format(2)\n",
        "  A, B = 5, format(2)\n",
        "  A, B = 5, [self].sum(&:weight)\n",
        "  A, B = 5, [Probe].sum(&:weight)\n",
        "  def self.pick\n    sheet = self\n    sheet.weight\n  end\n  A, B = 5, pick\n",
        "  A, B = 5, new.weight\n",
        "  A, B = 5, [Probe.new].sum(&:weight)\n",
        "  def kind = A * 3\n  A, B = 5, [new].map { |sheet| sheet.kind }\n",
        "  ONE = new\n  A, B = 5, ONE.weight\n",
        "  ONE = new\n  A, B = 5, [ONE].sum(&:weight)\n",
        "  TRIPLE = ->(n) { n * A }\n  A, B = 5, TRIPLE.call(3)\n",
        "  class Scale\n    def read = A * 3\n  end\n  A, B = 5, Scale.new.read\n",
    ] {
        let (_tree, errors) = emit_and_run::real_blog()
            .write("app/models/sheet.rb", SHEET)
            .write("app/models/probe.rb", &format!("class Probe < Sheet\n{body}  def self.both = [A, B]\nend\n"))
            .emit(BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("Probe::A") || e.contains("Probe::B")), "{body}: {errors:#?}");
    }
}

/// fugit's `Duration`: the values read a local of the body, and `entries` is `to_a`.
#[test]
fn a_multiple_constant_write_reads_the_bodys_locals() {
    emit_and_run::real_blog()
        .write(
            "app/models/span.rb",
            "class Span\n  KEYS = { day: { i: true }, month: { x: 1 } }.freeze\n  kes = KEYS.entries\n  fixed = kes.size\n  INFLA,\n  NON_INFLA =\n    kes.select { |_, v| v[:i] }.freeze,\n    kes.select { |_, v| ! v[:i] }.freeze\n  COUNT, LABEL = 1, fixed.to_s\nend\n",
        )
        .run_ruby(
            "got = [Span::INFLA, Span::NON_INFLA, Span::COUNT, Span::LABEL, [3, 1].entries]\n\
             raise got.inspect unless got == [[[:day, { i: true }]], [[:month, { x: 1 }]], 1, \"2\", [3, 1]]\nputs \"span constants passed\"\n",
        )
        .assert_passes();
}
