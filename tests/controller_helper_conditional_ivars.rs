//! An ivar a controller helper assigns reaches the view nil-able when the action may not call the helper (under a
//! branch, the right of `&&`, or past an early `return`), and stays as typed when every run calls it. The early
//! `return` still renders the action's template, as Rails' `default_render` does.

#[path = "support/scratch.rs"]
mod scratch;

use std::path::Path;
use std::process::Command;

use roundhouse::analyze::Analyzer;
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
fn a_helper_the_action_may_skip_seeds_its_ivars_nilable() {
    let root = scratch::dir("controller-helper-conditional-ivars");
    write_file(&root, "db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n");
    write_file(
        &root,
        "config/routes.rb",
        "Rails.application.routes.draw do\n  get \"/probe\", to: \"probes#show\"\n  get \"/formats\", to: \"probes#formats\"\nend\n",
    );
    write_file(
        &root,
        "app/controllers/application_controller.rb",
        "class ApplicationController < ActionController::Base\nend\n",
    );
    write_file(
        &root,
        "app/controllers/probes_controller.rb",
        r##"class ProbesController < ApplicationController
  def show
    load_both
    values = { label: load_label }
    @title = "#{load_title}#{values.size}"
    if params[:enabled]
      load_tag
      load_either
    else
      load_either
    end
    load_gate if params[:gate] && load_gate_flag
    return unless params[:late]
    load_late
  end

  def formats
    respond_to do |format|
      [].each { load_each_tag }
      format.html { load_format_tag }
    end
  end

  private

  def load_format_tag
    @format_tag = "html"
  end

  def load_each_tag
    @each_tag = "each"
  end

  def load_both
    @both = "both"
  end

  def load_tag
    @tag = "ok"
  end

  def load_label
    @label = "label"
  end

  def load_title
    @title_part = "t"
  end

  def load_either
    @either = "either"
  end

  def load_gate_flag
    @flag = "flag"
  end

  def load_gate
    @gate = "gate"
  end

  def load_late
    @late = "late"
  end
end
"##,
    );
    write_file(
        &root,
        "app/views/probes/show.html.erb",
        "<%= @label %><%= @title_part %>|<%= @both %>|<%= @tag %>|<%= @either %>|<%= @flag %>|<%= @gate %>|<%= @late %>",
    );

    write_file(&root, "app/views/probes/formats.html.erb", "<%= @format_tag.upcase %><%= @each_tag %>");

    let app = ingest_app(&root).expect("ingest");
    let mut checked = app.clone();
    Analyzer::new(&checked).analyze(&mut checked);
    let ivars = checked.view_ivar_types.get(&Symbol::from("probes/show")).expect("show's ivars");
    let nilable = Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
    for (name, want) in [
        ("both", &Ty::Str),
        ("label", &Ty::Str),
        ("title_part", &Ty::Str),
        ("either", &Ty::Str),
        ("tag", &nilable),
        ("flag", &nilable),
        ("gate", &nilable),
        ("late", &nilable),
    ] {
        assert_eq!(ivars.get(&Symbol::from(name)), Some(want), "@{name}: {ivars:?}");
    }
    // The html view renders only from the html arm, which assigns it.
    let formats = checked.view_ivar_types.get(&Symbol::from("probes/formats")).expect("formats' ivars");
    assert_eq!(formats.get(&Symbol::from("format_tag")), Some(&Ty::Str), "{formats:?}");
    // A block in the respond_to body that is no format arm may never run.
    assert_eq!(formats.get(&Symbol::from("each_tag")), Some(&nilable), "{formats:?}");

    let mut ruby_app = app;
    roundhouse::session::analyze_and_lower_for(&mut ruby_app, BuildTarget::Ruby);
    let ruby_files = project::target_files(&ruby_app, &root, BuildTarget::Ruby).expect("ruby emit");
    let emitted = root.join("emitted_ruby");
    project::write_to_dir(&ruby_files, &emitted).unwrap();
    let out = Command::new("ruby")
        .arg("-e")
        .arg(
            r##"require_relative "main"
Main.configure_default_adapter!
require "stringio"
s, _h, b = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/probe", "QUERY_STRING" => "late=1", "rack.input" => StringIO.new(""))
t = b.join.strip
raise "probe failed: #{s} #{t.inspect}" unless s == 200 && t == "labelt|both||either|||late"
s, _h, b = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/probe", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
t = b.join.strip
raise "early return failed: #{s} #{t.inspect}" unless s == 200 && t == "labelt|both||either|||"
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
        "emitted ruby failed in {}:\nstdout={}\nstderr={}",
        emitted.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = std::fs::remove_dir_all(&root);
}
