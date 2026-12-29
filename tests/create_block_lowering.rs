//! Block-form create inlining (`lower::apply_create_block_inline`).
//!
//! Shape tests over the factory rewrite: the bang form inlines to
//! new/body/raise-unless-save/value, the plain form saves without the
//! raise, `self.create!` drops the explicit receiver on `new`
//! (spinel#2157), and a block that breaks out stays put with a
//! `lower_residue` warning.

use roundhouse::analyze::{Analyzer, Diagnostic};
use roundhouse::emit::ruby::emit_library;
use roundhouse::ingest::{ingest_library_classes, ingest_model, ingest_schema};
use roundhouse::lower::apply_create_block_inline;
use roundhouse::App;

fn lower_and_emit(source: &str) -> (String, Vec<Diagnostic>) {
    let classes =
        ingest_library_classes(source.as_bytes(), "test.rb").expect("ingest test source");
    let mut app = App::new();
    for lc in classes {
        app.library_classes.push(lc);
    }
    Analyzer::new(&app).analyze(&mut app);
    let diags = apply_create_block_inline(&mut app);
    let out = emit_library(&app)
        .into_iter()
        .filter(|f| f.path.extension().is_some_and(|e| e == "rb"))
        .map(|f| f.content)
        .collect::<Vec<_>>()
        .join("\n");
    (out, diags)
}

#[test]
fn bang_form_inlines_with_raise_unless_save() {
    let (out, diags) = lower_and_emit(
        r#"
class Keystore
  def self.put(key, value)
    Keystore.create! do |kv|
      kv.key = key
      kv.value = value
    end
  end
end
"#,
    );
    assert!(!out.contains("create!"), "factory call should be inlined:\n{out}");
    assert!(out.contains("kv = Keystore.new"), "expected the new-binding:\n{out}");
    assert!(out.contains("kv.key = key"), "block body must survive inline:\n{out}");
    assert!(
        out.contains("ActiveRecord::RecordInvalid"),
        "bang form needs the raise arm:\n{out}"
    );
    assert!(out.contains("kv.save"), "{out}");
    assert!(diags.is_empty(), "matching site should not produce residue: {diags:?}");
}

#[test]
fn plain_form_saves_without_raise() {
    let (out, diags) = lower_and_emit(
        r#"
class Tagger
  def log(reason)
    Moderation.create do |m|
      m.reason = reason
    end
  end
end
"#,
    );
    assert!(!out.contains("create do"), "{out}");
    assert!(out.contains("m = Moderation.new"), "{out}");
    assert!(
        !out.contains("RecordInvalid"),
        "plain form must not raise:\n{out}"
    );
    assert!(out.contains("m.save"), "{out}");
    assert!(diags.is_empty(), "{diags:?}");
}

#[test]
fn self_receiver_becomes_bare_new() {
    let (out, _) = lower_and_emit(
        r#"
class Keystore
  def self.put(key)
    self.create! do |kv|
      kv.key = key
    end
  end
end
"#,
    );
    assert!(!out.contains("self.new"), "spinel#2157: emit bare new:\n{out}");
    assert!(out.contains("kv = new"), "{out}");
}

#[test]
fn a_block_that_breaks_out_keeps_shape_with_residue() {
    let (out, diags) = lower_and_emit(
        r#"
class Tagger
  def log
    Moderation.create { |m| break m }
  end
end
"#,
    );
    assert!(out.contains("create"), "unmatched block form must stay put:\n{out}");
    assert_eq!(diags.len(), 1, "expected one residue entry: {diags:?}");
    assert_eq!(diags[0].code(), "lower_residue");
}

#[test]
fn a_block_without_a_named_parameter_is_inlined() {
    for (block, expected) in [("{ _1.key = 1 }", ".key = 1"), ("{ puts \"side effect\" }", "puts \"side effect\"")] {
        let (out, diags) = lower_and_emit(&format!("class Tagger\n  def log\n    Moderation.create {block}\n  end\nend\n"));
        assert!(!out.contains("create") && !out.contains("_1.") && out.contains(expected), "{block}\n{out}");
        assert!(diags.is_empty(), "{diags:?}");
    }
}

#[test]
fn a_block_that_leaves_or_is_passed_runs_over_the_record() {
    for block in ["{ |m| next if m.key; m.key = 1 }", "{ |m| m.key = 1; m = nil }"] {
        let (out, diags) = lower_and_emit(&format!("class Tagger\n  def log\n    Moderation.create {block}\n  end\nend\n"));
        assert!(out.contains(".tap"), "{block}\n{out}");
        assert!(diags.is_empty(), "{diags:?}");
    }
}

#[test]
fn tempfile_create_block_is_not_inlined_as_record_factory() {
    let (out, diags) = lower_and_emit(
        r#"
class Uploader
  def receive(body)
    Tempfile.create(["upload", ".bin"], binmode: true) do |file|
      file.write(body)
      file.path
    end
  end
end
"#,
    );
    assert!(
        out.contains("Tempfile.create"),
        "Tempfile.create must stay intact:\n{out}"
    );
    assert!(
        !out.contains("Tempfile.new"),
        "Tempfile.create must not rewrite to Tempfile.new:\n{out}"
    );
    assert!(
        !out.contains(".save"),
        "Tempfile.create must not emit file.save:\n{out}"
    );
    assert!(diags.is_empty(), "stdlib Tempfile.create must not emit residue: {diags:?}");
}

fn lower_and_emit_with_post_model(library: &str) -> (String, Vec<Diagnostic>) {
    let schema = ingest_schema(
        br#"
ActiveRecord::Schema[7.1].define(version: 1) do
  create_table "posts", force: :cascade do |t|
    t.string "title"
  end
end
"#,
        "db/schema.rb",
    )
    .expect("ingest schema");
    let mut app = App::new();
    let post = ingest_model(
        b"class Post < ApplicationRecord\nend\n",
        "app/models/post.rb",
        &schema,
        &Default::default(),
    )
    .expect("ingest model")
    .expect("model recognized");
    app.models.push(post);
    app.schema = schema;
    for lc in ingest_library_classes(library.as_bytes(), "test.rb").expect("ingest library") {
        app.library_classes.push(lc);
    }
    Analyzer::new(&app).analyze(&mut app);
    let diags = apply_create_block_inline(&mut app);
    let out = emit_library(&app)
        .into_iter()
        .filter(|f| f.path.extension().is_some_and(|e| e == "rb"))
        .map(|f| f.content)
        .collect::<Vec<_>>()
        .join("\n");
    (out, diags)
}

#[test]
fn class_wrapped_model_receiver_still_inlines() {
    let (out, diags) = lower_and_emit_with_post_model(
        r#"
class PostFactory
  def build
    model_class = Post
    model_class.create! do |record|
      record.title = "draft"
    end
  end
end
"#,
    );
    assert!(!out.contains("create!"), "Class<Post> receiver should inline:\n{out}");
    assert!(out.contains("record = model_class.new"), "{out}");
    assert!(out.contains("record.save"), "{out}");
    assert!(diags.is_empty(), "unexpected residue: {diags:?}");
}

#[test]
fn shadowed_nested_block_param_does_not_suppress_model_inlining() {
    let (out, diags) = lower_and_emit_with_post_model(
        r#"
class PostFactory
  def build
    Post.create! do |record|
      File.tap { |record| record.name }
      record.title = "draft"
    end
  end
end
"#,
    );
    assert!(!out.contains("create!"), "shadowed inner param should not block inlining:\n{out}");
    assert!(out.contains("record = Post.new"), "{out}");
    assert!(out.contains("record.save"), "{out}");
    assert!(diags.is_empty(), "unexpected residue: {diags:?}");
}
