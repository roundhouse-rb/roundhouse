//! Tests static specialization of class-method `Class.new(self)` subclass
//! factories (`Sub = Base.for(self)` where `def self.for(log) = Class.new(self)
//! { define_singleton_method(:log) { log } }`) and `Net::HTTP.start`
//! instantiating the subclass (`new(...)` instead of `HTTP.new(...)`).

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use std::collections::HashMap;
use std::path::PathBuf;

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
    let run = emit_and_run::empty_app()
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
        .run_ruby(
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
