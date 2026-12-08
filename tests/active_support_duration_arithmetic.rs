//! `ActiveSupport::Duration` arithmetic (`+`, `-`, `*`, `/`, `-@`) and `in_*`
//! unit conversions (`in_milliseconds`, `in_seconds`, `in_minutes`, …) across
//! both the Ruby overlay and the Spinel runtime.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use roundhouse::project::BuildTarget;

#[test]
fn duration_arithmetic_and_in_conversions_work_on_ruby_overlay() {
    let run = emit_and_run::empty_app().run_ruby(
        r#"h = ActiveSupport::Duration.hour(1)
d = ActiveSupport::Duration.seconds(60)
res = [
  (h + 15).to_i,
  (h - ActiveSupport::Duration.minutes(30)).to_i,
  (d * 2).to_i,
  (h / ActiveSupport::Duration.minutes(30)).to_i,
  (h / 2).to_i,
  (-d).to_i,
  d.in_milliseconds,
  d.in_seconds,
  d.in_minutes,
  h.in_hours,
]
expected = [3615, 1800, 120, 2, 1800, -60, 60000, 60, 1.0, 1.0]
raise "expected #{expected.inspect}, got #{res.inspect}" unless res == expected
puts "OK"
"#,
    );
    run.assert_passes();
    assert_eq!(run.stdout, "OK\n", "stderr:\n{}", run.stderr);
}

#[test]
fn spinel_duration_supports_arithmetic_and_in_conversions() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r#"
module ActiveSupport
  def self.now; Time.now; end
end
require_relative "runtime/spinel/active_support_duration"

h = ActiveSupport::Duration.hour(1)
d = ActiveSupport::Duration.seconds(60)
res = [
  (h + 15).to_i,
  (h - ActiveSupport::Duration.minutes(30)).to_i,
  (d * 2).to_i,
  (h / ActiveSupport::Duration.minutes(30)).to_i,
  (h / 2).to_i,
  (-d).to_i,
  d.in_milliseconds,
  d.in_seconds,
  d.in_minutes,
  h.in_hours,
]
expected = [3615, 1800, 120, 2, 1800, -60, 60000, 60, 1.0, 1.0]
raise "expected #{expected.inspect}, got #{res.inspect}" unless res == expected
puts "OK"
"#;
    let out = Command::new("ruby")
        .current_dir(root)
        .args(["-e", script])
        .output()
        .expect("run ruby");
    assert!(
        out.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "OK\n");

    // Static analyzer admits arithmetic and `in_*` methods on `ActiveSupport::Duration`
    // with zero errors.
    let files: Vec<(&str, &str)> = vec![
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
        ),
        (
            "app/models/timer.rb",
            r#"
class Timer
  WINDOW = 1.hour
  DEADLINE = 60.seconds

  def self.ms
    extended = WINDOW + 15
    extended.to_i + DEADLINE.in_milliseconds
  end
end
"#,
        ),
        (
            "app/controllers/pings_controller.rb",
            "class PingsController < ApplicationController\n  def show\n    render plain: Timer.ms.to_s\n  end\nend\n",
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
}
