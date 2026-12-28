#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use emit_and_run::real_blog;

#[test]
fn a_model_keeps_its_own_body_beside_a_file_that_opens_it_for_a_nested_class() {
    for path in ["app/models/article/digest.rb", "lib/article/digest.rb"] {
        let run = real_blog()
            .edit(
                "app/models/article.rb",
                "validates :title, presence: true",
                "attr_accessor :fresh

  def freshen(value)
    self.fresh = value
    self
  end

  validates :title, presence: true",
            )
            .write(
                path,
                "class Article < ApplicationRecord
  class Digest
    def initialize(article)
      @article = article
    end

    def line = \"#{@article.title}: #{@article.comments.size}\"
  end
end
",
            )
            .write(
                "test/models/digest_test.rb",
                "require \"test_helper\"
class DigestTest < ActiveSupport::TestCase
  test \"the model and the nested class both work\" do
    article = Article.create!(title: \"Hello\", body: \"long enough body\")
    article.comments.create!(commenter: \"a\", body: \"b\")
    assert_equal \"Hello: 1\", Article::Digest.new(Article.find(article.id)).line
    assert_equal 3, article.freshen(3).fresh
    assert_not Article.new(body: \"long enough body\").valid?
  end
end
",
            )
            .run_test("test/models/digest_test.rb");
        run.assert_passes();
    }
}

#[test]
fn an_opening_that_only_names_the_table_names_the_models() {
    let run = real_blog()
        .edit("db/schema.rb", "  create_table \"articles\"", "  create_table \"archived_articles\", force: :cascade do |t|\n    t.string \"title\"\n    t.text \"body\"\n    t.string \"shelf\"\n    t.datetime \"created_at\", null: false\n    t.datetime \"updated_at\", null: false\n  end\n\n  create_table \"articles\"")
        .edit("db/schema.rb", "  add_foreign_key \"comments\", \"articles\"\n", "")
        .write("lib/article/table.rb", "class Article < ApplicationRecord\n  self.table_name = \"archived_articles\"\nend\n")
        .write(
            "test/models/table_test.rb",
            "require \"test_helper\"
class TableTest < ActiveSupport::TestCase
  test \"the later table name is the one read\" do
    assert_equal \"archived_articles\", Article.table_name
    article = Article.new(title: \"Hello\", body: \"long enough body\", shelf: \"top\")
    article.save!
    assert_equal \"top\", Article.find(article.id).shelf
    assert_not Article.new(body: \"long enough body\").valid?
  end
end
",
        )
        .run_test("test/models/table_test.rb");
    run.assert_passes();
}

#[test]
fn the_last_table_name_written_is_the_models_and_a_comment_writes_none() {
    let app = |files: &[(&str, &str)]| {
        let tree = [("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"articles\" do |t|\n    t.string \"a\"\n  end\n  create_table \"archived\" do |t|\n    t.string \"b\"\n  end\n  create_table \"live\" do |t|\n    t.string \"c\"\n  end\nend\n"), ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")]
            .iter()
            .chain(files)
            .map(|(path, text)| (std::path::PathBuf::from(path), text.as_bytes().to_vec()))
            .collect();
        let app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest");
        let tables: Vec<String> = app.models.iter().filter(|m| m.name.0.as_str() == "Article").map(|m| m.table.0.to_string()).collect();
        tables
    };
    let commented = "class Article < ApplicationRecord\n  # self.table_name is the model's\n  class Digest\n  end\nend\n";
    let model = |table: &str| format!("class Article < ApplicationRecord\n  self.table_name = \"{table}\"\n  def name = 1\nend\n");
    assert_eq!(app(&[("app/models/article.rb", &model("archived")), ("lib/article/digest.rb", commented)]), ["archived"]);
    let only = "class Article < ApplicationRecord\n  self.table_name = \"archived\"\nend\n";
    assert_eq!(app(&[("app/models/article.rb", only), ("lib/article_more.rb", &model("live"))]), ["live"]);
}
