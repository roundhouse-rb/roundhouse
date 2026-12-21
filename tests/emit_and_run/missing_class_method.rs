//! A class-side call nothing defines is an error, not a silent unknown.
//!
//! `Klass.x`, `self.x` in a class method and `self.class.x` name the class
//! object. In a library class whose class side the registry holds whole,
//! a name no table, mixin, subclass or class-object method answers is a
//! NoMethodError in Ruby and in the emitted program, so `check` reports
//! it as it reports a miss in a model. The refusal is pinned twice: the
//! error, and the emitted program failing the same way CRuby 4.0.5 does.

use super::emit_and_run;

const PLAIN_BOX: &str = r#"class PlainBox
  def self.by_constant
    PlainBox.missing_setting
  end

  def by_class
    self.class.missing_label
  end

  def self.by_self
    self.missing_size
  end

  def self.by_writer
    PlainBox.missing_flag = 1
  end
end
"#;

const GHOSTLY: &str = "module Ghostly\n  def ghost_owner\n    \"owner\"\n  end\nend\n";

fn errors_of(overlay: emit_and_run::Overlay) -> Vec<String> {
    overlay.emit(roundhouse::project::BuildTarget::Ruby).1
}

#[test]
fn a_class_side_call_nothing_defines_is_an_error() {
    let errors = errors_of(emit_and_run::real_blog().write("app/models/plain_box.rb", PLAIN_BOX));
    for name in ["missing_setting", "missing_label", "missing_size", "missing_flag="] {
        let want = format!("no known method `{name}` on PlainBox");
        assert!(errors.iter().any(|e| e.contains(&want)), "{want}:\n{errors:#?}");
    }
}

/// The errors are right: the emitted program raises where CRuby raises.
#[test]
fn the_emitted_program_raises_where_the_error_points() {
    let run = emit_and_run::real_blog().write("app/models/plain_box.rb", PLAIN_BOX).run_ruby(
        r#"[-> { PlainBox.by_constant }, -> { PlainBox.new.by_class }, -> { PlainBox.by_self }, -> { PlainBox.by_writer }].each do |call|
  call.call
  puts "answered"
rescue NoMethodError => e
  puts e.message
end
"#,
    );
    assert!(!run.errors.is_empty(), "the class-side misses are reported");
    assert_eq!(
        run.stdout,
        "undefined method 'missing_setting' for class PlainBox\n\
         undefined method 'missing_label' for class PlainBox\n\
         undefined method 'missing_size' for class PlainBox\n\
         undefined method 'missing_flag=' for class PlainBox\n",
        "stderr:\n{}",
        run.stderr
    );
}

/// Not refused: a hook a subclass defines (`self` may be the subclass),
/// a class-object method (`name`), a module's own singleton method, and a
/// library class's `extend`ed module, which its emission keeps.
#[test]
fn what_a_subclass_mixin_or_class_object_answers_stays_clean() {
    let run = emit_and_run::real_blog()
        .write(
            "app/models/hooked_base.rb",
            "class HookedBase\n  def self.build\n    \"#{self.prefix}-#{name}\"\n  end\n\n  def label\n    self.class.prefix\n  end\nend\n",
        )
        .write("app/models/hooked_child.rb", "class HookedChild < HookedBase\n  def self.prefix\n    \"child\"\n  end\nend\n")
        .write("app/models/ghostly.rb", GHOSTLY)
        .write(
            "app/models/extended_box.rb",
            "class ExtendedBox\n  extend Ghostly\n\n  def self.who\n    ExtendedBox.ghost_owner\n  end\nend\n",
        )
        .write("app/models/module_box.rb", "module ModuleBox\n  def self.real\n    \"r\"\n  end\n\n  def self.call_real\n    ModuleBox.real\n  end\nend\n")
        .run_ruby(
            "puts [HookedChild.build, HookedChild.new.label, ExtendedBox.who, ModuleBox.call_real].join(\",\")\n",
        );
    run.assert_passes();
    assert_eq!(run.stdout, "child-HookedChild,child,owner,r\n", "stderr:\n{}", run.stderr);
}

/// Not refused: a singleton method that a constant value or a class-ivar
/// write defines while the class body runs, which CRuby 4.0.5 answers.
#[test]
fn a_singleton_method_a_class_body_value_defines_stays_clean() {
    let errors = errors_of(emit_and_run::real_blog().write(
        "app/models/magic_box.rb",
        "class MagicBox\n  WAND = define_singleton_method(:magic) { \"m\" }\n  @spell = define_singleton_method(:charm) { \"c\" }\n\n  def self.both\n    [MagicBox.magic, MagicBox.charm]\n  end\nend\n",
    ));
    for name in ["magic", "charm"] {
        let unwanted = format!("no known method `{name}` on MagicBox");
        assert!(!errors.iter().any(|e| e.contains(&unwanted)), "{unwanted}:\n{errors:#?}");
    }
}

/// Not refused: a singleton method boot code defines on the class from
/// outside its body (an initializer), and one a module's `included` hook
/// installs through another method.
#[test]
fn a_singleton_method_defined_from_outside_the_class_body_stays_clean() {
    let errors = errors_of(
        emit_and_run::real_blog()
            .write("app/models/booted_box.rb", "class BootedBox\n  def self.use_flag\n    BootedBox.flag = 1\n  end\nend\n")
            .write("config/initializers/booted_box.rb", "BootedBox\n  .define_singleton_method(:flag=) { |v| v }\n")
            .write(
                "app/models/installer.rb",
                "module Installer\n  def self.install(base)\n    base.define_singleton_method(:magic) { \"m\" }\n  end\nend\n",
            )
            .write("app/models/installing.rb", "module Installing\n  def self.included(base)\n    Installer.install(base)\n  end\nend\n")
            .write("app/models/hooked_box.rb", "class HookedBox\n  include Installing\n\n  def self.use_magic\n    HookedBox.magic\n  end\nend\n"),
    );
    for (name, class) in [("flag=", "BootedBox"), ("magic", "HookedBox")] {
        let unwanted = format!("no known method `{name}` on {class}");
        assert!(!errors.iter().any(|e| e.contains(&unwanted)), "{unwanted}:\n{errors:#?}");
    }
}

/// Still refused: a singleton method an included module's constant defines on the class. The module's constant names
/// the class that includes it, so the emitted tree, which loads one file before the other, stops on whichever comes
/// first; Zeitwerk loads the module mid-way through the class body.
#[test]
fn a_singleton_method_an_included_module_constant_defines_stays_an_error() {
    let errors = errors_of(
        emit_and_run::real_blog()
            .write("app/models/spelled.rb", "module Spelled\n  WAND = SpelledBox.define_singleton_method(:magic) { \"m\" }\nend\n")
            .write("app/models/spelled_box.rb", "class SpelledBox\n  include Spelled\n\n  def self.use\n    SpelledBox.magic\n  end\nend\n"),
    );
    let want = "no known method `magic` on SpelledBox";
    assert!(errors.iter().any(|e| e.contains(want)), "{want}:\n{errors:#?}");
}

/// An extended module's `URI` answers a class-side call ahead of Kernel's.
#[test]
fn an_extended_module_s_kernel_named_method_runs() {
    let run = emit_and_run::real_blog()
        .write("app/models/uri_helpers.rb", "module UriHelpers\n  def URI(text)\n    text.length\n  end\nend\n")
        .write("app/models/uri_box.rb", "class UriBox\n  extend UriHelpers\n\n  def self.size_of(text)\n    URI(text) + 1\n  end\nend\n")
        .run_ruby("puts UriBox.size_of(\"abc\")\n");
    run.assert_passes();
    assert_eq!(run.stdout, "4\n", "stderr:\n{}", run.stderr);
}
