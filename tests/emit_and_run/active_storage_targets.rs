//! #1707: a schema with Active Storage's tables. An app that uses nothing of it builds on every target; each use is an
//! error on a target with no runtime for it, not a tree that does not build.

use super::active_storage_tables_app::{TABLES, app, with_tables};
use super::emit_and_run;
use roundhouse::project::BuildTarget;

const WITHOUT_RUNTIME: &[BuildTarget] = &[
    BuildTarget::Rust,
    BuildTarget::Typescript,
    BuildTarget::TypescriptWorker,
    BuildTarget::Go,
    BuildTarget::Python,
    BuildTarget::Crystal,
    BuildTarget::Elixir,
    BuildTarget::Kotlin,
    BuildTarget::Swift,
    BuildTarget::CSharp,
    BuildTarget::Roda,
];

fn assert_refused(what: &str, app: impl Fn() -> emit_and_run::Overlay, construct: &str) {
    for target in WITHOUT_RUNTIME {
        let (_, errors) = app().emit(*target);
        let found = errors.iter().filter(|e| e.contains(&format!("{construct} not supported"))).count();
        assert_eq!(found, 1, "{what} on {target:?}: {errors:?}");
    }
    let (_, errors) = app().emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{what} on Ruby: {errors:?}");
}

fn in_article(line: &str) -> emit_and_run::Overlay {
    let class = "class Article < ApplicationRecord\n";
    with_tables(TABLES).edit("app/models/article.rb", class, &format!("{class}{line}"))
}

#[test]
fn unused_tables_bring_no_model() {
    for target in WITHOUT_RUNTIME {
        let (out, errors) = with_tables(TABLES).emit(*target);
        assert!(errors.is_empty(), "{target:?}: {errors:?}");
        let mut stack = vec![out.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else if let Ok(text) = std::fs::read_to_string(&path) {
                    assert!(!text.contains("ActiveStorage::Attachment"), "{target:?}: {}", path.display());
                }
            }
        }
    }
}

#[test]
fn the_ruby_tree_keeps_the_model() {
    app()
        .edit(
            "test/models/article_test.rb",
            "    assert_equal 1, Attachment.count\n",
            "    assert_equal 1, Attachment.count\n    assert_equal 0, ActiveStorage::Attachment.count\n",
        )
        .run_test("test/models/article_test.rb")
        .assert_passes();
}

#[test]
fn an_attachment_is_refused() {
    assert_refused("has_one_attached", || in_article("  has_one_attached :cover\n"), "has_one_attached");
    assert_refused("has_many_attached", || in_article("  has_many_attached :covers, dependent: false\n"), "has_many_attached");
}

#[test]
fn an_attachment_from_a_concern_is_refused() {
    let app = || {
        in_article("  include Covered\n").write(
            "app/models/concerns/covered.rb",
            "module Covered\n  extend ActiveSupport::Concern\n  included do\n    has_one_attached :cover\n  end\nend\n",
        )
    };
    assert_refused("a concern", app, "has_one_attached");
}

#[test]
fn an_association_to_the_table_is_refused() {
    let line = "  has_many :files, class_name: \"ActiveStorage::Attachment\", as: :record\n";
    assert_refused("has_many", || in_article(line), "ActiveStorage");
}

#[test]
fn a_constant_is_refused() {
    let blob = "  def blobs\n    ActiveStorage::Blob.find(1)\n  end\n";
    assert_refused("ActiveStorage::Blob", || in_article(blob), "ActiveStorage");
}

#[test]
fn a_fixture_of_the_table_is_refused() {
    let rows = "one:\n  name: cover\n  record_type: Article\n  record_id: 1\n  blob_id: 1\n";
    assert_refused("a fixture", || with_tables(TABLES).write("test/fixtures/active_storage/attachments.yml", rows), "ActiveStorage");
}

/// Its record declares `has_many_attached :embeds`, with no line of the app's to point at.
#[test]
fn rich_text_beside_the_tables_is_refused_once() {
    let rich = "  create_table \"action_text_rich_texts\", force: :cascade do |t|\n    t.string \"name\", null: false\n    t.text \"body\"\n    t.string \"record_type\", null: false\n    t.bigint \"record_id\", null: false\n    t.datetime \"created_at\", null: false\n    t.datetime \"updated_at\", null: false\n  end\n\n";
    let class = "class Article < ApplicationRecord\n";
    let app = || with_tables(&format!("{TABLES}{rich}")).edit("app/models/article.rb", class, &format!("{class}  has_rich_text :notes\n"));
    assert_refused("has_rich_text", app, "has_rich_text");
}

fn in_index(app: emit_and_run::Overlay, line: &str) -> emit_and_run::Overlay {
    let index = std::fs::read_to_string(roundhouse::fixtures::real_blog().join("app/views/articles/index.html.erb")).unwrap();
    app.write("app/views/articles/index.html.erb", &format!("{index}{line}"))
}

/// `RouteHelpers.rails_blob_path` and the rest are the Ruby family's runtime's own (#2023).
#[test]
fn a_url_helper_only_the_runtime_defines_is_refused_where_it_is_called() {
    let construct = "Active Storage url helper";
    let view = |line: &str| in_index(emit_and_run::real_blog(), line);
    assert_refused("a view", || view("<%= rails_direct_uploads_url %>\n"), construct);
    assert_refused("a blob's path", || view("<%= rails_blob_path(@articles.first, disposition: \"attachment\") %>\n"), construct);
    assert_refused("a model", || in_article("  def upload_to\n    Rails.application.routes.url_helpers.rails_direct_uploads_path\n  end\n"), construct);
}

#[test]
fn an_apps_own_helper_of_that_name_is_not_refused() {
    let app = || {
        let helper = "module ApplicationHelper\n  def rails_direct_uploads_url\n    \"/mine\"\n  end\nend\n";
        in_index(emit_and_run::real_blog().write("app/helpers/application_helper.rb", helper), "<%= rails_direct_uploads_url %>\n")
    };
    for target in WITHOUT_RUNTIME {
        let (_, errors) = app().emit(*target);
        assert!(!errors.iter().any(|e| e.contains("Active Storage")), "{target:?}: {errors:?}");
    }
}
