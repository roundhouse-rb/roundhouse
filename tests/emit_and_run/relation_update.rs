use super::relation_update_app::{SCRIPT, app};

#[test]
fn update_on_a_relation_updates_each_row() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("relation update passed"), "{}", run.stdout);
}

/// Where the rows' own update would not be what runs, or a key would be left out.
#[test]
fn an_update_the_rows_would_not_run_stays_reported() {
    let own = "class Loan < ApplicationRecord\n  def update(attributes) = super(title: \"own\")\nend\n";
    let plain = "class Loan < ApplicationRecord\nend\n";
    for (loan, call) in [(own, "update(title: \"x\")"), (plain, "update(\"title\" => \"x\")"), (plain, "update(1, title: \"x\")")] {
        let (_emitted, errors) = app()
            .write("app/models/loan.rb", loan)
            .write("app/models/desk.rb", &format!("class Desk\n  def run = Loan.where(year: 1).{call}\nend\n"))
            .emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("update on a relation not supported")), "{call}: {errors:?}");
    }
}
