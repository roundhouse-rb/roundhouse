//! `first`, `take` and `first!` on a loaded relation answer its own first record, as ActiveRecord 8.1.4's
//! `find_nth_with_limit` does, so an edit made to the loaded record is what they answer and the relation stays loaded;
//! an unloaded relation's `first` still reads the database in its order. The expected values are Rails' own.
//!
//! Shared by `emit_and_run` (ruby) and `loaded_first_spinel` (the Spinel lane).

use super::emit_and_run;

pub const SCRIPT: &str = r#"[5, 1, 9].each { |s| Story.create!(score: s) }
got = []
rel = Story.order(score: :desc)
rel.load
rel.to_a.first.score = 99
got << rel.first.score
got << rel.to_a.first.score
got << rel.take.score
got << rel.first!.score
plain = Story.where("score > 1")
plain.load
plain.to_a[0].score = 7
got << plain.first.score
got << Story.where("score > 1").first.id
got << Story.order(score: :desc).first.id
raise "got: #{got.inspect}" unless got.inspect == "[99, 99, 99, 99, 7, 1, 3]"
puts "loaded first passed"
"#;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"stories\", force: :cascade do |t|\n    t.integer \"score\"\n  end\nend\n")
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/story.rb", "class Story < ApplicationRecord\nend\n")
}
