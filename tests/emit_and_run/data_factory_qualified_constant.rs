//! `Selection::LEVELS = %w[…].freeze` below the module's own
//! `Selection = Data.define(…) do … end` is a constant of that class. It
//! read as a second opening of the class, and the factory was refused
//! ("no class reopening or subclassing"). A Ruby gem's `ModelSelection`
//! did this.

use super::emit_and_run;
use roundhouse::project::BuildTarget;

const KIT: &str = r#"module Kit
  Selection = Data.define(:model, :level) do
    def initialize(model:, level: "off")
      super
    end

    def known? = Selection::LEVELS.include?(level)
  end

  Selection::LEVELS = %w[off low high].freeze
  Selection::LIMIT = 3
end
"#;

const ASSERTIONS: &str = r#"got = [Kit::Selection.new(model: "a").known?, Kit::Selection.new(model: "a", level: "x").known?, Kit::Selection::LEVELS, Kit::Selection::LIMIT]
raise got.inspect unless got == [true, false, ["off", "low", "high"], 3]
raise "thawed" unless Kit::Selection::LEVELS.frozen?
raise "on the owner" if Kit.const_defined?(:LEVELS, false)
puts "qualified constant passed"
"#;

#[test]
fn a_qualified_constant_below_a_data_factory_is_the_factory_s() {
    emit_and_run::real_blog().write("app/lib/kit.rb", KIT).run_ruby(ASSERTIONS).assert_passes();
}

/// A computed value may run code between the two writes, and a name
/// written twice is a redefinition: both stay reported.
#[test]
fn other_qualified_writes_stay_reported() {
    for write in ["Selection::NONE = Selection.new(model: 1)", "Selection::N = 1\n  Selection::N = 2", "BEFORE = Selection.const_defined?(:N, false)\n  Selection::N = 1"] {
        let source = format!("module Kit\n  Selection = Data.define(:model) do\n    def shown = model.to_s\n  end\n  {write}\nend\n");
        let (_, errors) = emit_and_run::real_blog().write("app/lib/kit.rb", &source).emit(BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("Data.define")), "{write}: {errors:#?}");
    }
}

/// Code between the two writes may look for the constant, wherever the file
/// has it: the write is not moved above it.
#[test]
fn a_write_below_code_that_could_look_for_it_stays_reported() {
    for between in [
        "@before = Selection.const_defined?(:N, false)",
        "class Other\n    BEFORE = Selection.const_defined?(:N, false)\n  end",
        "class Other\n    @before = Selection.const_defined?(:N, false)\n  end",
    ] {
        let source = format!("module Kit\n  Selection = Data.define(:a) do\n    def shown = a\n  end\n  {between}\n  Selection::N = 1\n  def self.before = @before\nend\n");
        let (_, errors) = emit_and_run::real_blog().write("app/lib/kit.rb", &source).emit(BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("Data.define")), "{between}: {errors:#?}");
    }
    let source = "module Kit\n  Selection = Data.define(:a) do\n    def shown = a\n  end\n  @label = \"kit\"\n  Selection::N = 1\n  def self.label = @label\nend\n";
    emit_and_run::real_blog().write("app/lib/kit.rb", source)
        .run_ruby("raise unless Kit::Selection::N == 1 && Kit.label == \"kit\"\nputs \"PASS\"\n").assert_passes();
}

const FACTORY: &str = "Selection = Data.define(:a) do\n    def shown = a\n  end\n";

/// `Selection` in `Outer::Inner` names the inner class: the outer one,
/// which the same path could name, gets nothing.
#[test]
fn a_qualified_write_goes_to_the_innermost_factory_alone() {
    let source = format!("module Outer\n  {FACTORY}  module Inner\n  {FACTORY}  Selection::LIMIT = 3\n  end\nend\n");
    emit_and_run::real_blog().write("app/lib/outer.rb", &source)
        .run_ruby("raise unless Outer::Inner::Selection::LIMIT == 3\nraise \"on the outer\" if Outer::Selection.const_defined?(:LIMIT, false)\nputs \"PASS\"\n")
        .assert_passes();
}

/// With no `Selection` of its own, `Outer::Inner` names the outer factory.
#[test]
fn a_write_from_an_inner_namespace_reaches_the_outer_factory() {
    let source = format!("module Outer\n  {FACTORY}  module Inner\n    Selection::LIMIT = 3\n    def self.limit = Selection::LIMIT\n  end\nend\n");
    emit_and_run::real_blog().write("app/lib/outer.rb", &source)
        .run_ruby("raise unless Outer::Selection::LIMIT == 3 && Outer::Inner.limit == 3 && Outer::Selection.new(a: 1).shown == 1\nputs \"PASS\"\n")
        .assert_passes();
}

/// Unless another file gives `Outer::Inner` one: the outer factory must not
/// take the constant then.
#[test]
fn an_inner_class_from_another_file_keeps_the_write_from_the_outer_factory() {
    let source = format!("module Outer\n  {FACTORY}  module Inner\n    Selection::LIMIT = 3\n  end\nend\n");
    let (emitted, errors) = emit_and_run::real_blog()
        .write("app/lib/outer.rb", &source)
        .write("app/lib/outer/inner/selection.rb", "module Outer\n  module Inner\n    class Selection\n      def label = \"inner\"\n    end\n  end\nend\n")
        .emit(BuildTarget::Ruby);
    let outer = std::fs::read_to_string(emitted.join("app/models/outer.rb")).expect("outer.rb");
    assert!(!outer.contains("  Selection::LIMIT"), "{errors:#?}\n{outer}");
}
