//! `owner.items << record` answers the association, as Rails' `CollectionProxy#<<` does, on a new owner (the record is
//! held) and a persisted one (it is saved). lobsters' `/cabinet` reads `story.merged_stories << other` on a new Story;
//! a push declared to answer the record had Spinel unbox the association's Array as a Story. Shared by
//! `emit_and_run::has_many_push_answer` (ruby) and the Spinel lane.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().edit(
        "app/models/article.rb",
        "  validates :title, presence: true\n",
        "  validates :title, presence: true\n\n  def self.pushed_sizes\n    fresh = Article.new(title: \"Fresh\", body: \"Body long enough for validation.\")\n    fresh.comments << Comment.new(commenter: \"ann\", body: \"one\")\n    held = fresh.comments << Comment.new(commenter: \"ann\", body: \"one\")\n    saved = Article.create!(title: \"Saved\", body: \"Body long enough for validation.\")\n    stored = saved.comments << Comment.new(commenter: \"bea\", body: \"two\")\n    [held.size, held.first.commenter, stored.size, stored.first.commenter]\n  end\n",
    )
}

pub const SCRIPT: &str = r#"got = Article.pushed_sizes
raise "got #{got.inspect}" unless got == [2, "ann", 1, "bea"]
puts "push answer passed"
"#;
