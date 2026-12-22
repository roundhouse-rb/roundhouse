//! End-to-end coverage for:
//! - `CurrentAttributes.set` typing (including block parameter, block return,
//!   rooted `::Ns::Current`, and lexical `Current` inside `module Ns`) and
//!   namespaced lowering
//! - Unparameterized `ActiveSupport::HashWithIndifferentAccess` in RBS/Sorbet
//!   signatures
//! - `ActiveStorage::Attached#download`, `ActiveStorage::Blob#checksum`, and
//!   `File#path` / `#size`.

#[path = "support/scratch.rs"]
mod scratch;

use std::path::Path;
use std::process::Command;

use roundhouse::analyze::{diagnose, Analyzer};
use roundhouse::diagnostic::Severity;
use roundhouse::ident::{ClassId, Symbol};
use roundhouse::ingest::ingest_app;
use roundhouse::project::{self, BuildTarget};
use roundhouse::ty::Ty;

fn write_file(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

#[test]
fn namespaced_current_set_indifferent_rbs_storage_and_file_run_end_to_end() {
    let root = scratch::dir("current-set-and-rails-catalog");
    write_file(
        &root,
        "db/schema.rb",
        r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "active_storage_blobs", force: :cascade do |t|
    t.string "key", null: false
    t.string "filename", null: false
    t.string "content_type"
    t.text "metadata"
    t.string "service_name", null: false
    t.bigint "byte_size", null: false
    t.string "checksum"
    t.datetime "created_at", null: false
  end
  create_table "active_storage_attachments", force: :cascade do |t|
    t.string "name", null: false
    t.string "record_type", null: false
    t.bigint "record_id", null: false
    t.bigint "blob_id", null: false
    t.datetime "created_at", null: false
  end
  create_table "documents", force: :cascade do |t|
    t.string "title"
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
        "app/models/vportal/current.rb",
        r#"module Vportal
  class Current < ActiveSupport::CurrentAttributes
    attribute :tenant
  end
end
"#,
    );
    write_file(
        &root,
        "app/models/vportal/runner.rb",
        r##"module Vportal
  class Runner
    def self.run_all
      Current.tenant = "base"
      a = Current.set(tenant: "lex") { |ctx| ctx.tenant.to_s.upcase }
      b = ::Vportal::Current.set(tenant: "root") { Vportal::Current.tenant.to_s }
      c = Vportal::Current.set(tenant: "num") { 42 }.positive?
      "#{a}|#{b}|#{c}|#{Current.tenant}"
    end

    #: (ActiveSupport::HashWithIndifferentAccess) -> String
    def self.read_indifferent(payload)
      payload.fetch(:label, "missing").to_s
    end

    #: (ActiveSupport::HashWithIndifferentAccess[String, String]) -> String
    def self.read_two_arg_indifferent(payload)
      payload[:code].to_s
    end

    #: (File) -> String
    def self.describe_file(file)
      "#{file.path}:#{file.size}"
    end
  end
end
"##,
    );
    write_file(
        &root,
        "app/models/document.rb",
        r##"class Document < ApplicationRecord
  has_one_attached :file

  def file_summary
    bytes = file.download
    sum = file.blob&.checksum
    "#{bytes.nil?}|#{sum}"
  end
end
"##,
    );
    write_file(
        &root,
        "app/controllers/probes_controller.rb",
        r##"class ProbesController < ApplicationController
  def show
    cur = Vportal::Runner.run_all
    bag = HashWithIndifferentAccess.new("label" => "ok")
    two = { "code" => "br" }.with_indifferent_access
    lbl = Vportal::Runner.read_indifferent(bag)
    code = Vportal::Runner.read_two_arg_indifferent(two)
    found = ActiveStorage::Blob.find_by_key("blob-key-1")
    doc = Document.create!(title: "t")
    render plain: "#{cur}|#{lbl}|#{code}|#{found&.checksum}|#{doc.file_summary}"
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
ActiveRecord.adapter.insert("active_storage_blobs", {
  "key" => "blob-key-1",
  "filename" => "doc.txt",
  "content_type" => "text/plain",
  "metadata" => "{}",
  "service_name" => "local",
  "byte_size" => 3,
  "checksum" => "chk123==",
  "created_at" => ActiveSupport.db_now,
})
require "stringio"
status, _headers, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/probe", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
text = body.join
expected = "LEX|root|true|base|ok|br|chk123==|true|"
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
fn current_set_still_refuses_unknown_attribute_or_missing_block() {
    let root = scratch::dir("current-set-negative");
    write_file(
        &root,
        "db/schema.rb",
        "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n",
    );
    write_file(
        &root,
        "app/models/current.rb",
        "class Current < ActiveSupport::CurrentAttributes\n  attribute :tenant\nend\n",
    );
    write_file(
        &root,
        "app/controllers/application_controller.rb",
        "class ApplicationController < ActionController::Base\nend\n",
    );
    write_file(
        &root,
        "app/controllers/probes_controller.rb",
        r#"class ProbesController < ApplicationController
  def bad_attr
    Current.set(nonexistent: 1) { "x" }
  end

  def no_block
    Current.set(tenant: "x")
  end
end
"#,
    );

    let mut app = ingest_app(&root).expect("ingest");
    Analyzer::new(&app).analyze(&mut app);
    let errors: Vec<String> = diagnose(&app)
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.render(&app.sources))
        .collect();
    assert!(
        errors.len() >= 2 && errors.iter().all(|e| e.contains("no known method `set`")),
        "expected refusal for unknown attr and missing block, got:\n{}",
        errors.join("\n")
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn current_set_break_custom_set_class_object_and_nested_indifferent_regressions() {
    let root = scratch::dir("current-set-review-regressions");
    write_file(
        &root,
        "db/schema.rb",
        "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n",
    );
    write_file(
        &root,
        "app/controllers/application_controller.rb",
        "class ApplicationController < ActionController::Base\nend\n",
    );
    write_file(
        &root,
        "app/models/widget.rb",
        "class Widget\n  def self.build\n    new\n  end\nend\n",
    );
    write_file(
        &root,
        "app/models/current.rb",
        "class Current < ActiveSupport::CurrentAttributes\n  attribute :tenant, :factory\nend\n",
    );
    // Custom `def self.set` must NOT have its kwargs harvested into `tenant`'s type.
    write_file(
        &root,
        "app/models/custom_current.rb",
        "class CustomCurrent < ActiveSupport::CurrentAttributes\n  attribute :tenant\n  def self.set(tenant:)\n    yield\n  end\nend\n",
    );
    // Nested module with NO user-defined HashWithIndifferentAccess: bare name
    // in a nested `sig/` sidecar is scope-prefixed by `rbs.rs` and resolved to
    // top-level `ActiveSupport::HashWithIndifferentAccess`.
    write_file(
        &root,
        "app/lib/reports/reader.rb",
        "module Reports\n  class Reader\n    def self.label(payload)\n      payload[:label].to_s\n    end\n\n    def self.bare(payload)\n      payload[:label].to_s\n    end\n  end\nend\n",
    );
    write_file(
        &root,
        "sig/reports/reader.rbs",
        "module Reports\n  class Reader\n    def self.label: (HashWithIndifferentAccess[String]) -> String\n    def self.bare: (HashWithIndifferentAccess) -> String\n  end\nend\n",
    );
    // Nested module WITH a user-defined HashWithIndifferentAccess: local class
    // takes precedence in both sibling and deeper nested `sig/` sidecars, even
    // when no call site supplies evidence to `prefer_declared`.
    write_file(
        &root,
        "app/lib/custom_ns/hash_with_indifferent_access.rb",
        "module CustomNs\n  class HashWithIndifferentAccess\n    def marker\n      \"local\"\n    end\n  end\nend\n",
    );
    write_file(
        &root,
        "app/lib/custom_ns/reader.rb",
        "module CustomNs\n  class Reader\n    def self.read(obj)\n      obj.marker\n    end\n  end\nend\n",
    );
    write_file(
        &root,
        "sig/custom_ns/reader.rbs",
        "module CustomNs\n  class Reader\n    def self.read: (HashWithIndifferentAccess) -> String\n  end\nend\n",
    );
    write_file(
        &root,
        "app/lib/custom_ns/inner/reader.rb",
        "module CustomNs\n  module Inner\n    class Reader\n      def self.read(obj)\n        obj.marker\n      end\n    end\n  end\nend\n",
    );
    write_file(
        &root,
        "sig/custom_ns/inner/reader.rbs",
        "module CustomNs\n  module Inner\n    class Reader\n      def self.read: (HashWithIndifferentAccess) -> String\n    end\n  end\nend\n",
    );
    write_file(
        &root,
        "app/controllers/probes_controller.rb",
        r##"class ProbesController < ApplicationController
  def show
    # Escaping break in Current.set contributes Integer to result.
    val = Current.set(tenant: "x") { break 42 }
    ok = val.positive?

    # Nonlocal return inside Current.set must NOT leak singleton(Widget) into the call type,
    # whereas a direct Widget tail still preserves singleton(Widget).
    stop = params[:stop] == "1"
    short = params[:short] == "1"
    nonlocal_num = Current.set(tenant: "x") do
      return Widget if stop
      break 42 if short
      7
    end
    ok2 = nonlocal_num.positive?
    cls_tail = Current.set(tenant: "x") { Widget }
    built = cls_tail.build

    # Class object harvested from Current.set preserves singleton identity.
    Current.set(factory: Widget) { Current.factory&.build }

    # Custom self.set does not pollute CustomCurrent.tenant with Integer.
    CustomCurrent.tenant = "real"
    CustomCurrent.set(tenant: 1) { "ignored" }
    up = (CustomCurrent.tenant || "").upcase

    # Nested bare HashWithIndifferentAccess vs user-defined nested class.
    a = Reports::Reader.label(HashWithIndifferentAccess.new("label" => "hi"))
    b = CustomNs::Reader.read(CustomNs::HashWithIndifferentAccess.new)
    render plain: "#{ok}|#{ok2}|#{built}|#{up}|#{a}|#{b}"
  end
end
"##,
    );

    let mut app = ingest_app(&root).expect("ingest");
    let first_param = |sig: &Ty| -> Ty {
        let Ty::Fn(fn_ty) = sig else {
            panic!("expected Ty::Fn signature, got {sig:?}");
        };
        (*fn_ty.params[0].ty).clone()
    };
    let class_ty = |name: &str, args: Vec<Ty>| Ty::Class {
        id: ClassId(Symbol::from(name)),
        args: args.into(),
    };

    // Confirm the `sig/` sidecars produced scope-prefixed inputs before resolution.
    assert_eq!(
        first_param(&app.rbs_signatures[&ClassId(Symbol::from("Reports::Reader"))][&Symbol::from("label")]),
        class_ty("Reports::HashWithIndifferentAccess", vec![Ty::Str]),
    );
    assert_eq!(
        first_param(&app.rbs_signatures[&ClassId(Symbol::from("Reports::Reader"))][&Symbol::from("bare")]),
        class_ty("Reports::HashWithIndifferentAccess", vec![]),
    );
    assert_eq!(
        first_param(&app.rbs_signatures[&ClassId(Symbol::from("CustomNs::Reader"))][&Symbol::from("read")]),
        class_ty("CustomNs::HashWithIndifferentAccess", vec![]),
    );
    assert_eq!(
        first_param(&app.rbs_signatures[&ClassId(Symbol::from("CustomNs::Inner::Reader"))][&Symbol::from("read")]),
        class_ty("CustomNs::Inner::HashWithIndifferentAccess", vec![]),
    );

    let mut analyzer = Analyzer::new(&app);
    analyzer.analyze(&mut app);

    let expected_resolved = [
        (
            "Reports::Reader",
            "label",
            class_ty("ActiveSupport::HashWithIndifferentAccess", vec![Ty::Str]),
        ),
        (
            "Reports::Reader",
            "bare",
            class_ty("ActiveSupport::HashWithIndifferentAccess", vec![Ty::Untyped]),
        ),
        (
            "CustomNs::Reader",
            "read",
            class_ty("CustomNs::HashWithIndifferentAccess", vec![]),
        ),
        (
            "CustomNs::Inner::Reader",
            "read",
            class_ty("CustomNs::HashWithIndifferentAccess", vec![]),
        ),
    ];

    for (owner, method, expected_param) in &expected_resolved {
        let owner_id = ClassId(Symbol::from(*owner));
        let method_sym = Symbol::from(*method);
        let registered = analyzer
            .class_registry()
            .get(&owner_id)
            .and_then(|c| c.instance_methods.get(&method_sym))
            .unwrap_or_else(|| panic!("missing resolved signature for {owner}.{method}"));
        assert_eq!(
            first_param(registered),
            *expected_param,
            "unexpected resolved registry param type for {owner}.{method}",
        );

        let stamped = app
            .library_classes
            .iter()
            .find(|lc| lc.name == owner_id)
            .and_then(|lc| lc.methods.iter().find(|m| m.name == method_sym))
            .and_then(|m| m.signature.as_ref())
            .unwrap_or_else(|| panic!("missing stamped signature for {owner}.{method}"));
        assert_eq!(
            first_param(stamped),
            *expected_param,
            "unexpected stamped signature param type for {owner}.{method}",
        );
    }

    let errors: Vec<String> = diagnose(&app)
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.render(&app.sources))
        .collect();
    assert!(errors.is_empty(), "unexpected check errors:\n{}", errors.join("\n"));

    let _ = std::fs::remove_dir_all(&root);
}
