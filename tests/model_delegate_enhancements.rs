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
  delegate :tag_for, to: :class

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
  delegate :priced, to: :class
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

  def self.tag_for(x)
    "inv-#{x}"
  end

  def self.priced(x)
    "p#{x}"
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

  def self.tag_for(x)
    "svc-#{x}"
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
    render plain: "#{inv.model_kind}|#{inv.model_scope}|#{inv.tag_label}|#{svc.tag_label}|#{svc.inherited_city_name}|#{svc.origin_upcase}|#{inv.city_state_code}|#{inv.city_state_display_code}|#{inv.direct_state_code}|#{orphan.city_state_code.nil?}|#{orphan.direct_state_code.nil?}|#{inv.priced("z")}|#{inv.tag_for(1)}|#{svc.tag_for(2)}"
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
expected = "fiscal|br|inv|svc|Sao Paulo|PORTAL|SP|BR-SP|SP|true|true|pz|inv-1|svc-2"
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

/// The arity `Tagged`'s `delegate :tag_for, to: :class` is expanded with, beside a model answering `tag_for(x)`, given
/// the other app files; `None` when it stays unexpanded.
fn tagged_class_delegate_arity(tag: &str, others: &[(&str, impl AsRef<str>)]) -> Option<usize> {
    let root = scratch::dir(&format!("model-delegate-class-arity-{tag}"));
    write_file(
        &root,
        "db/schema.rb",
        "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"base_tags\", force: :cascade do |t|\n    t.string \"name\"\n  end\nend\n",
    );
    write_file(
        &root,
        "app/models/application_record.rb",
        "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n",
    );
    write_file(
        &root,
        "app/models/concerns/tagged.rb",
        "module Tagged\n  extend ActiveSupport::Concern\n\n  delegate :tag_for, to: :class\n\n  def tagged?\n    true\n  end\nend\n",
    );
    write_file(
        &root,
        "app/models/base_tag.rb",
        "class BaseTag < ApplicationRecord\n  include Tagged\n\n  def self.tag_for(x)\n    x\n  end\nend\n",
    );
    for (path, source) in others {
        write_file(&root, path, source.as_ref());
    }

    let app = ingest_app(&root).expect("ingest");
    let tagged = app
        .library_classes
        .iter()
        .find(|c| c.name.0.as_str() == "Tagged")
        .expect("Tagged");
    let arity = tagged
        .methods
        .iter()
        .find(|m| m.name.as_str() == "tag_for")
        .map(|m| m.params.len());
    let _ = std::fs::remove_dir_all(&root);
    arity
}

#[test]
fn concern_class_delegate_stays_unexpanded_when_its_includers_disagree_on_arity() {
    let disagree = [(
        "app/services/plain_tag.rb",
        "class PlainTag\n  include Tagged\n\n  def self.tag_for(x, y)\n    [x, y]\n  end\nend\n",
    )];
    assert_eq!(
        tagged_class_delegate_arity("disagree", &disagree),
        None,
        "a model and a plain class answering `tag_for` with different arities must leave the concern's delegate unexpanded"
    );
    let absent = [(
        "app/services/plain_tag.rb",
        "class PlainTag\n  include Tagged\n\n  def self.other\n    1\n  end\nend\n",
    )];
    assert_eq!(
        tagged_class_delegate_arity("absent", &absent),
        None,
        "an includer that answers `tag_for` from elsewhere is no agreement with the one that defines it"
    );
    let redefined = [(
        "app/services/plain_tag.rb",
        "class PlainTag\n  include Tagged\n\n  def self.tag_for\n    0\n  end\n\n  def self.tag_for(x)\n    x\n  end\nend\n",
    )];
    assert_eq!(
        tagged_class_delegate_arity("redefined", &redefined),
        Some(1),
        "the later of two definitions in one class is the one its delegate reaches"
    );
    let child_concern = [
        (
            "app/services/plain_base.rb",
            "class PlainBase\n  def self.tag_for(x)\n    x\n  end\nend\n",
        ),
        (
            "app/services/two_arg_tags.rb",
            "module TwoArgTags\n  extend ActiveSupport::Concern\n\n  class_methods do\n    def tag_for(x, y)\n      [x, y]\n    end\n  end\nend\n",
        ),
        (
            "app/services/plain_child.rb",
            "class PlainChild < PlainBase\n  include Tagged\n  include TwoArgTags\nend\n",
        ),
    ];
    assert_eq!(
        tagged_class_delegate_arity("child-concern", &child_concern),
        None,
        "a child's concern answers `tag_for` ahead of its parent's own"
    );
    let concern = |name: &str, includes: &str, arity_params: &str| {
        format!(
            "module {name}\n  extend ActiveSupport::Concern\n{includes}\n  class_methods do\n    def tag_for({arity_params})\n      nil\n    end\n  end\nend\n"
        )
    };
    let repeated = [
        ("app/services/two_arg_tags.rb", concern("TwoArgTags", "", "x, y")),
        (
            "app/services/plain_base.rb",
            "class PlainBase\n  include TwoArgTags\n\n  def self.tag_for(x)\n    x\n  end\nend\n".to_string(),
        ),
        ("app/services/plain_child.rb", "class PlainChild < PlainBase\n  include Tagged\n  include TwoArgTags\nend\n".to_string()),
    ];
    assert_eq!(
        tagged_class_delegate_arity("repeated", &repeated),
        Some(1),
        "a concern the superclass already includes keeps the superclass's place"
    );
    for (tag, includes, expected) in [
        ("one-call", "  include Tagged\n  include OneArgTags, TwoArgTags\n", Some(1)),
        ("two-calls", "  include Tagged\n  include OneArgTags\n  include TwoArgTags\n", None),
    ] {
        let ordered = [
            ("app/services/one_arg_tags.rb", concern("OneArgTags", "", "x")),
            ("app/services/two_arg_tags.rb", concern("TwoArgTags", "", "x, y")),
            ("app/services/plain_child.rb", format!("class PlainChild\n{includes}end\n")),
        ];
        assert_eq!(
            tagged_class_delegate_arity(tag, &ordered),
            expected,
            "`include A, B` looks in A first, `include A; include B` in B first ({tag})"
        );
    }
    for (tag, reopening) in [("wrapper-one-call", None), ("wrapper-reopened", Some("module Wrapper\n  include OneArgTags\nend\n"))] {
        let mut wrapped = vec![
            ("app/services/one_arg_tags.rb", concern("OneArgTags", "", "x")),
            ("app/services/two_arg_tags.rb", concern("TwoArgTags", "", "x, y")),
            (
                "app/services/wrapper.rb",
                "module Wrapper\n  extend ActiveSupport::Concern\n  include OneArgTags, TwoArgTags\n\n  def wrapped?\n    true\n  end\nend\n".to_string(),
            ),
            ("app/services/plain_child.rb", "class PlainChild\n  include Tagged\n  include Wrapper\nend\n".to_string()),
        ];
        if let Some(source) = reopening {
            wrapped.push(("app/services/wrapper_more.rb", source.to_string()));
        }
        assert_eq!(
            tagged_class_delegate_arity(tag, &wrapped),
            Some(1),
            "a module's `include A, B` looks in A first ({tag})"
        );
    }
    let shared = [
        ("app/services/shared_tags.rb", concern("SharedTags", "", "x, y")),
        ("app/services/one_arg_tags.rb", concern("OneArgTags", "  include SharedTags\n", "x")),
        (
            "app/services/also_shared.rb",
            "module AlsoShared\n  extend ActiveSupport::Concern\n  include SharedTags\n\n  def also?\n    true\n  end\nend\n".to_string(),
        ),
        (
            "app/services/plain_child.rb",
            "class PlainChild\n  include Tagged\n  include OneArgTags\n  include AlsoShared\nend\n".to_string(),
        ),
    ];
    assert_eq!(
        tagged_class_delegate_arity("shared", &shared),
        Some(1),
        "a dependency two concerns share sits below both"
    );
    let split = [
        ("app/services/plain_tag.rb", "class PlainTag\n  include Tagged\nend\n"),
        ("app/services/plain_tag_class_side.rb", "class PlainTag\n  def self.tag_for(x)\n    x\n  end\nend\n"),
    ];
    assert_eq!(
        tagged_class_delegate_arity("split", &split),
        Some(1),
        "a class opened in two files is one includer"
    );
    for (tag, singleton) in [
        ("module-def-self", "  def self.tag_for(x, y)\n    [x, y]\n  end\n"),
        ("module-class-self", "  class << self\n    def tag_for(x, y)\n      [x, y]\n    end\n  end\n"),
    ] {
        let module_singleton = [
            (
                "app/services/plain_base.rb",
                "class PlainBase\n  def self.tag_for(x)\n    x\n  end\nend\n".to_string(),
            ),
            (
                "app/services/module_tags.rb",
                format!("module ModuleTags\n  extend ActiveSupport::Concern\n\n{singleton}\n  def module_tagged?\n    true\n  end\nend\n"),
            ),
            (
                "app/services/plain_child.rb",
                "class PlainChild < PlainBase\n  include Tagged\n  include ModuleTags\nend\n".to_string(),
            ),
        ];
        let module_singleton: Vec<(&str, &str)> = module_singleton.iter().map(|(p, s)| (*p, s.as_str())).collect();
        assert_eq!(
            tagged_class_delegate_arity(tag, &module_singleton),
            Some(1),
            "a module's own singleton `tag_for` ({tag}) stays on the module; the includer answers its parent's"
        );
    }
}

#[test]
fn concern_class_delegate_of_an_operator_keeps_the_operator_signature() {
    let plus_params = |tag: &str, definition: &str| {
        let root = scratch::dir(&format!("model-delegate-class-operator-{tag}"));
        write_file(
            &root,
            "db/schema.rb",
            "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"amounts\", force: :cascade do |t|\n    t.integer \"cents\"\n  end\nend\n",
        );
        write_file(
            &root,
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n",
        );
        write_file(
            &root,
            "app/models/concerns/summed.rb",
            "module Summed\n  extend ActiveSupport::Concern\n\n  delegate :+, to: :class\n\n  def summed?\n    true\n  end\nend\n",
        );
        write_file(&root, "app/models/amount.rb", &format!("class Amount < ApplicationRecord\n  include Summed\n\n{definition}end\n"));
        let app = ingest_app(&root).expect("ingest");
        let summed = app.library_classes.iter().find(|c| c.name.0.as_str() == "Summed").expect("Summed");
        let params = summed.methods.iter().find(|m| m.name.as_str() == "+").map(|m| m.params.len());
        let _ = std::fs::remove_dir_all(&root);
        params
    };
    assert_eq!(plus_params("binary", "  def self.+(other)\n    other\n  end\n"), Some(1));
    assert_eq!(
        plus_params("two-arg", "  def self.+(x, y)\n    x\n  end\n"),
        None,
        "`def +(other)` cannot take the two arguments the class method wants"
    );
}

#[test]
fn model_class_delegate_reads_a_repeated_concern_from_the_parents_place() {
    let root = scratch::dir("model-delegate-class-repeated-concern");
    write_file(
        &root,
        "db/schema.rb",
        "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"child_tags\", force: :cascade do |t|\n    t.string \"name\"\n  end\nend\n",
    );
    write_file(
        &root,
        "app/models/application_record.rb",
        "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n",
    );
    write_file(
        &root,
        "app/models/concerns/two_arg_tags.rb",
        "module TwoArgTags\n  extend ActiveSupport::Concern\n\n  class_methods do\n    def tag_for(x, y)\n      [x, y]\n    end\n  end\n\n  def two_arg?\n    true\n  end\nend\n",
    );
    write_file(
        &root,
        "app/models/base_tag.rb",
        "class BaseTag < ApplicationRecord\n  self.abstract_class = true\n  include TwoArgTags\n\n  def self.tag_for(x)\n    x\n  end\nend\n",
    );
    write_file(
        &root,
        "app/models/child_tag.rb",
        "class ChildTag < BaseTag\n  include TwoArgTags\n  delegate :tag_for, to: :class\n\n  def label\n    tag_for(1)\n  end\nend\n",
    );
    let app = ingest_app(&root).expect("ingest");
    let methods: Vec<(String, usize)> = app
        .models
        .iter()
        .find(|m| m.name.0.as_str() == "ChildTag")
        .map(|m| instance_arities(m.methods()))
        .or_else(|| {
            app.library_classes
                .iter()
                .find(|c| c.name.0.as_str() == "ChildTag")
                .map(|c| instance_arities(c.methods.iter()))
        })
        .expect("ChildTag");
    let _ = std::fs::remove_dir_all(&root);
    let forwarders: Vec<usize> = methods.iter().filter(|(name, _)| name == "tag_for").map(|(_, params)| *params).collect();
    assert_eq!(forwarders, vec![1], "the parent's `tag_for(x)` answers ahead of the concern it already includes");
}

fn instance_arities<'m>(methods: impl Iterator<Item = &'m roundhouse::dialect::MethodDef>) -> Vec<(String, usize)> {
    methods
        .filter(|d| d.receiver == roundhouse::dialect::MethodReceiver::Instance)
        .map(|d| (d.name.as_str().to_string(), d.params.len()))
        .collect()
}

#[test]
fn model_class_delegate_reads_a_reopened_concerns_carrier() {
    let root = scratch::dir("model-delegate-class-reopened-concern");
    write_file(
        &root,
        "db/schema.rb",
        "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"notes\", force: :cascade do |t|\n    t.string \"name\"\n  end\nend\n",
    );
    write_file(
        &root,
        "app/models/application_record.rb",
        "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n",
    );
    write_file(
        &root,
        "app/models/concerns/reopened_tags.rb",
        "module ReopenedTags\n  extend ActiveSupport::Concern\n\n  class_methods do\n    def tag_for(x)\n      x\n    end\n  end\n\n  def reopened?\n    true\n  end\nend\n",
    );
    write_file(
        &root,
        "app/models/concerns/reopened_tags_extra.rb",
        "module ReopenedTags\n  def extra?\n    true\n  end\nend\n",
    );
    write_file(
        &root,
        "app/models/note.rb",
        "class Note < ApplicationRecord\n  include ReopenedTags\n  delegate :tag_for, to: :class\nend\n",
    );
    let app = ingest_app(&root).expect("ingest");
    let note = app.models.iter().find(|m| m.name.0.as_str() == "Note").expect("Note");
    let forwarders: Vec<usize> = instance_arities(note.methods())
        .into_iter()
        .filter(|(name, _)| name == "tag_for")
        .map(|(_, params)| params)
        .collect();
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(forwarders, vec![1], "the carrier in the module's first opening answers `tag_for(x)`");
}
