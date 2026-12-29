//! `Model.build` and `record.becomes(OtherModel)`. Each expected value is ActiveRecord 8.1.4.1's.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/models/note.rb",
            r#"class Note < ApplicationRecord
  self.table_name = "articles"
  validates :title, presence: true

  def self.blank
    build(title: "blank")
  end
end
"#,
        )
        .write("app/models/memo.rb", "class Memo < Note\n  def self.fresh = build(title: \"fresh\")\n  def plain = becomes(Note)\nend\n")
        .write(
            "app/models/desk.rb",
            r##"class Desk
  def self.becomes(klass)
    klass.name
  end

  def self.its_own
    [becomes(Note), Desk.becomes(Note)]
  end

  def self.built
    [Note.build(title: "a").title, Note.build { |n| n.title = "b" }.title, Note.blank.title, Memo.build(title: "m").class.name, Memo.fresh.title]
  end

  def self.became
    memo = Memo.create!(title: "m", body: "A long enough body")
    note = memo.becomes(Note)
    "#{note.class.name} #{note.title} #{note.id == memo.id} #{note.persisted?} #{note.changed?} #{memo.plain.class.name}"
  end

  def self.saved
    memo = Memo.create!(title: "m", body: "A long enough body")
    note = memo.becomes(Note)
    note.title = "saved"
    note.save!
    "#{Note.find(memo.id).title} #{Note.where(id: memo.id).count}"
  end

  def self.refused
    memo = Memo.new
    memo.valid?
    note = memo.becomes(Note)
    "#{note.errors.full_messages.join} #{note.persisted?}"
  end
end
"##,
        )
}

const SCRIPT: &str = r##"
def check(name, got, want)
  raise "#{name}: #{got.inspect}, Rails #{want.inspect}" unless got == want
end

check "built", Desk.built, ["a", "b", "blank", "Memo", "fresh"]
check "its own", Desk.its_own, ["Note", "Note"]
check "became", Desk.became, "Note m true true false Note"
check "saved", Desk.saved, "saved 1"
check "refused", Desk.refused, "Title can't be blank false"
puts "record class calls passed"
"##;

#[test]
fn build_and_becomes_answer_a_record_of_the_named_class() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("record class calls passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn build_and_becomes_answer_a_record_of_the_named_class_natively() {
    let database = "Db.configure(\":memory:\")\nSchema.statements.each { |sql| Db.exec(sql) }\nActiveRecord.adapter = SqliteAdapter\n";
    let run = app().run_spinel(&format!("{database}{SCRIPT}"));
    run.assert_passes();
    assert!(run.stdout.contains("record class calls passed"), "{}", run.stdout);
}
