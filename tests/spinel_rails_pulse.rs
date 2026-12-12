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

#[test]
fn rails_pulse_configure_block_is_carried_into_boot_initializers() {
    let (emitted, errors) = app(true)
        .write(
            "config/initializers/rails_pulse.rb",
            "RailsPulse.configure do |config|\n  config.enabled = false\n  config.ignored_routes = [\"/up\"]\nend\n",
        )
        .emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let initializers = std::fs::read_to_string(emitted.join("config/initializers.rb"))
        .expect("config/initializers.rb should exist");
    assert!(
        initializers.contains("RailsPulse.configure") && initializers.contains("config.enabled = false"),
        "expected RailsPulse.configure block in config/initializers.rb:\n{initializers}"
    );
    assert!(
        initializers.contains("config.ignored_routes"),
        "expected ignored_routes setting in config/initializers.rb:\n{initializers}"
    );
    let boot = std::fs::read_to_string(emitted.join("boot.rb")).unwrap();
    let pkg = boot.find("require_relative \"runtime/gems/rails_pulse/rails_pulse\"").expect("package load");
    let init = boot.find("config/initializers").expect("initializers load");
    assert!(pkg < init, "rails_pulse package must load before config/initializers.rb:\n{boot}");
}

#[test]
fn ruby_target_loads_rails_pulse_when_referenced_and_skips_it_otherwise() {
    let (with_ref, errors) = app(true)
        .write(
            "app/controllers/health_controller.rb",
            "class HealthController < ApplicationController\n  def show\n    render plain: RailsPulse.enabled?.to_s\n  end\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw { get '/health', to: 'health#show' }\n")
        .emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let facades = std::fs::read_to_string(with_ref.join("runtime/gem_facades.rb")).unwrap();
    let gemfile = std::fs::read_to_string(with_ref.join("Gemfile")).unwrap();
    assert!(facades.contains("\"rails_pulse\""), "expected ruby gem_facades.rb to require rails_pulse:\n{facades}");
    assert!(gemfile.contains("rails_pulse"), "expected ruby Gemfile to declare rails_pulse:\n{gemfile}");

    let (without_ref, errors) = app(false).emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let facades_unused = std::fs::read_to_string(without_ref.join("runtime/gem_facades.rb")).unwrap();
    assert!(
        !facades_unused.contains("\"rails_pulse\""),
        "expected unused app not to require rails_pulse:\n{facades_unused}"
    );
}
