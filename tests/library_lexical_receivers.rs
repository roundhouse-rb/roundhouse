use roundhouse::{rbs::print_ty, runtime_src::parse_library_with_rbs};

#[test]
fn runtime_class_receiver_uses_its_lexical_namespace() {
    let source = br#"
module A
  class Rows
    def self.names
      []
    end
    def entries
      Rows.names
    end
  end
end
class Rows
  def self.names
    0
  end
end
"#;
    let sig = r#"
module A
  class Rows
    def self.names: () -> Array[String]
    def entries: () -> Array[String]
  end
end
class Rows
  def self.names: () -> Integer
end
"#;
    let classes = parse_library_with_rbs(source, sig, "rows.rb").unwrap();
    let entries = classes
        .iter()
        .flat_map(|class| class.methods())
        .find(|method| method.name.as_str() == "entries")
        .unwrap();
    assert_eq!(print_ty(entries.body.ty.as_ref().unwrap()), "Array[String]");
}

#[test]
fn compact_declaration_uses_top_level_receiver() {
    let source = br#"
class A::Rows
    def self.names
      []
    end
    def entries
      Rows.names
    end
end
class Rows
  def self.names
    0
  end
end
"#;
    let sig = r#"
module A
  class Rows
    def self.names: () -> Array[String]
    def entries: () -> Array[String]
  end
end
class Rows
  def self.names: () -> Integer
end
"#;
    let classes = parse_library_with_rbs(source, sig, "rows.rb").unwrap();
    let entries = classes
        .iter()
        .flat_map(|class| class.methods())
        .find(|method| method.name.as_str() == "entries")
        .unwrap();
    assert_eq!(print_ty(entries.body.ty.as_ref().unwrap()), "Integer");
}

#[test]
fn repeated_compact_segment_is_not_the_innermost_class() {
    let source = br#"
module X
  module Y
    def self.names
      0
    end
  end
  class Y::Y
    def self.names
      []
    end
    def entries
      Y.names
    end
  end
end
"#;
    let sig = r#"
module X
  module Y
    def self.names: () -> Integer
    class Y
      def self.names: () -> Array[String]
      def entries: () -> Integer
    end
  end
end
"#;
    let classes = parse_library_with_rbs(source, sig, "rows.rb").unwrap();
    let entries = classes.iter().flat_map(|class| class.methods())
        .find(|method| method.name.as_str() == "entries").unwrap();
    // In this ambiguous case the new qualification must not force X::Y::Y.
    assert_ne!(print_ty(entries.body.ty.as_ref().unwrap()), "Array[String]");
}
