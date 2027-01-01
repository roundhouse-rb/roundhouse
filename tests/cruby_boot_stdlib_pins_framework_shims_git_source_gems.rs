//! Regressions for CRuby boot gem-pinning, ActiveSupport dependency detection,
//! `$LOADED_FEATURES` Rails framework shims, and plain-Ruby GIT source gems:
//! 1. Locked stdlib/default gem versions (`bigdecimal`, `psych`) are activated
//!    at the top of `boot.rb` BEFORE `runtime/active_support_bigdecimal` and
//!    `require "yaml"`, avoiding `Gem::ConflictError` against external gems.
//! 2. `loads_active_support` inspects in-repo PATH engine direct dependencies
//!    and resolves required features against each dependency's installed `lib/`
//!    (e.g. `require "anyway"` in `anyway_config` -> `active_support/core_ext/hash/indifferent_access`,
//!    or `require "globalid"` -> `global_id` -> `active_support`), compiling
//!    such plain-Ruby gems from source instead of eagerly requiring them natively
//!    before Roundhouse's runtime boots.
//! 3. `boot.rb` registers Roundhouse's Rails framework entrypoints via a virtual
//!    `$LOAD_PATH` sentinel + `$LOADED_FEATURES` before loading `app/` so dynamic
//!    `require` calls (e.g. `require orm_name`) natively return `false` instead
//!    of activating conflicting real Rails gems.
//! 4. Plain-Ruby `GIT`-sourced gems installed in a locked Bundler checkout
//!    (both direct uses and extenders of compiled source gems) are admitted by
//!    `auto_source_gems` and retained on `--target ruby`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;
#[path = "support/scratch.rs"]
mod scratch;

use std::path::PathBuf;
use std::process::Command;

#[test]
fn cruby_boot_pins_stdlib_gems_blocks_framework_requires_and_compiles_git_and_as_gems() {
    let root = scratch::dir("rh_cruby_boot_shims_git");
    let gem_home = root.join("gem_home");
    let gems_dir = gem_home.join("gems");
    let bundler_gems = gem_home.join("bundler/gems");

    // 1. Plain-Ruby gem (`fake_auth`) that depends on railties (so compiled from source).
    let fake_auth_lib = gems_dir.join("fake_auth-1.0.0/lib");
    std::fs::create_dir_all(&fake_auth_lib).unwrap();
    std::fs::write(
        fake_auth_lib.join("fake_auth.rb"),
        "module FakeAuth\n  def self.modules\n    @modules ||= []\n  end\n  def self.add_module(name)\n    modules << name\n  end\nend\n",
    )
    .unwrap();

    // 2. Plain-Ruby GIT gem (`fake_auth_saml`) extending `fake_auth` (installed under bundler/gems/<name>-<rev12>).
    let saml_dir = bundler_gems.join("fake_auth_saml-abcdef123456");
    let saml_lib = saml_dir.join("lib");
    std::fs::create_dir_all(&saml_lib).unwrap();
    std::fs::write(
        saml_dir.join("fake_auth_saml.gemspec"),
        "Gem::Specification.new { |s| s.name = \"fake_auth_saml\"; s.version = \"0.5.0\" }\n",
    )
    .unwrap();
    std::fs::write(
        saml_lib.join("fake_auth_saml.rb"),
        "require \"fake_auth\"\nmodule FakeAuthSaml\n  def self.enabled?\n    true\n  end\nend\nFakeAuth.add_module(:saml)\n",
    )
    .unwrap();

    // 3. Engine-declared gem (`fake_metrics`) requiring `fake_cfg` via non-matching feature name `"fcfg"`,
    //    which unconditionally requires `"active_support/core_ext/hash/indifferent_access"`.
    let fake_metrics_lib = gems_dir.join("fake_metrics-1.0.0/lib");
    std::fs::create_dir_all(&fake_metrics_lib).unwrap();
    std::fs::write(
        fake_metrics_lib.join("fake_metrics.rb"),
        "require \"fcfg\"\nmodule FakeMetrics\n  def self.label\n    \"metrics:#{FakeCfg.mode}\"\n  end\nend\n",
    )
    .unwrap();

    let fake_cfg_lib = gems_dir.join("fake_cfg-1.0.0/lib");
    std::fs::create_dir_all(&fake_cfg_lib).unwrap();
    std::fs::write(
        fake_cfg_lib.join("fcfg.rb"),
        "begin\n  require \"active_support/core_ext/hash/indifferent_access\"\nrescue LoadError\nend\nmodule FakeCfg\n  def self.mode\n    \"compiled\"\n  end\nend\n",
    )
    .unwrap();
    std::fs::write(fake_cfg_lib.join("fake_cfg.rb"), "require \"fcfg\"\n").unwrap();

    // 3b. Two installed versions of a stdlib gem (`csv` 3.2.8 locked + 3.3.5 newer) plus
    //     an external gem pinning `csv (= 3.2.8)`, so the runtime probe proves the early pin
    //     genuinely activates `3.2.8` before `require "csv"` instead of defaulting to `3.3.5`.
    let specs_dir = gem_home.join("specifications");
    std::fs::create_dir_all(&specs_dir).unwrap();
    for ver in ["3.2.8", "3.3.5"] {
        let csv_lib = gems_dir.join(format!("csv-{ver}/lib"));
        std::fs::create_dir_all(&csv_lib).unwrap();
        std::fs::write(
            csv_lib.join("csv.rb"),
            format!("class CSV\n  VERSION = \"{ver}\"\nend\n"),
        )
        .unwrap();
        std::fs::write(
            specs_dir.join(format!("csv-{ver}.gemspec")),
            format!(
                "Gem::Specification.new do |s|\n  s.name = \"csv\"\n  s.version = \"{ver}\"\n  s.summary = \"csv\"\n  s.authors = [\"test\"]\n  s.require_paths = [\"lib\"]\nend\n"
            ),
        )
        .unwrap();
    }
    let consumer_lib = gems_dir.join("fake_csv_consumer-1.0.0/lib");
    std::fs::create_dir_all(&consumer_lib).unwrap();
    std::fs::write(
        consumer_lib.join("fake_csv_consumer.rb"),
        "require \"csv\"\nmodule FakeCsvConsumer\n  def self.ver; CSV::VERSION; end\nend\n",
    )
    .unwrap();
    std::fs::write(
        specs_dir.join("fake_csv_consumer-1.0.0.gemspec"),
        "Gem::Specification.new do |s|\n  s.name = \"fake_csv_consumer\"\n  s.version = \"1.0.0\"\n  s.summary = \"consumer\"\n  s.authors = [\"test\"]\n  s.require_paths = [\"lib\"]\n  s.add_runtime_dependency(\"csv\", [\"= 3.2.8\"])\nend\n",
    )
    .unwrap();

    // 4. App with an in-repo PATH engine, BigDecimal + YAML + CSV usage, dynamic `require` of Rails framework,
    //    plus `FakeAuth`, `FakeAuthSaml`, and `FakeMetrics`.
    let app_dir = root.join("app_proj");
    let write = |rel: &str, body: &str| {
        let p = app_dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    };

    write(
        "Gemfile",
        concat!(
            "source \"https://rubygems.org\"\n",
            "gem \"rails\", \"8.1.4\"\n",
            "gem \"fake_auth\", \"1.0.0\"\n",
            "gem \"fake_auth_saml\", git: \"https://example.com/fake_auth_saml.git\", ref: \"abcdef1234567890\"\n",
            "gem \"my_engine\", path: \"engines/my_engine\"\n",
        ),
    );
    write(
        "Gemfile.lock",
        concat!(
            "GIT\n",
            "  remote: https://example.com/fake_auth_saml.git\n",
            "  revision: abcdef1234567890abcdef1234567890abcdef12\n",
            "  specs:\n",
            "    fake_auth_saml (0.5.0)\n",
            "      fake_auth (>= 1.0)\n",
            "\n",
            "PATH\n",
            "  remote: engines/my_engine\n",
            "  specs:\n",
            "    my_engine (0.1.0)\n",
            "      fake_metrics (= 1.0.0)\n",
            "\n",
            "GEM\n",
            "  remote: https://rubygems.org/\n",
            "  specs:\n",
            "    activesupport (8.1.4)\n",
            "    bigdecimal (3.3.1)\n",
            "    csv (3.2.8)\n",
            "    fake_auth (1.0.0)\n",
            "      railties (>= 7.0)\n",
            "    fake_cfg (1.0.0)\n",
            "    fake_metrics (1.0.0)\n",
            "      fake_cfg (= 1.0.0)\n",
            "    psych (3.3.4)\n",
            "    rails (8.1.4)\n",
            "      activesupport (= 8.1.4)\n",
            "      railties (= 8.1.4)\n",
            "    railties (8.1.4)\n",
            "      activesupport (= 8.1.4)\n",
            "\n",
            "PLATFORMS\n",
            "  ruby\n",
            "\n",
            "DEPENDENCIES\n",
            "  fake_auth (= 1.0.0)\n",
            "  fake_auth_saml!\n",
            "  my_engine!\n",
            "  rails (= 8.1.4)\n",
        ),
    );
    write(
        "engines/my_engine/my_engine.gemspec",
        "Gem::Specification.new do |s|\n  s.name = \"my_engine\"\n  s.version = \"0.1.0\"\n  s.add_dependency \"fake_metrics\", \"1.0.0\"\nend\n",
    );
    write(
        "engines/my_engine/lib/my_engine.rb",
        "module MyEngine\n  def self.metric\n    FakeMetrics.label\n  end\nend\n",
    );
    write(
        "config/application.rb",
        "require_relative \"boot\"\nBundler.require(*Rails.groups)\n",
    );
    write("config/routes.rb", "Rails.application.routes.draw do\nend\n");
    write(
        "db/schema.rb",
        "ActiveRecord::Schema.define do\n  create_table \"widgets\" do |t|\n    t.decimal \"price\"\n  end\nend\n",
    );
    write(
        "app/models/application_record.rb",
        "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n",
    );
    write(
        "app/models/widget.rb",
        concat!(
            "require \"bigdecimal\"\n",
            "require \"yaml\"\n",
            "require \"csv\"\n",
            "class Widget < ApplicationRecord\n",
            "  def self.probe\n",
            "    orm = \"active_record\"\n",
            "    ar_req = require(orm)\n",
            "    as_req = require(\"active_support/core_ext/hash/indifferent_access\")\n",
            "    [ar_req, as_req, FakeAuth.modules, FakeAuthSaml.enabled?, MyEngine.metric, BigDecimal(\"1.5\").to_s(\"F\")]\n",
            "  end\n",
            "end\n",
        ),
    );

    let out_dir = root.join("emitted");
    let status = Command::new(env!("CARGO_BIN_EXE_roundhouse"))
        .env("GEM_PATH", &gem_home)
        .args(["--target", "ruby", "--allow-unsupported"])
        .arg(&app_dir)
        .arg("-o")
        .arg(&out_dir)
        .output()
        .expect("run roundhouse emit");
    let out_text = format!(
        "{}{}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(
        status.status.success(),
        "expected emit success, got:\n{out_text}"
    );

    // Verify boot.rb pins bigdecimal & psych BEFORE active_support_bigdecimal and yaml,
    // and does NOT eagerly `require "fake_metrics"` natively at top of boot.rb.
    let boot = std::fs::read_to_string(out_dir.join("boot.rb")).unwrap();
    let bd_pin = boot.find("_rh_activate_gem.call(\"bigdecimal\", \"3.3.1\", \"3\")");
    let bd_req = boot.find("require_relative \"runtime/active_support_bigdecimal\"");
    assert!(
        bd_pin.is_some() && bd_req.is_some() && bd_pin.unwrap() < bd_req.unwrap(),
        "expected bigdecimal pin before runtime/active_support_bigdecimal in boot.rb:\n{}",
        &boot[..boot.len().min(2000)]
    );
    let psych_pin = boot.find("_rh_activate_gem.call(\"psych\", \"3.3.4\", \"3\")");
    let yaml_req = boot.find("require \"yaml\"");
    assert!(
        psych_pin.is_some() && yaml_req.is_some() && psych_pin.unwrap() < yaml_req.unwrap(),
        "expected psych pin before require \"yaml\" in boot.rb:\n{}",
        &boot[..boot.len().min(2000)]
    );
    let csv_pin = boot.find("_rh_activate_gem.call(\"csv\", \"3.2.8\", \"3\")");
    let csv_req = boot.find("require \"csv\"");
    assert!(
        csv_pin.is_some() && csv_req.is_some() && csv_pin.unwrap() < csv_req.unwrap(),
        "expected csv pin before require \"csv\" in boot.rb:\n{}",
        &boot[..boot.len().min(2000)]
    );
    assert!(
        !boot.contains("require \"fake_metrics\""),
        "rails-dependent engine gem fake_metrics must not be required natively in boot.rb"
    );

    // Execute the emitted app on CRuby and verify:
    // - early pin actually activated locked `csv` 3.2.8 (not newer 3.3.5), allowing a
    //   `csv (= 3.2.8)` consumer to activate while rejecting a conflicting `= 3.3.5` constraint,
    // - dynamic framework requires return false without registering unimplemented `active_support/concern`,
    // - GIT source gem `FakeAuthSaml` ran its boot registration on `FakeAuth`, and
    // - compiled `FakeMetrics` + `FakeCfg` work without activating real Rails gems.
    let probe = PathBuf::from(&out_dir).join("probe.rb");
    std::fs::write(
        &probe,
        concat!(
            "require_relative \"boot\"\n",
            "res = Widget.probe\n",
            "raise \"unexpected probe: #{res.inspect}\" unless res == [false, false, [:saml], true, \"metrics:compiled\", \"1.5\"]\n",
            "csv_spec = Gem.loaded_specs[\"csv\"]\n",
            "raise \"expected csv 3.2.8 activated, got #{csv_spec&.version}\" unless csv_spec && csv_spec.version.to_s == \"3.2.8\"\n",
            "gem \"fake_csv_consumer\", \"= 1.0.0\"\n",
            "require \"fake_csv_consumer\"\n",
            "raise \"unexpected FakeCsvConsumer.ver: #{FakeCsvConsumer.ver.inspect}\" unless FakeCsvConsumer.ver == \"3.2.8\"\n",
            "conflict_raised = false\n",
            "begin\n",
            "  gem \"csv\", \"= 3.3.5\"\n",
            "rescue Gem::LoadError\n",
            "  conflict_raised = true\n",
            "end\n",
            "raise \"expected Gem::LoadError for conflicting csv 3.3.5\" unless conflict_raised\n",
            "raise \"active_support/concern must not be shimmed when ActiveSupport::Concern is undefined\" if $LOADED_FEATURES.any? { |f| f.end_with?(\".rh_framework_shims/active_support/concern.rb\") }\n",
            "rails_loaded = Gem.loaded_specs.keys.select { |k| k =~ /\\A(activesupport|activerecord|activemodel|actionpack|actionview|actionmailer|activejob|railties|rails)\\z/ }\n",
            "raise \"real rails gems activated: #{rails_loaded.inspect}\" unless rails_loaded.empty?\n",
            "puts \"BOOT_SHIMS_GIT_OK\"\n",
        ),
    )
    .unwrap();
    let existing_gem_path = std::env::var("GEM_PATH").unwrap_or_default();
    let combined_gem_path = if existing_gem_path.is_empty() {
        gem_home.display().to_string()
    } else {
        format!("{}:{existing_gem_path}", gem_home.display())
    };
    let run = Command::new("ruby")
        .env("GEM_PATH", &combined_gem_path)
        .current_dir(&out_dir)
        .arg(&probe)
        .output()
        .expect("run ruby probe");
    let r_out = String::from_utf8_lossy(&run.stdout);
    let r_err = String::from_utf8_lossy(&run.stderr);
    assert!(
        run.status.success() && r_out.contains("BOOT_SHIMS_GIT_OK"),
        "ruby probe failed\nstdout:\n{r_out}\nstderr:\n{r_err}"
    );
}
