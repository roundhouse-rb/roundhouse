//! Direct gemspec dependencies of in-repo (`PATH`) engines are treated like
//! direct `Gemfile` dependencies for `auto_source_gems`, CRuby external gem
//! wiring, and Spinel unknown-gem reporting.
//!
//! In a modular monolith whose root `Gemfile` mounts in-repo engines via
//! `gem "portal", path: "vendor/portal"`, gems declared only in the engine's
//! `.gemspec` (such as `view_component`) appear under `PATH` `spec_deps` rather
//! than top-level `DEPENDENCIES`.

#[path = "support/scratch.rs"]
mod scratch;

use std::path::{Path, PathBuf};
use std::process::Command;

use roundhouse::analyze::{diagnose, Analyzer};
use roundhouse::diagnostic::Severity;
use roundhouse::ingest::ingest_app;
use roundhouse::project::{self, BuildTarget};

fn write_file(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn setup_modular_app(root: &Path, include_shelf_install: bool) -> PathBuf {
    write_file(root, "db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n");
    write_file(root, "Gemfile", "source \"https://rubygems.org\"\ngem \"portal\", path: \"vendor/portal\"\n");
    write_file(
        root,
        "Gemfile.lock",
        "\
PATH
  remote: vendor/portal
  specs:
    portal (0.1.0)
      shelf (~> 1.0)
      uninstalled_kit (~> 1.0)

GEM
  remote: https://rubygems.org/
  specs:
    outer_ext (1.0.0)
      hidden_transitive (1.0.0)
    hidden_transitive (1.0.0)
    shelf (1.0.0)
    uninstalled_kit (1.0.0)

PLATFORMS
  ruby

DEPENDENCIES
  outer_ext
  portal!
",
    );
    write_file(root, ".bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n");
    write_file(
        root,
        "config/routes.rb",
        "Rails.application.routes.draw do\n  get \"/ping\", to: \"pings#show\"\nend\n",
    );
    write_file(
        root,
        "app/controllers/application_controller.rb",
        "class ApplicationController < ActionController::Base\nend\n",
    );
    write_file(
        root,
        "app/controllers/pings_controller.rb",
        "class PingsController < ApplicationController\n  def show\n    render plain: Portal::Formatter.tag(\"ok\")\n  end\nend\n",
    );
    write_file(
        root,
        "vendor/portal/lib/portal/engine.rb",
        "module Portal\n  class Engine < ::Rails::Engine\n  end\nend\n",
    );
    write_file(
        root,
        "vendor/portal/app/models/portal/formatter.rb",
        "module Portal\n  class Formatter\n    def self.tag(name)\n      Shelf::Label.format(name)\n    end\n  end\nend\n",
    );

    let shelf_lib = root.join("vendor/bundle/ruby/4.0.0/gems/shelf-1.0.0/lib");
    if include_shelf_install {
        write_file(
            root,
            "vendor/bundle/ruby/4.0.0/gems/shelf-1.0.0/lib/shelf.rb",
            "module Shelf\n  class Label\n    def self.format(text)\n      \"SHELF:\" + text.to_s\n    end\n  end\nend\n",
        );
    }
    // Installed transitive dep of an external gem (NOT of any in-repo engine):
    // must NOT become auto-sourced as a direct dependency.
    write_file(
        root,
        "vendor/bundle/ruby/4.0.0/gems/hidden_transitive-1.0.0/lib/hidden_transitive.rb",
        "module HiddenTransitive\n  def self.ping\n    \"hidden\"\n  end\nend\n",
    );
    shelf_lib
}

#[test]
fn in_repo_engine_dependency_is_auto_sourced_for_spinel_and_wired_for_ruby() {
    let root = scratch::dir("in-repo-engine-auto-source");
    let shelf_lib = setup_modular_app(&root, true);

    let mut app = ingest_app(&root).expect("ingest app with in-repo engine");
    assert!(
        app.auto_source_gems.iter().any(|g| g == "shelf"),
        "expected `shelf` (declared by in-repo engine `portal`) in auto_source_gems, got {:?}",
        app.auto_source_gems
    );
    assert!(
        !app.auto_source_gems.iter().any(|g| g == "hidden_transitive"),
        "transitive dep of external gem must not be auto-sourced: {:?}",
        app.auto_source_gems
    );

    Analyzer::new(&app).analyze(&mut app);
    let errors: Vec<String> = diagnose(&app)
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.render(&app.sources))
        .collect();
    assert!(errors.is_empty(), "unexpected check errors:\n{}", errors.join("\n"));

    let mut spinel_app = app.clone();
    roundhouse::session::analyze_and_lower_for(&mut spinel_app, BuildTarget::Spinel);
    let (spinel_res, spinel_diags) = roundhouse::emit::diagnostics::scope(|| {
        project::target_files(&spinel_app, &root, BuildTarget::Spinel)
    });
    let spinel_errors: Vec<String> = spinel_diags
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.render(&spinel_app.sources))
        .collect();
    assert!(spinel_errors.is_empty(), "unexpected Spinel emit errors:\n{}", spinel_errors.join("\n"));
    let spinel_files = spinel_res.expect("spinel emit should compile in-repo engine dependency from source");
    assert!(
        spinel_files.iter().any(|(_, text)| text.contains("def self.format") && text.contains("SHELF:")),
        "expected compiled `Shelf::Label.format` in Spinel output"
    );

    // Ruby target wires `shelf` into Gemfile and boot.rb and runs against the real gem.
    let mut ruby_app = app;
    roundhouse::session::analyze_and_lower_for(&mut ruby_app, BuildTarget::Ruby);
    let (ruby_res, ruby_diags) = roundhouse::emit::diagnostics::scope(|| {
        project::target_files(&ruby_app, &root, BuildTarget::Ruby)
    });
    let ruby_errors: Vec<String> = ruby_diags
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.render(&ruby_app.sources))
        .collect();
    assert!(ruby_errors.is_empty(), "unexpected Ruby emit errors:\n{}", ruby_errors.join("\n"));
    let ruby_files = ruby_res.expect("ruby emit should wire in-repo engine dependency");
    let gemfile = ruby_files
        .iter()
        .find(|(p, _)| p == "Gemfile")
        .map(|(_, c)| c.as_str())
        .expect("emitted Gemfile");
    assert!(gemfile.contains("gem \"shelf\", \"= 1.0.0\""), "missing shelf pin in Gemfile:\n{gemfile}");
    let boot = ruby_files
        .iter()
        .find(|(p, _)| p == "boot.rb")
        .map(|(_, c)| c.as_str())
        .expect("emitted boot.rb");
    assert!(boot.contains("require \"shelf\""), "missing require \"shelf\" in boot.rb:\n{boot}");

    let emitted_ruby = root.join("emitted_ruby");
    project::write_to_dir(&ruby_files, &emitted_ruby).unwrap();
    let out = Command::new("ruby")
        .arg("-I")
        .arg(&shelf_lib)
        .arg("-e")
        .arg(
            r#"require_relative "main"
Main.configure_default_adapter!
require "stringio"
status, _headers, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/ping", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
text = body.join
raise "expected 200 SHELF:ok, got #{status} #{text.inspect}" unless status == 200 && text == "SHELF:ok"
puts "PASS"
"#,
        )
        .current_dir(&emitted_ruby)
        .env("BLOG_DB", ":memory:")
        .env_remove("BUNDLE_GEMFILE")
        .env_remove("RUBYOPT")
        .output()
        .expect("run emitted ruby");
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("PASS"),
        "emitted ruby failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn uninstalled_in_repo_engine_dependency_stays_refused_on_spinel() {
    let root = scratch::dir("in-repo-engine-uninstalled-spinel");
    let _ = setup_modular_app(&root, false);
    write_file(
        &root,
        "vendor/portal/app/models/portal/formatter.rb",
        "module Portal\n  class Formatter\n    def self.tag(name)\n      UninstalledKit.format(name)\n    end\n  end\nend\n",
    );

    let app = ingest_app(&root).expect("ingest app");

    let mut spinel_app = app.clone();
    roundhouse::session::analyze_and_lower_for(&mut spinel_app, BuildTarget::Spinel);
    let (_files, diags) = roundhouse::emit::diagnostics::scope(|| {
        project::target_files(&spinel_app, &root, BuildTarget::Spinel)
    });
    let errors: Vec<String> = diags
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.message)
        .collect();
    assert!(
        errors.iter().any(|e| e.contains("uninstalled_kit") && e.contains("constant of an unknown gem")),
        "expected Spinel unknown-gem error for uninstalled_kit, got:\n{errors:#?}"
    );

    let mut ruby_app = app;
    roundhouse::session::analyze_and_lower_for(&mut ruby_app, BuildTarget::Ruby);
    let (ruby_res, ruby_diags) = roundhouse::emit::diagnostics::scope(|| {
        project::target_files(&ruby_app, &root, BuildTarget::Ruby)
    });
    assert!(
        !ruby_diags.iter().any(|d| d.message.contains("unknown gem")),
        "Ruby target should not refuse unknown gem: {ruby_diags:#?}"
    );
    let ruby_files = ruby_res.expect("ruby target emits");
    let gemfile = ruby_files.iter().find(|(p, _)| p == "Gemfile").map(|(_, c)| c.as_str()).unwrap();
    assert!(gemfile.contains("gem \"uninstalled_kit\", \"= 1.0.0\""), "missing uninstalled_kit in Gemfile:\n{gemfile}");
    // The Gemfile wires the engine's gem, so its constant is the gem's own once installed, not a raise stub.
    let formatter = ruby_files.iter().find(|(p, _)| p.ends_with("formatter.rb")).map(|(_, c)| c.as_str()).expect("formatter emitted");
    assert!(formatter.contains("UninstalledKit.format(name)"), "{formatter}");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn transitive_dependency_of_external_gem_is_not_auto_sourced() {
    let root = scratch::dir("in-repo-engine-no-external-transitive");
    let _ = setup_modular_app(&root, true);
    write_file(
        root.as_path(),
        "vendor/portal/app/models/portal/formatter.rb",
        "module Portal\n  class Formatter\n    def self.tag(name)\n      HiddenTransitive.ping\n    end\n  end\nend\n",
    );

    let app = ingest_app(&root).expect("ingest app");
    assert!(
        !app.auto_source_gems.iter().any(|g| g == "hidden_transitive"),
        "transitive dep of external gem must not be auto-sourced: {:?}",
        app.auto_source_gems
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn engine_dependency_with_non_matching_entry_file_does_not_force_bare_require() {
    let root = scratch::dir("in-repo-engine-rubyzip-require");
    let _ = setup_modular_app(&root, false);
    // Replace Gemfile.lock so `portal` depends on `rubyzip` (whose entry file
    // is `zip.rb`, not `rubyzip.rb`). Emitted Gemfile pins `rubyzip`, while
    // `boot.rb` must NOT emit a failing `require "rubyzip"`.
    write_file(
        &root,
        "Gemfile.lock",
        r#"PATH
  remote: vendor/portal
  specs:
    portal (0.1.0)
      rubyzip (= 2.3.2)

GEM
  remote: https://rubygems.org/
  specs:
    rubyzip (2.3.2)

PLATFORMS
  ruby

DEPENDENCIES
  portal!

BUNDLED WITH
   2.5.0
"#,
    );
    write_file(
        &root,
        "vendor/portal/app/models/portal/formatter.rb",
        "module Portal\n  class Formatter\n    def self.tag(name)\n      Zip::File.open(name)\n    end\n  end\nend\n",
    );

    let mut ruby_app = ingest_app(&root).expect("ingest app");
    roundhouse::session::analyze_and_lower_for(&mut ruby_app, BuildTarget::Ruby);
    let (ruby_res, _) = roundhouse::emit::diagnostics::scope(|| {
        project::target_files(&ruby_app, &root, BuildTarget::Ruby)
    });
    let ruby_files = ruby_res.expect("ruby target emits");
    let gemfile = ruby_files.iter().find(|(p, _)| p == "Gemfile").map(|(_, c)| c.as_str()).unwrap();
    let boot = ruby_files.iter().find(|(p, _)| p == "boot.rb").map(|(_, c)| c.as_str()).unwrap();
    assert!(gemfile.contains("gem \"rubyzip\", \"= 2.3.2\""), "missing rubyzip pin in Gemfile:\n{gemfile}");
    assert!(
        !boot.contains("require \"rubyzip\""),
        "engine dep with non-matching entry file must not emit bare `require \"rubyzip\"`:\n{boot}"
    );

    let _ = std::fs::remove_dir_all(&root);
}
