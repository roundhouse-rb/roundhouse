//! `Entry.group(:kind).sum(:amount)` is a Hash to the analyzer as it is to the emitted Ruby, with the values Rails
//! 8.1.4 answers, and a grouped calculation the runtime does not answer as Rails does is an error.

use super::emit_and_run;

fn app(tally: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"comments\"",
            "  create_table \"entries\", force: :cascade do |t|\n    t.string \"kind\"\n    t.string \"region\"\n    t.integer \"amount\"\n    t.float \"score\"\n    t.integer \"status\"\n  end\n\n  create_table \"comments\"",
        )
        .write("app/models/entry.rb", "class Entry < ApplicationRecord\n  enum :status, { open: 0, shut: 1 }\nend\n")
        .write("app/models/tally.rb", &format!("class Tally\n  def self.of\n    {tally}\n  end\nend\n"))
}

#[test]
fn a_grouped_calculation_answers_the_hash_rails_does() {
    let probes = [
        ("Entry.group(:kind).sum(:amount).to_a", r#"[[nil, 0], ["credit", 101], ["debit", 7]]"#),
        ("Entry.group(:kind).sum(:amount).keys", r#"[nil, "credit", "debit"]"#),
        ("Entry.group(:kind).sum(:score).to_a", r#"[[nil, 0.0], ["credit", 3.5], ["debit", 0.0]]"#),
        ("Entry.group(:kind).minimum(:amount).to_a", r#"[[nil, nil], ["credit", 41], ["debit", 7]]"#),
        ("Entry.group(:kind).maximum(:score).to_a", r#"[[nil, nil], ["credit", 2.0], ["debit", nil]]"#),
        ("Entry.group(:kind, :region).sum(:amount).to_a", r#"[[[nil, "w"], 0], [["credit", "e"], 60], [["credit", "w"], 41], [["debit", "e"], 7]]"#),
        ("Entry.where(id: 0).group(:kind).sum(:amount).to_a", "[]"),
        ("Entry.group(:kind).minimum(\"entries.amount\").to_a", r#"[[nil, nil], ["credit", 41], ["debit", 7]]"#),
    ];
    let source = probes.iter().map(|(call, _)| *call).collect::<Vec<_>>().join(",\n     ");
    let expected = probes.iter().map(|(_, value)| *value).collect::<Vec<_>>().join(", ");
    let run = app(&format!("[{source}]")).run_ruby(&format!(
        r##"Entry.create!(kind: "credit", region: "e", amount: 60, score: 1.5)
Entry.create!(kind: "credit", region: "w", amount: 41, score: 2.0)
Entry.create!(kind: "debit", region: "e", amount: 7)
Entry.create!(region: "w")
got = Tally.of.inspect
raise got unless got == [{expected}].inspect
"##
    ));
    run.assert_passes();
}

#[test]
fn a_grouped_calculation_the_runtime_does_not_answer_stays_an_error() {
    for (call, construct, reason) in [
        ("Entry.group(:kind).average(:amount)", "grouped average", "no runtime computes"),
        ("Entry.group(:kind).where(region: \"e\").average(:amount).keys", "grouped average", "no runtime computes"),
        ("Entry.group(:kind).minimum(\"amount * 2\")", "grouped minimum", "not a column"),
        ("Entry.group(:kind).sum", "grouped sum", "names no column"),
        ("Entry.group(:kind).minimum(\"entries.amount * 2\")", "grouped minimum", "not a column"),
    ] {
        let errors = app(call).check_errors();
        assert!(errors.iter().any(|e| e.contains(construct) && e.contains(reason)), "{call}: {errors:#?}");
    }
}

#[test]
fn an_app_class_with_its_own_group_is_left_alone() {
    let errors = app("Buckets.new.group(:status).average(:amount)")
        .write("app/models/buckets.rb", "class Buckets\n  def group(name)\n    @name = name\n    self\n  end\n\n  def average(name)\n    \"#{@name}/#{name}\"\n  end\nend\n")
        .check_errors();
    assert!(errors.is_empty(), "{errors:#?}");
}
