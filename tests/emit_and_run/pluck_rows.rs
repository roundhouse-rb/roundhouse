use super::pluck_rows_app::{SCRIPT, app};

#[test]
fn pluck_reads_rows_held_in_memory() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("pluck rows passed"), "{}", run.stdout);
}

/// Rails reads `record[:name]`, so a method of the name is not what answers: these stay reported.
#[test]
fn a_pluck_of_what_is_no_plain_column_stays_reported() {
    for (reader, code) in [
        ("  def shout = \"x\"\n", "Loan.all.map(&:reader).pluck(:shout)"),
        ("  def email = super.upcase\n", "Loan.all.map(&:reader).pluck(:email)"),
        ("  attr_accessor :nick\n", "Loan.all.map(&:reader).pluck(:nick)"),
        ("  include Loud\n", "Loan.all.map(&:reader).pluck(:email)"),
        ("", "[\"ab\"].map { |text| text }.pluck(:length)"),
    ] {
        let (_emitted, errors) = app()
            .write("app/models/concerns/loud.rb", "module Loud\n  def email = \"loud\"\nend\n")
            .write("app/models/reader.rb", &format!("class Reader < ApplicationRecord\n{reader}end\n"))
            .write("app/models/other.rb", &format!("class Other\n  def self.run = {code}\nend\n"))
            .emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("pluck")), "{reader}{code}: {errors:?}");
    }
}
