//! Tests static specialization of class-method `Class.new(self)` subclass
//! factories (`Sub = Base.for(self)` where `def self.for(log) = Class.new(self)
//! { define_singleton_method(:log) { log } }`) and `Net::HTTP.start`
//! instantiating the subclass (`new(...)` instead of `HTTP.new(...)`).

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;

use roundhouse::project::BuildTarget;

#[test]
fn class_method_subclass_factory_specializes_subclasses_and_base_methods() {
    let files: Vec<(&str, &str)> = vec![
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
        ),
        (
            "app/services/log_line.rb",
            r#"
require "net/http"

module LogLine
  class Connection < Net::HTTP
    def self.for(log) = Class.new(self) { define_singleton_method(:log) { log } }

    def tag_name
      log = self.class.log
      log.label
    end
  end
end
"#,
        ),
        (
            "app/services/alpha.rb",
            r#"
module Alpha
  module CallLog
    Connection = LogLine::Connection.for(self)

    def self.label
      "alpha"
    end
  end
end
"#,
        ),
        (
            "app/services/beta.rb",
            r#"
module Beta
  module CallLog
    Connection = LogLine::Connection.for(self)

    def self.label
      "beta"
    end
  end
end
"#,
        ),
        (
            "app/controllers/pings_controller.rb",
            r##"
class PingsController < ApplicationController
  def show
    a = Alpha::CallLog::Connection.new("example.com", 80)
    b = Beta::CallLog::Connection.new("example.com", 80)
    render plain: "#{a.tag_name},#{b.tag_name}"
  end
end
"##,
        ),
    ];

    let tree: HashMap<PathBuf, Vec<u8>> = files
        .into_iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest");
    let diags = roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Spinel);
    let errors: Vec<_> = diags
        .iter()
        .filter(|d| d.severity == roundhouse::diagnostic::Severity::Error)
        .collect();
    assert!(errors.is_empty(), "unexpected errors: {errors:#?}");

    let emitted = roundhouse::emit::ruby::emit_library(&app);
    let base = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("log_line/connection.rb"))
        .expect("log_line/connection.rb");
    assert!(
        !base.content.contains("Class.new") && !base.content.contains("define_singleton_method"),
        "expected factory method to avoid Class.new/define_singleton_method:\n{}",
        base.content
    );
    assert!(
        base.content.contains("Alpha::CallLog.label")
            && base.content.contains("Beta::CallLog.label"),
        "expected tag_name to specialize self.class.log to static constant calls:\n{}",
        base.content
    );

    let alpha_conn = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("alpha/call_log/connection.rb"))
        .expect("alpha/call_log/connection.rb");
    assert!(
        alpha_conn.content.contains("class Connection < LogLine::Connection")
            && alpha_conn.content.contains("def self.log")
            && alpha_conn.content.contains("Alpha::CallLog"),
        "unexpected alpha/call_log/connection.rb:\n{}",
        alpha_conn.content
    );

    let beta_conn = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("beta/call_log/connection.rb"))
        .expect("beta/call_log/connection.rb");
    assert!(
        beta_conn.content.contains("class Connection < LogLine::Connection")
            && beta_conn.content.contains("Beta::CallLog"),
        "unexpected beta/call_log/connection.rb:\n{}",
        beta_conn.content
    );
}

fn subclass_factory_overlay() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write(
            "app/services/log_line.rb",
            r#"
require "net/http"

module LogLine
  class Connection < Net::HTTP
    def self.for(log) = Class.new(self) { define_singleton_method(:log) { log } }

    def tag_name
      log = self.class.log
      log.label
    end
  end
end
"#,
        )
        .write(
            "app/services/alpha.rb",
            r#"
module Alpha
  module CallLog
    Connection = LogLine::Connection.for(self)

    def self.label
      "alpha"
    end
  end
end
"#,
        )
        .write(
            "app/services/beta.rb",
            r#"
module Beta
  module CallLog
    Connection = LogLine::Connection.for(self)

    def self.label
      "beta"
    end
  end
end
"#,
        )
}

#[test]
fn class_method_subclass_factory_runs_under_ruby_overlay() {
    let run = subclass_factory_overlay().run_ruby(
        r#"
a = Alpha::CallLog::Connection.new("example.com", 80)
b = Beta::CallLog::Connection.new("example.com", 80)
raise "a tag" unless a.tag_name == "alpha"
raise "b tag" unless b.tag_name == "beta"
raise "a log" unless Alpha::CallLog::Connection.log == Alpha::CallLog
raise "b log" unless Beta::CallLog::Connection.log == Beta::CallLog
raise "for alpha" unless LogLine::Connection.for(Alpha::CallLog) == Alpha::CallLog::Connection
raise "for beta" unless LogLine::Connection.for(Beta::CallLog) == Beta::CallLog::Connection
raise "is_a" unless a.is_a?(LogLine::Connection) && a.is_a?(Net::HTTP)
puts "OK"
"#,
    );
    run.assert_passes();
    assert_eq!(run.stdout, "OK\n", "stderr:\n{}", run.stderr);
}

const SUBCLASS_START_SCRIPT: &str = r#"
alpha_init = Alpha::CallLog::Connection.new("example.com", 80)
alpha_seen = alpha_init
alpha_started_inside = false
alpha_res = Alpha::CallLog::Connection.start("example.com", 80) do |http|
  alpha_seen = http
  alpha_started_inside = http.started?
  raise "alpha class: #{http.class}" unless http.instance_of?(Alpha::CallLog::Connection)
  raise "alpha is_a" unless http.is_a?(LogLine::Connection) && http.is_a?(Net::HTTP)
  raise "alpha tag: #{http.tag_name.inspect}" unless http.tag_name == "alpha"
  http.tag_name
end
raise "alpha result: #{alpha_res.inspect}" unless alpha_res == "alpha"
raise "alpha block did not assign seen" if alpha_seen.equal?(alpha_init)
raise "alpha started inside" unless alpha_started_inside
raise "alpha finished after" if alpha_seen.started?

beta_init = Beta::CallLog::Connection.new("example.com", 80)
beta_seen = beta_init
beta_started_inside = false
beta_res = Beta::CallLog::Connection.start("example.com", 80) do |http|
  beta_seen = http
  beta_started_inside = http.started?
  raise "beta class: #{http.class}" unless http.instance_of?(Beta::CallLog::Connection)
  raise "beta tag: #{http.tag_name.inspect}" unless http.tag_name == "beta"
  http.tag_name
end
raise "beta result: #{beta_res.inspect}" unless beta_res == "beta"
raise "beta block did not assign seen" if beta_seen.equal?(beta_init)
raise "beta started inside" unless beta_started_inside
raise "beta finished after" if beta_seen.started?

puts "START_OK"
"#;

#[test]
fn class_method_subclass_factory_start_runs_spinel_emitted_runtime_under_ruby() {
    let (emitted, errors) = subclass_factory_overlay().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "unexpected Spinel emit errors:\n{}", errors.join("\n"));

    let script = format!(
        r#"require_relative "runtime/net_http"
require_relative "app/models/alpha/call_log"
require_relative "app/models/beta/call_log"
require_relative "app/models/log_line/connection"
require_relative "app/models/alpha/call_log/connection"
require_relative "app/models/beta/call_log/connection"
{SUBCLASS_START_SCRIPT}"#
    );
    let output = Command::new("ruby")
        .args(["-e", &script])
        .current_dir(&emitted)
        .env_remove("BUNDLE_GEMFILE")
        .env_remove("RUBYOPT")
        .output()
        .expect("run ruby against emitted Spinel runtime");
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout) == "START_OK\n",
        "emitted Spinel runtime failed under Ruby:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn class_method_subclass_factory_start_runs_natively_on_spinel() {
    let run = subclass_factory_overlay().run_spinel_slim(
        &["runtime/net_http"],
        SUBCLASS_START_SCRIPT,
    );
    run.assert_passes();
    assert_eq!(run.stdout, "START_OK\n", "stderr:\n{}", run.stderr);
}

#[test]
fn class_method_factory_review_regressions_run_under_ruby_overlay() {
    let run = emit_and_run::empty_app()
        .write(
            "app/services/factory_cases.rb",
            r#"
class Base
  ARG = 999
  class String; end

  def self.setting
    :default
  end

  def self.first(val) = Class.new(self) { define_singleton_method(:setting) { val } }
  def self.second(val) = Class.new(self) { define_singleton_method(:setting) { val } }

  def value
    self.class.setting
  end

  def conditional_local(flag)
    x = self.class.setting if flag
    x
  end

  def tail_assign
    @seen = true
    x = self.class.setting
  end

  def seen?
    @seen == true
  end
end

module AlphaVal
  def self.tag = :alpha
end

module BetaVal
  def self.tag = :beta
end

module Owner
  ARG = 42
  One = ::Base.first(AlphaVal)
  Two = ::Base.second(BetaVal)
  WithOwnerArg = ::Base.first(ARG)
  WithRootedString = ::Base.first(::String)
  DynamicCustom = ::Base.first("custom")
  Overwritten = ::Base.first(AlphaVal)
  Overwritten = nil
end

class ChildOverride < Owner::One
  def self.setting
    :child_override
  end
end

class PlainChild < Owner::One
end

module Nest
  class Base
    def self.make_top(val) = Class.new(::Base) { define_singleton_method(:setting) { val } }
  end
end

module NestOwner
  FromTop = Nest::Base.make_top(AlphaVal)
end
"#,
        )
        .run_ruby(
            r#"
# 1. Dynamic non-materialized factory call preserved on Ruby.
raise "dynamic setting" unless Owner::DynamicCustom.setting == "custom"
raise "dynamic value" unless Owner::DynamicCustom.new.value == "custom"

# 2. Both factories on Base specialize instance dispatch.
raise "one value" unless Owner::One.new.value == AlphaVal
raise "two value" unless Owner::Two.new.value == BetaVal

# 3. Plain Base instance keeps its original getter value.
raise "base value" unless Base.new.value == :default

# 4. Descendant overriding self.setting is not hijacked; plain descendant inherits.
raise "child override" unless ChildOverride.new.value == :child_override
raise "plain child" unless PlainChild.new.value == AlphaVal

# 5. Multiple writes to a constant decline materialization and preserve final write.
raise "overwritten should be nil" unless Owner::Overwritten.nil?

# 6. Class.new(::Base) inside Nest::Base inherits from ::Base, not Nest::Base.
raise "nest top superclass" unless NestOwner::FromTop.superclass == ::Base

# 7. Constant argument resolves in Owner scope and preserves :: root marker.
raise "owner arg" unless Owner::WithOwnerArg.new.value == 42
raise "rooted string" unless Owner::WithRootedString.new.value == ::String

# 8. Conditional local assignment returns nil when condition is false.
one = Owner::One.new
raise "cond false" unless one.conditional_local(false).nil?
raise "cond true" unless one.conditional_local(true) == AlphaVal

# 9. Tail assignment preserves the assigned value instead of dropping the statement.
raise "tail assign" unless one.tail_assign == AlphaVal
raise "tail seen" unless one.seen?

puts "ALL_OK"
"#,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "ALL_OK\n", "stderr:\n{}", run.stderr);
}

#[test]
fn class_method_factory_multi_factory_and_base_fallback_on_spinel() {
    let files: Vec<(&str, &str)> = vec![
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
        ),
        (
            "app/services/multi.rb",
            r#"
class Base
  def self.setting
    :default
  end

  def self.first(val) = Class.new(self) { define_singleton_method(:setting) { val } }
  def self.second(val) = Class.new(self) { define_singleton_method(:setting) { val } }

  def value
    self.class.setting
  end
end

module A
  def self.tag = :a
end

module B
  def self.tag = :b
end

module Holder
  One = Base.first(A)
  Two = Base.second(B)
end
"#,
        ),
        (
            "app/controllers/pings_controller.rb",
            "class PingsController < ApplicationController\n  def show\n    render plain: \"ok\"\n  end\nend\n",
        ),
    ];

    let tree: HashMap<PathBuf, Vec<u8>> = files
        .into_iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest");
    let diags = roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Spinel);
    let errors: Vec<_> = diags
        .iter()
        .filter(|d| d.severity == roundhouse::diagnostic::Severity::Error)
        .collect();
    assert!(errors.is_empty(), "unexpected errors: {errors:#?}");

    let emitted = roundhouse::emit::ruby::emit_library(&app);
    let base = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("base.rb"))
        .expect("base.rb");
    assert!(
        base.content.contains("instance_of?(::Holder::One)")
            && base.content.contains("instance_of?(::Holder::Two)"),
        "expected exact-class dispatch for both factories:\n{}",
        base.content
    );
    assert!(
        base.content.contains("self.class.setting"),
        "expected Base#value fallback to preserve self.class.setting when Base defines it:\n{}",
        base.content
    );
}
