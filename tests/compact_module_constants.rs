//! A constant read in a module written compact (`module Jquery::Rails`) is looked up outside `Jquery`: the source
//! never opens it, so `Rails.env` there is `::Rails.env`. The emitted file nests every segment, which opens `Jquery`
//! and finds `Jquery::Rails` first. A nest the source wrote itself keeps its meaning.

use roundhouse::ingest::ingest_library_classes;
use roundhouse::App;

fn emitted(source: &str) -> String {
    let classes = ingest_library_classes(source.as_bytes(), "test.rb").expect("ingest");
    let mut app = App::new();
    for lc in classes {
        app.library_classes.push(lc);
    }
    roundhouse::emit::ruby::emit_library(&app)
        .into_iter()
        .filter(|f| f.path.extension().is_some_and(|e| e == "rb"))
        .map(|f| f.content)
        .collect::<Vec<_>>()
        .join("\n")
}

const GEM: &str = "module Jquery; module Rails; VERSION = 1; end; end\n";

#[test]
fn a_compact_module_reads_the_top_level_constant_it_names() {
    let out = emitted(&format!(
        "{GEM}module Jquery::Rails\n  module Cdn\n    def offline\n      Rails.env.test?\n    end\n\n  end\nend\n"
    ));
    assert!(out.contains("::Rails.env.test?"), "{out}");
}

#[test]
fn a_module_nested_in_source_keeps_the_name_it_wrote() {
    let out = emitted(&format!(
        "{GEM}module Jquery\n  module Rails\n    module Cdn\n      def offline\n        Rails.env\n      end\n    end\n  end\nend\n"
    ));
    assert!(out.contains("Rails.env"), "{out}");
    assert!(!out.contains("::Rails.env"), "{out}");
}

#[test]
fn a_class_written_compact_reads_the_top_level_constant_too() {
    let out = emitted(&format!("{GEM}class Jquery::Rails::Probe\n  def offline\n    Rails.env\n  end\nend\n"));
    assert!(out.contains("::Rails.env"), "{out}");
}

#[test]
fn a_constant_the_compact_module_defines_itself_keeps_its_binding() {
    let out = emitted(&format!(
        "{GEM}module Jquery::Rails\n  Rails = 1\n\n  def offline(x = Rails)\n    Rails\n  end\nend\n"
    ));
    assert!(!out.contains("::Rails\n") && !out.contains("::Rails)"), "{out}");
}

#[test]
fn a_name_a_source_opened_scope_owns_is_not_rooted() {
    let out = emitted("module X\n  module Y; end\n  module Y::Y\n    def m\n      Y\n    end\n  end\nend\n");
    assert!(!out.contains("::Y\n"), "{out}");
}

#[test]
fn a_repeated_name_with_no_owning_scope_stays_rooted() {
    let out = emitted("module Y; end\nmodule Y::Y\n  def m\n    Y\n  end\nend\n");
    assert!(out.contains("::Y\n"), "{out}");
}

#[test]
fn a_constant_another_opening_defines_keeps_its_binding() {
    let out = emitted("module A\n  class B\n    B = 7\n  end\nend\nclass A::B\n  def value(x = B)\n    [x, B]\n  end\nend\n");
    assert!(!out.contains("::B"), "{out}");
}

#[test]
fn a_constant_of_the_singleton_class_does_not_keep_a_method_s_read() {
    let out = emitted("module A::B\n  class << self\n    B = 7\n  end\n\n  def self.value(x = B)\n    [x, B]\n  end\nend\n");
    assert_eq!(out.matches("::B").count(), 2, "{out}");
}

#[test]
fn a_nested_path_to_a_value_constant_is_left_alone() {
    let out = emitted(
        "module A::B::C\n  NAMES = 1\nend\nclass A::B::D\n  def value\n    B::C::NAMES\n  end\nend\n",
    );
    assert!(!out.contains("::B::C::NAMES"), "{out}");
}
