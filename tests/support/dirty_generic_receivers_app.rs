//! ActiveModel::Dirty's public generic forms called on a record (`a.attribute_was("title")`, `a.changes_applied`, …)
//! answer as Rails does. They resolved on a self call through `Base`, and on a record were "no known method". The
//! private ones (`attribute_will_change!`, `clear_attribute_change`, `restore_attribute!`) stay refused on a record,
//! as Rails raises there. The expected values are ActiveRecord 8.1.4.1's. Shared by
//! `emit_and_run::dirty_generic_receivers` (ruby) and the Spinel lane.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().edit(
        "app/models/article.rb",
        "  validates :title, presence: true\n",
        "  validates :title, presence: true\n\n  def self.dirty_probe\n    a = Article.create!(title: \"old\", body: \"Body long enough for validation.\")\n    fresh = [a.previously_new_record?]\n    a.update!(title: \"new\")\n    a.title = \"newer\"\n    out = [a.attribute_changed?(\"title\"), a.attribute_was(\"title\"), a.attribute_previously_was(\"title\"),\n           a.saved_change_to_attribute?(:title), a.saved_change_to_attribute(:title), a.will_save_change_to_attribute?(:title),\n           a.has_changes_to_save?, a.changes_to_save.keys, a.previously_new_record?]\n    a.title = \"x\"\n    out << a.restore_attributes << a.title\n    a.title = \"y\"\n    a.changes_applied\n    out << a.changed << a.title\n    fresh + out\n  end\n",
    )
}

pub const SCRIPT: &str = r#"got = Article.dirty_probe
want = [true, true, "new", "old", true, ["old", "new"], true, true, ["title"], false, ["title"], "new", [], "y"]
raise "got #{got.inspect}" unless got == want
puts "dirty passed"
"#;

/// A module the model includes that defines one of those names answers in Rails' ancestor order, ahead of the
/// framework's: its String, not the Dirty Bool.
pub fn override_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("app/models/pending_label.rb", "module PendingLabel\n  def has_changes_to_save?\n    \"pending\"\n  end\nend\n")
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            "  validates :title, presence: true\n  include PendingLabel\n\n  def self.override_probe\n    a = Article.new(title: \"t\")\n    a.has_changes_to_save?.length\n  end\n",
        )
}

pub const OVERRIDE_SCRIPT: &str = r#"got = Article.override_probe
raise "got #{got.inspect}" unless got == 7
puts "override passed"
"#;
