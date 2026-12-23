use super::emit_and_run;
use roundhouse::project::BuildTarget;

/// A hall keyed by its number, hidden by its default scope when closed, whose counter column is a SQL keyword, and a
/// shelf whose plain counter is one too.
fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"comments\"",
            "  create_table \"halls\", force: :cascade do |t|\n    t.integer \"number\", null: false\n    t.boolean \"open\", default: true, null: false\n    t.integer \"order\", default: 0\n  end\n\n  create_table \"seats\", force: :cascade do |t|\n    t.integer \"hall_number\"\n  end\n\n  create_table \"shelves\", force: :cascade do |t|\n    t.integer \"group\"\n  end\n\n  create_table \"books\", force: :cascade do |t|\n    t.integer \"shelf_id\"\n  end\n\n  create_table \"comments\"",
        )
        .write("app/models/hall.rb", "class Hall < ApplicationRecord\n  default_scope { where(open: true) }\nend\n")
        .write(
            "app/models/seat.rb",
            "class Seat < ApplicationRecord\n  belongs_to :hall, foreign_key: :hall_number, primary_key: :number, counter_cache: :order, optional: true\nend\n",
        )
        .write("app/models/shelf.rb", "class Shelf < ApplicationRecord\nend\n")
        .write("app/models/book.rb", "class Book < ApplicationRecord\n  belongs_to :shelf, counter_cache: :group\nend\n")
}

const ASSERTIONS: &str = r##"def counts = ActiveRecord.adapter.select_rows("SELECT \"order\" AS n FROM halls ORDER BY number").map { |r| r["n"].to_i }
Hall.create!(number: 98, open: true)
Hall.create!(number: 99, open: false)
seat = Seat.create!(hall_number: 99)
raise "create: #{counts}" unless counts == [0, 1]
seat.update!(hall_number: 98)
raise "move: #{counts}" unless counts == [1, 0]
seat.destroy!
raise "destroy: #{counts}" unless counts == [0, 0]
shelf = Shelf.create!
book = Book.create!(shelf_id: shelf.id)
group = Shelf.find(shelf.id).group
raise "keyword column: #{group.inspect}" unless group == 1
book.destroy!
raise "keyword column after destroy" unless Shelf.find(shelf.id).group == 0
puts "counter cache passed"
"##;

#[test]
fn a_counter_is_updated_through_the_association_key_past_the_default_scope() {
    app().run_ruby(ASSERTIONS).assert_passes();
}

#[test]
fn a_target_without_the_update_says_so() {
    use roundhouse::lower::counter_cache_target::counter_cache_target_warnings;
    let (_emitted, app, _errors) = app().emit_with_app(BuildTarget::Ruby);
    for target in [BuildTarget::Ruby, BuildTarget::Jruby, BuildTarget::Spinel] {
        assert!(counter_cache_target_warnings(&app, target).is_empty(), "{}", target.as_str());
    }
    let warnings = counter_cache_target_warnings(&app, BuildTarget::Rust);
    let texts: Vec<&str> = warnings.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(texts.len(), 2, "{texts:#?}");
    assert!(texts.iter().any(|t| t.contains("Seat") && t.contains(":hall") && t.contains("rust")), "{texts:#?}");
}
