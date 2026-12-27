//! #1707: `db/schema.rb` holds Active Storage's tables and nothing uses them. The app's own `Attachment` shares the last
//! segment of the model those tables bring, which several targets write as the whole name.

use super::emit_and_run;

pub const TABLES: &str = r#"  create_table "active_storage_blobs", force: :cascade do |t|
    t.string "key", null: false
    t.string "filename", null: false
    t.string "content_type"
    t.text "metadata"
    t.string "service_name", null: false
    t.bigint "byte_size", null: false
    t.string "checksum"
    t.datetime "created_at", null: false
  end

  create_table "active_storage_attachments", force: :cascade do |t|
    t.string "name", null: false
    t.string "record_type", null: false
    t.bigint "record_id", null: false
    t.bigint "blob_id", null: false
    t.datetime "created_at", null: false
  end

"#;

const OWN_TABLE: &str = r#"  create_table "attachments", force: :cascade do |t|
    t.string "label", null: false
  end

"#;

const TEST: &str = r##"require "test_helper"

class ArticleTest < ActiveSupport::TestCase
  test "active storage tables leave a model alone" do
    article = articles(:one)
    assert_difference("Article.count", -1) do
      article.destroy
    end
  end

  test "active storage tables leave the own attachment alone" do
    row = Attachment.new(label: "mine")
    assert row.save
    assert_equal 1, Attachment.count
    assert_equal "mine", Attachment.find(row.id).label
  end
end
"##;

pub fn with_tables(tables: &str) -> emit_and_run::Overlay {
    let schema = std::fs::read_to_string("fixtures/real-blog/db/schema.rb").unwrap();
    let at = schema.find("  create_table").unwrap();
    emit_and_run::real_blog().write("db/schema.rb", &format!("{}{tables}{}", &schema[..at], &schema[at..]))
}

pub fn app() -> emit_and_run::Overlay {
    with_tables(&format!("{TABLES}{OWN_TABLE}"))
        .write("app/models/attachment.rb", "class Attachment < ApplicationRecord\nend\n")
        .write("test/models/article_test.rb", TEST)
}
