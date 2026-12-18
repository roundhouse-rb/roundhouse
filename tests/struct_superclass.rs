//! `class Image < Struct.new(:asset_path, :width, :height)` — a
//! superclass EXPRESSION.
//!
//! `constant_path_of` has no answer for a call node, so the parent came
//! back `None` and the class emitted as a bare `class Image`. Its
//! `super(...)` then reached `BasicObject#initialize` and campfire died
//! at LOAD time with "wrong number of arguments (given 3, expected 0)"
//! — the fifth wall of a stub-free boot, and a drop with no diagnostic
//! to show for it.
//!
//! The anonymous struct gets a NAME instead: a sibling class carrying a
//! reader, a writer, and a positional constructor per member, which is
//! what makes the subclass's `super` resolve on every target rather
//! than needing each one to grow a struct notion.

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::emit::ruby;
use roundhouse::ingest::ingest_app_from_tree;

fn emitted(src: &str) -> Vec<(String, String)> {
    let mut tree: HashMap<PathBuf, Vec<u8>> = HashMap::new();
    tree.insert(
        PathBuf::from("db/schema.rb"),
        b"ActiveRecord::Schema.define do\n  create_table \"posts\", force: :cascade do |t|\n    t.string \"body\", null: false\n  end\nend\n".to_vec(),
    );
    tree.insert(PathBuf::from("app/models/sound.rb"), src.as_bytes().to_vec());
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);
    ruby::emit_library(&app)
        .into_iter()
        .map(|f| (f.path.display().to_string(), f.content))
        .collect()
}

const SOUND: &str = r#"class Sound
  class Image < Struct.new(:asset_path, :width, :height)
    def initialize(name:, width:, height:)
      super "sounds/#{name}", width, height
    end
  end
end
"#;

fn find<'a>(files: &'a [(String, String)], stem: &str) -> &'a str {
    files
        .iter()
        .find(|(p, _)| p.ends_with(stem))
        .map(|(_, c)| c.as_str())
        .unwrap_or_else(|| panic!("no {stem} in {:?}", files.iter().map(|(p, _)| p).collect::<Vec<_>>()))
}

#[test]
fn the_superclass_expression_becomes_a_named_class() {
    let files = emitted(SOUND);
    // Both live in their parent's file now, so the assertion is on
    // ORDER rather than on a require between two files: the base has
    // to be defined when the `class X < Y` line runs, and that is the
    // requirement either layout has to meet.
    let sound = find(&files, "sound.rb");
    assert!(sound.contains("class Image < Sound::ImageStruct"), "{sound}");
    let base_at = sound.find("class ImageStruct").expect("the base is emitted");
    let sub_at = sound.find("class Image <").expect("the subclass is emitted");
    assert!(base_at < sub_at, "the base must come first:\n{sound}");
}

#[test]
fn the_named_base_carries_the_positional_constructor_super_calls() {
    let files = emitted(SOUND);
    let base = find(&files, "sound.rb");
    assert!(
        base.contains("def initialize(asset_path = nil, width = nil, height = nil)"),
        "{base}"
    );
    assert!(base.contains("@asset_path = asset_path"), "{base}");
    // Reader and writer per member, as `Struct` gives.
    assert!(base.contains("def width\n"), "{base}");
    assert!(base.contains("def width=(value)"), "{base}");
}

/// The keyword-init form is a keyword constructor: the base built for it takes its members by keyword
/// (rails-settings-cached's `Fields::Base`), not positionally.
#[test]
fn the_keyword_init_form_takes_keywords() {
    let files = emitted(
        r#"class Sound
  class Image < Struct.new(:asset_path, keyword_init: true)
  end
end
"#,
    );
    let image = find(&files, "sound.rb");
    assert!(image.contains("def initialize(asset_path: nil)"), "{image}");
    assert!(image.contains("class Image < Sound::ImageStruct"), "{image}");
}

fn diagnostics(files: &[(&str, &str)]) -> Vec<String> {
    let mut tree: HashMap<PathBuf, Vec<u8>> = HashMap::new();
    tree.insert(
        PathBuf::from("db/schema.rb"),
        b"ActiveRecord::Schema.define do\n  create_table \"posts\", force: :cascade do |t|\n    t.string \"body\", null: false\n  end\nend\n".to_vec(),
    );
    for (path, src) in files {
        tree.insert(PathBuf::from(path), src.as_bytes().to_vec());
    }
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    roundhouse::analyze::Analyzer::new(&app).analyze(&mut app);
    roundhouse::analyze::diagnose(&app)
        .into_iter()
        .filter(|d| d.severity == roundhouse::diagnostic::Severity::Error)
        .map(|d| d.message)
        .collect()
}

/// Since Ruby 3.2 a positional Struct also takes `new(x: 1, y: 2)`, which
/// the synthesized positional constructor would bind whole to `x`. That
/// call reports; positional and braced-Hash calls do not, and neither
/// does a subclass whose own `initialize` takes keywords.
#[test]
fn keyword_construction_of_a_positional_struct_reports() {
    let errors = diagnostics(&[
        ("app/models/point.rb", "class Point < Struct.new(:x, :y)\n  def sum\n    x + y\n  end\nend\n"),
        ("app/models/sound.rb", SOUND),
        (
            "app/models/maker.rb",
            "class Maker\n  def self.points\n    [Point.new(1, 2), Point.new({ x: 1, y: 2 }), Sound::Image.new(name: \"a\", width: 1, height: 2)]\n  end\n\n  def self.keyword_point\n    Point.new(x: 1, y: 2)\n  end\nend\n",
        ),
    ]);
    let keyword: Vec<_> = errors.iter().filter(|m| m.contains("Struct keyword construction")).collect();
    assert_eq!(keyword.len(), 1, "{errors:#?}");
}

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

/// `owner`'s `probe`, from the files `files` add to an empty app, run on the
/// Ruby target against Ruby 4.0.7's answer `want` (its `inspect`).
fn probe_runs(files: &[(&str, &str)], owner: &str, want: &str) {
    let mut app = emit_and_run::empty_app();
    for (path, source) in files {
        app = app.write(path, source);
    }
    let script = format!(
        "got = {owner}.probe.inspect\nraise \"got #{{got}}, want {want_escaped}\" unless got == {want:?}\nputs \"probe passed\"\n",
        want_escaped = want.replace('"', "\\\""),
    );
    let run = app.run_ruby(&script);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}

/// The base of `class Pair < Struct.new(:value)` would be `Gizmo::PairStruct`,
/// the name of the sibling `PairStruct = Struct.new(:tag)`: the two were one
/// class, and the later `initialize` took the base's member (#2562).
#[test]
fn a_struct_base_named_as_a_sibling_struct_takes_another_name() {
    let gizmo = "class Gizmo\n  PairStruct = Struct.new(:tag)\n\n  class Pair < Struct.new(:value)\n    def double = value * 2\n  end\n\n  def self.probe = [Pair.new(3).double, PairStruct.new(:t).tag]\nend\n";
    probe_runs(&[("app/models/gizmo.rb", gizmo)], "Gizmo", "[6, :t]");
}

/// The same with the sibling in another opening of the owner, in another file (#2562).
#[test]
fn a_struct_base_named_as_a_sibling_in_another_opening_takes_another_name() {
    let widget = "class Widget\n  class Pair < Struct.new(:value)\n    def double = value * 2\n  end\n\n  def self.probe = [Pair.new(3).double, PairStruct.new(:t).tag]\nend\n";
    let reopening = "class Widget\n  PairStruct = Struct.new(:tag)\nend\n";
    probe_runs(&[("app/models/widget.rb", widget), ("lib/widget_pairs.rb", reopening)], "Widget", "[6, :t]");
}

/// A sibling constant that is not a class keeps its value (#2562).
#[test]
fn a_struct_base_named_as_a_sibling_constant_takes_another_name() {
    let gadget = "class Gadget\n  PairStruct = 5\n\n  class Pair < Struct.new(:value)\n    def double = value * 2\n  end\n\n  def self.probe = [Pair.new(3).double, PairStruct]\nend\n";
    probe_runs(&[("app/models/gadget.rb", gadget)], "Gadget", "[6, 5]");
}

/// `Pair = Struct.new(:value) do def initialize … super … end end` sits on a
/// base named as a `class X < Struct.new` superclass's: the same rename, for a
/// sibling in another opening of the owner (#2562).
#[test]
fn a_struct_constants_base_named_as_a_sibling_in_another_opening_takes_another_name() {
    let holder = "class Holder\n  Pair = Struct.new(:value) do\n    def initialize(value)\n      super(value * 2)\n    end\n  end\n\n  def self.probe = [Pair.new(3).value, PairStruct.new(:t).tag]\nend\n";
    let reopening = "class Holder\n  PairStruct = Struct.new(:tag)\nend\n";
    probe_runs(&[("app/models/holder.rb", holder), ("lib/holder_pairs.rb", reopening)], "Holder", "[6, :t]");
}

/// A class below the struct subclass reads the member through the renamed
/// base: `Quad < Pair < <renamed base>` (#2562).
#[test]
fn a_subclass_of_a_struct_subclass_reads_through_the_renamed_base() {
    let sprocket = "class Sprocket\n  PairStruct = Struct.new(:tag)\n\n  class Pair < Struct.new(:value)\n    def double = value * 2\n  end\n\n  class Quad < Pair\n    def quad = double * 2\n  end\n\n  def self.probe = [Quad.new(3).value, Quad.new(3).quad, PairStruct.new(:t).tag]\nend\n";
    probe_runs(&[("app/models/sprocket.rb", sprocket)], "Sprocket", "[3, 12, :t]");
}

/// A class an initializer defines under the name the base would move to
/// (`PairStruct2`, beside an ordinary `PairStruct` in `lib/`): the base takes
/// another name, and the initializer's class stays, `"init"` (#2562).
#[test]
fn a_renamed_struct_base_leaves_an_initializers_class_of_the_next_name() {
    let pair = "class Pair < Struct.new(:value)\n  def double = value * 2\nend\n";
    let lib = "class PairStruct\n  def self.tag = \"lib\"\nend\n";
    let initializer = "class PairStruct2\n  def self.tag = \"init\"\nend\n";
    let prober = "class Prober\n  def self.probe = [Pair.new(3).double, PairStruct.tag, PairStruct2.tag]\nend\n";
    probe_runs(
        &[("app/models/pair.rb", pair), ("lib/pair_struct.rb", lib), ("config/initializers/pair_struct2.rb", initializer), ("app/models/prober.rb", prober)],
        "Prober",
        "[6, \"lib\", \"init\"]",
    );
}

/// A model's own `PairStruct2 = 5`, beside a nested `class PairStruct`: the
/// base takes neither name, so the constant keeps its value (#2562).
#[test]
fn a_renamed_struct_base_leaves_a_models_constant_of_the_next_name() {
    emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true",
            "  class PairStruct\n    def self.tag\n      \"nested\"\n    end\n  end\n\n  PairStruct2 = 5\n\n  class Pair < Struct.new(:value)\n    def double\n      value * 2\n    end\n  end\n\n  def self.probe\n    [Pair.new(3).double, PairStruct.tag, PairStruct2]\n  end\n\n  validates :title, presence: true",
        )
        .run_ruby("got = Article.probe.inspect\nraise \"got #{got}, want [6, \\\"nested\\\", 5]\" unless got == \"[6, \\\"nested\\\", 5]\"\nputs \"probe passed\"\n")
        .assert_passes();
}

/// The files a sibling-class probe shares: a top-level `Pair < Struct.new(:value)`,
/// a `PairStruct` in `lib/`, and a prober reading `PairStruct2` as an error class
/// once `owner`, whose file declares it, is loaded.
fn sibling_error_class_probe(file: &str, owner: &str, anchor: &str, replacement: &str) {
    emit_and_run::real_blog()
        .write("app/models/pair.rb", "class Pair < Struct.new(:value)\n  def double = value * 2\nend\n")
        .write("lib/pair_struct.rb", "class PairStruct\n  def self.tag = \"lib\"\nend\n")
        .write(
            "app/models/prober.rb",
            &format!("class Prober\n  def self.probe\n    {owner}\n    [Pair.new(3).double, PairStruct.tag, PairStruct2.new(\"boom\").message, PairStruct2.superclass.name]\n  end\nend\n"),
        )
        .edit(file, anchor, replacement)
        .run_ruby("got = Prober.probe.inspect\nwant = [6, \"lib\", \"boom\", \"StandardError\"].inspect\nraise \"got #{got}, want #{want}\" unless got == want\nputs \"probe passed\"\n")
        .assert_passes();
}

/// An error class declared beside a controller (`class PairStruct2 <
/// StandardError; end`) keeps its name: the base takes another (#2562).
#[test]
fn a_renamed_struct_base_leaves_a_controllers_sibling_class_of_the_next_name() {
    let anchor = "class ArticlesController < ApplicationController";
    sibling_error_class_probe("app/controllers/articles_controller.rb", "ArticlesController", anchor, &format!("class PairStruct2 < StandardError; end\n\n{anchor}"));
}

/// A constant of a reopened `Object` (`class Object; PairStruct2 = 5; end` in
/// `lib/`) is the top-level `PairStruct2`: the base, renamed past an ordinary
/// `PairStruct`, takes neither name, so the constant keeps its value (#2562).
#[test]
fn a_renamed_struct_base_leaves_an_object_constant_of_the_next_name() {
    let pair = "class Pair < Struct.new(:value)\n  def double = value * 2\nend\n";
    let lib = "class PairStruct\n  def self.tag = \"lib\"\nend\n";
    let constants = "class Object\n  PairStruct2 = 5\nend\n";
    let prober = "class Prober\n  def self.probe = [Pair.new(3).double, PairStruct.tag, PairStruct2]\nend\n";
    probe_runs(
        &[("app/models/pair.rb", pair), ("lib/pair_struct.rb", lib), ("lib/constants.rb", constants), ("app/models/prober.rb", prober)],
        "Prober",
        "[6, \"lib\", 5]",
    );
}

/// The same constant under the base's own name (`class Object; PairStruct = 5;
/// end`): the base takes another name rather than reopening an Integer (#2562).
#[test]
fn a_struct_base_named_as_an_object_constant_takes_another_name() {
    let pair = "class Pair < Struct.new(:value)\n  def double = value * 2\nend\n";
    let constants = "class Object\n  PairStruct = 5\nend\n";
    let prober = "class Prober\n  def self.probe = [Pair.new(3).double, PairStruct]\nend\n";
    probe_runs(&[("app/models/pair.rb", pair), ("lib/constants.rb", constants), ("app/models/prober.rb", prober)], "Prober", "[6, 5]");
}

/// A class declared inside a reopened `Object` (`class Object; class
/// PairStruct2 < StandardError; end; end`) is the top-level `PairStruct2`: the
/// base, renamed past an ordinary `PairStruct`, leaves it alone (#2562). Read
/// through `const_get`, as the analysis refuses a bare read of such a class.
#[test]
fn a_renamed_struct_base_leaves_a_class_declared_in_object_of_the_next_name() {
    let pair = "class Pair < Struct.new(:value)\n  def double = value * 2\nend\n";
    let lib = "class PairStruct\n  def self.tag = \"lib\"\nend\n";
    let errors = "class Object\n  class PairStruct2 < StandardError; end\nend\n";
    let prober = "class Prober\n  def self.probe\n    error = Object.const_get(:PairStruct2)\n    [Pair.new(3).double, PairStruct.tag, error.new(\"boom\").message, error.superclass.name]\n  end\nend\n";
    probe_runs(
        &[("app/models/pair.rb", pair), ("lib/pair_struct.rb", lib), ("lib/errors.rb", errors), ("app/models/prober.rb", prober)],
        "Prober",
        "[6, \"lib\", \"boom\", \"StandardError\"]",
    );
}

/// The same for a module declared inside a reopened `Object` (#2562).
#[test]
fn a_renamed_struct_base_leaves_a_module_declared_in_object_of_the_next_name() {
    let pair = "class Pair < Struct.new(:value)\n  def double = value * 2\nend\n";
    let lib = "class PairStruct\n  def self.tag = \"lib\"\nend\n";
    let helpers = "class Object\n  module PairStruct2\n    def self.tag = \"mod\"\n  end\nend\n";
    let prober = "class Prober\n  def self.probe = [Pair.new(3).double, PairStruct.tag, Object.const_get(:PairStruct2).tag]\nend\n";
    probe_runs(
        &[("app/models/pair.rb", pair), ("lib/pair_struct.rb", lib), ("lib/helpers.rb", helpers), ("app/models/prober.rb", prober)],
        "Prober",
        "[6, \"lib\", \"mod\"]",
    );
}

/// A file of constants alone (`Anchor = 1; PairStruct2 = 5` in
/// `app/models/anchor.rb`) writes them at the top level: the base, renamed
/// past an ordinary `PairStruct`, leaves `PairStruct2` alone (#2562).
#[test]
fn a_renamed_struct_base_leaves_a_file_constant_of_the_next_name() {
    let pair = "class Pair < Struct.new(:value)\n  def double = value * 2\nend\n";
    let lib = "class PairStruct\n  def self.tag = \"lib\"\nend\n";
    let anchor = "Anchor = 1\nPairStruct2 = 5\n";
    let prober = "class Prober\n  def self.probe = [Anchor, Pair.new(3).double, PairStruct.tag, PairStruct2]\nend\n";
    probe_runs(
        &[("app/models/pair.rb", pair), ("lib/pair_struct.rb", lib), ("app/models/anchor.rb", anchor), ("app/models/prober.rb", prober)],
        "Prober",
        "[1, 6, \"lib\", 5]",
    );
}

/// A constant an initializer's module defines (`module Toolbox; PairStruct2 =
/// 5; end`) under the name `Toolbox::Pair`'s base would move to: the base
/// takes another name, and the constant keeps its value (#2562).
#[test]
fn a_renamed_struct_base_leaves_an_initializers_constant_of_the_next_name() {
    let lib = "module Toolbox\n  class PairStruct\n    def self.tag = \"lib\"\n  end\n\n  class Pair < Struct.new(:value)\n    def double = value * 2\n  end\nend\n";
    let initializer = "module Toolbox\n  PairStruct2 = 5\nend\n";
    let prober = "class Prober\n  def self.probe = [Toolbox::Pair.new(3).double, Toolbox::PairStruct.tag, Toolbox::PairStruct2]\nend\n";
    probe_runs(
        &[("lib/toolbox.rb", lib), ("config/initializers/toolbox.rb", initializer), ("app/models/prober.rb", prober)],
        "Prober",
        "[6, \"lib\", 5]",
    );
}

/// A struct subclass declared inside a reopened `Object` (`class Object;
/// class Pair < Struct.new(:value); end; end`) is the top-level `Pair`, and
/// its base would be the top-level `PairStruct`: an ordinary `PairStruct` in
/// `lib/` moves it on rather than becoming its superclass (#2562).
#[test]
fn a_struct_base_declared_in_object_takes_another_name_past_a_top_level_class() {
    let pair = "class Object\n  class Pair < Struct.new(:value)\n    def double = value * 2\n  end\nend\n";
    let lib = "class PairStruct\n  def self.tag = \"lib\"\nend\n";
    let prober = "class Prober\n  def self.probe\n    pair = Object.const_get(:Pair)\n    [pair.new(3).double, PairStruct.tag, pair.superclass.equal?(PairStruct)]\n  end\nend\n";
    probe_runs(&[("lib/pairs.rb", pair), ("lib/pair_struct.rb", lib), ("app/models/prober.rb", prober)], "Prober", "[6, \"lib\", false]");
}

/// The same base, moved past `class Object; PairStruct = 5; end`, leaves a
/// top-level `PairStruct2` in `lib/` alone: `Object::PairStruct2` is that
/// class (#2562).
#[test]
fn a_struct_base_declared_in_object_moves_past_a_top_level_class_of_the_next_name() {
    let pair = "class Object\n  PairStruct = 5\n\n  class Pair < Struct.new(:value)\n    def double = value * 2\n  end\nend\n";
    let lib = "class PairStruct2\n  def self.tag = \"lib\"\nend\n";
    let prober = "class Prober\n  def self.probe\n    pair = Object.const_get(:Pair)\n    [pair.new(3).double, PairStruct2.tag, pair.superclass.equal?(PairStruct2)]\n  end\nend\n";
    probe_runs(&[("lib/pairs.rb", pair), ("lib/pair_struct2.rb", lib), ("app/models/prober.rb", prober)], "Prober", "[6, \"lib\", false]");
}
