//! `find_each` / `find_in_batches` walk the rows in primary-key order whatever order the scope gave, `order:` turning
//! it round and a limit kept, and `find_in_batches` hands them on `batch_size` at a time, as ActiveRecord 8.1.4's
//! `batches.rb` does. The expected values are Rails' own.
//!
//! Shared by `emit_and_run` (ruby) and `batches_order_spinel` (the Spinel lane).

use super::emit_and_run;

pub const SCRIPT: &str = r#"[5, 1, 9].each { |s| Story.create!(score: s) }
got = []
a = []
Story.order("score desc").find_each { |s| a << s.id }
got << a
a = []
Story.order(:score).find_each(order: :desc) { |s| a << s.id }
got << a
a = []
Story.order("id desc").limit(2).find_each { |s| a << s.id }
got << a
a = []
Story.where("score > 1").find_in_batches(batch_size: 1) { |b| a << b.map(&:id) }
got << a
a = []
Story.order(score: :desc).find_in_batches(batch_size: 2) { |b| a << b.map(&:id) }
got << a
a = []
Story.all.find_in_batches(batch_size: 0) { |b| a << b.size }
got << a
rel = Story.order("id desc").limit(2)
rel.load
rel.to_a.first.score = 99
a = []
rel.find_each { |s| a << [s.id, s.score] }
got << a
a = []
Story.find_each(order: :desc) { |s| a << s.id }
got << a
a = []
Story.find_in_batches(batch_size: 2) { |b| a << b.map(&:id) }
got << a
begin
  Story.all.find_each(order: :descending) { |s| s }
  got << "no raise"
rescue ArgumentError => e
  got << e.message
end
raise "got: #{got.inspect}" unless got.inspect == "[[1, 2, 3], [3, 2, 1], [1, 2], [[1], [3]], [[1, 2], [3]], [], [[2, 1], [3, 99]], [3, 2, 1], [[1, 2], [3]], \":order must be :asc or :desc or an array consisting of :asc or :desc, got :descending\"]"
puts "batches passed"
"#;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"stories\", force: :cascade do |t|\n    t.integer \"score\"\n  end\nend\n")
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/story.rb", "class Story < ApplicationRecord\nend\n")
}
