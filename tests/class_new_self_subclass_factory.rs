//! Tests static specialization of class-method `Class.new(self)` subclass
//! factories (`Sub = Base.for(self)` where `def self.for(log) = Class.new(self)
//! { define_singleton_method(:log) { log } }`) and `Net::HTTP.start`
//! instantiating the subclass (`new(...)` instead of `HTTP.new(...)`).

#[path = "support/class_new_self_subclass_factory_app.rs"]
mod class_new_self_subclass_factory_app;
#[path = "support/emit_and_run.rs"]
mod emit_and_run;
#[path = "support/prerequisite.rs"]
mod prerequisite;

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;

use class_new_self_subclass_factory_app::{subclass_factory_overlay, SUBCLASS_START_SCRIPT};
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
# Ordinary Ruby factory calls return fresh distinct subclasses.
fresh1 = LogLine::Connection.for(Alpha::CallLog)
fresh2 = LogLine::Connection.for(Alpha::CallLog)
raise "fresh1 should not alias materialized" if fresh1.equal?(Alpha::CallLog::Connection)
raise "fresh calls should be distinct" if fresh1.equal?(fresh2)
raise "fresh1 log" unless fresh1.log == Alpha::CallLog
raise "fresh1 tag" unless fresh1.new("example.com", 80).tag_name == "alpha"
raise "is_a" unless a.is_a?(LogLine::Connection) && a.is_a?(Net::HTTP)
puts "OK"
"#,
    );
    run.assert_passes();
    assert_eq!(run.stdout, "OK\n", "stderr:\n{}", run.stderr);
}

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
    let Some(output) = prerequisite::output_of(
        Command::new("ruby")
            .args(["-e", &script])
            .current_dir(&emitted)
            .env_remove("BUNDLE_GEMFILE")
            .env_remove("RUBYOPT"),
    ) else {
        return;
    };
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout) == "START_OK\n",
        "emitted Spinel runtime failed under Ruby:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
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

  def probe_other
    OtherTarget.new.instance_eval { self.class.setting }
  end

  def defined_local
    x = self.class.setting
    [defined?(x), x]
  end

  def seen?
    @seen == true
  end
end

class OtherTarget
  def self.setting
    :other
  end
end

module AlphaVal
  def self.tag = :alpha
end

module BetaVal
  def self.tag = :beta
end

module Owner
  ARG = ::String
  module Target
    def self.tag = :owner_target
  end
  One = ::Base.first(AlphaVal)
  Two = ::Base.second(BetaVal)
  WithOwnerArg = ::Base.first(ARG)
  WithOwnerTarget = ::Base.first(Target)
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

module ShadowNest
  class Class
    def self.new(x)
      x
    end
  end

  class Base
    def self.make(val)
      Class.new(self) { define_singleton_method(:setting) { val } }
    end
  end
end

module ShadowOwner
  Sub = ShadowNest::Base.make(::String)
end
"#,
        )
        .write(
            "app/services/split_base_first.rb",
            r#"
class SplitBase
  def marker
    :first_opening
  end
end
"#,
        )
        .write(
            "app/services/split_base_second.rb",
            r#"
class SplitBase
  def self.make(val) = Class.new(self) { define_singleton_method(:setting) { val } }

  def fetch
    self.class.setting
  end
end

module SplitOwner
  Sub = SplitBase.make(AlphaVal)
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

# 7. Value constant captures value once even if rebound; declared module & ::String resolve properly.
raise "owner arg before rebind" unless Owner::WithOwnerArg.setting == ::String
Owner.send(:remove_const, :ARG)
Owner.const_set(:ARG, ::Integer)
raise "owner arg after rebind" unless Owner::WithOwnerArg.setting == ::String
raise "owner arg value after rebind" unless Owner::WithOwnerArg.new.value == ::String
raise "owner target" unless Owner::WithOwnerTarget.new.value == Owner::Target
raise "rooted string" unless Owner::WithRootedString.new.value == ::String

# 8. Ordinary Ruby factory calls return fresh distinct classes.
f1 = ::Base.first(::String)
f2 = ::Base.first(::String)
raise "f1 aliased WithRootedString" if f1.equal?(Owner::WithRootedString)
raise "f1 aliased f2" if f1.equal?(f2)
raise "f1 setting" unless f1.setting == ::String

# 9. Conditional local assignment returns nil when condition is false.
one = Owner::One.new
raise "cond false" unless one.conditional_local(false).nil?
raise "cond true" unless one.conditional_local(true) == AlphaVal

# 10. Tail assignment preserves the assigned value instead of dropping the statement.
raise "tail assign" unless one.tail_assign == AlphaVal
raise "tail seen" unless one.seen?

# 11. Shadowed ShadowNest::Class.new(self) is not treated as built-in Class.new.
raise "shadowed Class.new" unless ShadowOwner::Sub == ShadowNest::Base

# 12. instance_eval on another object does not specialize outer self's getter.
raise "probe_other" unless one.probe_other == :other

# 13. defined?(x) keeps local variable semantics ("local-variable", not "constant").
raise "defined_local" unless one.defined_local == ["local-variable", AlphaVal]

# 14. Multi-opening SplitBase rewrites & restores factory in its defining opening.
raise "split sub" unless SplitOwner::Sub.new.fetch == AlphaVal
raise "split marker" unless SplitOwner::Sub.new.marker == :first_opening
raise "split dynamic" unless SplitBase.make("dyn").new.fetch == "dyn"

puts "ALL_OK"
"#,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "ALL_OK\n", "stderr:\n{}", run.stderr);
}

#[test]
fn class_method_factory_spinel_descendants_split_openings_self_change_and_defined() {
    let files: Vec<(&str, &str)> = vec![
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
        ),
        (
            "app/services/split_a.rb",
            r#"
class Base
  def marker
    :first
  end
end
"#,
        ),
        (
            "app/services/split_b.rb",
            r#"
class Other
  def self.setting
    :other
  end
end

class Base
  def self.make(val) = Class.new(self) { define_singleton_method(:setting) { val } }

  def value
    self.class.setting
  end

  def probe_other
    Other.new.instance_eval { self.class.setting }
  end

  def probe_default_other
    Other.new.instance_exec { |x = self.class.setting| x }
  end

  def defined_local
    x = self.class.setting
    defined?(x)
  end

  def defined_receiver
    x = self.class.setting
    defined?(x.tag)
  end
end

module A
  def self.tag = :a
end

module Holder
  One = Base.make(A)
end

class PlainChild < Holder::One
end

class GrandChild < PlainChild
end

class ChildOverride < Holder::One
  def self.setting
    :override
  end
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
        !base.content.contains("Class.new") && !base.content.contains("define_singleton_method"),
        "expected factory in second opening to be rewritten:\n{}",
        base.content
    );
    assert!(
        base.content.contains("instance_of?(::Holder::One)")
            && base.content.contains("instance_of?(::PlainChild)")
            && base.content.contains("instance_of?(::GrandChild)"),
        "expected AOT dispatch for materialized class and proven descendants:\n{}",
        base.content
    );
    assert!(
        base.content.contains("instance_of?(::ChildOverride)")
            && base.content.contains("::ChildOverride.setting"),
        "expected ChildOverride branch to dispatch to ::ChildOverride.setting instead of raising:\n{}",
        base.content
    );
    let probe_idx = base.content.find("def probe_other").expect("def probe_other");
    let probe_default_idx = base
        .content
        .find("def probe_default_other")
        .expect("def probe_default_other");
    let defined_idx = base.content.find("def defined_local").expect("def defined_local");
    let defined_recv_idx = base
        .content
        .find("def defined_receiver")
        .expect("def defined_receiver");
    let probe_body = &base.content[probe_idx..probe_default_idx];
    assert!(
        !probe_body.contains("::A") && probe_body.contains("self.class.setting"),
        "probe_other must not specialize getter across instance_eval:\n{probe_body}"
    );
    let probe_default_body = &base.content[probe_default_idx..defined_idx];
    assert!(
        !probe_default_body.contains("::A") && probe_default_body.contains("self.class.setting"),
        "probe_default_other must not specialize getter in instance_exec block default:\n{probe_default_body}"
    );
    let defined_body = &base.content[defined_idx..defined_recv_idx];
    assert!(
        defined_body.contains("defined?(x)") && !defined_body.contains("defined?(::A)"),
        "defined_local must keep local operand for defined?(x):\n{defined_body}"
    );
    let defined_recv_body = &base.content[defined_recv_idx..];
    assert!(
        defined_recv_body.contains("x = ::A") && defined_recv_body.contains("defined?(x.tag)"),
        "defined_receiver must retain x assignment when defined?(x.tag) reads x:\n{defined_recv_body}"
    );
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

#[test]
fn class_method_factory_declines_conditional_factory_and_rebound_enclosing_namespace() {
    let files: Vec<(&str, &str)> = vec![
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
        ),
        (
            "app/services/guarded.rb",
            r#"
class CondBase
  if ENV["ENABLE"]
    def self.make(val) = Class.new(self) { define_singleton_method(:setting) { val } }
  end
end

module Stable
  module Leaf
  end
end

module ReboundHolder
  module Arg
  end
end

class MutBase
  def self.make(val) = Class.new(self) { define_singleton_method(:setting) { val } }
end

module Owner
  CondSub = CondBase.make(::Stable::Leaf)
  ReboundSub = MutBase.make(::ReboundHolder::Arg)
end

class Rebinder
  def self.swap
    Object.const_set(:ReboundHolder, Stable)
  end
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
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Ruby);

    let materialized_names: Vec<&str> = app
        .library_classes
        .iter()
        .map(|lc| lc.name.0.as_str())
        .collect();
    assert!(
        !materialized_names.contains(&"Owner::CondSub"),
        "conditionally defined factory must not be materialized: {materialized_names:?}"
    );
    assert!(
        !materialized_names.contains(&"Owner::ReboundSub"),
        "argument under rebound enclosing namespace must not be materialized: {materialized_names:?}"
    );
}

/// A base method the factory's specialization restores on JRuby still loses `Ractor`, which JRuby never shipped:
/// the restore ran after the target pass that rewrites `Ractor.make_shareable`.
#[test]
fn a_restored_base_method_on_jruby_has_no_ractor() {
    let files: Vec<(&str, &str)> = vec![
        ("config/routes.rb", "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n"),
        (
            "app/services/shared_base.rb",
            r#"
class SharedBase
  def self.make(val) = Class.new(self) { define_singleton_method(:setting) { val } }

  def value
    Ractor.make_shareable([])
    self.class.setting
  end
end

module Owner
  SharedSub = SharedBase.make(:x)
end
"#,
        ),
        (
            "app/controllers/pings_controller.rb",
            "class PingsController < ApplicationController\n  def show\n    render plain: \"ok\"\n  end\nend\n",
        ),
    ];
    let tree: HashMap<PathBuf, Vec<u8>> = files.into_iter().map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec())).collect();
    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest");
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Jruby);
    let base = app.library_classes.iter().find(|lc| lc.name.0.as_str() == "SharedBase").expect("SharedBase");
    let value = base.methods.iter().find(|m| m.name.as_str() == "value").expect("SharedBase#value");
    let body = format!("{:?}", value.body);
    assert!(!body.contains("\"Ractor\""), "JRuby kept Ractor in the restored body: {body}");
}
