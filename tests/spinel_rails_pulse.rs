//! rails_pulse remote-mode package on the Spinel tree
//! (`runtime/gems/rails_pulse/`, registered by `src/gems/rails_pulse.rs`).

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use roundhouse::project::BuildTarget;

const LOCK: &str = "\
GIT
  remote: https://github.com/virtual360-io/rails_pulse.git
  revision: 34355db0101dc1c94c82b09219d376e759dcfeb6
  branch: remote-mode
  specs:
    rails_pulse (0.5.1.pre.3)
      rails (>= 7.2.0, < 9.0.0)

PLATFORMS
  ruby

DEPENDENCIES
  rails_pulse!

BUNDLED WITH
   2.5.0
";

fn app(with_gem: bool) -> emit_and_run::Overlay {
    let overlay = emit_and_run::empty_app()
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n");
    if with_gem { overlay.write("Gemfile.lock", LOCK) } else { overlay }
}

#[test]
fn the_package_ships_when_the_lock_pins_rails_pulse() {
    let (emitted, errors) = app(true).emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let boot = std::fs::read_to_string(emitted.join("boot.rb")).unwrap();
    let hooks = boot.find("require_relative \"runtime/request_hooks\"\n").expect("the hooks load");
    let package = boot
        .find("require_relative \"runtime/gems/rails_pulse/rails_pulse\"\n")
        .expect("the package loads");
    assert!(hooks < package, "{boot}");
    assert!(emitted.join("runtime/gems/rails_pulse/rails_pulse.rb").is_file());
}

#[test]
fn without_rails_pulse_nothing_of_it_ships() {
    let (emitted, _) = app(false).emit(BuildTarget::Spinel);
    let boot = std::fs::read_to_string(emitted.join("boot.rb")).unwrap();
    assert!(!boot.contains("require_relative \"runtime/gems/rails_pulse"), "{boot}");
    assert!(!emitted.join("runtime/gems/rails_pulse").exists());
}

#[test]
fn a_gemfile_require_false_keeps_the_package_out() {
    let (emitted, _) = app(true)
        .write("Gemfile", "gem \"rails_pulse\", require: false\n")
        .emit(BuildTarget::Spinel);
    let boot = std::fs::read_to_string(emitted.join("boot.rb")).unwrap();
    assert!(!boot.contains("require_relative \"runtime/gems/rails_pulse"), "{boot}");
}
