//! Rails turns YJIT on at the end of boot (railties 8.1.4 `finisher.rb`, `enable_yjit`) when `config.yjit` is set:
//! `config.load_defaults` 7.2 and 8.0 set it everywhere, 8.1 and later outside development and test
//! (`!Rails.env.local?`), and an explicit `config.yjit = …` wins (in `config/application.rb` or an initializer for every
//! environment, in `config/environments/<name>.rb` for its own). The emitted app booted in each environment answers as
//! Rails would.

use super::emit_and_run;

const SCRIPT: &str = r#"puts "yjit #{defined?(RubyVM::YJIT) ? RubyVM::YJIT.enabled? : "absent"}""#;

fn app(load_defaults: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog().edit(
        "config/application.rb",
        "config.load_defaults 8.1",
        &format!("config.load_defaults {load_defaults}"),
    )
}

fn with_line(overlay: emit_and_run::Overlay, path: &str, line: &str) -> emit_and_run::Overlay {
    overlay.edit(path, "Rails.application.configure do", &format!("Rails.application.configure do\n  {line}"))
}

/// The emitted app's answer alone: a YJIT the shell turns on (`RUBY_YJIT_ENABLE=1`, or `--jit`, `--yjit…`,
/// `--enable=yjit` in `RUBYOPT`) is kept out of the process. `require` is loaded ahead of the app, before its boot.
fn yjit_with(overlay: emit_and_run::Overlay, env: &str, require: Option<&std::path::Path>) -> String {
    let rubyopt = std::env::var("RUBYOPT").unwrap_or_default();
    let mut rubyopt: Vec<String> =
        rubyopt.split_whitespace().filter(|o| !o.contains("jit")).map(str::to_string).collect();
    if let Some(path) = require {
        rubyopt.push(format!("-r{}", path.display()));
    }
    let rubyopt = rubyopt.join(" ");
    let run =
        overlay.run_ruby_env(SCRIPT, &[("RAILS_ENV", env), ("RUBY_YJIT_ENABLE", "0"), ("RUBYOPT", rubyopt.as_str())]);
    run.assert_passes();
    run.stdout.lines().find(|l| l.starts_with("yjit ")).unwrap_or_default().to_string()
}

fn yjit_in(overlay: emit_and_run::Overlay, env: &str) -> String {
    yjit_with(overlay, env, None)
}

#[test]
fn load_defaults_8_1_turns_yjit_on_in_production() {
    assert_eq!(yjit_in(app("8.1"), "production"), "yjit true");
}

#[test]
fn load_defaults_8_1_leaves_yjit_off_in_test() {
    assert_eq!(yjit_in(app("8.1"), "test"), "yjit false");
}

#[test]
fn load_defaults_8_2_keeps_8_1s_rule() {
    // Campfire's `config.load_defaults 8.2`, on Rails main.
    assert_eq!(yjit_in(app("8.2"), "production"), "yjit true");
    assert_eq!(yjit_in(app("8.2"), "test"), "yjit false");
}

#[test]
fn load_defaults_7_2_turns_yjit_on_in_test_too() {
    assert_eq!(yjit_in(app("7.2"), "test"), "yjit true");
}

#[test]
fn load_defaults_8_0_turns_yjit_on_in_test_too() {
    assert_eq!(yjit_in(app("8.0"), "test"), "yjit true");
}

#[test]
fn load_defaults_7_1_leaves_yjit_off_in_production() {
    assert_eq!(yjit_in(app("7.1"), "production"), "yjit false");
}

#[test]
fn a_ruby_without_yjit_boots_where_yjit_is_due() {
    // Rails' guard, `defined?(RubyVM::YJIT.enable)`: JRuby, or a CRuby built without YJIT.
    let path = std::env::temp_dir().join(format!("roundhouse-no-yjit-{}.rb", std::process::id()));
    std::fs::write(&path, "RubyVM.send(:remove_const, :YJIT)\n").expect("write the require");
    let answer = yjit_with(app("8.1"), "production", Some(&path));
    let _ = std::fs::remove_file(&path);
    assert_eq!(answer, "yjit absent");
}

#[test]
fn an_application_config_yjit_false_wins_over_load_defaults() {
    let overlay = emit_and_run::real_blog().edit(
        "config/application.rb",
        "config.load_defaults 8.1",
        "config.load_defaults 8.1\n    config.yjit = false",
    );
    assert_eq!(yjit_in(overlay, "production"), "yjit false");
}

#[test]
fn an_environment_file_sets_yjit_for_its_own_environment_only() {
    let overlay = || with_line(emit_and_run::real_blog(), "config/environments/development.rb", "config.yjit = true");
    assert_eq!(yjit_in(overlay(), "development"), "yjit true");
    assert_eq!(yjit_in(overlay(), "test"), "yjit false");
}

#[test]
fn an_environment_file_turns_yjit_on_where_load_defaults_does_not() {
    let overlay = || with_line(app("7.1"), "config/environments/production.rb", "config.yjit = true");
    assert_eq!(yjit_in(overlay(), "production"), "yjit true");
    assert_eq!(yjit_in(overlay(), "test"), "yjit false");
}

#[test]
fn an_environment_file_turns_yjit_off_for_its_own_environment() {
    let overlay = with_line(emit_and_run::real_blog(), "config/environments/production.rb", "config.yjit = false");
    assert_eq!(yjit_in(overlay, "production"), "yjit false");
}

#[test]
fn an_initializer_turns_yjit_on_in_every_environment() {
    let overlay = app("7.1").write("config/initializers/yjit.rb", "Rails.application.config.yjit = true\n");
    assert_eq!(yjit_in(overlay, "test"), "yjit true");
}

#[test]
fn an_initializer_wins_over_an_environment_file() {
    // Rails runs the initializers after `config/environments/<name>.rb`.
    let overlay = with_line(app("7.1"), "config/environments/production.rb", "config.yjit = true")
        .write("config/initializers/yjit.rb", "Rails.application.config.yjit = false\n");
    assert_eq!(yjit_in(overlay, "production"), "yjit false");
}

#[test]
fn an_initializer_rails_configuration_yjit_false_wins_over_load_defaults() {
    // `Rails.configuration` is the spelling of Rails 8.1's `new_framework_defaults_8_1.rb`.
    let overlay = emit_and_run::real_blog().write("config/initializers/yjit.rb", "Rails.configuration.yjit = false\n");
    assert_eq!(yjit_in(overlay, "production"), "yjit false");
}

#[test]
fn a_config_yjit_inside_a_block_comment_is_not_read() {
    let overlay = app("7.1").write(
        "config/initializers/yjit.rb",
        "=begin\nRails.application.config.yjit = true\n=end\n",
    );
    assert_eq!(yjit_in(overlay, "test"), "yjit false");
}

#[test]
fn an_app_setting_that_ends_in_yjit_is_not_rails_config_yjit() {
    let overlay = app("7.1").edit(
        "config/application.rb",
        "config.load_defaults 7.1",
        "config.load_defaults 7.1\n    config.x.configuration.yjit = true",
    );
    assert_eq!(yjit_in(overlay, "production"), "yjit false");
}

#[test]
fn an_environment_named_with_ruby_interpolation_is_matched_literally() {
    let env = "staging-#{1}";
    let overlay = app("7.1").write(
        &format!("config/environments/{env}.rb"),
        "Rails.application.configure do\n  config.yjit = true\nend\n",
    );
    assert_eq!(yjit_in(overlay, env), "yjit true");
}

#[test]
fn a_config_yjit_the_build_cannot_read_leaves_yjit_off() {
    // Unset, the variable gives Rails `false` too.
    let overlay = emit_and_run::real_blog().edit(
        "config/application.rb",
        "config.load_defaults 8.1",
        "config.load_defaults 8.1\n    config.yjit = ENV[\"APP_YJIT\"] == \"1\"",
    );
    assert_eq!(yjit_in(overlay, "production"), "yjit false");
}

#[test]
fn a_config_yjit_behind_a_trailing_if_leaves_yjit_off() {
    // Unset, the variable leaves Rails' `false` from `load_defaults` 7.1.
    let overlay = app("7.1").edit(
        "config/application.rb",
        "config.load_defaults 7.1",
        "config.load_defaults 7.1\n    config.yjit = true if ENV[\"APP_YJIT\"]",
    );
    assert_eq!(yjit_in(overlay, "production"), "yjit false");
}

#[test]
fn a_config_yjit_inside_an_uncalled_method_is_not_read() {
    let overlay = app("7.1").write(
        "config/initializers/yjit.rb",
        "def configure_yjit\n  Rails.application.config.yjit = true\nend\nyjit_later = -> { Rails.application.config.yjit = true }\n",
    );
    assert_eq!(yjit_in(overlay, "test"), "yjit false");
}

#[test]
fn a_config_yjit_on_the_right_of_a_short_circuit_leaves_yjit_off() {
    let overlay = app("7.1").write(
        "config/initializers/yjit.rb",
        "false && (Rails.application.config.yjit = true)\ntrue || (Rails.application.config.yjit = true)\n",
    );
    assert_eq!(yjit_in(overlay, "test"), "yjit false");
}

#[test]
fn a_config_yjit_in_a_rescue_leaves_yjit_off() {
    let overlay = app("7.1").write(
        "config/initializers/yjit.rb",
        "begin\n  nil\nrescue StandardError\n  Rails.application.config.yjit = true\nend\n",
    );
    assert_eq!(yjit_in(overlay, "test"), "yjit false");
}

