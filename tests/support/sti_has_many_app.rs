//! An STI subclass reads its parent's has_many as the parent does: `<<` on a new record holds the child, the reads
//! see it, and the save writes it. The subclass is a library class here, so the association registry did not know
//! it, and its `comments << c` went to the reader's Array and was lost. A subclass that defines `comments` itself, or
//! includes a module that does, keeps that reader. The expected values are ActiveRecord
//! 8.1.4.1's. Shared by `emit_and_run::sti_has_many` (ruby) and the Spinel lane.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("db/schema.rb", "    t.string \"title\"\n    t.text \"body\"\n", "    t.string \"title\"\n    t.text \"body\"\n    t.string \"type\"\n")
        .write(
            "app/models/featured_article.rb",
            "class FeaturedArticle < Article\n  def self.sti_probe\n    f = FeaturedArticle.new(title: \"Featured\", body: \"Body long enough for validation.\")\n    f.comments << Comment.new(commenter: \"a\", body: \"one\")\n    before = [f.comments.size, f.comments.map(&:commenter)]\n    f.save!\n    saved = FeaturedArticle.find(f.id)\n    before + [saved.comments.count, saved.comments.first.commenter]\n  end\nend\n",
        )
        .write(
            "app/models/pinned_article.rb",
            "class PinnedArticle < Article\n  def comments\n    @mine ||= []\n  end\n\n  def self.override_probe\n    p = PinnedArticle.new(title: \"Pinned\", body: \"Body long enough for validation.\")\n    p.comments << Comment.new(commenter: \"b\", body: \"two\")\n    before = p.comments.map(&:commenter)\n    p.save!\n    before + [Comment.count]\n  end\nend\n",
        )
        .write("app/models/kept_comments.rb", "module KeptComments\n  def comments\n    @kept ||= []\n  end\nend\n")
        .write(
            "app/models/kept_article.rb",
            "class KeptArticle < Article\n  include KeptComments\n\n  def self.module_probe\n    k = KeptArticle.new(title: \"Kept\", body: \"Body long enough for validation.\")\n    k.comments << Comment.new(commenter: \"c\", body: \"three\")\n    before = k.comments.map(&:commenter)\n    k.save!\n    before + [Comment.count]\n  end\nend\n",
        )
}

pub const SCRIPT: &str = r#"got = FeaturedArticle.sti_probe
raise "got #{got.inspect}" unless got == [1, ["a"], 1, "a"]
own = PinnedArticle.override_probe
raise "override got #{own.inspect}" unless own == ["b", 1]
kept = KeptArticle.module_probe
raise "module got #{kept.inspect}" unless kept == ["c", 1]
puts "sti has_many passed"
"#;
