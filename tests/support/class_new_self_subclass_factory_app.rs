//! Shared fixture and script for `tests/class_new_self_subclass_factory.rs`
//! and its native Spinel twin in `tests/spinel_toolchain/class_new_self_subclass_factory.rs`.

use super::emit_and_run;

pub fn subclass_factory_overlay() -> emit_and_run::Overlay {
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

pub const SUBCLASS_START_SCRIPT: &str = r#"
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
