//! The Spinel emit of `support/gem_method_require.rs`; the ruby family keeps
//! loading the installed gem, so its lane has nothing of the gem's to emit.

use roundhouse::build_target::BuildTarget;

use super::gem_method_require_contract as contract;

/// The Spinel emit loads what Ruby loads: nothing until the method runs,
/// then the `LoadError` Ruby raises at the `require`. Spinel resolves a
/// `require` statically, and `spin build` refuses one it cannot satisfy
/// (`--strict-require`), so the `require` itself must not reach the tree.
#[test]
fn the_spinel_emit_raises_load_error_for_a_gems_method_body_require_of_an_absent_library() {
    let (emitted, errors) = contract::app().emit(BuildTarget::Spinel);
    assert!(!errors.iter().any(|e| e.contains("shelf") || e.contains("fancy_printer")), "{errors:#?}");
    let pretty = std::fs::read_to_string(emitted.join("app/models/shelf/pretty.rb")).expect("pretty.rb");
    assert!(!pretty.contains("require \"fancy_printer\""), "{pretty}");
    assert!(pretty.contains("raise LoadError.new(\"cannot load such file -- fancy_printer\")"), "{pretty}");
}

/// A library another locked, installed gem ships as `lib/optional_backend.rb` loads on Ruby, whatever that gem's
/// name or namespace: its `require` stays.
#[test]
fn the_spinel_emit_keeps_a_require_another_locked_gem_ships() {
    let (emitted, errors) = contract::app_with_backend().emit(BuildTarget::Spinel);
    assert!(!errors.iter().any(|e| e.contains("optional_backend")), "{errors:#?}");
    let backend = std::fs::read_to_string(emitted.join("app/models/shelf/backend.rb")).expect("backend.rb");
    assert!(!backend.contains("cannot load such file -- optional_backend"), "{backend}");
    assert!(backend.contains("require \"optional_backend\""), "{backend}");
}

/// A feature under a standard-library root (`net`) is the standard library's only where it ships that path:
/// `net/http` stays a `require`, and `net/http/persistent`, which only the absent net-http-persistent ships,
/// becomes Ruby's `LoadError`.
#[test]
fn the_spinel_emit_raises_load_error_for_an_absent_feature_under_a_standard_library_root() {
    let (emitted, errors) = contract::app_with_http().emit(BuildTarget::Spinel);
    assert!(!errors.iter().any(|e| e.contains("net/http")), "{errors:#?}");
    let http = std::fs::read_to_string(emitted.join("app/models/shelf/http.rb")).expect("http.rb");
    assert!(!http.contains("require \"net/http/persistent\""), "{http}");
    assert!(http.contains("raise LoadError.new(\"cannot load such file -- net/http/persistent\")"), "{http}");
    assert!(http.contains("require \"net/http\""), "{http}");
}

/// A native extension required with its suffix is looked up without it: Ruby's own `io/wait.so` stays a
/// `require`, and the `LoadError` for one nothing ships keeps the name as written.
#[test]
fn the_spinel_emit_looks_up_a_native_extension_without_its_suffix() {
    let (emitted, errors) = contract::app_with_native().emit(BuildTarget::Spinel);
    assert!(!errors.iter().any(|e| e.contains("io/wait") || e.contains("fancy_printer")), "{errors:#?}");
    let native = std::fs::read_to_string(emitted.join("app/models/shelf/native.rb")).expect("native.rb");
    assert!(native.contains("require \"io/wait.so\""), "{native}");
    assert!(!native.contains("cannot load such file -- io/wait"), "{native}");
    assert!(native.contains("raise LoadError.new(\"cannot load such file -- fancy_printer.so\")"), "{native}");
}

/// The gem's mixin method spliced into an app controller is still the gem's: its copy raises the `LoadError`
/// the original does, instead of keeping the `require`.
#[test]
fn the_spinel_emit_raises_load_error_in_a_controller_copy_of_a_gems_mixin_method() {
    let (emitted, errors) = contract::app_with_controller().emit(BuildTarget::Spinel);
    assert!(!errors.iter().any(|e| e.contains("fancy_printer")), "{errors:#?}");
    let controller = std::fs::read_to_string(emitted.join("app/controllers/boxes_controller.rb")).expect("boxes_controller.rb");
    assert!(controller.contains("pretty_loaded"), "{controller}");
    assert!(!controller.contains("require \"fancy_printer\""), "{controller}");
    assert!(controller.contains("raise LoadError.new(\"cannot load such file -- fancy_printer\")"), "{controller}");
}

/// An absent gem's own path (tzinfo-data's `tzinfo/data`) that another locked, installed gem ships is that file:
/// Ruby's `require` loads it, so the `require` stays.
#[test]
fn the_spinel_emit_keeps_a_require_of_an_absent_gems_path_another_gem_ships() {
    let (emitted, errors) = contract::app_with_shipped_absent_path().emit(BuildTarget::Spinel);
    assert!(!errors.iter().any(|e| e.contains("tzinfo/data")), "{errors:#?}");
    let zones = std::fs::read_to_string(emitted.join("app/models/shelf/zones.rb")).expect("zones.rb");
    assert!(zones.contains("require \"tzinfo/data\""), "{zones}");
    assert!(!zones.contains("cannot load such file -- tzinfo/data"), "{zones}");
}

/// A gem class whose constructor raises once its optional library's `require` is the `LoadError` (tzinfo's
/// `RubyDataSource` without tzinfo-data) makes no instance, so its other methods, and the `require` of a path built
/// at run time one of them makes, never run: they are not refused, and the constructor stops at its raise.
#[test]
fn the_spinel_emit_drops_the_methods_of_a_gem_class_its_constructor_never_makes() {
    let (emitted, errors) = contract::app_with_sources().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let source = std::fs::read_to_string(emitted.join("app/models/shelf/printer_source.rb")).expect("printer_source.rb");
    assert!(source.contains("raise LoadError.new(\"cannot load such file -- fancy_printer\")"), "{source}");
    assert!(!source.contains("require_style") && !source.contains("@base"), "{source}");
}

/// A feature a locked gem taken from Git ships (`dry/gadget` in dry-widgets, checked out under `bundler/gems`) is
/// shipped like an installed gem's: Ruby loads it, so the `require` stays.
#[test]
fn the_spinel_emit_keeps_a_require_a_git_gem_ships() {
    let (emitted, errors) = contract::app_with_git_gem_feature().emit(BuildTarget::Spinel);
    assert!(!errors.iter().any(|e| e.contains("dry/gadget")), "{errors:#?}");
    let gadget = std::fs::read_to_string(emitted.join("app/models/shelf/gadget.rb")).expect("gadget.rb");
    assert!(gadget.contains("require \"dry/gadget\""), "{gadget}");
    assert!(!gadget.contains("cannot load such file -- dry/gadget"), "{gadget}");
}

#[test]
fn only_the_unguarded_method_require_needs_a_local_rescue() {
    let (tree, errors) = contract::optional_features().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:?}");
    let code = std::fs::read_to_string(tree.join("app/models/shelf/box.rb")).unwrap();
    for feature in ["prism", "parser/current", "minitest", "aws-eventstream", "aws-sdk-s3", "websocket/driver", "faraday/multipart"] {
        assert!(code.contains(&format!("require \"{feature}\"")), "{code}");
    }
    assert_eq!(code.matches("rescue ::LoadError").count(), 1, "{code}");
    assert!(code.split("def upload").nth(1).unwrap().contains("rescue ::LoadError"), "{code}");
}

fn box_source(app: super::emit_and_run::Overlay) -> String {
    let (tree, errors) = app.emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::read_to_string(tree.join("app/models/shelf/box.rb")).unwrap()
}

#[test]
fn a_parenthesized_literal_defers_but_an_apps_method_in_the_same_class_does_not() {
    let app = contract::loader("module Shelf\n  class Box\n    def self.kind\n      require(\"optional_codec\")\n    end\n  end\nend\n");
    let code = box_source(app.write("app/models/reopen.rb", r#"module Shelf
  class Box
    def self.local
      require "aws-sdk-s3"
    end
  end
end
"#));
    assert!(code.contains("require(\"optional_codec\")") && code.contains("require \"aws-sdk-s3\""), "{code}");
    assert_eq!(code.matches("::Kernel.raise").count(), 1, "{code}");
}

#[test]
fn a_require_defined_anywhere_keeps_even_an_unguarded_call() {
    for (owner, method) in [("Shelf::Box", "self.require"), ("Another", "require")] {
        let code = box_source(contract::optional_features().write("app/models/reopen.rb", &format!(
            "class {owner}\n  def {method}(feature)\n    feature\n  end\nend\n"
        )));
        assert!(code.contains("require \"faraday/multipart\"") && !code.contains("::Kernel.raise"), "{code}");
    }
    let code = box_source(contract::loader(r#"module Shelf
  class Box
    def self.require(name)
      "handled " + name
    end
    def self.kind
      require "optional_codec"
    end
  end
end
"#));
    assert!(code.contains("require \"optional_codec\"") && !code.contains("::Kernel.raise"), "{code}");
}

#[test]
fn guarded_loads_and_loadable_features_are_left_to_the_loader() {
    let code = box_source(contract::loader(r#"module Shelf
  class Box
    class LoadError < StandardError
    end

    def self.kind
      require "json"
      require "io/console"
      require "shelf/helper"
      "box"
    end

    def self.read
      require "optional_codec"
    rescue ::LoadError => e
      raise unless e.path == "optional_codec"
      "fallback"
    rescue LoadError
      "internal"
    end

    def self.lookup
      require "aws-sdk-s3"
    rescue ScriptError
      nil
    end

    def self.other
      require "aws-eventstream"
    rescue Exception
      nil
    end
  end
end
"#));
    for feature in ["json", "io/console", "shelf/helper", "optional_codec", "aws-sdk-s3", "aws-eventstream"] {
        assert!(code.contains(&format!("require \"{feature}\"")), "{code}");
    }
    assert!(!code.contains("::Kernel.raise"), "{code}");
}

#[test]
fn an_extension_can_supply_a_subfeature_when_spin_builds_it() {
    use super::extension_gem_package_app::{C, GEM_DIR};
    let app = contract::loader(r#"module Shelf
  class Box
    def self.kind
      require "dicer/native"
      "box"
    end
  end
end
"#)
        .edit("Gemfile.lock", "    debug (1.11.1)\n", "    dicer (0.1.0)\n    debug (1.11.1)\n")
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  dicer\n")
        .edit("app/models/article.rb", "class Article < ApplicationRecord\n",
              "class Article < ApplicationRecord\n  def dice\n    Dicer.twice(title.length)\n  end\n")
        .write(&format!("{GEM_DIR}/lib/dicer.rb"), r#"require "dicer/native"
module Dicer
  def self.twice(n)
    Native.twice(n)
  end
end
"#)
        .write(&format!("{GEM_DIR}/ext/native/extconf.rb"), "require \"mkmf\"\ncreate_makefile(\"dicer/native\")\n")
        .write(&format!("{GEM_DIR}/ext/native/native.c"), &C.replace("Init_dicer_native", "Init_native"));
    let (tree, errors) = app.emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:?}");
    assert!(tree.join("vendor/cext/dicer/spin.toml").is_file());
    let code = std::fs::read_to_string(tree.join("app/models/shelf/box.rb")).unwrap();
    assert!(code.contains("require \"dicer/native\"") && !code.contains("::Kernel.raise"), "{code}");
}
