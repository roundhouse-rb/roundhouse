//! When a CRuby app or test overrides a `has_many` reader on a single record via
//! `define_singleton_method(:<assoc>)` or `stub(:<assoc>, ...)`, calling
//! `<owner>.<assoc>.create!` must still hit the singleton override instead of
//! bypassing it through the lowered direct `Target.create!(..., fk: owner.id)`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn singleton_override_on_has_many_intercepts_create_bang() {
    emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "posts", force: :cascade do |t|
    t.string "title"
  end
  create_table "notes", force: :cascade do |t|
    t.integer "post_id"
    t.string "body"
  end
end
"#,
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/models/post.rb",
            r#"class Post < ApplicationRecord
  has_many :notes
  def add_note!(text)
    self.notes.create!(body: text)
  end
end
"#,
        )
        .write(
            "app/models/note.rb",
            "class Note < ApplicationRecord\n  belongs_to :post\nend\n",
        )
        .write(
            "app/models/note_writer.rb",
            r#"class NoteWriter
  def self.write!(post, text)
    post.notes.create!(body: text)
  end
end
"#,
        )
        .write(
            "test/models/post_test.rb",
            r#"require "test_helper"

class PostTest < ActiveSupport::TestCase
  test "singleton override raises before creating note" do
    broken = Post.create!(title: "broken")
    fine = Post.create!(title: "fine")
    broken.define_singleton_method(:notes) { raise ActiveRecord::StatementInvalid, "disk full" }
    err = assert_raises(ActiveRecord::StatementInvalid) { NoteWriter.write!(broken, "nope") }
    assert_includes err.message, "disk full"
    assert_equal 0, Note.where(post_id: broken.id).count

    note = NoteWriter.write!(fine, "ok")
    assert_equal "ok", note.body
    assert_equal 1, Note.where(post_id: fine.id).count
  end
end
"#,
        )
        .write(
            "config/application.rb",
            "require_relative \"boot\"\nrequire \"rails/all\"\n\nmodule Shop\n  class Application < Rails::Application\n    config.load_defaults 8.1\n    config.api_only = true\n  end\nend\n",
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::API\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .run_ruby(
            r#"
broken = Post.create!(title: "broken")
fine = Post.create!(title: "fine")
broken.define_singleton_method(:notes) { raise ActiveRecord::StatementInvalid, "disk full" }

raised = nil
begin
  NoteWriter.write!(broken, "nope")
rescue ActiveRecord::StatementInvalid => e
  raised = e.message
end
raise "expected singleton override to raise, got #{raised.inspect}" unless raised == "disk full"
raise "expected 0 notes on broken, got #{Note.where(post_id: broken.id).count}" unless Note.where(post_id: broken.id).count == 0

note = NoteWriter.write!(fine, "ok")
raise "expected ok note, got #{note.inspect}" unless note.body == "ok" && Note.where(post_id: fine.id).count == 1
puts "ALL OK"
"#,
        )
        .assert_passes();
}
