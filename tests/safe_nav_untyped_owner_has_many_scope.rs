//! `Owner.find_by(...)&.gadgets&.recent` where the owner model includes a
//! module the tree does not define (a gem's concern).
//!
//! Such a model's finders have unknown ownership (the module may define
//! them), so the analysis leaves `Widget.find_by(...)` untyped. The
//! `&.` after the has_many reader binds it to a temporary, and
//! `errors_safe_nav` only folded that guard away for an owner typed as a
//! model: the scope stayed a call on the temporary, which holds the
//! reader's Array, and raised NoMethodError at run time. The reader
//! answers a collection, never nil, whatever the owner's static type, and
//! `scope_chain`'s seed arm resolves an untyped owner's has_many by its
//! name; the fold now does the same, so the chain lowers to the seeded
//! relation as it does for a typed owner.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::project::{target_files, BuildTarget};

const SCHEMA: &str = "ActiveRecord::Schema.define(version: 1) do\n  \
    create_table :widgets do |t|\n    t.string :name\n  end\n  \
    create_table :gizmos do |t|\n    t.string :name\n  end\n  \
    create_table :gadgets do |t|\n    t.integer :widget_id\n    t.string :kind\n  end\nend\n";

/// The emitted `widget_lookup.rb` for a library class whose `find` reads
/// `chain`, with `widget_head` as the first lines of the Widget model.
fn lookup_for(target: BuildTarget, widget_head: &str, chain: &str) -> String {
    lookup_with(target, widget_head, &format!("  def self.find(name)\n    {chain}\n  end\n"), &[])
}

/// `lookup_for` with the lookup class's whole body, and more files.
fn lookup_with(target: BuildTarget, widget_head: &str, lookup_body: &str, extra: &[(&str, &str)]) -> String {
    let mut tree: HashMap<PathBuf, Vec<u8>> = HashMap::new();
    tree.insert(PathBuf::from("db/schema.rb"), SCHEMA.as_bytes().to_vec());
    tree.insert(
        PathBuf::from("app/models/application_record.rb"),
        b"class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n".to_vec(),
    );
    tree.insert(
        PathBuf::from("app/models/widget.rb"),
        format!("class Widget < ApplicationRecord\n{widget_head}  has_many :gadgets\nend\n").into_bytes(),
    );
    tree.insert(
        PathBuf::from("app/models/gadget.rb"),
        b"class Gadget < ApplicationRecord\n  belongs_to :widget\n  scope :recent, -> { where(kind: \"new\") }\nend\n".to_vec(),
    );
    tree.insert(
        PathBuf::from("app/models/widget_lookup.rb"),
        format!("class WidgetLookup\n{lookup_body}end\n").into_bytes(),
    );
    for (path, src) in extra {
        tree.insert(PathBuf::from(path), src.as_bytes().to_vec());
    }
    tree.insert(PathBuf::from("config/routes.rb"), b"Rails.application.routes.draw do\nend\n".to_vec());
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);
    let files = target_files(&app, Path::new("fixtures/tiny-blog"), target).expect("emit");
    files
        .into_iter()
        .filter(|(p, _)| p.ends_with("widget_lookup.rb"))
        .map(|(_, c)| c)
        .collect::<Vec<_>>()
        .join("\n")
}

const SEEDED: &str = "Gadget.recent(ActiveRecord::Relation.new(Gadget).where(widget_id: ";

#[test]
fn a_scope_on_an_untyped_owners_has_many_is_seeded() {
    for chain in [
        "Widget.find_by(name: name)&.gadgets&.recent || Gadget.none",
        "widget = Widget.find_by(name: name)\n    widget&.gadgets&.recent",
        "Widget.find_by(name: name)&.gadgets&.where(kind: \"x\")",
    ] {
        for target in [BuildTarget::Ruby, BuildTarget::Spinel] {
            let src = lookup_for(target, "  include Searchable::Model\n", chain);
            let seeded = if chain.contains("where(") { "ActiveRecord::Relation.new(Gadget).where(widget_id: " } else { SEEDED };
            assert!(src.contains(seeded), "{target:?} {chain}:\n{src}");
            assert!(!src.contains(".gadgets) && __safe_nav"), "{target:?} {chain}:\n{src}");
        }
    }
}

/// The typed owner (no unknown module) was already folded; it still is.
#[test]
fn a_typed_owner_is_unchanged() {
    let src = lookup_for(BuildTarget::Ruby, "", "Widget.find_by(name: name)&.gadgets&.recent || Gadget.none");
    assert!(src.contains(SEEDED), "{src}");
}

/// A name no model declares as a has_many is no association read: its `&.` stays.
#[test]
fn an_unknown_reader_keeps_its_guard() {
    let src = lookup_for(BuildTarget::Ruby, "  include Searchable::Model\n", "Widget.find_by(name: name)&.gizmos&.recent");
    assert!(src.contains(".gizmos") && src.matches("if nil == (").count() == 2, "{src}");
    assert!(!src.contains("Relation.new(Gadget)"), "{src}");
}

/// An untyped owner that only shares the reader's name with a model's
/// has_many is no evidence the read is that association: a parameter
/// declared `untyped`, or a finder on a model that does not declare it
/// (whose own `gadgets` is a plain method), may answer nil, so the `&.`
/// after the read keeps its guard.
#[test]
fn an_owner_that_only_shares_the_name_keeps_its_guard() {
    let gizmo = "class Gizmo < ApplicationRecord\n  include Searchable::Model\n\n  def gadgets\n    nil\n  end\nend\n";
    let body = "  #: (untyped) -> untyped\n  def self.annotated(owner)\n    owner.gadgets&.upcase\n  end\n\n  \
        def self.find(name)\n    Gizmo.find_by(name: name)&.gadgets&.upcase\n  end\n";
    for target in [BuildTarget::Ruby, BuildTarget::Spinel] {
        let src = lookup_with(target, "", body, &[("app/models/gizmo.rb", gizmo)]);
        assert!(!src.contains("owner.gadgets.upcase"), "{target:?}:\n{src}");
        assert!(!src.contains(".gadgets.upcase"), "{target:?}:\n{src}");
    }
}
