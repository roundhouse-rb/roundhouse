//! A class method that a module's own method hands its `self` (aasm's `StateMachineStore.fetch(self)` in
//! `ClassMethods`): the sidecar leaves that parameter untyped, since Spinel compiles the module's method for the
//! module as well, whose `self` is no class to it.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("app/models/registry.rb", "class Registry\n  def self.label(klass)\n    klass.name.to_s\n  end\n\n  def self.plain(klass)\n    klass.name.to_s\n  end\n\n  def self.last(*words, klass)\n    words.join(\"-\") + klass.name.to_s\n  end\nend\n")
        .write("app/models/other/registry.rb", "module Other\n  class Registry\n    def self.label(klass)\n      klass.name.to_s\n    end\n  end\nend\n")
        .write("app/models/label_methods.rb", "module LabelMethods\n  def label\n    Registry.label(self)\n  end\n\n  def tagged\n    Registry.last(\"a\", \"b\", self)\n  end\nend\n")
        .write("app/models/gadget.rb", "class Gadget\n  extend LabelMethods\n\n  def kind\n    Registry.plain(self.class) + Other::Registry.label(self.class)\n  end\nend\n")
}

const SCRIPT: &str = "raise Gadget.label unless Gadget.label == \"Gadget\"\nraise Gadget.new.kind unless Gadget.new.kind == \"GadgetGadget\"\nraise Gadget.tagged unless Gadget.tagged == \"a-bGadget\"\nputs \"module self passed\"\n";

#[test]
fn a_parameter_a_module_hands_its_self_is_declared_untyped() {
    let (emitted, errors) = app().emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let path = ["app/models/registry.rbs", "sig/app/models/registry.rbs"].map(|p| emitted.join(p)).into_iter().find(|p| p.exists()).expect("registry.rbs");
    let sidecar = std::fs::read_to_string(path).unwrap();
    assert!(sidecar.contains("def self.label: (untyped klass)"), "{sidecar}");
    assert!(sidecar.contains("def self.plain: (singleton(Gadget) klass)"), "{sidecar}");
    let last = sidecar.lines().find(|l| l.contains("self.last")).expect("last");
    assert!(last.contains("untyped klass)"), "{last}");
    let other = ["app/models/other/registry.rbs", "sig/app/models/other/registry.rbs"].map(|p| emitted.join(p)).into_iter().find(|p| p.exists()).expect("other/registry.rbs");
    let other = std::fs::read_to_string(other).unwrap();
    assert!(other.contains("def self.label: (singleton(Gadget) klass)"), "{other}");
    app().run_ruby(SCRIPT).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_modules_self_passed_to_a_class_method_runs_on_spinel() {
    let run = app().run_spinel(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("module self passed"), "{}", run.stdout);
}

/// A parameter after a `*rest` takes the call's last argument, not the one at its own index.
#[test]
fn a_parameter_after_a_rest_is_typed_from_the_end_of_the_call() {
    let (emitted, errors) = emit_and_run::real_blog()
        .write("app/models/joiner.rb", "class Joiner\n  def self.join(*words, times)\n    words.join(\"-\") * times\n  end\n\n  def self.run\n    [join(2), join(\"a\", 1), join(\"a\", \"b\", \"c\", 2)]\n  end\nend\n")
        .emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let path = ["app/models/joiner.rbs", "sig/app/models/joiner.rbs"].map(|p| emitted.join(p)).into_iter().find(|p| p.exists()).expect("joiner.rbs");
    let sidecar = std::fs::read_to_string(path).unwrap();
    assert!(sidecar.contains("Integer times)"), "{sidecar}");
}

/// The same where one file holds the class and the class nested in it, which share its sidecar.
#[test]
fn a_nested_class_in_its_owners_file_is_declared_the_same_way() {
    let app = || {
        emit_and_run::real_blog()
            .write("app/models/depot.rb", "class Depot\n  class Shelf\n    def self.label(klass)\n      klass.name.to_s\n    end\n  end\n\n  def self.tag(klass)\n    klass.name.to_s + Shelf.label(klass)\n  end\nend\n")
            .write("app/models/stocked.rb", "module Stocked\n  def shelf\n    Depot::Shelf.label(self)\n  end\n\n  def depot\n    Depot.tag(self)\n  end\nend\n")
            .write("app/models/crate.rb", "class Crate\n  extend Stocked\nend\n")
    };
    let (emitted, errors) = app().emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let read = |name: &str| ["app/models", "sig/app/models"].map(|d| emitted.join(d).join(name)).iter().filter_map(|p| std::fs::read_to_string(p).ok()).collect::<String>();
    let sidecars = read("depot.rbs") + &read("depot/shelf.rbs");
    assert!(sidecars.contains("def self.label: (untyped klass)") && sidecars.contains("def self.tag: (untyped klass)"), "{sidecars}");
    app().run_ruby("raise Crate.shelf unless Crate.shelf == \"Crate\"\nraise Crate.depot unless Crate.depot == \"CrateCrate\"\n").assert_passes();
}
