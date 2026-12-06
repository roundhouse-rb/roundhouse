//! A PostgreSQL array column on the ruby family (#1272). Rails reads it as
//! an `Array` of the column's type. Measured on activerecord 8.1.4 with
//! PostgreSQL:
//! - a nullable column with no default reads nil, new or loaded;
//! - `default: []` reads `[]` on a new record and after a load;
//! - an assigned `[1, 2]` reloads as `[1, 2]`;
//! - `attributes` and `[]` give the same Array;
//! - an in-place `labels << "z"` is saved by the next `save!`;
//! - `where(id: tag_ids)` is an IN list over the Array's elements;
//! - `pluck(:tag_ids)` gives each row's Array.
//!
//! The ruby and spinel targets store the column in SQLite as JSON text and
//! keep the decoded Array in the record, so each read is that Array.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

const COLUMNS: &str = "create_table \"articles\", force: :cascade do |t|\n    t.bigint \"tag_ids\", array: true\n    t.string \"labels\", array: true, default: [], null: false\n    t.string \"aliases\", array: true\n    t.bigint \"owner_ids\", array: true, null: false";

const MODEL_METHODS: &str = "class Article < ApplicationRecord\n  has_many :comments, dependent: :destroy\n\n  def first_label\n    labels.first\n  end\n\n  def tagged?(id)\n    tag_ids.present? && tag_ids.include?(id)\n  end\n\n  def peer_titles\n    Article.where(id: tag_ids).map(&:title).sort\n  end";

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("db/schema.rb", "create_table \"articles\", force: :cascade do |t|", COLUMNS)
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n  has_many :comments, dependent: :destroy",
            MODEL_METHODS,
        )
}

const TEST: &str = r#"require "test_helper"

class ArticleArrayColumnTest < ActiveSupport::TestCase
  test "a new record reads nil or its empty default" do
    article = Article.new
    assert_nil article.tag_ids
    assert_equal [], article.labels
    assert_nil article.first_label
    assert_nil article.aliases
  end

  test "an array round-trips and every read gives it" do
    article = Article.create!(title: "Arrays", body: "A body long enough to validate.", tag_ids: [1, 2], labels: ["x", "y"], aliases: ["a"], owner_ids: [7])
    found = Article.find(article.id)
    assert_equal [1, 2], found.tag_ids
    assert_equal ["x", "y"], found.labels
    assert_equal ["a"], found.aliases
    assert_equal [7], found.owner_ids
    assert_equal [1, 2], found[:tag_ids]
    assert_equal ["x", "y"], found.attributes["labels"]
    assert_equal "x", found.first_label
    assert found.tagged?(2)
    assert_not found.tagged?(3)
  end

  test "a where over the Array is an IN list, and pluck gives the Array" do
    one = Article.create!(title: "One", body: "A body long enough to validate.")
    two = Article.create!(title: "Two", body: "A body long enough to validate.")
    Article.create!(title: "Three", body: "A body long enough to validate.")
    tagged = Article.create!(title: "Tagged", body: "A body long enough to validate.", tag_ids: [one.id, two.id])
    assert_equal ["One", "Two"], Article.find(tagged.id).peer_titles
    assert_equal [[one.id, two.id]], Article.where(id: tagged.id).pluck(:tag_ids)
    assert_equal [[[one.id, two.id], []]], Article.where(id: tagged.id).pluck(:tag_ids, :labels)
  end

  test "an unset column loads as nil or its default" do
    article = Article.create!(title: "Bare", body: "A body long enough to validate.")
    found = Article.find(article.id)
    assert_nil found.tag_ids
    assert_equal [], found.labels
  end

  test "an update and an in-place append are saved" do
    article = Article.create!(title: "Grow", body: "A body long enough to validate.", labels: ["a"])
    article.update!(labels: ["c"])
    assert_equal ["c"], Article.find(article.id).labels
    found = Article.find(article.id)
    found.labels << "z"
    found.save!
    assert_equal ["c", "z"], Article.find(article.id).labels
  end
end
"#;

#[test]
fn an_array_column_round_trips_on_ruby() {
    app().write("test/models/article_array_column_test.rb", TEST).run_test("test/models/article_array_column_test.rb").assert_passes();
}

/// A model on its own table with an array column, under an abstract parent
/// whose name also names a table in the schema (so the parent gets the
/// table's synthesized methods, its Dirty baseline among them): the
/// subclass keeps the runtime's copy, so an in-place append still reads as
/// pending and is saved.
const ABSTRACT_PARENT_TABLES: &str = "create_table \"entries\", force: :cascade do |t|\n    t.string \"title\"\n  end\n\n  create_table \"features\", force: :cascade do |t|\n    t.string \"title\"\n    t.string \"labels\", array: true, default: [], null: false\n    t.datetime \"created_at\", null: false\n    t.datetime \"updated_at\", null: false\n  end\n\n  create_table \"articles\", force: :cascade do |t|";

const FEATURE_TEST: &str = r#"require "test_helper"

class FeatureArrayColumnTest < ActiveSupport::TestCase
  test "an in-place append on a subclass's own array column is saved" do
    feature = Feature.create!(title: "Grow", labels: ["a"])
    found = Feature.find(feature.id)
    found.labels << "z"
    assert_equal ["labels"], found.changes_to_save.keys
    found.save!
    assert_equal ["a", "z"], Feature.find(feature.id).labels
  end
end
"#;

/// A `serialize` column whose coder hands back the same Array for the same
/// text (a cache keyed by the serialized value): `attributes` reads the
/// column through `Coder.load`, so a baseline that is `attributes`' own Hash
/// holds the Array the record's reader holds too, and an append changes
/// both. Rails compares the stored text with the dump of the value and saves
/// the column; so must the emit. The cache is emptied before the read-back,
/// or it would answer the appended Array whatever the row holds.
const CACHING_CODER: &str = "class CachingList\n  CACHE = {}\n\n  def self.load(data)\n    return [] if data.nil?\n    CACHE[data] ||= data.split(\",\")\n  end\n\n  def self.dump(data)\n    Array(data).join(\",\")\n  end\nend\n";

const CODED_TEST: &str = r#"require "test_helper"

class ArticleCodedColumnTest < ActiveSupport::TestCase
  test "an in-place append on a coded column whose coder shares its Array is saved" do
    article = Article.create!(title: "Coded", body: "A body long enough to validate.", labels: ["a"])
    found = Article.find(article.id)
    found.labels << "z"
    assert_equal ["labels"], found.changes_to_save.keys
    found.save!
    CachingList::CACHE.clear
    assert_equal ["a", "z"], Article.find(article.id).labels
  end
end
"#;

#[test]
fn a_coded_column_whose_coder_shares_its_array_saves_an_append_on_ruby() {
    emit_and_run::real_blog()
        .edit("db/schema.rb", "create_table \"articles\", force: :cascade do |t|", "create_table \"articles\", force: :cascade do |t|\n    t.text \"labels\"")
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n  has_many :comments, dependent: :destroy",
            "class Article < ApplicationRecord\n  has_many :comments, dependent: :destroy\n  serialize :labels, coder: CachingList",
        )
        .write("app/models/caching_list.rb", CACHING_CODER)
        .write("test/models/article_coded_column_test.rb", CODED_TEST)
        .run_test("test/models/article_coded_column_test.rb")
        .assert_passes();
}

/// The same coder on a model below an abstract parent whose name is the
/// table's: the parent gets the table's synthesized methods, its Dirty
/// baseline among them, and the model on that table inherits it.
const SHARED_TABLE: &str = "create_table \"entries\", force: :cascade do |t|\n    t.string \"title\"\n    t.text \"labels\"\n    t.datetime \"created_at\", null: false\n    t.datetime \"updated_at\", null: false\n  end\n\n  create_table \"articles\", force: :cascade do |t|";

const CODED_BELOW_TEST: &str = r#"require "test_helper"

class FeatureCodedColumnTest < ActiveSupport::TestCase
  test "an in-place append on an inherited table's coded column is saved" do
    feature = Feature.create!(title: "Coded", labels: ["a"])
    found = Feature.find(feature.id)
    found.labels << "z"
    assert_equal ["labels"], found.changes_to_save.keys
    found.save!
    CachingList::CACHE.clear
    assert_equal ["a", "z"], Feature.find(feature.id).labels
  end
end
"#;

#[test]
fn a_coded_column_below_an_abstract_parent_on_its_table_saves_an_append_on_ruby() {
    emit_and_run::real_blog()
        .edit("db/schema.rb", "create_table \"articles\", force: :cascade do |t|", SHARED_TABLE)
        .write("app/models/entry.rb", "class Entry < ApplicationRecord\n  self.abstract_class = true\nend\n")
        .write("app/models/feature.rb", "class Feature < Entry\n  self.table_name = \"entries\"\n  serialize :labels, coder: CachingList\nend\n")
        .write("app/models/caching_list.rb", CACHING_CODER)
        .write("test/models/feature_coded_column_test.rb", CODED_BELOW_TEST)
        .run_test("test/models/feature_coded_column_test.rb")
        .assert_passes();
}

#[test]
fn a_model_with_an_array_column_under_an_abstract_parent_saves_an_append_on_ruby() {
    emit_and_run::real_blog()
        .edit("db/schema.rb", "create_table \"articles\", force: :cascade do |t|", ABSTRACT_PARENT_TABLES)
        .write("app/models/entry.rb", "class Entry < ApplicationRecord\n  self.abstract_class = true\nend\n")
        .write("app/models/feature.rb", "class Feature < Entry\n  def first_label\n    labels.first\n  end\nend\n")
        .write("test/models/feature_array_column_test.rb", FEATURE_TEST)
        .run_test("test/models/feature_array_column_test.rb")
        .assert_passes();
}

/// A subclass of a concrete model is lowered as a library class on its
/// parent's table and inherits the parent's `_attributes_snapshot`. One
/// whose own `attributes` hands back a Hash it keeps and refreshes would
/// have that Hash as its baseline, which every later call rewrites: a
/// change would never read as pending. The parent's shortcut answers only
/// for its own class, so the subclass takes the runtime's copy.
const KEPT_ATTRIBUTES_COLUMNS: &str = "create_table \"articles\", force: :cascade do |t|\n    t.string \"type\"";

const KEPT_ATTRIBUTES_TEST: &str = r#"require "test_helper"

class SpecialKeptAttributesTest < ActiveSupport::TestCase
  test "a change on a subclass whose attributes is one refreshed Hash is saved" do
    special = Special.create!(title: "Old", body: "A body long enough to validate.")
    found = Special.find(special.id)
    found.title = "New"
    assert_equal ["title"], found.changes_to_save.keys
    found.save!
    assert_equal "New", Special.find(special.id).title
  end
end
"#;

#[test]
fn a_subclass_of_a_concrete_model_with_a_kept_attributes_hash_saves_a_change_on_ruby() {
    emit_and_run::real_blog()
        .edit("db/schema.rb", "create_table \"articles\", force: :cascade do |t|", KEPT_ATTRIBUTES_COLUMNS)
        .write(
            "app/models/special.rb",
            "class Special < Article\n  def attributes\n    held = (@held_attributes ||= {})\n    held.replace(super)\n    held\n  end\nend\n",
        )
        .write("test/models/special_kept_attributes_test.rb", KEPT_ATTRIBUTES_TEST)
        .run_test("test/models/special_kept_attributes_test.rb")
        .assert_passes();
}

/// A module prepended to a model answers `attributes` ahead of the
/// synthesized one. A Concern's plain methods stay on the module, and the
/// emit keeps the `prepend`, in the model's body or in an initializer. One
/// whose `attributes` hands back a Hash it keeps and refreshes would be
/// the baseline if the model kept the shortcut: such a model takes the
/// runtime's copy.
const PREPENDED_KEPT_ATTRIBUTES: &str = "module KeptAttributes\n  extend ActiveSupport::Concern\n\n  def attributes\n    held = (@held_attributes ||= {})\n    held.replace(super)\n    held\n  end\nend\n";

const PREPENDED_KEPT_ATTRIBUTES_TEST: &str = r#"require "test_helper"

class ArticleKeptAttributesTest < ActiveSupport::TestCase
  test "a change on a model whose prepended attributes is one refreshed Hash is saved" do
    article = Article.create!(title: "Old", body: "A body long enough to validate.")
    found = Article.find(article.id)
    assert_equal KeptAttributes, Article.ancestors.first, "the module is prepended"
    found.title = "New"
    assert_equal ["title"], found.changes_to_save.keys, "changes_to_save"
    found.save!
    assert_equal "New", Article.find(article.id).title, "saved row"
  end
end
"#;

fn prepended_kept_attributes() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("app/models/concerns/kept_attributes.rb", PREPENDED_KEPT_ATTRIBUTES)
        .write("test/models/article_kept_attributes_test.rb", PREPENDED_KEPT_ATTRIBUTES_TEST)
}

#[test]
fn a_model_whose_body_prepends_a_kept_attributes_concern_saves_a_change_on_ruby() {
    prepended_kept_attributes()
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  prepend KeptAttributes\n",
        )
        .run_test("test/models/article_kept_attributes_test.rb")
        .assert_passes();
}

#[test]
fn a_model_an_initializer_prepends_a_kept_attributes_concern_to_saves_a_change_on_ruby() {
    prepended_kept_attributes()
        .write(
            "config/initializers/kept_attributes.rb",
            "Rails.application.config.to_prepare do\n  Article.prepend(KeptAttributes)\nend\n",
        )
        .run_test("test/models/article_kept_attributes_test.rb")
        .assert_passes();
}
