//! The Ruby half of `support/date_ago_app.rs`.

use super::date_ago_app::{app, script};

#[test]
fn ago_and_since_answer_as_rails() {
    let run = app().run_ruby(&script());
    run.assert_passes();
    assert!(run.stdout.contains("ago and since passed"), "{}", run.stdout);
}

/// Ruby raises for a Range between the two that is no condition's value.
#[test]
fn a_range_from_a_time_to_a_date_elsewhere_is_reported() {
    for body in ["(day.ago(1.month)..day).cover?(time)", "where.not(at: day.ago(1.month)..day).count"] {
        let (_tree, errors) = app()
            .edit("app/models/item.rb", "  def self.day = Date.new(2025, 3, 31)\n", &format!("  def self.day = Date.new(2025, 3, 31)\n  def self.asked = {body}\n"))
            .emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("a Range between a Time and a Date")), "{body}: {errors:#?}");
    }
}

/// A relation of no known class, asked for a column some model has as a date: Rails would cast the Time.
#[test]
fn a_range_on_what_may_be_a_date_column_is_reported() {
    let (_tree, errors) = app()
        .edit("app/models/item.rb", "  def self.through(rows)", "  def self.never_called(rows) = rows.where(day: day.ago(1.month)..day)\n  def self.through(rows)")
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("a Range between a Time and a Date")), "{errors:#?}");
}

/// A signature's `Time` is a class to the typer, not its own type of one.
#[test]
fn a_declared_time_and_date_answer_alike() {
    let run = app()
        .write(
            "app/models/due.rb",
            "class Due\n  def self.same?(time, date) = time == date\n  def self.before?(time, date) = time < date\n  def self.back(time, date) = [time.ago(1.month).day, date.ago(1.month).day]\nend\n",
        )
        .write("sig/due.rbs", "class Due\n  def self.same?: (Time time, Date date) -> bool\n  def self.before?: (Time time, Date date) -> bool\n  def self.back: (Time time, Date date) -> Array[Integer]\nend\n")
        .run_ruby(
            "time = Time.utc(2025, 3, 31)\ndate = Date.new(2025, 3, 31)\ngot = [Due.same?(time, date), Due.before?(time - 1, date), Due.before?(time, date), Due.back(time, date)]\nraise got.inspect unless got == [true, true, false, [28, 28]]\n",
        );
    run.assert_passes();
}
