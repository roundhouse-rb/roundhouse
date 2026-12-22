//! A block's parameter nothing types, handed on through a method that is called with nothing else (aasm's
//! `names.each { |name| create_scopes(name) }`): the method it ends in also takes a String from another call, and its
//! sidecar said so alone, which Spinel believed and raised for a Symbol.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write(
        "app/models/scope_list.rb",
        "class ScopeList\n  attr_reader :made\n\n  def initialize(prefix)\n    @prefix = prefix\n    @made = \"\"\n  end\n\n  def add(*names)\n    names.each { |name| add_scopes(name) }\n    self\n  end\n\n  def add_scopes(name)\n    if @prefix\n      spaced = \"#{@prefix}_#{name}\"\n      add_scope(spaced)\n    end\n    add_scope(name)\n  end\n\n  def add_scope(name)\n    @made = \"#{@made}#{name.inspect};\"\n  end\n\n  def self.pair(value)\n    [value].each { |v| relay(v) }\n  end\n\n  def self.relay(value)\n    show(value)\n  end\n\n  def self.show(value)\n    value.to_s\n  end\n\n  def self.shown = show(\"a\")\n\n  def self.counted(number) = number.to_s\n\n  def self.count = [1, 2].map { |n| counted(n) }.join(\",\")\nend\n",
    )
}

const SCRIPT: &str = "l = ScopeList.new(\"p\")\nl.add(:start, \"stop\")\nraise l.made unless l.made == \"\\\"p_start\\\";:start;\\\"p_stop\\\";\\\"stop\\\";\"\nraise ScopeList.pair(:x).inspect unless ScopeList.pair(:x) == [:x]\nraise ScopeList.count unless ScopeList.count == \"1,2\"\nputs \"block arguments passed\"\n";

#[test]
fn a_value_typed_nowhere_leaves_the_parameters_it_reaches_untyped() {
    let (emitted, errors) = app().emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let path = ["app/models/scope_list.rbs", "sig/app/models/scope_list.rbs"].map(|p| emitted.join(p)).into_iter().find(|p| p.exists()).expect("scope_list.rbs");
    let sidecar = std::fs::read_to_string(path).unwrap();
    for line in ["def add_scope: (untyped name)", "def self.show: (untyped value)", "def self.counted: (Integer number)"] {
        assert!(sidecar.contains(line), "{line}\n{sidecar}");
    }
    app().run_ruby(SCRIPT).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_symbol_and_a_string_reach_the_same_parameter_on_spinel() {
    let run = app().run_spinel(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("block arguments passed"), "{}", run.stdout);
}
