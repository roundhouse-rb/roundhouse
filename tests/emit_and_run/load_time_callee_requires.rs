//! A constant whose value calls a class method as its file loads (et-orbi's `ZONES_OLSON = TZInfo::Timezone.all…`):
//! what that method runs names classes too, and they must be loaded first. Ruby has them by et-orbi's
//! `require 'tzinfo'`; the emitted files load in name order, so `AZone` loaded ahead of the classes `Registry.all`
//! reaches (a class method, the `new` it makes and the `initialize` its parent's `super` runs) and raised NameError.
//! So do the defaults the call leaves to run: an optional one ahead of a required one the call fills, and the
//! ancestor's that a `super()` passes nothing for, even after a call that gave them all; and what a closure called
//! right there (`-> { … }.call`) calls, its parameter defaults the call leaves to run included. A keyword default the call supplies does not run.

use super::emit_and_run;

const ZONE: &str = r#"module AZone
  NAMES = Registry.all.map { |n| n.upcase }
  TOTAL = Registry.value(5, 7) + Registry.value(7)
  PICKED = ChildPick.pick(1)
  LATE = -> { Registry.late }.call
  KEYED = Registry.keyed(k: 2)
  OPTED = ->(x = Registry.opted) { x }.call
  UNPACKED = proc { |x = Registry.unpacked, y = 0| x }.call([])
end
"#;

const REGISTRY: &str = r#"class Registry
  def self.all
    source.names
  end

  def self.source
    Source.get
  end

  def self.late
    ZLate::VALUE
  end

  def self.keyed(k: ZKeyed::VALUE)
    k
  end

  def self.opted
    ZOpted::VALUE
  end

  def self.unpacked
    ZUnpacked::VALUE
  end

  def self.value(x = ZDefault::VALUE, required)
    x + required
  end
end
"#;

const PICK: &str = r#"class ParentPick
  def self.pick(x = ZSuper::VALUE)
    x
  end
end

class ChildPick < ParentPick
  def self.pick(y)
    super() + y
  end
end
"#;

const SOURCE: &str = r#"class SourceBase
  def initialize
    @cache = Cache.new
  end
end

class Source < SourceBase
  def self.get
    new
  end

  def initialize
    super
    @names = Seed::NAMES
  end

  def names
    @names
  end
end
"#;

const CACHE: &str = "class Cache\nend\n";
const SEED: &str = "module Seed\n  NAMES = [\"utc\", \"jst\"].freeze\nend\n";

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/probe\", to: \"probes#index\"\n")
        .write("lib/a_zone.rb", ZONE)
        .write("lib/registry.rb", REGISTRY)
        .write("lib/source.rb", SOURCE)
        .write("lib/zz_cache.rb", CACHE)
        .write("lib/zz_seed.rb", SEED)
        .write("lib/child_pick.rb", PICK)
        .write("lib/zz_default.rb", "module ZDefault\n  VALUE = 30\nend\n")
        .write("lib/zz_super.rb", "module ZSuper\n  VALUE = 40\nend\n")
        .write("lib/zz_late.rb", "module ZLate\n  VALUE = 3\nend\n")
        .write("lib/zz_keyed.rb", "module ZKeyed\n  VALUE = 9\nend\n")
        .write("lib/zz_opted.rb", "module ZOpted\n  VALUE = 8\nend\n")
        .write("lib/zz_unpacked.rb", "module ZUnpacked\n  VALUE = 5\nend\n")
        .write("app/controllers/probes_controller.rb", "class ProbesController < ApplicationController\n  def index\n    render plain: AZone::NAMES.join(\",\") + \":\" + AZone::TOTAL.to_s + \":\" + AZone::PICKED.to_s + \":\" + AZone::LATE.to_s + \":\" + AZone::KEYED.to_s + \":\" + AZone::OPTED.to_s + \":\" + AZone::UNPACKED.to_s\n  end\nend\n")
}

#[test]
fn what_a_load_time_call_reaches_is_loaded_first() {
    let run = app().run_ruby(
        r##"response = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/probe", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
raise "GET /probe answered #{response[0]}" unless response[0] == 200
text = +""
response[2].each { |part| text << part }
raise "probe: #{text.inspect}" unless text == "UTC,JST:49:41:3:2:8:5"
puts "load-time callee passed"
"##,
    );
    run.assert_passes();
    // A keyword the call supplies leaves its default unrun, so the zone does not load the default's file.
    let zone = std::fs::read_to_string(run.emitted.join("app/models/azone.rb")).expect("emitted zone");
    assert!(!zone.contains("zkeyed"), "{zone}");
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn what_a_load_time_call_reaches_is_loaded_first_on_spinel() {
    let run = app().run_spinel(
        r##"controller = ProbesController.new
controller.request_method = "GET"
controller.params = {}
controller.process_action(:index)
raise "probe: #{controller.body}" unless controller.body == "UTC,JST:49:41:3:2:8:5"
puts "load-time callee passed"
"##,
    );
    run.assert_passes();
}
