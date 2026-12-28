//! An error in the boot code of an in-repo engine names its file and line (roundhouse#2642). The blocks are read ahead
//! of the walk that registers the app's files, and were reported with no position.

use super::emit_and_run;
use roundhouse::project::BuildTarget;

const ENGINE: &str = "module Telemetry
  class Engine < ::Rails::Engine
    initializer \"telemetry.hooks\" do
      ActiveSupport.on_load(:active_record) { Telemetry::Probe.start }
      ActionMailer::Base.register_observer(Telemetry::Probe)
    end
    config.after_initialize do
      ActionMailer::Base.add_delivery_method :probe, Telemetry::Probe
    end
  end
end
";

#[test]
fn an_engine_initializers_error_names_its_file_and_line() {
    let lock = std::fs::read_to_string(roundhouse::fixtures::real_blog().join("Gemfile.lock"))
        .expect("the fixture's lock")
        .replacen("DEPENDENCIES\n", "DEPENDENCIES\n  telemetry!\n", 1);
    let (_emitted, app, errors) = emit_and_run::real_blog()
        .write("Gemfile.lock", &format!("PATH\n  remote: engines/telemetry\n  specs:\n    telemetry (0.1.0)\n\n{lock}"))
        .write("engines/telemetry/lib/telemetry/engine.rb", ENGINE)
        .write("engines/telemetry/app/models/telemetry/probe.rb", "module Telemetry\n  class Probe\n    def self.start\n      nil\n    end\n\n    def self.delivered_email(message)\n      nil\n    end\n  end\nend\n")
        .emit_with_app(BuildTarget::Ruby);
    for (call, line) in [("on_load", 4), ("add_delivery_method", 8)] {
        let error = errors
            .iter()
            .find(|d| d.message.contains(&format!("no known method `{call}`")))
            .unwrap_or_else(|| panic!("no error for `{call}`: {errors:?}"));
        let path = app.source_path(error.span.file).unwrap_or_else(|| panic!("`{call}` has no position: {error:?}"));
        assert!(path.ends_with("engines/telemetry/lib/telemetry/engine.rb"), "{path}");
        assert_eq!(ENGINE[..error.span.start as usize].matches('\n').count() + 1, line, "{call}");
    }
    // The observer is registered (`ingest::mail_hooks`; `mail_hooks` runs one).
    assert!(!errors.iter().any(|d| d.message.contains("register_observer")), "{errors:?}");
}
