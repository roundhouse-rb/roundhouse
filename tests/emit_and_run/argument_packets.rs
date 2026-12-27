//! Argument packets (`...`, `*`, `**`, `**name`) whose one destination no declaration names, bound by the emitted Ruby as by
//! CRuby running the source (#2641), and the ones the framework answers, refused.

use std::process::Command;

use super::emit_and_run;

const PRELUDE: &str = include_str!("../support/argument_packets/prelude.rb");
const PACKETS: &str = include_str!("../support/argument_packets/packets.rb");
const REOPENED: &str = include_str!("../support/argument_packets/packets_reopened.rb");
const REOPENING: &str = include_str!("../support/argument_packets/packets_reopening.rb");
const CORE: &str = include_str!("../support/argument_packets/packets_core.rb");
const GEMS: &str = include_str!("../support/argument_packets/packets_gems.rb");

fn answers_as_cruby(files: &[(&str, &str)], script: &str) {
    let script = format!("{PRELUDE}{script}");
    let source: String = files.iter().map(|(_, source)| *source).collect();
    let native = Command::new("ruby").args(["-e", &format!("{source}\n{script}")]).output().expect("spawn ruby");
    assert!(native.status.success(), "{}", String::from_utf8_lossy(&native.stderr));
    let run = files
        .iter()
        .fold(emit_and_run::real_blog(), |app, (name, source)| app.write(&format!("app/models/{name}.rb"), source))
        .run_ruby(&script);
    run.assert_passes();
    assert_eq!(run.stdout, String::from_utf8_lossy(&native.stdout));
}

#[test]
fn a_packet_binds_where_ruby_dispatches_it() {
    answers_as_cruby(
        &[("packets", PACKETS), ("packets_reopened", REOPENED), ("packets_reopening", REOPENING), ("packets_core", CORE)],
        include_str!("../support/argument_packets/script.rb"),
    );
}

#[test]
fn the_gems_forwarding_calls_answer_as_the_gems() {
    answers_as_cruby(&[("packets_gems", GEMS)], include_str!("../support/argument_packets/gems_script.rb"));
}

#[test]
fn a_record_behind_an_untyped_receiver_binds_the_packet() {
    let run = emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  scope :titled, ->(t, lim: 9) { where(title: t).limit(lim) }\n  def self.latest(t, lim: 9) = where(title: t).limit(lim)\n  def marks(a, b: 1, **c) = [a, b, c]\n",
        )
        .write(
            "app/models/opaque.rb",
            "class Opaque\n  def initialize(o) = @o = o\n  def update(...) = @o.update(...)\n  def where(...) = @o.where(...)\n  def titled(...) = @o.titled(...)\n  def sent(...) = @o.public_send(...)\nend\n",
        )
        .run_ruby(
            r#"article = Article.create!(title: "first", body: "a body long enough")
raise "update" unless Opaque.new(article).update(title: "second") && article.reload.title == "second"
raise "where" unless Opaque.new(Article).where(title: "second").to_a.size == 1
raise "scope" unless Opaque.new(Article).titled("second").to_a.size == 1 && Opaque.new(Article).titled("second", lim: 0).to_a.empty?
raise "class method" unless Opaque.new(Article).sent(:latest, "second", lim: 1).to_a.size == 1
raise "keywords" unless Opaque.new(article).sent(:marks, 1, b: 4, q: 5) == [1, 4, {q: 5}]
"#,
        );
    run.assert_passes();
}

#[test]
fn a_packet_the_framework_answers_stays_refused() {
    for (path, source) in [
        ("app/helpers/packet_helper.rb", "module PacketHelper\n  def fancy(...) = link_to(...)\nend\n"),
        ("app/controllers/packets_controller.rb", "class PacketsController < ApplicationController\n  def index = go(\"x\")\n  private\n  def go(...) = render(...)\nend\n"),
        ("app/models/packet.rb", "class Packet\n  def rows(...) = Article.where(...)\nend\n"),
        ("app/models/packet.rb", "class Packet\n  def cut(...) = \"abc\".truncate(...)\nend\n"),
        ("app/models/packet.rb", "class Packet\n  def initialize(o) = @o = o\n  def add(...) = @o.errors.add(...)\nend\n"),
        ("app/models/packet.rb", "class Packet\n  def initialize(o) = @o = o\n  def attempt(...) = @o.try(...)\nend\n"),
        ("app/models/packet.rb", "Packet = Data.define(:x) do\n  def self.at(...) = new(...)\nend\n"),
        ("app/models/concerns/packet.rb", "module Packet\n  def go(...) = update(...)\nend\n"),
    ] {
        let (_, errors) = emit_and_run::real_blog().write(path, source).emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("full argument forwarding")), "{source}\n{errors:?}");
    }
}

/// The packets the Spinel lane runs, on Ruby.
#[test]
fn the_packets_spinel_binds_answer_the_same_on_ruby() {
    super::argument_packets_spinel::app().run_ruby(super::argument_packets_spinel::SCRIPT).assert_passes();
}

/// `Array.new(...)`: Spinel refuses the call where its counts differ, and `Enumerator.new(...)` runs there without its block.
#[test]
fn a_packet_to_a_class_of_rubys_own_is_refused_on_spinel_alone() {
    use roundhouse::project::BuildTarget;
    for call in ["Array.new(...)", "Enumerator.new(...)", "\"abc\".sub(...)"] {
        let app = || emit_and_run::real_blog().write("app/models/packet.rb", &format!("class Packet\n  def made(...) = {call}\nend\n"));
        let (_, errors) = app().emit(BuildTarget::Spinel);
        assert!(errors.iter().any(|e| e.contains("full argument forwarding")), "{call}: {errors:?}");
        let (_, errors) = app().emit(BuildTarget::Ruby);
        assert!(errors.is_empty(), "{call}: {errors:?}");
    }
}
