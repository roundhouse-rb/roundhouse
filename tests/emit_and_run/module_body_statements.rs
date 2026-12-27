//! A module body that defines a class and then runs statements on
//! constants (a call chain on a constant it just assigned, a constant
//! built from the class above) keeps those statements and runs them with
//! the class already defined, as Ruby runs the module body in order.
//! The expected values are ActiveRecord 8.1.4's answers.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/palette.rb", r##"module Palette
  class Swatch
    attr_reader :name

    def initialize(name)
      @name = name
    end
  end

  SWATCHES = []
  SWATCHES.push(Swatch.new("teal"))
  SWATCHES.concat(%w[rust sand].map { |n| Swatch.new(n) })
  DEFAULT = SWATCHES.first
  NAMES = SWATCHES.map(&:name).freeze

  TALLY = { seen: 1 }
  TALLY[:teal] ||= 1
  TALLY[:teal] ||= 5
  TALLY[:seen] += 1
  TALLY[:seen] &&= TALLY[:seen] * 10
  TALLY[:gone] &&= 1
end
"##)
        .write("app/services/register.rb", r##"class Register
  def self.first_key = "rust"

  SEEN = {}
  SEEN[first_key] ||= 1
  SEEN[first_key] += 2
end
"##)
        .write("app/models/probe.rb", r##"module Probe
  def self.check(label, ok)
    raise "#{label} differs from Rails" unless ok
  end

  def self.run
    # Rails: ["teal", "rust", "sand"], "teal", true
    check("statements on a constant", Palette::SWATCHES.map(&:name) == %w[teal rust sand])
    check("constant from the class", Palette::DEFAULT.name == "teal")
    check("derived constant", Palette::NAMES == %w[teal rust sand] && Palette::NAMES.frozen?)
    # Ruby: {seen: 20, teal: 1}, {"rust" => 3}
    check("compound writes on a module's constant", Palette::TALLY == { seen: 20, teal: 1 })
    check("compound writes on a class's constant", Register::SEEN == { "rust" => 3 })
  end
end
"##)
}

const SCRIPT: &str = "Probe.run\nputs \"probe passed\"\n";

#[test]
fn a_module_body_runs_its_statements_after_the_class_it_defines() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_module_body_runs_its_statements_after_the_class_it_defines_on_spinel() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}

/// A class from a namespace further out (`Catalog::Swatch`, read as `Swatch`
/// inside `Catalog::Palette`) is not one the emitted body requires, so a
/// call building it is not written back to run at load (where it would
/// raise NameError if the palette loaded first): it stays a reported drop.
#[test]
fn a_call_on_a_class_from_an_outer_namespace_is_not_written_back() {
    let catalog = || {
        emit_and_run::empty_app()
            .write("app/models/catalog/palette.rb", "module Catalog\n  module Palette\n    ITEMS = []\n    ITEMS.push(Swatch.new(\"teal\"))\n  end\nend\n")
            .write("app/models/catalog/swatch.rb", "module Catalog\n  class Swatch\n    def initialize(name)\n      @name = name\n    end\n  end\nend\n")
    };
    let (tree, _errors) = catalog().emit(roundhouse::project::BuildTarget::Ruby);
    let text = std::fs::read_to_string(tree.join("app/models/catalog/palette.rb")).unwrap();
    assert!(text.contains("ITEMS = []") && !text.contains("Swatch.new"), "{text}");
    let warnings = catalog().emit_warnings(roundhouse::project::BuildTarget::Ruby);
    assert!(
        warnings.iter().any(|w| w.message.contains("`push` in the body of `Catalog::Palette` is not modelled and is dropped")),
        "{warnings:#?}"
    );
    // Nor when both a nested and a top-level `Swatch` exist: the bare name
    // written back could reach the top-level one first.
    let (tree, _errors) = emit_and_run::empty_app()
        .write("app/models/palette.rb", "module Palette\n  ITEMS = []\n  ITEMS.push(Swatch.new)\nend\n")
        .write("app/models/palette/swatch.rb", "module Palette\n  class Swatch\n  end\nend\n")
        .write("app/models/swatch.rb", "class Swatch\nend\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    let text = std::fs::read_to_string(tree.join("app/models/palette.rb")).unwrap();
    assert!(text.contains("ITEMS = []") && !text.contains("Swatch.new"), "{text}");
}

/// A call reading a body local (`color`) is not written back alone: the
/// emitted body does not keep that local, so it would raise NameError.
/// One reading only its own block's parameter is (`%w[…].map { |n| … }`).
#[test]
fn a_constant_call_reading_a_body_local_is_not_written_back() {
    let (tree, _errors) = emit_and_run::empty_app()
        .write("app/models/palette.rb", "module Palette\n  color = \"teal\"\n  ITEMS = []\n  ITEMS.push(color)\n  ITEMS.concat(%w[rust].map { |n| n.upcase })\nend\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    let text = std::fs::read_to_string(tree.join("app/models/palette.rb")).unwrap();
    assert!(!text.contains("ITEMS.push(color)") && text.contains("ITEMS.concat("), "{text}");
}

/// A default may read its own parameter from a lambda (`->(k = -> { k })`), which is no body local.
#[test]
fn a_lambda_default_reading_its_own_parameter_is_written_back() {
    let run = emit_and_run::empty_app()
        .write("app/models/palette.rb", "module Palette\n  ITEMS = []\n  ITEMS.push((->(key = -> { key }) { key.call.equal?(key) }).call)\n  ITEMS.push((->(key: -> { key }) { key.call.equal?(key) }).call)\n\n  def self.items = ITEMS\nend\n")
        .run_ruby("raise Palette.items.inspect unless Palette.items == [true, true]\nputs \"passed\"\n");
    run.assert_passes();
}

/// A lambda's parameter default is read when it is called, so one reading a body local keeps the write from being
/// written back, as a read in the lambda's body does. One reading only the lambda's own parameters does not.
#[test]
fn a_lambda_default_reading_a_body_local_is_not_written_back() {
    let (tree, _errors) = emit_and_run::empty_app()
        .write("app/models/palette.rb", "module Palette\n  seed = :teal\n  ITEMS = {}\n  ITEMS[(->(key = seed) { key }).call] ||= 1\n  ITEMS[(->(key: seed) { key }).call] = 2\n  ITEMS.store((->(key = seed) { key }).call, 3)\n  ITEMS[(->(key = seed, seed = :sand) { key }).call] ||= 5\n  ITEMS[(->(key: seed, seed: :sand) { key }).call] ||= 6\n  ITEMS[(->(a, b = a) { b }).call(:own)] ||= 4\nend\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    let text = std::fs::read_to_string(tree.join("app/models/palette.rb")).unwrap();
    assert!(!text.contains("seed") && text.contains("||= 4"), "{text}");
}
