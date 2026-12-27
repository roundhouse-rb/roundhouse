//! Which of two modules' methods a plain class or a model answers with, and where a hook's def stands (#2278).
//!
//! The answers are CRuby 4.0.9's with ActiveSupport 8.1.4, for the same modules and classes. Controllers are in
//! `concern_include_order`.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

use roundhouse::project::BuildTarget;

fn label(text: &str) -> String {
    format!("  def label\n    \"{text}\"\n  end\n")
}

fn hook(body: &str) -> String {
    format!("  extend ActiveSupport::Concern\n\n  included do\n{body}  end\n")
}

/// (module, its body)
fn modules() -> Vec<(&'static str, String)> {
    let concern = |body: &str| format!("  extend ActiveSupport::Concern\n\n{body}");
    let hook_label = |text: &str| hook(&format!("    def label\n      \"{text}\"\n    end\n"));
    let calls_super = "    def label\n      \"super:\" + super\n    end\n";
    vec![
        ("OrdA", label("a")),
        ("OrdB", label("b")),
        ("OrdC", label("c")),
        ("ConA", concern(&label("con a"))),
        ("ConB", concern(&label("con b"))),
        ("HookH", hook_label("h")),
        ("HookI", hook_label("i")),
        ("HookRe", hook_label("re")),
        ("HookReTwo", hook_label("re two")),
        ("SelfHook", hook_label("self").replace("  included do", "  self.included do")),
        ("HookReader", hook("    attr_reader :label\n")),
        ("HookSuper", hook(calls_super)),
        ("ReaderSuper", hook(&format!("    attr_reader :label\n{calls_super}"))),
        ("IncludesB", hook("    include OrdB\n")),
        ("IncludesAb", hook("    include OrdA, OrdB\n")),
        ("IncludesReTwo", hook("    include HookReTwo\n")),
        ("Bundle", concern("  include HookH\n")),
        ("BothCon", concern("  include ConA, ConB\n")),
        ("WrapArgs", "  include OrdA, OrdB\n".to_string()),
        ("WrapHook", "  include Bundle\n  include ConA\n".to_string()),
        ("SuperPlain", "  def label\n    \"plain:\" + super\n  end\n".to_string()),
        ("Prepended", concern("  prepended do\n    def label\n      \"prepended\"\n    end\n  end\n")),
    ]
}

/// (its name, the body of the class, Ruby's `label`)
const CASES: &[(&str, &str, &str)] = &[
    // [K, OrdA, OrdB]
    ("ArgsTwo", "  include OrdA, OrdB\n", "a"),
    // [K, WrapArgs, OrdA, OrdB]
    ("ArgsInModule", "  include WrapArgs\n", "a"),
    // [K, BothCon, ConA, ConB]
    ("ArgsInConcern", "  include BothCon\n", "con a"),
    ("Sent", "  include OrdA\n  send(:include, OrdB)\n", "b"),
    ("SentArgs", "  send :include, OrdA, OrdB\n", "a"),
    ("SentHook", "  self.send(:include, HookH)\n", "h"),
    // [K, OrdA, OrdB, IncludesAb]
    ("ArgsInHook", "  include IncludesAb\n", "a"),
    // [K, OrdC, OrdB, IncludesB]: the hook runs ahead of the arguments left of its module
    ("HookLast", "  include OrdB, OrdC, IncludesB\n", "c"),
    ("HookRight", "  include OrdC, IncludesB\n", "c"),
    ("HookThen", "  include IncludesB\n  include OrdC\n", "c"),
    ("HookThenAgain", "  include IncludesB\n  include OrdC\n  include OrdB\n", "c"),
    // The hook defines `label` on the class itself
    ("HookAhead", "  include HookH\n  include ConA\n", "h"),
    ("HookOfSelf", "  include SelfHook\n  include ConA\n", "self"),
    ("HookDeferred", "  include Bundle\n  include ConA\n", "h"),
    ("HookArgs", "  include HookH, HookI\n", "h"),
    // [K, WrapHook, ConA, Bundle, HookH]: the hook ran on WrapHook
    ("HookOnModule", "  include WrapHook\n", "h"),
    ("HookOfHook", "  include HookRe\n  include IncludesReTwo\n", "re two"),
    ("HookOfHookFirst", "  include IncludesReTwo\n  include HookRe\n", "re"),
    ("DefOverReader", "  include HookReader\n  include HookH\n", "h"),
    ("SuperPast", "  include HookSuper\n  include ConA\n", "super:con a"),
    ("SuperOnce", "  include ConA\n  include HookSuper\n", "super:con a"),
];

/// The same with a superclass: (its name, the superclass's body, its own, Ruby's `label`)
const CHILDREN: &[(&str, &str, &str, &str)] = &[
    // `prepend_features` skips a concern the superclass has: [K, ConB, Parent, ConA]
    ("PrependAgain", "  include ConA\n", "  prepend ConA\n  include ConB\n", "con b"),
    ("SuperOverReader", "  def label\n    \"base\"\n  end\n", "  include ReaderSuper\n", "super:base"),
];

/// `self.included do` is `included do`: its def is the model's own, ahead of a later concern's.
#[test]
fn a_model_runs_a_self_included_block() {
    let concern = |name: &str, body: &str| format!("module {name}\n  extend ActiveSupport::Concern\n\n{body}end\n");
    emit_and_run::real_blog()
        .write("app/models/concerns/self_hook.rb", &concern("SelfHook", "  self.included do\n    def label\n      \"self\"\n    end\n  end\n"))
        .write("app/models/concerns/con_a.rb", &concern("ConA", &label("con a")))
        .edit("app/models/article.rb", "class Article < ApplicationRecord\n", "class Article < ApplicationRecord\n  include SelfHook\n  include ConA\n")
        .run_ruby("raise Article.new.label unless Article.new.label == \"self\"\n")
        .assert_passes();
}

fn snake(name: &str) -> String {
    name.char_indices().map(|(i, c)| if i > 0 && c.is_uppercase() { format!("_{}", c.to_lowercase()) } else { c.to_lowercase().to_string() }).collect()
}

fn with_modules() -> emit_and_run::Overlay {
    let mut app = emit_and_run::real_blog();
    for (name, body) in modules() {
        let reopened = if name.starts_with("HookRe") && name != "HookReader" { format!("\nmodule {name}\n{}end\n", label("ordinary")) } else { String::new() };
        app = app.write(&format!("app/models/concerns/{}.rb", snake(name)), &format!("module {name}\n{body}end\n{reopened}"));
    }
    app
}

fn asserts(rows: impl Iterator<Item = (String, String)>) -> String {
    let checks: String = rows.map(|(class, want)| format!("got = {class}.new.label\nwrong << [{class:?}, got, {want:?}] unless got == {want:?}\n")).collect();
    format!("wrong = []\n{checks}raise wrong.inspect unless wrong.empty?\n")
}

#[test]
fn a_plain_class_answers_with_the_method_ruby_finds() {
    let mut app = with_modules();
    for (name, body, _) in CASES {
        app = app.write(&format!("app/models/{}.rb", snake(name)), &format!("class {name}\n{body}end\n"));
    }
    for (name, parent, body, _) in CHILDREN {
        app = app
            .write(&format!("app/models/{}_parent.rb", snake(name)), &format!("class {name}Parent\n{parent}end\n"))
            .write(&format!("app/models/{}.rb", snake(name)), &format!("class {name} < {name}Parent\n{body}end\n"));
    }
    let rows = CASES.iter().map(|(name, _, want)| (name, want)).chain(CHILDREN.iter().map(|(name, _, _, want)| (name, want)));
    app.run_ruby(&asserts(rows.map(|(name, want)| (name.to_string(), want.to_string())))).assert_passes();
}

fn models() -> emit_and_run::Overlay {
    let mut app = with_modules();
    let mut tables = String::new();
    for (name, body, _) in CASES {
        app = app.write(&format!("app/models/{}_row.rb", snake(name)), &format!("class {name}Row < ApplicationRecord\n{body}end\n"));
        tables.push_str(&format!("  create_table \"{}_rows\", force: :cascade do |t|\n    t.string \"title\"\n  end\n\n", snake(name)));
    }
    app.edit("db/schema.rb", "  create_table \"articles\"", &format!("{tables}  create_table \"articles\""))
}

#[test]
fn a_model_answers_with_the_method_ruby_finds() {
    models().run_ruby(&asserts(CASES.iter().map(|(name, _, want)| (format!("{name}Row"), want.to_string())))).assert_passes();
}

/// A strict target's model has the method written on it.
#[test]
fn a_strict_models_copy_is_the_method_ruby_finds() {
    let signatures: String = modules().iter().map(|(name, _)| format!("module {name}\n  def label: () -> String\nend\n")).collect();
    let (emitted, errors) = models().write("sig/app/models/order.rbs", &signatures).emit(BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:#?}");
    let source = std::fs::read_to_string(emitted.join("app/v2/models.py")).expect("the emitted models");
    for (name, _, want) in CASES.iter().filter(|(_, _, want)| !want.contains(':')) {
        let class = source.split(&format!("class {name}Row(")).nth(1).unwrap_or_else(|| panic!("no {name}Row"));
        let class = class.split("\nclass ").next().unwrap_or_default();
        let answer = class.split("def label(self)").nth(1).and_then(|m| m.split('"').nth(1));
        assert_eq!(answer, Some(*want), "{name}: {class}");
    }
}

/// A module the superclass has already is not put ahead of the superclass's own method.
#[test]
fn a_strict_class_may_repeat_its_superclasss_include() {
    let parent = "class KBase\n  include OrdA\n\n  def label\n    \"base\"\n  end\nend\n";
    let (_, errors) = with_modules()
        .write("app/models/k_base.rb", parent)
        .write("app/models/k.rb", "class K < KBase\n  include OrdA\nend\n")
        .emit(BuildTarget::Typescript);
    assert!(!errors.iter().any(|e| e.contains("stands ahead")), "{errors:#?}");
}

/// `private` in a `self.included do` block covers the defs under it, as in `included do`.
#[test]
fn a_self_included_blocks_private_def_is_private() {
    for block in ["included do", "self.included do"] {
        with_modules()
            .write(
                "app/models/concerns/hidden.rb",
                &format!("module Hidden\n  extend ActiveSupport::Concern\n\n  {block}\n    def open_label\n      secret\n    end\n\n    private\n\n    def secret\n      \"s\"\n    end\n  end\nend\n"),
            )
            .write("app/models/k.rb", "class K\n  include Hidden\nend\n")
            .write("app/models/k_row.rb", "class KRow < ApplicationRecord\n  self.table_name = \"articles\"\n  include Hidden\nend\n")
            .run_ruby("[K, KRow].each do |k|\n  raise k.name unless k.new.open_label == \"s\"\n  raise \"#{k}#secret is public\" if k.new.respond_to?(:secret)\nend\n")
            .assert_passes();
    }
}

/// What the emitted module would answer instead of Ruby's method, each with the words of its error.
#[test]
fn a_def_that_cannot_stand_where_ruby_has_it_is_refused() {
    let refused = [
        ("a prepend does not run", "  prepend HookH\n  include ConA\n"),
        ("only a model's is carried", "  prepend Prepended\n"),
        ("which `K`'s own replaced", "  include OrdA\n  include HookH\n\n  def label\n    \"own:\" + super\n  end\n"),
        ("reaches the copy `HookSuper` holds", "  include HookSuper\n  include SuperPlain\n"),
    ];
    for (words, body) in refused {
        let (_, errors) = with_modules().write("app/models/k.rb", &format!("class K\n{body}end\n")).emit(BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains(words)), "{words}: {errors:#?}");
    }
}

/// A concern's hook runs on the plain module that includes it: the last of its def and the module's own stands.
#[test]
fn a_modules_own_def_stands_by_its_place_beside_the_include() {
    let wrap = |body: &str| format!("module OwnWrap\n{body}end\n");
    for (body, want) in [
        ("  include HookH\n\n  def label\n    \"own\"\n  end\n", "own"),
        ("  def label\n    \"own\"\n  end\n\n  include HookH\n", "h"),
    ] {
        with_modules()
            .write("app/models/concerns/own_wrap.rb", &wrap(body))
            .write("app/models/k.rb", "class K\n  include OwnWrap\nend\n")
            .run_ruby(&asserts(std::iter::once(("K".to_string(), want.to_string()))))
            .assert_passes();
    }
}

/// A strict target makes no copy for a plain class: what a module's method would stand ahead of is reported.
#[test]
fn a_strict_class_reports_the_module_method_it_passes_over() {
    let base = "class KBase\n  def label\n    \"base\"\n  end\nend\n";
    for (words, class) in [
        ("`OrdA`'s `label` stands ahead of `K`'s", format!("class K\n  prepend OrdA\n\n{}end\n", label("own"))),
        ("stands ahead of the one `K` inherits", "class K < KBase\n  include OrdA\nend\n".to_string()),
    ] {
        let (_, errors) = with_modules().write("app/models/k_base.rb", base).write("app/models/k.rb", &class).emit(BuildTarget::Typescript);
        assert!(errors.iter().any(|e| e.contains(words)), "{words}: {errors:#?}");
    }
}
