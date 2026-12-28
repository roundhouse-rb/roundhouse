use roundhouse::ingest::ingest_migration;

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use emit_and_run::real_blog;

#[test]
fn a_column_only_a_guarded_migration_adds_is_a_column() {
    let migration = "class More < ActiveRecord::Migration[8.1]
  def up
    create_table :gadgets do |t|
      t.string :name
    end
    unless column_exists?(:gadgets, :pinned_ids)
      add_column :gadgets, :pinned_ids, :bigint, array: true
    end
    add_column :gadgets, :late, :string if table_exists?(:gadgets) && !column_exists?(:gadgets, :late)
    add_column :gadgets, :never, :string unless table_exists?(:gadgets)
    if column_exists?(:gadgets, :gone)
      add_column :gadgets, :then, :string
    else
      add_column :gadgets, :other, :string
    end
    return if column_exists?(:gadgets, :'legacy.name')
    add_column :gadgets, :kept, :string
    return if column_exists?(:gadgets, :name)
    add_column :gadgets, :after, :string
  end
end
";
    let mut schema = roundhouse::schema::Schema::default();
    ingest_migration(migration.as_bytes(), "db/migrate/20240101000001_more.rb", &mut schema).expect("fold");
    let columns: Vec<&str> = schema.tables.values().find(|t| t.name.as_str() == "gadgets").expect("table").columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(columns, ["id", "name", "pinned_ids", "late", "other", "kept"]);
}

#[test]
fn a_model_writes_a_column_only_a_guarded_migration_adds() {
    let migration = "class AddSlug < ActiveRecord::Migration[8.1]
  def change
    add_column :articles, :slug, :string unless column_exists?(:articles, :slug)
  end
end
";
    let run = real_blog()
        .remove("db/schema.rb")
        .write("db/migrate/20991231000000_add_slug.rb", migration)
        .edit("app/models/article.rb", "validates :title, presence: true", "validates :title, presence: true\n\n  def name_slug = self.slug = title.downcase")
        .write(
            "test/models/slug_test.rb",
            "require \"test_helper\"
class SlugTest < ActiveSupport::TestCase
  test \"a guarded column is stored\" do
    article = Article.new(title: \"Hello\", body: \"long enough body\")
    article.name_slug
    article.save!
    assert_equal \"hello\", Article.find(article.id).slug
  end
end
",
        )
        .run_test("test/models/slug_test.rb");
    run.assert_passes();
}
