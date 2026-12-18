//! The app and script shared by `has_many_create_hash_var.rs` (Ruby) and
//! `has_many_create_hash_var_spinel.rs` (Spinel): a has_many's `create!`,
//! `create` and `build` given the attributes as a value, not a keyword
//! literal (#2685). Rails merges the owner's key over that value. The
//! lowering rewrote only no argument, a keyword literal or
//! `x.merge(k: v)`; any other argument left the call on the reader's
//! Array (`undefined method 'create!' for an instance of Array`). A
//! caller's `<belongs_to>: other` must not win over the owner's key, and
//! an argument that reassigns the owner must not move the record.

use super::emit_and_run;

const METHODS: &str = "  has_many :comments, dependent: :destroy\n  has_many :notes, class_name: \"Comment\", foreign_key: :article_id\n\n  def add_comment(attrs)\n    comments.create!(attrs)\n  end\n\n  def try_comment(attrs)\n    comments.create(attrs)\n  end\n\n  def build_comment(attrs)\n    comments.build(attrs)\n  end\n\n  def add_comments(list)\n    list.each { |attrs| comments.create!(attrs) }\n  end\n\n  def add_merged(attrs, extra)\n    comments.create!(attrs.merge(extra))\n  end\n\n  def add_note(attrs)\n    notes.create!(attrs)\n  end\n\n  def add_bound(commenter)\n    attrs = { commenter: commenter, body: \"6\" }\n    comments.create!(attrs)\n  end\n\n  def add_each_it(list)\n    list.each { comments.create!(it) }\n  end\n\n  def add_moved(other)\n    @target = self\n    @target.comments.create!(moved_attrs(other))\n  end\n\n  def moved_attrs(other)\n    @target = other\n    { commenter: \"mo\", body: \"5\" }\n  end\n";

pub const SCRIPT: &str = r##"
def check(label, got, want)
  raise "#{label}: #{got.inspect} (want #{want.inspect})" unless got == want
end
body = "A body long enough to validate."
a = Article.create!(title: "t", body: body)
other = Article.create!(title: "o", body: body)
attrs = { commenter: "ann", body: "hi" }
c = a.add_comment(attrs)
check("create! with a Hash local", [c.persisted?, c.article_id == a.id, c.commenter], [true, true, "ann"])
check("the caller's Hash is left as it was", attrs, { commenter: "ann", body: "hi" })
d = a.add_comment({ commenter: "bo", body: "yo", article_id: other.id })
check("the owner's key wins over the caller's", d.article_id == a.id, true)
e = a.try_comment({ commenter: "cy", body: "hey" })
check("create with a Hash", [e.persisted?, e.article_id == a.id], [true, true])
bad = a.try_comment({ commenter: "", body: "x" })
check("create with an invalid Hash", bad.persisted?, false)
f = a.build_comment({ commenter: "di", body: "ok" })
check("build with a Hash", [f.persisted?, f.article_id == a.id], [false, true])
a.add_comments([{ commenter: "ed", body: "1" }, { commenter: "fi", body: "2" }])
a.add_merged({ commenter: "gu" }, { body: "3" })
check("each element, and a merge of two values", Comment.where(article_id: a.id).order(:id).pluck(:commenter), ["ann", "bo", "cy", "ed", "fi", "gu"])
# `notes` declares its key, so it has no automatic inverse and presets
# `article_id`. A caller's `article:` names the belongs_to over that key;
# Rails sets the owner's key after the caller's attributes, so it loses.
n = a.add_note({ commenter: "hu", body: "4", article: other })
check("the owner's key wins over a caller's belongs_to object", n.article_id == a.id, true)
a.add_bound("ik")
a.add_each_it([{ commenter: "jo", body: "7" }])
check("a local bound earlier, and `it` in a block", Comment.where(article_id: a.id).order(:id).pluck(:commenter).last(2), ["ik", "jo"])
# Ruby reads the owner (`@target`, still `a`) before the argument, whose
# method moves `@target` to `other`. A rewrite that reads the owner after
# the argument would save under `other`; an argument that runs code keeps
# the call as written instead (which raises here, as on main).
begin
  a.add_moved(other)
rescue StandardError
end
check("nothing under the other article", Comment.where(article_id: other.id).count, 0)
puts "has_many create hash var passed"
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().edit("app/models/article.rb", "  has_many :comments, dependent: :destroy\n", METHODS)
}
