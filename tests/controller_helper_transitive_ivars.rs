//! Controller actions that call private helpers transitively
//! (`show` -> `render_listing` -> `editor?` -> `admin?` -> `owner?`) seed
//! views with every ivar assigned along the reachable helper call chain,
//! including inherited parent-controller helpers and cyclic helper graphs,
//! while letting the action's own assignments win over helper assignments.

#[path = "support/scratch.rs"]
mod scratch;

use std::path::Path;
use std::process::Command;

use roundhouse::analyze::{diagnose, Analyzer};
use roundhouse::diagnostic::Severity;
use roundhouse::ident::Symbol;
use roundhouse::ingest::ingest_app;
use roundhouse::project::{self, BuildTarget};
use roundhouse::ty::Ty;

fn write_file(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

#[test]
fn transitive_controller_helper_ivars_seed_views_and_run_end_to_end() {
    let root = scratch::dir("controller-helper-transitive-ivars");
    write_file(
        &root,
        "db/schema.rb",
        "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n",
    );
    write_file(
        &root,
        "config/routes.rb",
        r#"Rails.application.routes.draw do
  get "/probe", to: "probes#show"
  get "/cycle", to: "probes#cycle"
  get "/inherited", to: "probes#inherited_show"
end
"#,
    );
    write_file(
        &root,
        "app/controllers/application_controller.rb",
        r#"class ApplicationController < ActionController::Base
  private

  def load_parent_chain
    self.load_parent_leaf
  end

  def load_parent_leaf
    @parent_tag = "from-parent"
  end
end
"#,
    );
    write_file(
        &root,
        "app/controllers/base_probes_controller.rb",
        r#"class BaseProbesController < ApplicationController
  def inherited_show
    load_parent_chain
    render :inherited_show
  end
end
"#,
    );
    write_file(
        &root,
        "app/controllers/probes_controller.rb",
        r#"class ProbesController < BaseProbesController
  def show
    render_listing if editor?
    @priority = 7
  end

  def cycle
    ping_a(false)
  end

  private

  def render_listing
    @unlocked = true
    @priority = "lower"
    editor?
    load_parent_chain
  end

  def editor?
    return @editor if defined?(@editor)
    admin?
    @editor = true
  end

  def admin?
    return @admin if defined?(@admin)
    owner?
    @admin = true
  end

  def owner?
    return @owner if defined?(@owner)
    @owner = true
  end

  def ping_a(stop)
    ping_b(stop)
  end

  def ping_b(stop)
    @cycled = "ok"
    ping_a(true) unless stop
  end
end
"#,
    );
    write_file(
        &root,
        "app/views/probes/show.html.erb",
        "<%= @priority.abs %>|<%= @unlocked %>|<%= @editor %>|<%= @admin %>|<%= @owner %>|<%= @parent_tag.upcase %>",
    );
    write_file(
        &root,
        "app/views/probes/cycle.html.erb",
        "<%= @cycled.upcase %>",
    );
    write_file(
        &root,
        "app/views/probes/inherited_show.html.erb",
        "<%= @parent_tag.upcase %>",
    );

    let app = ingest_app(&root).expect("ingest");
    let mut checked = app.clone();
    Analyzer::new(&checked).analyze(&mut checked);
    let inherited_ivars = checked
        .view_ivar_types
        .get(&Symbol::from("probes/inherited_show"))
        .expect("inherited action view should have folded ivars");
    assert_eq!(
        inherited_ivars.get(&Symbol::from("parent_tag")),
        Some(&Ty::Str),
        "inherited action should fold transitive parent helper ivars: {inherited_ivars:?}"
    );
    let errors: Vec<String> = diagnose(&checked)
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.render(&checked.sources))
        .collect();
    assert!(errors.is_empty(), "unexpected check errors:\n{}", errors.join("\n"));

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
    let ruby_files = ruby_res.expect("ruby emit");
    let emitted = root.join("emitted_ruby");
    project::write_to_dir(&ruby_files, &emitted).unwrap();

    let out = Command::new("ruby")
        .arg("-e")
        .arg(
            r##"require_relative "main"
Main.configure_default_adapter!
require "stringio"
s1, _h1, b1 = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/probe", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
t1 = b1.join.strip
raise "probe failed: #{s1} #{t1.inspect}" unless s1 == 200 && t1 == "7|true|true|true|true|FROM-PARENT"
s2, _h2, b2 = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/cycle", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
t2 = b2.join.strip
raise "cycle failed: #{s2} #{t2.inspect}" unless s2 == 200 && t2 == "OK"
s3, _h3, b3 = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/inherited", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
t3 = b3.join.strip
raise "inherited failed: #{s3} #{t3.inspect}" unless s3 == 200 && t3 == "FROM-PARENT"
puts "PASS"
"##,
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
