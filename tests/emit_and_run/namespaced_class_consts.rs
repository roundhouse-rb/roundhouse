//! Part of #1707: several lowerings built a constant for a namespaced model
//! from the class id in ONE path segment (`Const { path: ["Admin::Note"] }`),
//! so Python, Go and Elixir wrote the Ruby spelling into code:
//! `Admin::Note.from_stmt(stmt)`, `Admin::Note_from_stmt(stmt)`. A
//! constant's path now has one segment per name, as everywhere else. The
//! first model found this way was the `ActiveStorage::Attachment` a schema
//! brings, which these targets are no longer given (`active_storage_targets`).

use super::emit_and_run;
use roundhouse::project::BuildTarget;

fn app() -> emit_and_run::Overlay {
    let schema = std::fs::read_to_string("fixtures/real-blog/db/schema.rb").unwrap();
    let at = schema.find("  create_table").unwrap();
    let table = "  create_table \"notes\", force: :cascade do |t|\n    t.string \"body\"\n  end\n\n";
    emit_and_run::real_blog()
        .write("db/schema.rb", &format!("{}{table}{}", &schema[..at], &schema[at..]))
        .write("app/models/admin/note.rb", "module Admin\n  class Note < ApplicationRecord\n  end\nend\n")
}

/// Every code line of the emitted tree with the Ruby spelling: a comment,
/// or the quoted `"Admin::Note"` an error message interpolates, is the
/// Ruby name on purpose.
fn ruby_spellings(target: BuildTarget, exts: &[&str]) -> Vec<String> {
    let (out, errors) = app().emit(target);
    assert!(errors.is_empty(), "{target:?}: {errors:?}");
    let mut hits = Vec::new();
    let mut stack = vec![out.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if exts.iter().any(|e| path.extension().is_some_and(|x| x == *e)) {
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                for line in text.lines() {
                    let code = line.trim();
                    if code.starts_with("//") || code.starts_with('#') {
                        continue;
                    }
                    let unquoted = code.replace("\"Admin::Note\"", "").replace("\"Admin::NoteRow\"", "");
                    if unquoted.contains("Admin::Note") {
                        hits.push(format!("{}: {}", path.file_name().unwrap().to_string_lossy(), line.trim()));
                    }
                }
            }
        }
    }
    hits
}

#[test]
fn python_spells_a_namespaced_model_as_a_python_name() {
    let hits = ruby_spellings(BuildTarget::Python, &["py"]);
    assert!(hits.is_empty(), "{hits:#?}");
}

#[test]
fn go_spells_a_namespaced_model_as_a_go_name() {
    let hits = ruby_spellings(BuildTarget::Go, &["go"]);
    assert!(hits.is_empty(), "{hits:#?}");
}

#[test]
fn elixir_spells_a_namespaced_model_as_an_elixir_name() {
    let hits = ruby_spellings(BuildTarget::Elixir, &["ex", "exs"]);
    assert!(hits.is_empty(), "{hits:#?}");
}

/// A Go test naming a namespaced model calls the shims by the Go type
/// name, as `emit_v2_test_compat` declares them (`AdminNoteCount()`): the
/// constant was joined with `.` (`Admin.NoteCount()`, `undefined: Admin`)
/// and `assert_difference("Admin::Note.count")` was left as a raw call.
#[test]
fn go_tests_call_a_namespaced_model_by_its_go_name() {
    let test = "require \"test_helper\"\n\nclass Admin::NoteTest < ActiveSupport::TestCase\n  test \"count\" do\n    assert_equal 0, Admin::Note.count\n    assert_difference(\"Admin::Note.count\", 1) do\n      Admin::Note.create!(body: \"x\")\n    end\n  end\nend\n";
    let (out, errors) = app()
        .write("test/models/admin/note_test.rb", test)
        .emit(BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    let compat = std::fs::read_to_string(out.join("app/v2/test_compat_test.go")).unwrap();
    assert!(compat.contains("func AdminNoteCount() int64"), "{compat}");
    let spec = std::fs::read_dir(out.join("app/v2")).unwrap().filter_map(|e| e.ok())
        .find(|e| e.file_name().to_string_lossy().contains("note_test"))
        .map(|e| std::fs::read_to_string(e.path()).unwrap()).expect("note test");
    assert!(!spec.contains("Admin.Note") && !spec.contains("assert_difference(\""), "{spec}");
    assert!(spec.matches("AdminNoteCount()").count() >= 3, "{spec}");
}
