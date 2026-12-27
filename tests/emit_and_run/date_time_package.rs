//! `DateTime` on Spinel is its `date` package's (ruby/date), loaded when
//! the program names it. The tree used to carry a program-defined `Date`
//! with no `DateTime` (svg-graph's `TimeSeries`, behind lobsters'
//! `/stats`), which could not load beside the package either.

use super::emit_and_run;

const STAMP: &str = r##"class Stamp
  def self.at(text)
    DateTime.strptime(text, "%Y-%m-%d %H:%M")
  end

  def self.label(text)
    at(text).strftime("%b %d %H:%M")
  end
end
"##;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("app/models/stamp.rb", STAMP)
}

const ASSERTIONS: &str = r##"at = Stamp.at("2024-01-02 03:04")
got = [at.year, at.month, at.day, at.hour, at.minute, Stamp.label("2024-12-31 23:59"), (at + 1).day]
raise got.inspect unless got == [2024, 1, 2, 3, 4, "Dec 31 23:59", 3]
puts "date time package passed"
"##;

#[test]
fn date_time_package_runs() {
    let run = app().run_ruby(ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("date time package passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn date_time_package_runs_on_spinel() {
    let run = app().run_spinel(ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("date time package passed"), "{}", run.stdout);
}

const PLANNER: &str = r##"class Planner
  attr_reader :due

  def initialize(text)
    @due = Stamp.at(text)
  end

  def self.start(text)
    found = Stamp.at(text)
    found + 1
  end

  def self.day_of(moment)
    moment.day
  end

  def self.first_day(text)
    day_of(DateTime.strptime(text, "%Y-%m-%d %H:%M"))
  end

  def self.epoch
    Time.at(0).utc
  end
end
"##;

const PLANNER_ASSERTIONS: &str = r##"got = [Planner.new("2024-01-02 03:04").due.day, Planner.start("2024-01-31 03:04").day, Planner.first_day("2024-05-06 07:08"), Planner.epoch.year]
raise got.inspect unless got == [2, 1, 6, 1970]
puts "date time handed on"
"##;

#[test]
fn a_date_time_handed_on_runs() {
    let run = app().write("app/models/planner.rb", PLANNER).run_ruby(PLANNER_ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("date time handed on"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_date_time_handed_on_runs_on_spinel() {
    let run = app().write("app/models/planner.rb", PLANNER).run_spinel_slim(&["runtime/active_support_ext"], &format!("require \"date\"\n{PLANNER_ASSERTIONS}"));
    run.assert_passes();
    assert!(run.stdout.contains("date time handed on"), "{}", run.stdout);
}

#[test]
fn the_sidecar_does_not_call_a_date_time_a_time() {
    let (emitted, errors) = app().write("app/models/planner.rb", PLANNER).emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:?}");
    let sidecar = |name: &str| std::fs::read_to_string(emitted.join(format!("app/models/{name}.rbs"))).unwrap();
    let (stamp, planner) = (sidecar("stamp"), sidecar("planner"));
    assert!(stamp.contains("def self.at: (untyped text) -> untyped"), "{stamp}");
    for slot in ["attr_reader due: untyped", "def self.start: (untyped text) -> untyped", "def self.day_of: (untyped moment)", "def self.epoch: () -> Time"] {
        assert!(planner.contains(slot), "no `{slot}` in\n{planner}");
    }
}
