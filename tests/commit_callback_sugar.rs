//! `after_create_commit :method` — the SYMBOL form of Rails' per-lifecycle
//! commit-callback sugar.
//!
//! Only the BLOCK form was ever recognized (`BLOCK_CALLBACK_HOOKS`); the
//! symbol form fell through to `Unknown`, so the declaration was DROPPED.
//! The target method still emitted, and nothing ever called it —
//! campfire's `User` never granted membership to the open rooms, and
//! `Message::Searchable` never wrote a row to its search index. Both
//! failed silently, which is what kept it hidden.
//!
//! `after_save_commit` gets its own hook rather than an `on:` because it
//! spans TWO lifecycle events; mapping it onto the bare `after_commit`
//! would also fire it on destroy, the one event Rails excludes.

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::emit::ruby;
use roundhouse::ingest::ingest_app_from_tree;

fn tree(files: &[(&str, &str)]) -> HashMap<PathBuf, Vec<u8>> {
    files
        .iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect()
}

fn thing_src() -> String {
    let app = ingest_app_from_tree(tree(&[
        (
            "db/schema.rb",
            r#"ActiveRecord::Schema.define do
  create_table "things", force: :cascade do |t|
    t.string "name", null: false
  end
end
"#,
        ),
        (
            "app/models/thing.rb",
            r#"class Thing < ApplicationRecord
  after_create_commit  :on_create
  after_update_commit  :on_update
  after_destroy_commit :on_destroy
  after_save_commit    :on_save

  def on_create; end
  def on_update; end
  def on_destroy; end
  def on_save; end
end
"#,
        ),
    ]))
    .expect("ingest callback app");
    let files = ruby::emit_lowered_models(&app);
    files
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("thing.rb"))
        .map(|f| f.content.clone())
        .expect("thing.rb")
}

/// Each spelling lands in the runtime hook of each lifecycle it fires on, which `save_after_validation` / `destroy`
/// fire: `after_save_commit` in create's and update's, beside the sugar of the same lifecycle in declared order.
#[test]
fn each_sugar_spelling_lands_in_its_lifecycles_hooks() {
    let src = thing_src();
    let body = |hook: &str| {
        let needle = format!("def {hook}");
        let idx = src.find(&needle).unwrap_or_else(|| panic!("expected `{needle}`:\n{src}"));
        let rest = &src[idx..];
        rest[..rest.find("\n  end").unwrap_or(rest.len())].to_string()
    };
    for (hook, calls) in [
        ("after_create_commit", &["on_create", "on_save"][..]),
        ("after_update_commit", &["on_update", "on_save"][..]),
        ("after_destroy_commit", &["on_destroy"][..]),
    ] {
        let body = body(hook);
        let at: Vec<usize> = calls.iter().map(|c| body.find(c).unwrap_or_else(|| panic!("`{hook}` must call `{c}`:\n{body}"))).collect();
        assert!(at.windows(2).all(|w| w[0] < w[1]), "`{hook}` calls out of declared order:\n{body}");
        assert!(calls.len() == 2 || !body.contains("on_save"), "`{hook}` must not call `on_save`:\n{body}");
    }
    assert!(!src.contains("def after_save_commit"), "{src}");
}

/// `after_save_commit` must NOT collapse onto the bare `after_commit`
/// hook — the runtime fires that one on destroy too.
#[test]
fn after_save_commit_does_not_become_after_commit() {
    let src = thing_src();
    assert!(
        !src.contains("def after_commit"),
        "no bare after_commit override was declared:\n{src}"
    );
}

fn lambda_thing_src(decl: &str) -> String {
    let model = format!(
        "class Thing < ApplicationRecord\n  {decl}\n\n  def on_create; end\nend\n"
    );
    let app = ingest_app_from_tree(tree(&[
        (
            "db/schema.rb",
            r#"ActiveRecord::Schema.define do
  create_table "things", force: :cascade do |t|
    t.string "name", null: false
  end
end
"#,
        ),
        ("app/models/thing.rb", &model),
    ]))
    .expect("ingest callback app");
    let files = ruby::emit_lowered_models(&app);
    files
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("thing.rb"))
        .map(|f| f.content.clone())
        .expect("thing.rb")
}

/// Rails means the same thing by a BLOCK and a zero-arity LAMBDA
/// ARGUMENT, and campfire's `Message` writes the second
/// (`after_create_commit -> { room.receive(self) }`). Matching only the
/// block form dropped the declaration silently.
#[test]
fn a_zero_arity_lambda_argument_is_the_block_form() {
    let src = lambda_thing_src("after_create_commit -> { on_create }");
    assert!(
        src.contains("def after_create_commit"),
        "the lambda-argument spelling must fold:\n{src}"
    );
    // The body is its own method, which the hook calls: inlined, a `next` in it would skip the hook's later callbacks.
    let body = |def: &str| {
        let idx = src.find(def).unwrap_or_else(|| panic!("expected `{def}`:\n{src}"));
        src[idx..idx + src[idx..].find("\n  end").unwrap_or(src.len() - idx)].to_string()
    };
    assert!(body("def after_create_commit").contains("__commit_callback_thing_0"), "{src}");
    assert!(body("def __commit_callback_thing_0").contains("on_create"), "the hook must run the lambda's body:\n{src}");
}

/// A lambda WITH PARAMETERS declines: Rails `instance_exec`s the
/// zero-arity form (so `self` is the record) but passes the record as
/// an ARGUMENT to this one and leaves `self` as the declaring context.
/// Splicing its body into a hook method would bind `self` wrong.
#[test]
fn a_lambda_with_parameters_still_declines() {
    let src = lambda_thing_src("after_create_commit ->(record) { record.on_create }");
    assert!(
        !src.contains("def after_create_commit"),
        "an arity-1 lambda must not fold:\n{src}"
    );
}

/// Whether `config/application.rb` makes Rails run the app's transaction callbacks in reverse declared order.
fn reversed_under(application: &str) -> bool {
    let app = ingest_app_from_tree(tree(&[
        ("config/application.rb", application),
        (
            "db/schema.rb",
            "ActiveRecord::Schema.define do\n  create_table \"things\", force: :cascade do |t|\n    t.string \"name\"\n  end\nend\n",
        ),
        ("app/models/thing.rb", "class Thing < ApplicationRecord\nend\n"),
    ]))
    .expect("ingest");
    app.models.iter().find(|m| m.name.0.as_str() == "Thing").expect("Thing").commit_callbacks_reversed
}

/// `load_defaults` before 7.1 reverses; a setting read in source order overrides it, and `config.x.…` is not the setting.
#[test]
fn the_reverse_order_follows_load_defaults_and_the_setting_in_source_order() {
    let app = |body: &str| format!("module Blog\n  class Application < Rails::Application\n{body}  end\nend\n");
    assert!(!reversed_under(&app("    config.load_defaults 8.1\n")));
    assert!(reversed_under(&app("    config.load_defaults 7.0\n")));
    assert!(reversed_under(&app(
        "    config.load_defaults 8.1\n    config.active_record.run_after_transaction_callbacks_in_order_defined = false\n"
    )));
    assert!(!reversed_under(&app(
        "    config.active_record.run_after_transaction_callbacks_in_order_defined = false\n    config.load_defaults 8.1\n"
    )));
    assert!(reversed_under(&app(
        "    config.load_defaults 7.0\n    config.x.active_record.run_after_transaction_callbacks_in_order_defined = true\n"
    )));
    assert!(!reversed_under(&app(
        "    config.active_record.run_after_transaction_callbacks_in_order_defined = true\n    config.load_defaults 7.0\n"
    )));
}

/// A block's helper takes a name no method of the model holds, even one the model writes with the next number.
#[test]
fn a_block_helper_skips_a_name_the_model_already_defines() {
    let src = lambda_thing_src("after_create_commit -> { on_create }\n  def __commit_callback_thing_0; end\n  def __commit_callback_thing_1; end");
    let hook = src.split("def after_create_commit").nth(1).expect("hook").split("\n  end").next().unwrap();
    assert!(hook.contains("__commit_callback_thing_2"), "{src}");
}
