//! Model `delegate` extensions:
//! - `delegate ..., to: :class` (and `to: "self.class"`) on models and model concerns
//! - Chained cross-model delegations (`Invoice -> City#state_code -> State#code`)
//! - Inherited parent-model associations and reader targets (abstract parent models).

#[path = "support/scratch.rs"]
mod scratch;

use std::path::Path;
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

#[test]
fn model_delegates_to_class_chained_targets_and_parent_inheritance_run_end_to_end() {
    let root = scratch::dir("model-delegate-enhancements");
    write_file(
        &root,
        "db/schema.rb",
        r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "states", force: :cascade do |t|
    t.string "code"
  end
  create_table "cities", force: :cascade do |t|
    t.string "name"
    t.integer "state_id"
  end
  create_table "invoices", force: :cascade do |t|
    t.integer "city_id"
  end
  create_table "service_invoices", force: :cascade do |t|
    t.integer "city_id"
  end
end
"#,
    );
    write_file(
        &root,
        "config/routes.rb",
        "Rails.application.routes.draw do\n  get \"/probe\", to: \"probes#show\"\nend\n",
    );
    write_file(
        &root,
        "app/controllers/application_controller.rb",
        "class ApplicationController < ActionController::Base\nend\n",
    );
    write_file(
        &root,
        "app/models/application_record.rb",
        "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n",
    );
    write_file(
        &root,
        "app/models/concerns/class_tagged.rb",
        r#"module ClassTagged
  extend ActiveSupport::Concern

  delegate :tag_label, to: :class

  def tagged?
    true
  end
end
"#,
    );
    write_file(
        &root,
        "app/models/state.rb",
        "class State < ApplicationRecord\n  def display_code\n    \"BR-#{code}\"\n  end\nend\n",
    );
    write_file(
        &root,
        "app/models/city.rb",
        r#"class City < ApplicationRecord
  belongs_to :state, optional: true

  delegate :code, :display_code, to: :state, prefix: true, allow_nil: true
end
"#,
    );
    write_file(
        &root,
        "app/models/billing_record.rb",
        r#"class BillingRecord < ApplicationRecord
  self.abstract_class = true
  belongs_to :city, optional: true

  def billing_origin
    "portal"
  end
end
"#,
    );
    write_file(
        &root,
        "app/models/invoice.rb",
        r#"class Invoice < ApplicationRecord
  include ClassTagged
  belongs_to :city, optional: true

  delegate :state_code, :state_display_code, to: :city, prefix: true, allow_nil: true
  delegate :state, to: :city, allow_nil: true
  delegate :code, to: :state, prefix: :direct_state, allow_nil: true
  delegate :model_kind, to: :class
  delegate :model_scope, to: "self.class"

  def self.model_kind
    "fiscal"
  end

  def self.model_scope
    "br"
  end

  def self.tag_label
    "inv"
  end
end
"#,
    );
    write_file(
        &root,
        "app/models/service_invoice.rb",
        r#"class ServiceInvoice < BillingRecord
  include ClassTagged
  delegate :name, to: :city, prefix: :inherited_city, allow_nil: true
  delegate :upcase, to: :billing_origin, prefix: :origin

  def self.tag_label
    "svc"
  end
end
"#,
    );
    write_file(
        &root,
        "app/controllers/probes_controller.rb",
        r##"class ProbesController < ApplicationController
  def show
    st = State.create!(code: "SP")
    ct = City.create!(name: "Sao Paulo", state_id: st.id)
    inv = Invoice.create!(city_id: ct.id)
    svc = ServiceInvoice.create!(city_id: ct.id)
    orphan = Invoice.create!
    render plain: "#{inv.model_kind}|#{inv.model_scope}|#{inv.tag_label}|#{svc.tag_label}|#{svc.inherited_city_name}|#{svc.origin_upcase}|#{inv.city_state_code}|#{inv.city_state_display_code}|#{inv.direct_state_code}|#{orphan.city_state_code.nil?}|#{orphan.direct_state_code.nil?}"
  end
end
"##,
    );

    let app = ingest_app(&root).expect("ingest");
    let mut checked = app.clone();
    Analyzer::new(&checked).analyze(&mut checked);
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
status, _headers, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/probe", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
text = body.join
expected = "fiscal|br|inv|svc|Sao Paulo|PORTAL|SP|BR-SP|SP|true|true"
raise "expected 200 #{expected.inspect}, got #{status} #{text.inspect}" unless status == 200 && text == expected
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

#[test]
fn child_concern_method_with_args_shadows_parent_zero_arg_reader() {
    let root = scratch::dir("model-delegate-shadowing");
    write_file(
        &root,
        "db/schema.rb",
        r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "sub_items", force: :cascade do |t|
    t.string "name"
  end
end
"#,
    );
    write_file(
        &root,
        "app/models/application_record.rb",
        "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n",
    );
    write_file(
        &root,
        "app/models/concerns/shadowing_reader.rb",
        "module ShadowingReader\n  def helper(arg)\n    arg\n  end\nend\n",
    );
    write_file(
        &root,
        "app/models/base_item.rb",
        "class BaseItem < ApplicationRecord\n  self.abstract_class = true\n  def helper\n    \"base\"\n  end\nend\n",
    );
    write_file(
        &root,
        "app/models/sub_item.rb",
        "class SubItem < BaseItem\n  include ShadowingReader\n  delegate :upcase, to: :helper\nend\n",
    );

    let app = ingest_app(&root).expect("ingest");
    let sub = app
        .models
        .iter()
        .find(|m| m.name.0.as_str() == "SubItem")
        .expect("SubItem");
    assert!(
        !sub.methods().any(|m| m.name.as_str() == "upcase"),
        "a child concern's arg-taking method must shadow a parent's zero-arg reader"
    );

    let _ = std::fs::remove_dir_all(&root);
}
