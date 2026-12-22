//! Core Array, Hash, Range and Date methods the runtimes of the Ruby family answer themselves: `transpose`,
//! `find_all`, `minmax_by`, a Date range's `map`, `Date#cweek`. Strict targets report the ones they lack.

use super::emit_and_run;

const REPORT: &str = r##"class Report
  def self.columns(rows)
    rows.transpose
  end

  def self.hours
    [[*("00".."02")], [*(0..2)]].transpose
  end

  def self.totals(quantities)
    total = [0, 0]
    quantities.each { |row| total = [total, row.map { |q| q * 2 }].transpose.map(&:sum) }
    total
  end

  def self.days(from, to)
    (from..to).map { |d| d.day }
  end

  def self.numbered(from, to)
    out = []
    (from..to).each_with_index { |year, at| out << "#{at}:#{year + 1}" }
    out
  end

  def self.zeros(from, to)
    (from..to).reduce(Hash.new(0)) { |seen, d| seen[d.day] = 0; seen }
  end

  def self.first_over(limit)
    (1..).find { |n| n * n > limit }
  end

  def self.second_day(from)
    days = (from..)
    days.find { |d| d.day == 2 }
  end

  def self.busiest(hours)
    hours.minmax_by { |pair| pair.fetch(1) }.map { |pair| pair ? pair[0] : "" }
  end

  def self.weekend(from, to)
    [(from..to).find_all { |d| d.on_weekend? }.length, (from..to).group_by { |d| d.month }.keys, (from..to).any? { |d| d.day == 1 }]
  end

  def self.week(date)
    [date.cweek, date.cwyear, date.cwday]
  end

  def self.real_date?(year, month, day)
    Date.valid_date?(year, month, day)
  end

  def self.extremes(hours)
    low, high = hours.minmax_by { |_name, hour| hour }
    [low, high]
  end

  def self.by_parity(counts)
    counts.group_by { |_name, count| count.odd? }
  end

  def self.odd_ones(numbers)
    numbers.find_all { |n| n.odd? }
  end

  def self.shuffled(numbers)
    numbers.shuffle.sort
  end

  def self.by_length(words)
    words.minmax { |a, b| a.length <=> b.length }
  end

  def self.longest_row(rows)
    rows.minmax { |a, b| a.length <=> b.length }
  end

  def self.over_one(counts)
    counts.find_all { |_name, count| count > 1 }.map { |pair| pair[0] }
  end

  def self.rate(total)
    total.nonzero? ? 10 / total : 0.0
  end

  def self.long_titles
    Article.all.find_all { |a| a.title.length > 3 }.map(&:title)
  end
end
"##;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("app/models/report.rb", REPORT)
}

const ASSERTIONS: &str = r##"from = Date.new(2026, 1, 30)
to = Date.new(2026, 2, 1)
got = [
  Report.columns([[1, 2], [3, 4]]), Report.hours, Report.totals([[1, 2], [3, 4]]),
  Report.days(from, to), Report.numbered(2024, 2025), Report.zeros(from, to), Report.first_over(20),
  Report.second_day(from).to_s, Report.busiest({ "a" => 3, "b" => 1 }), Report.weekend(from, to),
  Report.week(Date.new(2027, 1, 1)), Report.real_date?(2026, 2, 30), Report.real_date?(2026, 2, 28),
  Report.extremes({ "a" => 3, "b" => 1, "c" => 2 }), Report.by_parity({ "a" => 3, "b" => 2 }),
  Report.odd_ones([1, 2, 3]), Report.shuffled([3, 1, 2]), Report.by_length(["bbb", "a", "cc"]),
  Report.longest_row([[1, 2, 3], [4]]), Report.over_one({ "a" => 3, "b" => 1 }), Report.rate(4.0), Report.rate(0.0)
]
want = [
  [[1, 3], [2, 4]], [["00", 0], ["01", 1], ["02", 2]], [8, 12],
  [30, 31, 1], ["0:2025", "1:2026"], { 30 => 0, 31 => 0, 1 => 0 }, 5,
  "2026-02-02", ["b", "a"], [2, [1, 2], true],
  [53, 2026, 5], false, true,
  [["b", 1], ["a", 3]], { true => [["a", 3]], false => [["b", 2]] },
  [1, 3], [1, 2, 3], ["a", "bbb"],
  [[4], [1, 2, 3]], ["a"], 2.5, 0.0
]
raise got.inspect unless got == want
puts "core collections passed"
"##;

#[test]
fn core_collection_methods_run() {
    let run = app().run_ruby(ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("core collections passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn core_collection_methods_run_on_spinel() {
    let run = app().run_spinel(ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("core collections passed"), "{}", run.stdout);
}

#[test]
fn find_all_loads_a_relation() {
    app()
        .write(
            "test/models/report_test.rb",
            r##"require "test_helper"

class ReportTest < ActiveSupport::TestCase
  test "find_all filters the loaded records" do
    Article.create!(title: "abc", body: "long enough body")
    Article.create!(title: "abcdef", body: "long enough body")
    assert_includes Report.long_titles, "abcdef"
    assert_not_includes Report.long_titles, "abc"
  end
end
"##,
        )
        .run_test("test/models/report_test.rb")
        .assert_passes();
}

#[test]
fn a_strict_target_reports_the_methods_it_lacks() {
    let source = "class Report\n  def self.columns\n    [[1, 2], [3, 4]].transpose\n  end\n\n  def self.mixed\n    [3, 1].shuffle\n  end\n\n  \
        def self.parity\n    { \"a\" => 1 }.group_by { |_k, v| v.odd? }\n  end\n\n  def self.walk\n    (1..2).each_with_index { |n, at| n + at }\n  end\n\n  \
        def self.over\n    (1..).find { |n| n > 2 }\n  end\nend\n";
    let (_, errors) = emit_and_run::real_blog()
        .write("app/models/report.rb", source)
        .emit(roundhouse::project::BuildTarget::Rust);
    for construct in ["Array#transpose", "Array#shuffle", "Hash#group_by", "Range#each_with_index", "Range's Enumerable calls"] {
        assert!(errors.iter().any(|e| e.contains(construct)), "{construct}: {errors:#?}");
    }
}

/// Crystal's Array has `transpose` and `shuffle` of its own.
#[test]
fn crystal_keeps_its_own_transpose_and_shuffle() {
    let (_, errors) = emit_and_run::real_blog()
        .write("app/models/report.rb", "class Report\n  def self.columns\n    [[1, 2], [3, 4]].transpose\n  end\n\n  def self.mixed\n    [3, 1].shuffle\n  end\nend\n")
        .emit(roundhouse::project::BuildTarget::Crystal);
    assert!(errors.iter().all(|e| !e.contains("Array#")), "{errors:#?}");
}
