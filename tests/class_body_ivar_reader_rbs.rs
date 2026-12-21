//! A class-side reader of an ivar the class body assigns (`@stores = Concurrent::Map.new`, aasm's
//! `StateMachineStore`) answers what the body assigned. An index write through the reader
//! (`stores[name] = v`) is a call of the object's own `[]=`, not evidence the ivar is a Hash: Spinel
//! refuses a seed declaring the reader's return `Hash[...]` when the body stores the runtime's
//! `Concurrent::Map`.
use std::path::PathBuf;

fn rbs(source: &str) -> String {
    let tree = [
        ("db/schema.rb", "ActiveRecord::Schema.define do\nend\n"),
        ("app/services/store.rb", source),
    ].into_iter().map(|(p, s)| (PathBuf::from(p), s.as_bytes().to_vec())).collect();
    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).unwrap();
    roundhouse::session::analyze_and_lower(&mut app);
    roundhouse::emit::ruby::emit_library(&app).into_iter()
        .filter(|f| f.path.extension().is_some_and(|e| e == "rbs"))
        .map(|f| f.content).collect::<Vec<_>>().join("\n")
}

#[test]
fn an_index_write_through_the_reader_keeps_the_class_bodys_object() {
    let rbs = rbs("require \"concurrent\"\nclass Store\n  @stores = Concurrent::Map.new\n\n  def self.stores\n    @stores\n  end\n\n  def self.put(name)\n    stores[name] = 1\n  end\nend\n");
    assert!(rbs.contains("def self.stores: () -> Concurrent::Map"), "{rbs}");
    assert!(!rbs.contains("Hash["), "{rbs}");
}

#[test]
fn a_class_body_hash_still_takes_the_writes() {
    let rbs = rbs("class Store\n  @stores = {}\n\n  def self.stores\n    @stores\n  end\n\n  def self.put(name)\n    stores[name.to_s] = 1\n  end\nend\n");
    assert!(rbs.contains("def self.stores: () -> Hash[String, Integer]"), "{rbs}");
}

/// The class body's ivar is the class object's: an instance reader of the same name reads an ivar no instance assigns.
#[test]
fn the_class_bodys_ivar_does_not_type_an_instance_reader() {
    let rbs = rbs("class Store\n  @value = 1\n\n  def self.value\n    @value\n  end\n\n  def value\n    @value\n  end\nend\n");
    assert!(rbs.contains("def self.value: () -> Integer"), "{rbs}");
    assert!(!rbs.contains("def value: () -> Integer"), "{rbs}");
}

/// An instance write of the same type is the instance's own: `initialize`'s `@value = 2` still types the instance reader.
#[test]
fn an_instance_write_of_the_class_bodys_type_still_types_the_instance_reader() {
    let rbs = rbs("class Store\n  @value = 1\n\n  def initialize\n    @value = 2\n  end\n\n  def value\n    @value\n  end\nend\n");
    assert!(rbs.contains("def value: () -> Integer"), "{rbs}");
}
