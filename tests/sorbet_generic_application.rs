use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::emit::ruby;
use roundhouse::ingest::ingest_app_from_tree;

fn ingest(files: &[(&str, &str)]) -> roundhouse::App {
    let mut tree: HashMap<PathBuf, Vec<u8>> = [
        (
            "db/schema.rb",
            "ActiveRecord::Schema.define do\n  create_table \"gauges\", force: :cascade do |t|\n    t.string \"label\", null: false\n  end\nend\n",
        ),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\nend\n"),
        (
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        ),
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/gauges\", to: \"gauges#index\"\nend\n",
        ),
    ]
    .into_iter()
    .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
    .collect();
    for (p, c) in files {
        tree.insert(PathBuf::from(p), c.as_bytes().to_vec());
    }
    ingest_app_from_tree(tree).expect("ingest")
}

fn generic_flag(app: &roundhouse::App, name: &str) -> bool {
    app.library_classes
        .iter()
        .find(|lc| lc.name.0.as_str() == name)
        .unwrap_or_else(|| panic!("{name} is a library class"))
        .is_sorbet_generic
}

#[test]
fn extend_t_generic_marks_the_class() {
    let app = ingest(&[
        ("app/services/box.rb", "class Box\n  extend T::Generic\n  Elem = type_member\nend\n"),
        ("app/services/plain.rb", "class Plain\nend\n"),
    ]);
    assert!(generic_flag(&app, "Box"));
    assert!(!generic_flag(&app, "Plain"));
}

#[test]
fn only_t_generic_marks_the_class_and_a_leading_colon_is_fine() {
    let app = ingest(&[
        ("app/services/rooted.rb", "class Rooted\n  extend ::T::Generic\n  Elem = type_member\nend\n"),
        ("app/services/typed.rb", "class Typed\n  extend T::Sig\n  extend T::Helpers\nend\n"),
    ]);
    assert!(generic_flag(&app, "Rooted"));
    assert!(!generic_flag(&app, "Typed"));
}

/// Lower first, then diagnose: the order the CLI runs them in.
fn diagnostics_for(files: &[(&str, &str)]) -> Vec<String> {
    let mut app = ingest(files);
    let residue = roundhouse::session::analyze_and_lower(&mut app);
    residue
        .iter()
        .chain(roundhouse::analyze::diagnose(&app).iter())
        .map(roundhouse::diagnostic::Diagnostic::to_string)
        .collect()
}

fn emitted(files: &[(&str, &str)], file: &str) -> String {
    let mut app = ingest(files);
    roundhouse::session::analyze_and_lower(&mut app);
    ruby::emit_library(&app)
        .into_iter()
        .find(|f| f.path.display().to_string().ends_with(file))
        .map(|f| f.content)
        .unwrap_or_else(|| panic!("{file} is emitted"))
}

const BOX: &str = "class Box\n  extend T::Generic\n  Elem = type_member\n\n  def initialize(v)\n    @v = v\n  end\n\n  def value\n    @v\n  end\nend\n";

#[test]
fn generic_application_dispatches_to_the_class() {
    let files = [
        ("app/services/box.rb", BOX),
        ("app/services/use.rb", "class Use\n  def run = Box[Integer].new(1).value\nend\n"),
    ];
    let diags = diagnostics_for(&files);
    assert!(!diags.iter().any(|d| d.contains("`[]`")), "`Box[Integer]` must not dispatch `[]`; diagnostics = {diags:?}");
    let out = emitted(&files, "use.rb");
    assert!(out.contains("Box.new(1)"), "{out}");
    assert!(!out.contains("Box["), "{out}");
}

#[test]
fn a_subclass_of_a_generic_class_is_generic() {
    let out = emitted(
        &[
            ("app/services/base.rb", "class Base\n  extend T::Generic\n  Elem = type_member\nend\n"),
            ("app/services/ok.rb", "class Ok < Base\nend\n"),
            ("app/services/use.rb", "class Use\n  def run\n    Ok[Integer].new\n  end\nend\n"),
        ],
        "use.rb",
    );
    assert!(out.contains("Ok.new"), "{out}");
    assert!(!out.contains("Ok["), "{out}");
}

#[test]
fn a_nested_generic_class_is_found_from_outside_and_inside_its_namespace() {
    let files = [
        (
            "app/services/outcome/holder.rb",
            "module Outcome\n  class Holder\n    extend T::Generic\n    Elem = type_member\n  end\nend\n",
        ),
        ("app/services/use.rb", "class Use\n  def run\n    Outcome::Holder[Integer].new\n  end\n\n  def bare\n    Holder[Integer]\n  end\nend\n"),
        ("app/services/outcome/use.rb", "module Outcome\n  class Use\n    def run\n      Holder[Integer].new\n    end\n  end\nend\n"),
    ];
    let out = emitted(&files, "models/use.rb");
    assert!(out.contains("Outcome::Holder.new"), "{out}");
    assert!(!out.contains("Outcome::Holder["), "{out}");
    let inner = emitted(&files, "outcome/use.rb");
    assert!(inner.contains("Holder.new"), "{inner}");
    assert!(!inner.contains("Holder["), "{inner}");
    // Read before lowering: at the top level a bare `Holder` names no class, and lowering replaces such a read with a raise.
    let app = ingest(&files);
    assert!(is_index_send(&method_def(&app, "Use", "bare").body), "`Holder` outside `Outcome` resolves to nothing, so it stays a `[]` send");
}

#[test]
fn a_constant_initializer_is_rewritten() {
    let out = emitted(
        &[
            (
                "app/services/holder.rb",
                "class Holder\n  extend T::Generic\n  Elem = type_member\n\n  def initialize(v)\n    @v = v\n  end\nend\n",
            ),
            ("app/services/registry.rb", "class Registry\n  DEP = Holder[Integer].new(1)\nend\n"),
        ],
        "registry.rb",
    );
    assert!(out.contains("Holder.new(1)"), "{out}");
    assert!(!out.contains("Holder["), "{out}");
}

#[test]
fn a_non_generic_class_keeps_its_own_index_method() {
    let out = emitted(
        &[
            ("app/services/box.rb", BOX),
            ("app/services/settings.rb", "class Settings\n  def self.[](k)\n    k.to_s\n  end\nend\n"),
            ("app/services/use.rb", "class Use\n  def run\n    Settings[:mode]\n  end\nend\n"),
        ],
        "use.rb",
    );
    assert!(out.contains("Settings[:mode]"), "{out}");
}

#[test]
fn a_generic_class_with_its_own_index_method_is_left_alone() {
    let out = emitted(
        &[
            (
                "app/services/box.rb",
                "class Box\n  extend T::Generic\n  Elem = type_member\n\n  class << self\n    def [](k)\n      k\n    end\n  end\nend\n",
            ),
            ("app/services/use.rb", "class Use\n  def run\n    Box[:mode]\n  end\nend\n"),
        ],
        "use.rb",
    );
    assert!(out.contains("Box[:mode]"), "{out}");
}

#[test]
fn hash_and_set_brackets_are_untouched() {
    let out = emitted(
        &[
            ("app/services/box.rb", BOX),
            (
                "app/services/use.rb",
                "require \"set\"\n\nclass Use\n  def pairs\n    Hash[[[1, 2]]]\n  end\n\n  def ones\n    Set[1]\n  end\nend\n",
            ),
        ],
        "use.rb",
    );
    assert!(out.contains("Hash[[[1, 2]]]"), "{out}");
    assert!(out.contains("Set[1]"), "{out}");
}

#[test]
fn a_name_two_classes_share_resolves_from_the_call_site() {
    let files = [
        ("app/services/a/holder.rb", "module A\n  class Holder\n    extend T::Generic\n    Elem = type_member\n  end\nend\n"),
        ("app/services/b/holder.rb", "module B\n  class Holder\n  end\nend\n"),
        ("app/services/a/use.rb", "module A\n  class Use\n    def run\n      Holder[Integer]\n    end\n  end\nend\n"),
        ("app/services/b/use.rb", "module B\n  class Use\n    def run\n      Holder[Integer]\n    end\n  end\nend\n"),
        ("app/services/c/use.rb", "module C\n  class Use\n    def run\n      Holder[Integer]\n    end\n  end\nend\n"),
    ];
    let app = ingest(&files);
    // Inside `A`, `Holder` is the generic `A::Holder`.
    let a = &method_def(&app, "A::Use", "run").body;
    assert!(matches!(&*a.node, roundhouse::expr::ExprNode::Const { .. }), "{:?}", a.node);
    // Inside `B`, it is the plain `B::Holder`; inside `C`, no class at all.
    assert!(is_index_send(&method_def(&app, "B::Use", "run").body));
    assert!(is_index_send(&method_def(&app, "C::Use", "run").body));
}

#[test]
fn a_core_bracket_call_is_not_mistaken_for_a_same_named_generic_class() {
    let files = [
        ("app/services/coll/set.rb", "module Coll\n  class Set\n    extend T::Generic\n    Elem = type_member\n  end\nend\n"),
        ("app/services/types/hash.rb", "module Types\n  class Hash\n    extend T::Generic\n    Elem = type_member\n  end\nend\n"),
        (
            "app/services/use.rb",
            "require \"set\"\n\nclass Use\n  def ones\n    Set[1]\n  end\n\n  def rooted_ones\n    ::Set[1]\n  end\n\n  def pairs\n    Hash[[[1, 2]]]\n  end\nend\n",
        ),
        ("app/services/other/use.rb", "require \"set\"\n\nmodule Other\n  class Use\n    def ones\n      Set[1]\n    end\n  end\nend\n"),
        ("app/services/coll/use.rb", "module Coll\n  class Use\n    def ones\n      Set[1]\n    end\n  end\nend\n"),
    ];
    let out = emitted(&files, "models/use.rb");
    assert!(out.lines().any(|l| l.trim() == "Set[1]"), "{out}");
    assert!(out.lines().any(|l| l.trim() == "::Set[1]"), "{out}");
    assert!(out.contains("Hash[[[1, 2]]]"), "{out}");
    let other = emitted(&files, "other/use.rb");
    assert!(other.contains("Set[1]"), "{other}");
    // Inside `Coll`, Ruby's lookup finds `Coll::Set` before the core class.
    let app = ingest(&files);
    let coll = &method_def(&app, "Coll::Use", "ones").body;
    assert!(matches!(&*coll.node, roundhouse::expr::ExprNode::Const { .. }), "{:?}", coll.node);
}

#[test]
fn a_rooted_path_matches_only_the_exact_class() {
    let files = [
        ("app/services/a/holder.rb", "module A\n  class Holder\n    extend T::Generic\n    Elem = type_member\n  end\nend\n"),
        (
            "app/services/a/use.rb",
            "module A\n  class Use\n    def bare\n      ::Holder[Integer]\n    end\n\n    def full\n      ::A::Holder[Integer].new\n    end\n  end\nend\n",
        ),
    ];
    // Read before lowering: `::Holder` names no class, and lowering replaces such a read with a raise.
    let app = ingest(&files);
    let bare = app
        .library_classes
        .iter()
        .find(|lc| lc.name.0.as_str() == "A::Use")
        .and_then(|lc| lc.methods.iter().find(|m| m.name.as_str() == "bare"))
        .expect("A::Use#bare");
    assert!(
        matches!(&*bare.body.node, roundhouse::expr::ExprNode::Send { method, .. } if method.as_str() == "[]"),
        "`::Holder[Integer]` is not `A::Holder`, so it stays a `[]` send: {:?}",
        bare.body.node
    );
    let out = emitted(&files, "a/use.rb");
    assert!(out.contains("A::Holder.new"), "{out}");
    assert!(!out.contains("A::Holder[Integer]"), "{out}");
}

#[test]
fn a_parameter_default_is_rewritten() {
    let out = emitted(
        &[
            (
                "app/services/holder.rb",
                "class Holder\n  extend T::Generic\n  Elem = type_member\n\n  def initialize(v)\n    @v = v\n  end\nend\n",
            ),
            (
                "app/services/use.rb",
                "class Use\n  def initialize(dep: Holder[Integer].new(1))\n    @dep = dep\n  end\nend\n",
            ),
        ],
        "use.rb",
    );
    assert!(out.contains("Holder.new(1)"), "{out}");
    assert!(!out.contains("Holder["), "{out}");
}

const HOLDER: &str = "class Holder\n  extend T::Generic\n  Elem = type_member\n\n  def initialize(v)\n    @v = v\n  end\nend\n";

#[test]
fn a_generic_class_reopened_in_a_nested_file_is_rewritten() {
    let files = [
        ("app/services/holder.rb", HOLDER),
        // An outer opening that only wraps the nested class: a second `Holder` entry, still the same class.
        ("app/services/holder/strict.rb", "class Holder\n  class Strict < Holder\n  end\nend\n"),
        (
            "app/services/use.rb",
            "class Use\n  def plain\n    Holder[Integer].new(1)\n  end\n\n  def strict\n    Holder::Strict[String].new(\"x\")\n  end\nend\n",
        ),
    ];
    let out = emitted(&files, "use.rb");
    assert!(out.contains("Holder.new(1)"), "{out}");
    assert!(out.contains("Holder::Strict.new(\"x\")"), "{out}");
    assert!(!out.contains("Holder["), "{out}");
    assert!(!out.contains("Strict["), "{out}");
}

#[test]
fn an_index_method_in_another_opening_blocks_the_rewrite() {
    for (index_file, generic_file) in [
        ("app/services/holder.rb", "app/services/holder/generic.rb"),
        ("app/services/holder/index.rb", "app/services/holder.rb"),
    ] {
        let files = [
            (index_file, "class Holder\n  def self.[](k)\n    k\n  end\nend\n"),
            (generic_file, "class Holder\n  extend T::Generic\n  Elem = type_member\nend\n"),
            ("app/services/sub.rb", "class Sub < Holder\nend\n"),
            ("app/services/use.rb", "class Use\n  def own\n    Holder[Integer]\n  end\n\n  def inherited\n    Sub[Integer]\n  end\nend\n"),
        ];
        let app = ingest(&files);
        for method in ["own", "inherited"] {
            let body = &method_def(&app, "Use", method).body;
            assert!(
                matches!(&*body.node, roundhouse::expr::ExprNode::Send { method, .. } if method.as_str() == "[]"),
                "`[]` from {index_file} must keep Use#{method} a `[]` send: {:?}",
                body.node
            );
        }
    }
}

#[test]
fn a_class_body_call_and_a_model_method_are_rewritten() {
    let app = ingest(&[
        ("app/services/holder.rb", HOLDER),
        (
            "app/services/registry.rb",
            "class Registry\n  @default = Holder[Integer].new(1)\n  register Holder[String]\nend\n",
        ),
        ("app/models/gauge.rb", "class Gauge < ApplicationRecord\n  def holder\n    Holder[String].new(label)\n  end\nend\n"),
    ]);
    let registry = app.library_classes.iter().find(|lc| lc.name.0.as_str() == "Registry").expect("Registry");
    assert_eq!(registry.class_ivar_initializers.len(), 1, "{:?}", registry.class_ivar_initializers);
    assert_eq!(registry.unknown_calls.len(), 1, "{:?}", registry.unknown_calls);
    for e in registry.class_ivar_initializers.iter().chain(&registry.unknown_calls) {
        assert!(!mentions_index(e), "a class-body `Holder[...]` reads as `Holder`: {:?}", e.node);
    }
    let gauge = app.models.iter().find(|m| m.name.0.as_str() == "Gauge").expect("Gauge");
    let holder = gauge
        .body
        .iter()
        .find_map(|item| match item {
            roundhouse::dialect::ModelBodyItem::Method { method, .. } if method.name.as_str() == "holder" => Some(method),
            _ => None,
        })
        .expect("Gauge#holder");
    assert!(!mentions_index(&holder.body), "{:?}", holder.body.node);
    assert!(
        matches!(&*holder.body.node, roundhouse::expr::ExprNode::Send { recv: Some(r), method, .. }
            if method.as_str() == "new" && matches!(&*r.node, roundhouse::expr::ExprNode::Const { .. })),
        "{:?}",
        holder.body.node
    );
}

fn method_def<'a>(app: &'a roundhouse::App, class: &str, method: &str) -> &'a roundhouse::dialect::MethodDef {
    app.library_classes
        .iter()
        .filter(|lc| lc.name.0.as_str() == class)
        .flat_map(|lc| lc.methods.iter())
        .find(|m| m.name.as_str() == method)
        .unwrap_or_else(|| panic!("{class}#{method}"))
}

fn is_index_send(e: &roundhouse::expr::Expr) -> bool {
    matches!(&*e.node, roundhouse::expr::ExprNode::Send { method, .. } if method.as_str() == "[]")
}

fn mentions_index(e: &roundhouse::expr::Expr) -> bool {
    let here = matches!(&*e.node, roundhouse::expr::ExprNode::Send { method, .. } if method.as_str() == "[]");
    let mut found = here;
    e.node.for_each_child(&mut |c| found |= mentions_index(c));
    found
}

#[test]
fn a_top_level_match_an_ancestor_could_shadow_is_left_alone() {
    let app = ingest(&[
        ("app/services/holder.rb", HOLDER),
        ("app/services/base.rb", "class Base\n  class Holder\n  end\nend\n"),
        ("app/services/sub.rb", "class Sub < Base\n  def run\n    Holder[Integer]\n  end\nend\n"),
        ("app/services/use.rb", "class Use\n  def run\n    Holder[Integer]\n  end\nend\n"),
    ]);
    // Ruby reads `Base::Holder` through `Sub`'s ancestors before the top-level generic `Holder`.
    assert!(is_index_send(&method_def(&app, "Sub", "run").body));
    let plain = &method_def(&app, "Use", "run").body;
    assert!(matches!(&*plain.node, roundhouse::expr::ExprNode::Const { .. }), "{:?}", plain.node);
}

#[test]
fn a_superclass_two_scopes_could_answer_still_shadows() {
    let app = ingest(&[
        ("app/services/holder.rb", HOLDER),
        ("app/services/base.rb", "class Base\n  class Holder\n    def self.[](k) = k\n  end\nend\n"),
        ("app/services/a/base.rb", "module A\n  class Base\n  end\nend\n"),
        ("app/services/a/child.rb", "module A\n  class Child < ::Base\n    def run\n      Holder[1]\n    end\n  end\nend\n"),
    ]);
    // `class_parents` drops the `::`, so `A` and the top level could both answer `Base`; Ruby reads
    // `::Base::Holder` through `A::Child`'s ancestors before the top-level generic `Holder`.
    assert!(is_index_send(&method_def(&app, "A::Child", "run").body));
}

#[test]
fn a_generic_class_nested_in_a_superclass_is_found_through_the_ancestors() {
    let files = [
        (
            "app/services/base.rb",
            "class Base\n  class Box\n    extend T::Generic\n    Elem = type_member\n  end\n\n  module Outcome\n    class Holder\n      extend T::Generic\n      Elem = type_member\n    end\n  end\nend\n",
        ),
        ("app/services/mid.rb", "class Mid < Base\nend\n"),
        ("app/services/pkg/use.rb", "class Pkg::Use < Mid\n  def run\n    Box[Integer].new\n  end\n\n  def nested\n    Outcome::Holder[Integer].new\n  end\nend\n"),
        ("app/services/pkg.rb", "module Pkg\nend\n"),
    ];
    // Ruby reads `Box` and `Outcome` through `Pkg::Use`'s ancestors `Mid` and `Base`, before the top level.
    let out = emitted(&files, "pkg/use.rb");
    assert!(out.contains("Box.new"), "{out}");
    assert!(out.contains("Outcome::Holder.new"), "{out}");
    assert!(!out.contains("Box["), "{out}");
    assert!(!out.contains("Holder["), "{out}");
}
