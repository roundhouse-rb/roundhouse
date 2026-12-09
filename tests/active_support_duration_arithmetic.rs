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
[:+, :-, :*, :/].each do |op|
  raised = false
  begin
    d.public_send(op, "5")
  rescue TypeError
    raised = true
  end
  raise "expected TypeError for #{op} with String" unless raised
end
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
[:+, :-, :*, :/].each do |op|
  raised = false
  begin
    d.public_send(op, "5")
  rescue TypeError
    raised = true
  end
  raise "expected TypeError for #{op} with String" unless raised
end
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

    // Fractional-capable getters (`in_seconds`, `in_milliseconds`, `seconds`, `value`)
    // are typed as `Integer | Float`, while `to_i` remains `Int`.
    let odd_files: Vec<(&str, &str)> = vec![
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
        ),
        (
            "app/models/timer.rb",
            r#"
class Timer
  def self.frac_in_seconds = (ActiveSupport::Duration.seconds(7) - 0.5).in_seconds
  def self.frac_in_ms = (ActiveSupport::Duration.seconds(7) - 0.5).in_milliseconds
  def self.frac_seconds = (ActiveSupport::Duration.seconds(7) - 0.5).seconds
  def self.frac_value = (ActiveSupport::Duration.seconds(7) - 0.5).value
  def self.ok_to_i = (ActiveSupport::Duration.seconds(7) - 0.5).to_i
end
"#,
        ),
        (
            "app/controllers/pings_controller.rb",
            "class PingsController < ApplicationController\n  def show\n    render plain: Timer.ok_to_i.to_s\n  end\nend\n",
        ),
    ];
    let odd_tree: HashMap<PathBuf, Vec<u8>> = odd_files
        .into_iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let mut odd_app = roundhouse::ingest::ingest_app_from_tree(odd_tree).expect("ingest");
    roundhouse::analyze::Analyzer::new(&odd_app).analyze(&mut odd_app);
    let timer = odd_app
        .library_classes
        .iter()
        .find(|lc| lc.name.0.as_str() == "Timer")
        .expect("Timer");
    let ty_of = |name: &str| {
        timer
            .methods
            .iter()
            .find(|m| m.name.as_str() == name)
            .and_then(|m| m.body.ty.clone())
            .unwrap_or_else(|| panic!("missing type for Timer.{name}"))
    };
    let int_or_float = roundhouse::ty::Ty::Union {
        variants: vec![roundhouse::ty::Ty::Int, roundhouse::ty::Ty::Float].into(),
    };
    assert_eq!(ty_of("frac_in_seconds"), int_or_float);
    assert_eq!(ty_of("frac_in_ms"), int_or_float);
    assert_eq!(ty_of("frac_seconds"), int_or_float);
    assert_eq!(ty_of("frac_value"), int_or_float);
    assert_eq!(ty_of("ok_to_i"), roundhouse::ty::Ty::Int);
}
