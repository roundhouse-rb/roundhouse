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
fn a_nested_generic_class_is_matched_by_its_trailing_path() {
    let out = emitted(
        &[
            (
                "app/services/outcome/holder.rb",
                "module Outcome\n  class Holder\n    extend T::Generic\n    Elem = type_member\n  end\nend\n",
            ),
            ("app/services/use.rb", "class Use\n  def run\n    Outcome::Holder[Integer].new\n  end\nend\n"),
        ],
        "use.rb",
    );
    assert!(out.contains("Outcome::Holder.new"), "{out}");
    assert!(!out.contains("Holder["), "{out}");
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
fn an_ambiguous_trailing_path_is_left_alone() {
    let out = emitted(
        &[
            ("app/services/a/holder.rb", "module A\n  class Holder\n    extend T::Generic\n    Elem = type_member\n  end\nend\n"),
            ("app/services/b/holder.rb", "module B\n  class Holder\n  end\nend\n"),
            // Inside `A`, so the bare name resolves; the suffix rule still matches both classes.
            ("app/services/a/use.rb", "module A\n  class Use\n    def run\n      Holder[Integer]\n    end\n  end\nend\n"),
        ],
        "a/use.rb",
    );
    assert!(out.contains("Holder[Integer]"), "{out}");
}

#[test]
fn a_core_bracket_call_is_not_mistaken_for_a_same_named_generic_class() {
    let out = emitted(
        &[
            ("app/services/coll/set.rb", "module Coll\n  class Set\n    extend T::Generic\n    Elem = type_member\n  end\nend\n"),
            ("app/services/types/hash.rb", "module Types\n  class Hash\n    extend T::Generic\n    Elem = type_member\n  end\nend\n"),
            (
                "app/services/use.rb",
                "require \"set\"\n\nclass Use\n  def ones\n    Set[1]\n  end\n\n  def rooted_ones\n    ::Set[1]\n  end\n\n  def pairs\n    Hash[[[1, 2]]]\n  end\nend\n",
            ),
        ],
        "use.rb",
    );
    assert!(out.contains("Set[1]"), "{out}");
    assert!(out.contains("::Set[1]"), "{out}");
    assert!(out.contains("Hash[[[1, 2]]]"), "{out}");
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
