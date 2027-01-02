//! What a file runs as it loads beside its classes, and forms a class's own text lost.

use roundhouse::build_target::BuildTarget;

fn app() -> super::emit_and_run::Overlay {
    super::emit_and_run::empty_app()
        .write(
            "app/models/shop.rb",
            r#"module Shop
  class StandardError < ::StandardError
  end

  class Registry
    def self.all = (@all ||= {})

    def self.add(name, klass)
      all[name] = klass
    end
  end

  class Apple
    def taste = "sweet"
  end

  Registry.add("apple", Apple)
end
"#,
        )
        // Below `StandardError` of its own: the core one is still what an early class names.
        .write("app/models/shop/early.rb", "class Shop::Early < StandardError\nend\n")
        .write("app/models/shop_pear.rb", "class ShopPear\n  def taste = \"mild\"\nend\n\nShop::Registry.add(\"pear\", ShopPear)\n")
        .write(
            "app/models/shelf.rb",
            r#"class Shelf
  class << self
    attr_accessor :labels
    Shelf.labels = ["top"]
    private :labels=
  end

  def initialize
    @rows = []
  end

  def add(row)
    @rows << row
  end

  def trim
    last = @rows.last
    if last.is_a?(String)
      last.rstrip!
      last << "." unless last.empty?
    end
    @rows
  end
end
"#,
        )
        .write(
            "app/models/built.rb",
            "class Built\n  class << self\n    def build(name) = new(name)\n\n    private :new\n  end\n\n  def initialize(name)\n    @name = name\n  end\n\n  def show = \"#{self.class} #{@name}\"\nend\n",
        )
        // Indexed as a Hash is, by the callers alone.
        .write(
            "app/models/tags.rb",
            r#"class Tags
  class Names
    def initialize = @held = {}
    def [](name) = @held[name]
    def []=(name, tag)
      @held[name] = tag
    end
  end

  class << self
    attr_accessor :named

    def add(name, tag)
      named[name] = tag
    end
  end
  self.named = Names.new
end
"#,
        )
        .write("app/models/built_loud.rb", "class BuiltLoud < Built\n  def show = super + \"!\"\nend\n")
}

const SCRIPT: &str = r#"puts Shop::Registry.all.keys.sort.join(",")
puts Shop::Registry.all["pear"].new.taste
puts Shop::Registry.all["apple"].new.taste
puts Shop::Early.superclass
puts Shelf.labels.inspect
shelf = Shelf.new
shelf.add(+"milk  ")
puts shelf.trim.inspect
puts Built.build("a").show
puts BuiltLoud.build("b").show
Tags.add("a", 1)
puts Tags.named["a"]
"#;
const EXPECTED: &str = "apple,pear\nmild\nsweet\nStandardError\n[\"top\"]\n[\"milk.\"]\nBuilt a\nBuiltLoud b!\n1\n";

#[test]
fn a_call_beside_a_class_runs_as_its_file_loads() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout, EXPECTED, "{}", run.stderr);
}

#[test]
fn a_call_beside_a_class_is_the_spinel_trees_too() {
    let (tree, errors) = app().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let pear = std::fs::read_to_string(tree.join("app/models/shop_pear.rb")).unwrap();
    assert!(pear.contains("Shop::Registry.add(\"pear\", ShopPear)"), "{pear}");
    let tags = std::fs::read_to_string(tree.join("app/models/tags.rbs")).unwrap();
    assert!(tags.contains("def self.named: () -> Tags::Names?"), "{tags}");
}
