//! Marker `ActiveSupport::Concern` modules (`module Tag; extend ActiveSupport::Concern; end`)
//! have no methods, constants, or includes of their own, but classes still include
//! them as runtime ancestors (`include Tag`, `obj.is_a?(Tag)`, `Klass < Tag`).

#[path = "support/scratch.rs"]
mod scratch;

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;

use roundhouse::analyze::{diagnose, Analyzer};
use roundhouse::diagnostic::Severity;
use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::project::{self, BuildTarget};

const SCHEMA: &str = "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n";

fn write_tree(root: &std::path::Path, files: &[(&str, &str)]) {
    for (rel, content) in files {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
}

#[test]
fn marker_concern_resolves_in_check_and_runs_in_emitted_ruby_and_spinel() {
    let files = [
        ("db/schema.rb", SCHEMA),
        ("config/routes.rb", "Rails.application.routes.draw do\n  get \"/check\", to: \"checks#show\"\nend\n"),
        ("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n"),
        (
            "app/controllers/checks_controller.rb",
            "class ChecksController < ApplicationController\n  def show\n    ep = Gateways::Endpoints::FetchInvoice.new\n    render plain: \"#{ep.is_a?(Gateways::Endpoints::Endpointable)}:#{ep.label}\"\n  end\nend\n",
        ),
        (
            "app/gateways/gateways/endpoints/endpointable.rb",
            "module Gateways::Endpoints\n  module Endpointable\n    extend ActiveSupport::Concern\n  end\nend\n",
        ),
        (
            "app/gateways/gateways/endpoints/fetch_invoice.rb",
            "module Gateways::Endpoints\n  class FetchInvoice\n    include Endpointable\n\n    def label\n      \"ok\"\n    end\n  end\nend\n",
        ),
    ];

    let root = scratch::dir("marker-concern-module");
    write_tree(&root, &files);
    let app = roundhouse::ingest::ingest_app(&root).expect("ingest");
    assert!(
        app.library_classes.iter().any(|c| c.name.0.as_str() == "Gateways::Endpoints::Endpointable" && c.is_module),
        "marker concern must be ingested as a module: {:?}",
        app.library_classes.iter().map(|c| c.name.0.as_str()).collect::<Vec<_>>()
    );

    let mut checked = app.clone();
    Analyzer::new(&checked).analyze(&mut checked);
    let errors: Vec<String> = diagnose(&checked)
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.render(&checked.sources))
        .collect();
    assert!(errors.is_empty(), "unexpected check errors:\n{}", errors.join("\n"));

    // Spinel emit succeeds cleanly with the marker module emitted.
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
    assert!(spinel_errors.is_empty(), "unexpected Spinel errors:\n{}", spinel_errors.join("\n"));
    let spinel_files = spinel_res.expect("spinel emit");
    assert!(
        spinel_files.iter().any(|(_, text)| text.contains("module Endpointable")),
        "expected emitted `module Endpointable` in Spinel tree"
    );

    // Ruby emit runs end-to-end and answers true for is_a? and Module#<.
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
    assert!(ruby_errors.is_empty(), "unexpected Ruby errors:\n{}", ruby_errors.join("\n"));
    let ruby_files = ruby_res.expect("ruby emit");
    let emitted = root.join("emitted_ruby");
    project::write_to_dir(&ruby_files, &emitted).unwrap();
    let out = Command::new("ruby")
        .arg("-e")
        .arg(
            r#"require_relative "main"
Main.configure_default_adapter!
require "stringio"
status, _headers, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/check", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
text = body.join
raise "expected 200 true:ok, got #{status} #{text.inspect}" unless status == 200 && text == "true:ok"
raise "expected ancestor" unless Gateways::Endpoints::FetchInvoice < Gateways::Endpoints::Endpointable
puts "PASS"
"#,
        )
        .current_dir(&emitted)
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
fn empty_plain_modules_and_namespace_wrappers_keep_existing_behavior() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        ("app/helpers/empty_helper.rb", "module EmptyHelper\nend\n"),
        ("app/lib/wrapper/child.rb", "module Wrapper\n  class Child\n    def value = 1\n  end\nend\n"),
        (
            "app/lib/marker_with_self_extend.rb",
            "module MarkerWithSelfExtend\n  self.extend ::ActiveSupport::Concern\nend\n",
        ),
    ]
    .into_iter()
    .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
    .collect();
    let app = ingest_app_from_tree(tree).expect("ingest");
    let names: Vec<&str> = app.library_classes.iter().map(|c| c.name.0.as_str()).collect();
    assert!(!names.contains(&"EmptyHelper"), "empty plain helper must remain omitted: {names:?}");
    assert!(!names.contains(&"Wrapper"), "namespace wrapper must remain omitted: {names:?}");
    assert!(names.contains(&"Wrapper::Child"), "nested class kept: {names:?}");
    assert!(names.contains(&"MarkerWithSelfExtend"), "self.extend ::ActiveSupport::Concern kept: {names:?}");
}
