//! `db/seeds.rb` defining its own helpers at the top of the script, as
//! Rails apps do (`def auction(seller, title, …)`, then `auction(alice,
//! …)`): each is a private method on `main` in Rails, and a `Seeds`
//! module function beside `Seeds.run` in the emitted app
//! (`ingest::seed_helpers`).

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/user.rb", "class User < ApplicationRecord\n  has_many :items\nend\n")
        .write("app/models/item.rb", "class Item < ApplicationRecord\n  belongs_to :user\nend\n")
        .write(
            "db/seeds.rb",
            r#"return if User.exists?

alice = User.create!(name: "Alice")
bob = User.create!(name: "Bob")

def item(user, title, price = 1, **options)
  Item.create!(user:, title:, price:, **options)
end

def items(user, *pairs)
  pairs.each { |title, price| item(user, title, price).persisted? || raise("seed item rejected") }
end

item(alice, "Lamp", note: "brass")
items bob, [ "Bike", 150 ], [ "Atlas", 50 ]
puts "Seeded #{Item.count} items."
"#,
        )
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema.define do\n  create_table \"users\", force: :cascade do |t|\n    t.string \"name\"\n  end\n  create_table \"items\", force: :cascade do |t|\n    t.integer \"user_id\"\n    t.string \"title\"\n    t.integer \"price\"\n    t.string \"note\"\n  end\nend\n",
        )
}

const SEEDED: &str = r#"require File.expand_path("db/seeds", Dir.pwd)
Seeds.run
lamp = Item.find_by(title: "Lamp")
raise "lamp" unless lamp && lamp.price == 1 && lamp.note == "brass" && lamp.user.name == "Alice"
raise "bob's items" unless Item.where(user_id: User.find_by(name: "Bob").id).order(:id).pluck(:title, :price) == [["Bike", 150], ["Atlas", 50]]
# Run again: the guard returns before the helpers are called.
Seeds.run
raise "guarded" unless Item.count == 3
puts "seed helpers ran"
"#;

#[test]
fn seeds_helpers_defined_at_the_top_of_the_script_run() {
    let run = app().run_ruby(SEEDED);
    run.assert_passes();
    assert!(run.stdout.contains("Seeded 3 items."), "{}", run.stdout);
    assert!(run.stdout.contains("seed helpers ran"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn seeds_helpers_defined_at_the_top_of_the_script_run_on_spinel() {
    let run = app().run_spinel_with_db(SEEDED);
    run.assert_passes();
    assert!(run.stdout.contains("seed helpers ran"), "{}", run.stdout);
}

/// A `def` inside a block defines its method only when the block runs:
/// it is not lifted, and stays the nested-def refusal.
#[test]
fn a_def_inside_a_seeds_block_is_still_refused() {
    let (_, errors) = app()
        .write("db/seeds.rb", "[1].each do |n|\n  def helper\n    1\n  end\nend\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("nested def not supported")), "{errors:?}");
}

/// Off the ruby family the helpers are refused, naming the target:
/// TypeScript's `db/seeds.ts` shadows the helpers' `Seeds` class, and the
/// SQL seed interpreter the compiled targets use declines a call of one.
#[test]
fn seed_helpers_are_refused_off_the_ruby_family() {
    use roundhouse::project::BuildTarget;
    let plain = || app().write(
        "db/seeds.rb",
        "alice = User.create!(name: \"Alice\")\n\ndef item(user, title)\n  Item.create!(user_id: user.id, title: title)\nend\n\nitem(alice, \"Lamp\")\n",
    );
    for target in [BuildTarget::Typescript, BuildTarget::Crystal, BuildTarget::Go, BuildTarget::Rust] {
        let (_, errors) = plain().emit(target);
        assert!(errors.iter().any(|e| e.contains("seed helper not supported")), "{target:?}: {errors:?}");
    }
}
