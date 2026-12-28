use super::select_alias_forms_app::{SCRIPT, app};

#[test]
fn a_select_s_aliases_are_read_from_a_list_and_through_an_association() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("select alias forms passed"), "{}", run.stdout);
}

/// A method of another class by the association's name, or the model's own `select`, names no alias.
#[test]
fn a_select_that_is_no_projection_of_the_association_adds_no_reader() {
    for (file, body, code, taken) in [
        ("app/models/shelf.rb", "class Shelf\nend\n", "Library.first!.loans.select(\"1 AS score\")", true),
        ("app/models/shelf.rb", "class Shelf\n  def self.loans = Note.all\nend\n", "Shelf.loans.select(\"1 AS score\")", false),
        ("app/models/shelf.rb", "class Shelf\n  def loans = Note.all\nend\n", "Shelf.new.loans.select(\"1 AS score\")", false),
        ("app/models/loan.rb", "class Loan < ApplicationRecord\n  def self.select(items) = items\n  def self.own = select([\"1 AS score\"])\nend\n", "Loan.own", false),
        ("app/models/loan.rb", "class Loan < ApplicationRecord\n  def self.select(items) = items\nend\n", "Loan.all.select(\"1 AS score\")", true),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\n  def self.select(items) = items\nend\n", "Loan.select([\"1 AS score\"])", false),
    ] {
        let (_emitted, errors) = app()
            .write("app/models/desk.rb", "class Desk\nend\n")
            .write("app/models/library.rb", "class Library < ApplicationRecord\n  has_many :loans\nend\n")
            .write("app/models/loan.rb", "class Loan < ApplicationRecord\nend\n")
            .write(file, body)
            .write("app/models/asks.rb", &format!("class Asks\n  def self.run = {code}\nend\n"))
            .emit(roundhouse::project::BuildTarget::Typescript);
        // Each alias a model takes is reported by a target that can't read it.
        assert_eq!(errors.iter().any(|e| e.contains("select alias `score`")), taken, "{code}: {errors:?}");
    }
}
