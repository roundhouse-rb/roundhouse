//! A Hash ivar filled under a key whose type is not known (aasm's `@events[name] = Event.new(...)`): the sidecar
//! declared its key String, which Spinel believed, and a Symbol key raised there.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write(
        "app/models/event_table.rb",
        "class EventTable\n  attr_reader :events, :counts, :tags\n\n  def initialize\n    @events = {}\n    @counts = {}\n    @tags = {}\n  end\n\n  def add(name, event)\n    @events[name] = event\n    self\n  end\n\n  def count(word)\n    @counts[word.to_s] = word.to_s.length\n    self\n  end\n\n  def tag(key, text)\n    @tags[key] = text\n    self\n  end\n\n  def self.tagged\n    EventTable.new.tag(:lines, \"three\")\n  end\nend\n",
    )
}

const SCRIPT: &str = "t = EventTable.new\nt.send(:add, :start, \"s\")\nt.send(:add, \"stop\", \"t\")\nraise t.events.inspect unless t.events[:start] == \"s\" && t.events[\"stop\"] == \"t\" && t.events[\"start\"].nil?\nt.count(:abc)\nraise t.counts.inspect unless t.counts[\"abc\"] == 3\nputs \"untyped keys passed\"\n";

#[test]
fn a_hash_filled_under_an_unknown_key_is_not_declared_string_keyed() {
    let (emitted, errors) = app().emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let path = ["app/models/event_table.rbs", "sig/app/models/event_table.rbs"].map(|p| emitted.join(p)).into_iter().find(|p| p.exists()).expect("event_table.rbs");
    let sidecar = std::fs::read_to_string(path).unwrap();
    assert!(sidecar.contains("attr_reader events: Hash[untyped, untyped]"), "{sidecar}");
    assert!(sidecar.contains("attr_reader counts: Hash[String, Integer]"), "{sidecar}");
    // A key its caller types, which the first round of analysis does not see.
    assert!(sidecar.contains("attr_reader tags: Hash[Symbol, String]"), "{sidecar}");
    app().run_ruby(SCRIPT).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_symbol_key_written_through_an_unknown_parameter_runs_on_spinel() {
    let run = app().run_spinel(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("untyped keys passed"), "{}", run.stdout);
}
