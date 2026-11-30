//! A `try` whose class defines its own (parslet's atoms' `try(source, context, consume_all)`, called as
//! `obj.try(source, self, consume_all)` from its parse cache): ActiveSupport's Object#try is not the method, so the
//! call is not written as its body (`respond_to?(source)` raised on lobsters' search parse). An untyped receiver in a
//! program with such a class takes the class's `try` where it answers one, and ActiveSupport's otherwise. A receiver
//! only a subclass's method types (parslet's `Parser#try` calling the `root` each parser defines) takes its own.

use super::emit_and_run;

const PROBE: &str = r#"class Atom
  def try(source, context, consume_all)
    source + (consume_all ? "!" : "?")
  end
end

class Grammar
  def run(source)
    root.try(source, self, true)
  end
end

class WordGrammar < Grammar
  def initialize
    @atom = Atom.new
  end

  def root
    @atom
  end
end

class Plain
  def label
    "plain"
  end
end

class Probe
  def initialize(raw)
    @raw = raw
    @atom = Atom.new
  end

  def typed
    source = "atom"
    @atom.try(source, self, true)
  end

  # (untyped)

  def grammar
    source = "word"
    WordGrammar.new.run(source)
  end

  # (picked)
end
"#;

const UNTYPED: &str = "  def untyped\n    name = \"label\"\n    JSON.parse(@raw)[\"word\"].try(name) || \"none\"\n  end\n";
const PICKED: &str = "  def picked\n    name = \"label\"\n    pick = @raw.empty? ? Atom.new : Plain.new\n    pick.try(name)\n  end\n";

fn app() -> emit_and_run::Overlay {
    let probe = PROBE.replace("  # (untyped)\n", UNTYPED).replace("  # (picked)\n", PICKED);
    let text = "probe.typed + \" \" + probe.untyped + \" \" + probe.picked + \" \" + probe.grammar";
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/probe\", to: \"probes#index\"\n")
        .write("lib/probe.rb", &probe)
        .write(
            "app/controllers/probes_controller.rb",
            &format!("class ProbesController < ApplicationController\n  def index\n    probe = Probe.new('{{\"word\":\"hey\"}}')\n    render plain: {text}\n  end\nend\n"),
        )
}

const EXPECTED: &str = "atom! none plain word!";

#[test]
fn a_class_s_own_try_is_called() {
    let run = app().run_ruby(&format!(
        r##"response = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/probe", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
raise "GET /probe answered #{{response[0]}}" unless response[0] == 200
text = +""
response[2].each {{ |part| text << part }}
raise "probe: #{{text.inspect}}" unless text == "{EXPECTED}"
puts "own try passed"
"##
    ));
    run.assert_passes();
    let probe = std::fs::read_to_string(run.emitted.join("app/models/probe.rb")).expect("emitted probe");
    assert!(probe.contains("@atom.try(source, self, true)"), "{probe}");
    // A method only the subclasses define answers as they do, so `root` is an Atom or nil and its own `try` is called.
    assert!(!probe.contains("public_send(source"), "{probe}");
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_class_s_own_try_is_called_on_spinel() {
    let run = app().run_spinel(&format!(
        r##"controller = ProbesController.new
controller.request_method = "GET"
controller.params = {{}}
controller.process_action(:index)
raise "probe: #{{controller.body}}" unless controller.body == "{EXPECTED}"
puts "own try passed"
"##
    ));
    run.assert_passes();
}

/// A subclass that answers `root` through its `method_missing` is not bounded by the subclasses' typed answers: its
/// String takes ActiveSupport's `try`, which answers nil for a name the String lacks.
#[test]
fn a_subclass_s_method_missing_keeps_active_support_s_try() {
    let probe = PROBE.replace("  # (untyped)\n", "").replace("  # (picked)\n", "  def missing\n    MissingGrammar.new.run(\"word\").inspect\n  end\n").replace(
        "class Plain\n",
        "class MissingGrammar < Grammar\n  def method_missing(name, *args)\n    \"missing\"\n  end\n\n  def respond_to_missing?(name, include_private = false)\n    true\n  end\nend\n\nclass Plain\n",
    );
    let run = emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/probe\", to: \"probes#index\"\n")
        .write("lib/probe.rb", &probe)
        .write(
            "app/controllers/probes_controller.rb",
            "class ProbesController < ApplicationController\n  def index\n    probe = Probe.new(\"\")\n    render plain: probe.grammar + \" \" + probe.missing\n  end\nend\n",
        )
        .run_ruby(
            r##"response = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/probe", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
text = +""
response[2].each { |part| text << part }
raise "probe: #{response[0]} #{text.inspect}" unless response[0] == 200 && text == "word! nil"
puts "method_missing try passed"
"##,
        );
    run.assert_passes();
    let grammar = std::fs::read_to_string(run.emitted.join("app/models/grammar.rb")).expect("emitted grammar");
    assert!(grammar.contains("public_send(source"), "{grammar}");
}

/// A base class with a `method_missing` and subclasses that define `root`: a plain instance's call answers the
/// `method_missing` (a String, ActiveSupport's `try`), and a subclass's its own `root` (the Atom's own `try`), so the
/// call is typed by both.
const LOOSE: &str = r#"class Atom
  def try(source, context, consume_all)
    source + (consume_all ? "!" : "?")
  end
end

class LooseGrammar
  def run(source)
    root.try(source, self, true)
  end

  def method_missing(name, *args)
    "missing"
  end
end

class AtomGrammar < LooseGrammar
  def root
    Atom.new
  end
end

class Probe
  def both
    [AtomGrammar.new.run("word"), LooseGrammar.new.run("word").inspect].join(" ")
  end
end
"#;

// Not on Spinel: a class whose `method_missing` answers every name is refused there before this call matters.
fn loose_app(probe: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/probe\", to: \"probes#index\"\n")
        .write("lib/probe.rb", probe)
        .write(
            "app/controllers/probes_controller.rb",
            "class ProbesController < ApplicationController\n  def index\n    render plain: Probe.new.both\n  end\nend\n",
        )
}

#[test]
fn a_base_s_method_missing_and_the_subclasses_answers_are_both_taken() {
    loose_runs(LOOSE);
}

/// A subclass whose `root` comes from a module it includes: its answer is not known here, so the call is not typed
/// by the `method_missing` alone.
#[test]
fn a_subclass_s_mixed_in_answer_beside_a_base_s_method_missing_is_not_left_out() {
    let mixed = LOOSE.replace(
        "class AtomGrammar < LooseGrammar\n  def root\n    Atom.new\n  end\nend\n",
        "module AtomRoot\n  def root\n    Atom.new\n  end\nend\n\nclass AtomGrammar < LooseGrammar\n  include AtomRoot\nend\n",
    );
    assert_ne!(mixed, LOOSE);
    loose_runs(&mixed);
}

/// The same where the subclass sits in a namespace and its include names the module from the top (`::AtomRoot`).
#[test]
fn a_nested_subclass_s_top_level_include_beside_a_base_s_method_missing_is_found() {
    let nested = LOOSE.replace(
        "class AtomGrammar < LooseGrammar\n  def root\n    Atom.new\n  end\nend\n",
        "module AtomRoot\n  def root\n    Atom.new\n  end\nend\n\nmodule Grammars\n  class AtomGrammar < LooseGrammar\n    include ::AtomRoot\n  end\nend\n",
    )
    .replace("AtomGrammar.new.run", "Grammars::AtomGrammar.new.run");
    assert_ne!(nested, LOOSE);
    loose_runs(&nested);
}

fn loose_runs(probe: &str) {
    let run = loose_app(probe).run_ruby(
            r##"response = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/probe", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
text = +""
response[2].each { |part| text << part }
raise "probe: #{response[0]} #{text.inspect}" unless response[0] == 200 && text == "word! nil"
puts "base method_missing try passed"
"##,
        );
    run.assert_passes();
}

