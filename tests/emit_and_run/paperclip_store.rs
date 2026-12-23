//! kt-paperclip's storing side on this machine's files (`runtime/gems/paperclip/storing.rb`).

use super::paperclip_store_app::{SCRIPT, app};

#[test]
fn a_file_is_kept_replaced_and_deleted_as_the_gem_does() {
    app().run_ruby(SCRIPT).assert_passes();
}

/// Where the files would go elsewhere, or through a processor of the app's own, the declaration still says so.
#[test]
fn a_storage_the_runtime_lacks_stays_reported() {
    let bucket = "class Doc < ApplicationRecord\n  has_attached_file :file, storage: :s3, bucket: \"b\"\nend\n";
    let errors = app().write("app/models/doc.rb", bucket).check_errors();
    assert!(errors.iter().any(|e| e.contains("storing its file under `storage:` is not modeled")), "{errors:#?}");
    let style = "class Doc < ApplicationRecord\n  has_attached_file :file, styles: { thumb: { geometry: \"4x4\", processors: [:mine] } }\nend\n";
    let errors = app().write("app/models/doc.rb", style).check_errors();
    assert!(errors.iter().any(|e| e.contains("storing its file under a style's `processors:` is not modeled")), "{errors:#?}");
}

/// An option behind a constant is checked where the model assigns it, and reported where nothing here does.
#[test]
fn a_constants_options_are_not_passed_over() {
    let refused = |body: &str| {
        let errors = app().write("app/models/doc.rb", &format!("class Doc < ApplicationRecord\n{body}end\n")).check_errors();
        errors.iter().find(|e| e.contains("storing its file under")).cloned().unwrap_or_default()
    };
    assert!(refused("  has_attached_file :file, ELSEWHERE\n").contains("options not written out in it"));
    assert!(refused("  THUMB = { geometry: \"4x4\", processors: [:mine] }.freeze\n  has_attached_file :file, styles: { thumb: THUMB }\n").contains("a style's `processors:`"));
    assert!(refused("  has_attached_file :file, styles: { thumb: Sizes::THUMB }\n").contains("styles held in `Sizes::THUMB`"));
    assert!(refused("  OPTS = {}\n  OPTS = { storage: :s3 }\n  has_attached_file :file, OPTS\n").contains("options not written out in it"));
    assert_eq!(refused("  SIZES = { thumb: \"4x4\" }\n  has_attached_file :file, styles: SIZES\n"), "");
}

/// A bucket by default, and this machine for one declaration.
#[test]
fn a_declaration_puts_a_default_out_of_force() {
    let config = "module Shop\n  class Application < Rails::Application\n    config.paperclip_defaults = { storage: :s3, bucket: \"b\", s3_region: \"x\" }\n  end\nend\n";
    let doc = |options: &str| format!("class Doc < ApplicationRecord\n  has_attached_file :file{options}\nend\n");
    let refused = |options: &str| {
        let errors = app().write("config/application.rb", config).write("app/models/stamp.rb", "class Stamp < ApplicationRecord\nend\n").write("app/models/doc.rb", &doc(options)).check_errors();
        errors.iter().any(|e| e.contains("storing its file under"))
    };
    assert!(refused(""));
    assert!(!refused(", storage: :filesystem"));
}

const UPLOAD_TEST: &str = r#"require "test_helper"

class NotesControllerTest < ActionDispatch::IntegrationTest
  test "a file kept while the app runs is served" do
    get "/notes"
    article = Article.first
    article.keep_note("n.txt", "noted")
    get article.photo.url(:original, timestamp: false)
    assert_response :success
    assert_equal "noted", response.body
    article.photo.destroy
  end
end
"#;

/// The server lists `public/` once, before the upload.
#[test]
fn a_new_file_is_served_from_public() {
    super::emit_and_run::real_blog()
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  kt-paperclip\n")
        .edit("Gemfile.lock", "  specs:\n", "  specs:\n    kt-paperclip (8.0.0)\n")
        .edit("db/schema.rb", "create_table \"articles\", force: :cascade do |t|\n", "create_table \"articles\", force: :cascade do |t|\n    t.string \"photo_file_name\"\n")
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  has_attached_file :photo\n\n  def keep_note(name, text)\n    self.photo = ActionDispatch::Http::UploadedFile.new(text, name, \"text/plain\")\n    save!\n  end\n\n",
        )
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/notes\", to: \"notes#index\"\n")
        .write("app/controllers/notes_controller.rb", "class NotesController < ApplicationController\n  def index\n    head :ok\n  end\nend\n")
        .write("test/controllers/notes_controller_test.rb", UPLOAD_TEST)
        .run_test("test/controllers/notes_controller_test.rb")
        .assert_passes();
}

/// Another target's tree has no such runtime, which `check` does not see.
#[test]
fn a_strict_target_reports_the_attachment() {
    let (_, errors) = app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.iter().any(|e| e.contains("has_attached_file")), "{errors:#?}");
}
