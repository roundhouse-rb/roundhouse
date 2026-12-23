//! kt-paperclip's `has_attached_file`, reading side (`ingest::paperclip`, `runtime/gems/paperclip/`).

use super::paperclip_app::{SCRIPT, app};

#[test]
fn an_attachment_is_read_as_the_gem_reads_it() {
    app().run_ruby(SCRIPT).assert_runs_reporting("storing its file under `storage:` is not modeled");
}

/// The reader is there; what would store a file is still an error, on the declaration and where it is called.
#[test]
fn what_the_runtime_does_not_do_stays_reported() {
    let runner = "class Runner\n  def show\n    Pic.create!.photo.url(:thumb)\n  end\n\n  def again\n    Pic.create!.photo.reprocess!\n  end\nend\n";
    let errors = app().write("app/models/runner.rb", runner).check_errors();
    let of = |text: &str| errors.iter().filter(|e| e.contains(text)).count();
    assert_eq!(of("storing its file under `storage:` is not modeled"), 1, "{errors:#?}");
    assert_eq!(of("reprocess! lacks a shared runtime"), 1, "{errors:#?}");
    assert_eq!(errors.len(), 2, "{errors:#?}");
}

/// A local assigned twice has no one value to write into the reader: the declaration keeps the error it had.
#[test]
fn options_that_cannot_be_read_leave_the_declaration_refused() {
    let errors = app()
        .write("app/models/pic.rb", "class Pic < ApplicationRecord\n  sizes = { thumb: \"1x1\" }\n  sizes = { thumb: \"2x2\" } if ENV[\"BIG\"]\n  has_attached_file :photo, styles: sizes\nend\n")
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("`has_attached_file` in the body of `Pic` is not modelled")), "{errors:#?}");
}

const VIEW_TEST: &str = r#"require "test_helper"

class PicsControllerTest < ActionDispatch::IntegrationTest
  test "a view asks the attachment whether it is there" do
    article = Article.first
    article.update_columns(photo_file_name: "a.jpg")
    get "/pics"
    assert_response :success
    assert_equal "[/system/articles/photos/#{article.id.to_s.rjust(9, "0").scan(/.../).join("/")}/original/a.jpg] first", response.body.split.join(" ")
    article.update_columns(photo_file_name: nil)
    get "/pics"
    assert_equal "[none] blank no first", response.body.split.join(" ")
  end
end
"#;

/// A view's `present?` is another rewrite than a model's: both ask the attachment.
#[test]
fn a_view_asks_the_attachment_whether_it_is_there() {
    super::emit_and_run::real_blog()
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  kt-paperclip\n")
        .edit("Gemfile.lock", "  specs:\n", "  specs:\n    kt-paperclip (8.0.0)\n")
        .edit("db/schema.rb", "create_table \"articles\", force: :cascade do |t|\n", "create_table \"articles\", force: :cascade do |t|\n    t.string \"photo_file_name\"\n")
        .edit("app/models/article.rb", "class Article < ApplicationRecord\n", "class Article < ApplicationRecord\n  has_attached_file :photo\n")
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/pics\", to: \"pics#index\"\n")
        .write("app/controllers/pics_controller.rb", "class PicsController < ApplicationController\n  def index\n    @article = Article.first\n    render layout: false\n  end\nend\n")
        .write(
            "app/views/pics/index.html.erb",
            "<% if @article.photo.present? %>[<%= @article.photo.url %>]<% else %>[none]<% end %>\n<%= \"blank\" if @article.photo.blank? %>\n<%= @article.photo.present? ? \"first\" : \"no first\" %>\n",
        )
        .write("test/controllers/pics_controller_test.rb", VIEW_TEST)
        .run_test("test/controllers/pics_controller_test.rb")
        .assert_passes();
}

/// A setting that reads a local of its file has nothing to read at boot.
#[test]
fn a_default_that_reads_a_local_is_reported() {
    let config = "module Shop\n  class Application < Rails::Application\n    enabled = true\n    if enabled\n      config.paperclip_defaults = { default_url: \"/x.png\" }\n    end\n  end\nend\n";
    let errors = app().write("config/application.rb", config).check_errors();
    assert!(errors.iter().any(|e| e.contains("config/application.rb reads a local variable")), "{errors:#?}");
}

/// A `return` would leave the written method, and a form not modeled keeps its error whole.
#[test]
fn a_condition_that_returns_is_not_taken() {
    let errors = app()
        .write("app/models/pic.rb", "class Pic < ApplicationRecord\n  has_attached_file :photo\n  validates_attachment_size :photo, less_than: 4, if: -> { return true }\n  validates_attachment_presence :photo, if: -> { next true }\nend\n")
        .check_errors();
    for refused in ["validates_attachment_size", "validates_attachment_presence"] {
        assert!(errors.iter().any(|e| e.contains(refused)), "{refused}: {errors:#?}");
    }
}

/// Roda's tree has neither the gem nor its runtime: each declaration stays for a person to convert, as it was written.
#[test]
fn a_roda_tree_keeps_the_declarations_to_convert() {
    let model = "class Upload < ApplicationRecord\n  has_attached_file :photo\n  to_param :photo_file_name\n  validates_attachment_size :photo, less_than: 40\n  do_not_validate_attachment_file_type :photo\n\n  def photo?\n    true\n  end\nend\n";
    let (emitted, _) = app().write("app/models/upload.rb", model).emit(roundhouse::project::BuildTarget::Roda);
    let upload = std::fs::read_to_string(emitted.join("models/upload.rb")).unwrap();
    for kept in ["# ROUNDHOUSE-TODO: unconverted: has_attached_file", "# ROUNDHOUSE-TODO: unconverted: validates_attachment_size", "# ROUNDHOUSE-TODO: unconverted: do_not_validate_attachment_file_type", "def photo?", "def to_param"] {
        assert!(upload.contains(kept), "{kept}: {upload}");
    }
    assert!(!upload.contains("Paperclip::") && !upload.contains("def photo=") && !upload.contains("_photo_file"), "{upload}");
}
