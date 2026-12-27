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

/// Whether a line of `rbs` is `signature`, whole: `Integer` is also the start of `Integer?`.
fn declares(rbs: &str, signature: &str) -> bool {
    rbs.lines().any(|line| line.trim() == signature)
}

#[test]
fn an_index_write_through_the_reader_keeps_the_class_bodys_object() {
    let rbs = rbs("require \"concurrent\"\nclass Store\n  @stores = Concurrent::Map.new\n\n  def self.stores\n    @stores\n  end\n\n  def self.put(name)\n    stores[name] = 1\n  end\nend\n");
    assert!(declares(&rbs, "def self.stores: () -> Concurrent::Map"), "{rbs}");
    assert!(!rbs.contains("Hash["), "{rbs}");
}

#[test]
fn a_class_body_hash_still_takes_the_writes() {
    let rbs = rbs("class Store\n  @stores = {}\n\n  def self.stores\n    @stores\n  end\n\n  def self.put(name)\n    stores[name.to_s] = 1\n  end\nend\n");
    assert!(declares(&rbs, "def self.stores: () -> Hash[String, Integer]"), "{rbs}");
}

/// The class body's ivar is the class object's: an instance reader of the same name reads an ivar no instance assigns.
#[test]
fn the_class_bodys_ivar_does_not_type_an_instance_reader() {
    let rbs = rbs("class Store\n  @value = 1\n\n  def self.value\n    @value\n  end\n\n  def value\n    @value\n  end\nend\n");
    assert!(declares(&rbs, "def self.value: () -> Integer"), "{rbs}");
    assert!(!rbs.contains("def value: () -> Integer"), "{rbs}");
}

/// An instance write of the same type is the instance's own: `initialize`'s `@value = 2` still types the instance reader.
#[test]
fn an_instance_write_of_the_class_bodys_type_still_types_the_instance_reader() {
    let rbs = rbs("class Store\n  @value = 1\n\n  def initialize\n    @value = 2\n  end\n\n  def value\n    @value\n  end\nend\n");
    assert!(declares(&rbs, "def value: () -> Integer"), "{rbs}");
}

/// The class body runs before any class method can be called, so what it assigns is never nil to a class-side
/// reader, `class << self; attr_reader` included (carrierwave's `AllowlistSafety.warned`).
#[test]
fn a_class_body_value_is_not_nilable_on_the_class_side() {
    let rbs = rbs("class Store\n  @warned = {}\n\n  class << self\n    attr_reader :warned\n  end\n\n  def self.warn(hazard)\n    warned[hazard.to_s] = true\n  end\nend\n");
    assert!(declares(&rbs, "def self.warned: () -> Hash[String, bool]"), "{rbs}");
}

/// `@value &&= 1` leaves an unset variable nil; `||=` sets it.
#[test]
fn a_class_body_and_assignment_does_not_set_the_value() {
    for (op, returns) in [("&&=", "Integer?"), ("||=", "Integer")] {
        let rbs = rbs(&format!("class Store\n  @value {op} 1\n\n  def self.value\n    @value\n  end\nend\n"));
        assert!(declares(&rbs, &format!("def self.value: () -> {returns}")), "{op}\n{rbs}");
    }
}

/// The class body may call the reader before it sets the variable: `EARLY` is nil.
#[test]
fn a_class_body_value_is_nilable_to_a_reader_the_body_calls_first() {
    let store = |body: &str| rbs(&format!("class Store\n  def self.value\n    @value\n  end\n\n{body}end\n"));
    let early = store("  EARLY = value\n  @value = 1\n");
    assert!(declares(&early, "def self.value: () -> Integer?"), "{early}");
    let late = store("  @value = 1\n  LATE = value\n");
    assert!(declares(&late, "def self.value: () -> Integer"), "{late}");
}

/// A subclass inherits the reader and not the variable: `Child.value` is nil.
#[test]
fn a_class_body_value_is_nilable_where_a_subclass_inherits_the_reader() {
    let rbs = rbs("class Store\n  @value = 1\n\n  def self.value\n    @value\n  end\nend\n\nclass Child < Store\nend\n");
    assert!(declares(&rbs, "def self.value: () -> Integer?"), "{rbs}");
}

/// An ivar only a class method writes may not have been written yet: nilable.
#[test]
fn a_class_methods_own_write_is_nilable() {
    let rbs = rbs("class Store\n  def self.load\n    @value = 1\n  end\n\n  def self.value\n    @value\n  end\nend\n");
    assert!(declares(&rbs, "def self.value: () -> Integer?"), "{rbs}");
}

/// An instance method's write is the instance's variable, not the class object's, and a class method's is not the
/// instance's.
#[test]
fn neither_sides_writes_reach_the_other() {
    let rbs = rbs("class Store\n  def self.load\n    @value = \"s\"\n  end\n\n  def self.value\n    @value\n  end\n\n  def fill\n    @value = 1\n  end\n\n  def value\n    @value\n  end\nend\n");
    assert!(declares(&rbs, "def self.value: () -> String?"), "{rbs}");
    assert!(declares(&rbs, "def value: () -> Integer?"), "{rbs}");
}

/// Only a call that may be this class's reads the variable early: not another class's method of the name. One in a
/// lambda, or on a constant that may hold the class, may be.
#[test]
fn a_class_body_value_is_set_for_a_reader_the_body_does_not_call() {
    let store = |body: &str| rbs(&format!("class Other\n  def self.value\n    \"other\"\n  end\nend\n\nclass Store\n  def self.value\n    @value\n  end\n\n{body}  @value = 1\nend\n"));
    for body in ["  EARLY = Other.value\n", "  @other = Other.value\n", "  ALIAS = self\n  EARLY = Other::ALIAS.value\n", "  ALIAS = self\n  EARLY = ::Other::ALIAS.value\n"] {
        let rbs = store(body);
        assert!(declares(&rbs, "def self.value: () -> Integer"), "{body}{rbs}");
    }
    for body in ["  EARLY = Store.value\n", "  EARLY = self.value\n", "  EARLY = -> { value }.call\n", "  EARLY = [1].map { value }\n", "  CALLBACK = -> { value }\n  EARLY = CALLBACK.call\n", "  @callback = proc { value }\n  EARLY = @callback.()\n", "  ALIAS = self\n  EARLY = ALIAS.value\n", "  ALIAS = self\n  EARLY = Store::ALIAS.value\n", "  CACHE = {}\n  CACHE[value] = 0\n", "  CACHE = {}\n  CACHE[value] ||= 0\n"] {
        let rbs = store(body);
        assert!(declares(&rbs, "def self.value: () -> Integer?"), "{body}{rbs}");
    }
}

/// A Concern sets the variable at its `include`, wherever its block is written: above in the same file, or in another.
#[test]
fn a_concerns_value_is_set_where_the_class_includes_it() {
    let concern = |indent: &str| format!("{indent}module Counted\n{indent}  extend ActiveSupport::Concern\n{indent}  included do\n{indent}    @value = 1\n{indent}  end\n{indent}end\n\n");
    let reader = "  def self.value\n    @value\n  end\n\n";
    for (outside, inside) in [(String::new(), concern("  ")), (concern(""), String::new())] {
        for (body, returns) in [("  EARLY = value\n  include Counted\n", "Integer?"), ("  include Counted\n  LATE = value\n", "Integer")] {
            let rbs = rbs(&format!("{outside}class Store\n{inside}{reader}{body}end\n"));
            assert!(declares(&rbs, &format!("def self.value: () -> {returns}")), "{outside}{inside}{body}{rbs}");
        }
    }
}
