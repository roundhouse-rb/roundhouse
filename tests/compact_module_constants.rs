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
