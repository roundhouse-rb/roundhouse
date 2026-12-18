//! Core Ruby declared types (`Object`, `Numeric`, `Module`, `Class`, …),
//! `ActiveSupport::SafeBuffer`, stdlib classes (`CSV::Row`, `Process::Status`),
//! Tapioca per-model relation types (`Model::PrivateRelation`,
//! `Model::PrivateAssociationRelation`, `Model::PrivateCollectionProxy`), and
//! flattened `ActiveSupport::Concern` `Concern::ClassMethods` declarations.

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::analyze::{diagnose, Analyzer, DiagnosticKind};
use roundhouse::diagnostic::Severity;
use roundhouse::expr::{Expr, ExprNode};
use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::ty::Ty;
use roundhouse::App;

const SCHEMA: &str = r#"ActiveRecord::Schema.define(version: 1) do
  create_table "widgets", force: :cascade do |t|
    t.string "name"
  end
  create_table "billing_statuses", force: :cascade do |t|
    t.string "code"
  end
end
"#;

fn analyze_tree(extra: &[(&str, &str)]) -> App {
    let mut files: Vec<(&str, &str)> = vec![
        ("db/schema.rb", SCHEMA),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\nend\n"),
        ("app/models/widget.rb", "class Widget < ApplicationRecord\nend\n"),
        ("app/models/billing/status.rb", "module Billing\n  class Status < ApplicationRecord\n    self.table_name = \"billing_statuses\"\n  end\nend\n"),
    ];
    files.extend_from_slice(extra);
    let tree: HashMap<PathBuf, Vec<u8>> = files
        .into_iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    Analyzer::new(&app).analyze(&mut app);
    app
}

fn error_messages(app: &App) -> Vec<String> {
    diagnose(app)
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.render(&app.sources))
        .collect()
}

fn send_types_in(app: &App, class_name: &str, method: &str) -> Vec<Option<Ty>> {
    fn walk(expr: &Expr, method: &str, out: &mut Vec<Option<Ty>>) {
        if matches!(&*expr.node, ExprNode::Send { method: m, .. } if m.as_str() == method) {
            out.push(expr.ty.clone());
        }
        expr.node.for_each_child(&mut |child| walk(child, method, out));
    }
    let mut out = Vec::new();
    for lc in app.library_classes.iter().filter(|c| c.name.0.as_str() == class_name) {
        for m in &lc.methods {
            walk(&m.body, method, &mut out);
        }
    }
    out
}

#[test]
fn core_ruby_safe_buffer_and_stdlib_declared_types_are_accepted() {
    let app = analyze_tree(&[(
        "app/lib/probe.rb",
        r#"class Probe
  def check_types(raw)
    a = raw #: Object
    b = raw #: BasicObject
    c = raw #: Numeric
    d = raw #: Module
    e = raw #: Class
    buf = raw #: ActiveSupport::SafeBuffer
    row = raw #: CSV::Row
    status = raw #: Process::Status
    _s = buf.upcase
    _h = row.headers
    _ok = status.success?
    [a, b, c, d, e]
  end

  #: (ActiveSupport::SafeBuffer) -> String
  def format_safe(html)
    html.strip
  end

  sig { params(html: ActiveSupport::SafeBuffer).returns(String) }
  def sorbet_safe(html)
    html.upcase
  end
end
"#,
    )]);
    let errors = error_messages(&app);
    assert!(errors.is_empty(), "unexpected errors:\n{}", errors.join("\n"));
    assert_eq!(send_types_in(&app, "Probe", "upcase"), vec![Some(Ty::Str), Some(Ty::Str)]);
    assert_eq!(send_types_in(&app, "Probe", "strip"), vec![Some(Ty::Str)]);
    assert_eq!(
        send_types_in(&app, "Probe", "headers"),
        vec![Some(Ty::Array { elem: std::sync::Arc::new(Ty::Union { variants: vec![Ty::Untyped, Ty::Nil].into() }) })]
    );
}

#[test]
fn core_ruby_classes_remain_rejected_in_include() {
    let app = analyze_tree(&[(
        "app/lib/bad_include.rb",
        "class BadInclude\n  include Object\nend\n",
    )]);
    let diags = diagnose(&app);
    assert!(
        diags.iter().any(|d| matches!(
            &d.kind,
            DiagnosticKind::Unsupported { construct, detail, .. }
                if construct.as_str() == "include" && detail.contains("Object")
        )),
        "expected unresolved include for Object, got: {diags:#?}"
    );
}

#[test]
fn tapioca_private_relation_types_lower_to_model_relations() {
    let app = analyze_tree(&[
        (
            "app/lib/billing/queries.rb",
            r#"module Billing
  class Queries
    def by_cast(raw)
      rel = raw #: Widget::PrivateRelation
      assoc = raw #: Widget::PrivateAssociationRelation
      proxy = raw #: Widget::PrivateCollectionProxy
      scoped = raw #: Status::PrivateRelation
      _n1 = rel.where(name: "a").first&.name
      _n2 = assoc.first&.name
      _n3 = proxy.count
      _c = scoped.first&.code
      [_n1, _n2, _n3, _c]
    end

    #: (Widget::PrivateRelation) -> String?
    def from_rbs_sig(rel)
      rel.first&.name
    end

    sig { params(rel: Widget::PrivateRelation).returns(T.nilable(String)) }
    def from_sorbet_sig(rel)
      rel.first&.name
    end
  end
end
"#,
        ),
    ]);
    let errors = error_messages(&app);
    assert!(errors.is_empty(), "unexpected errors:\n{}", errors.join("\n"));
    let expected_name = Some(Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() });
    let name_tys = send_types_in(&app, "Billing::Queries", "name");
    assert_eq!(name_tys.len(), 4, "{name_tys:?}");
    for ty in name_tys {
        assert_eq!(ty, expected_name);
    }
    assert_eq!(send_types_in(&app, "Billing::Queries", "count"), vec![Some(Ty::Int)]);
}

#[test]
fn tapioca_private_relation_preserves_model_method_checking_and_refuses_non_models() {
    let app = analyze_tree(&[
        ("app/lib/plain.rb", "class Plain\nend\n"),
        (
            "app/models/checker.rb",
            r#"class Checker < ApplicationRecord
  self.table_name = "widgets"

  #: (Widget::PrivateRelation) -> void
  def bad_method(rel)
    rel.first.no_such_widget_method
  end

  def non_model(raw)
    _a = raw #: Plain::PrivateRelation
    _b = raw #: Missing::PrivateRelation
  end
end
"#,
        ),
    ]);
    let diags = diagnose(&app);
    assert!(
        diags.iter().any(|d| matches!(
            &d.kind,
            DiagnosticKind::SendDispatchFailed { method, .. } if method.as_str() == "no_such_widget_method"
        )),
        "expected model dispatch check on Widget::PrivateRelation, got: {diags:#?}"
    );
    for missing in ["Plain::PrivateRelation", "Missing::PrivateRelation"] {
        assert!(
            diags.iter().any(|d| matches!(
                &d.kind,
                DiagnosticKind::Unsupported { construct, detail, .. }
                    if construct.as_str() == "declared type" && detail.contains(missing)
            )),
            "expected declared type refusal for {missing}, got: {diags:#?}"
        );
    }
}

#[test]
fn concern_class_methods_declarations_resolve_against_parent_concern() {
    let app = analyze_tree(&[
        (
            "app/models/concerns/taggable.rb",
            r#"module Taggable
  extend ActiveSupport::Concern

  module ClassMethods
    #: -> String
    def tag_prefix
      "tag"
    end
  end

  def read_prefix
    klass = self.class #: as ::Taggable::ClassMethods
    klass.tag_prefix
  end

  def bad_missing_concern(raw)
    _x = raw #: MissingConcern::ClassMethods
  end
end
"#,
        ),
    ]);
    let diags = diagnose(&app);
    let declared_errors: Vec<_> = diags
        .iter()
        .filter(|d| matches!(&d.kind, DiagnosticKind::Unsupported { construct, .. } if construct.as_str() == "declared type"))
        .collect();
    assert_eq!(declared_errors.len(), 1, "{declared_errors:#?}");
    assert!(declared_errors[0].message.contains("MissingConcern::ClassMethods"), "{declared_errors:#?}");
    assert_eq!(send_types_in(&app, "Taggable", "tag_prefix"), vec![Some(Ty::Str)]);
}

#[test]
fn class_self_binding_custom_constructor_real_nested_private_relation_concern_sig_and_csv_row() {
    let app = analyze_tree(&[
        (
            "app/lib/factory.rb",
            r#"class Factory
  def self.new
    "built"
  end

  def make
    #: self as Class[Factory]
    new.upcase
  end
end
"#,
        ),
        (
            "app/lib/widget/private_relation.rb",
            r#"class Widget
  class PrivateRelation
    def custom_marker
      42
    end
  end
end
"#,
        ),
        (
            "app/models/concerns/markered.rb",
            r#"module Markered
  extend ActiveSupport::Concern

  module ClassMethods
    #: -> String
    def badge
      "ok"
    end
  end

  #: (Markered::ClassMethods) -> String
  def read_badge(klass)
    klass.badge
  end
end
"#,
        ),
        (
            "app/lib/probe.rb",
            r#"class Probe
  #: (Widget::PrivateRelation) -> Integer
  def read_nested(rel)
    rel.custom_marker
  end

  #: (CSV::Row) -> untyped
  def read_csv(row)
    _h = row.headers
    row["count"]&.abs
  end
end
"#,
        ),
    ]);
    let errors = error_messages(&app);
    assert!(errors.is_empty(), "unexpected errors:\n{}", errors.join("\n"));
    assert_eq!(send_types_in(&app, "Factory", "upcase"), vec![Some(Ty::Str)]);
    assert_eq!(send_types_in(&app, "Probe", "custom_marker"), vec![Some(Ty::Int)]);
    assert_eq!(send_types_in(&app, "Markered", "badge"), vec![Some(Ty::Str)]);
}

#[test]
fn nested_model_private_relation_precedence_and_csv_row_symbol_headers() {
    let app = analyze_tree(&[
        (
            "app/models/billing/widget.rb",
            "module Billing\n  class Widget < ApplicationRecord\n    self.table_name = \"billing_statuses\"\n  end\nend\n",
        ),
        (
            "app/lib/widget/private_relation.rb",
            "class Widget\n  class PrivateRelation\n    def custom_marker\n      42\n    end\n  end\nend\n",
        ),
        (
            "app/lib/billing/status/private_relation.rb",
            "module Billing\n  class Status\n    class PrivateRelation\n      def status_marker\n        99\n      end\n    end\n  end\nend\n",
        ),
        (
            "app/lib/billing/reader.rb",
            r#"module Billing
  class Reader
    #: (Widget::PrivateRelation) -> String?
    def nested_code(rel)
      rel.first&.code
    end

    #: (Status::PrivateRelation) -> Integer
    def real_nested_marker(rel)
      rel.status_marker
    end

    #: (CSV::Row) -> Hash[Symbol, untyped]
    def symbol_hash(row)
      _hs = row.headers #: Array[Symbol]
      row.to_h
    end
  end
end
"#,
        ),
        (
            "app/lib/top_reader.rb",
            r#"class TopReader
  #: (Widget::PrivateRelation) -> Integer
  def top_level_marker(rel)
    rel.custom_marker
  end
end
"#,
        ),
    ]);
    let errors = error_messages(&app);
    assert!(errors.is_empty(), "unexpected errors:\n{}", errors.join("\n"));
    assert_eq!(
        send_types_in(&app, "Billing::Reader", "code"),
        vec![Some(Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() })]
    );
    assert_eq!(send_types_in(&app, "Billing::Reader", "status_marker"), vec![Some(Ty::Int)]);
    assert_eq!(send_types_in(&app, "TopReader", "custom_marker"), vec![Some(Ty::Int)]);
    let untyped_or_nil = Ty::Union { variants: vec![Ty::Untyped, Ty::Nil].into() };
    assert_eq!(
        send_types_in(&app, "Billing::Reader", "to_h"),
        vec![Some(Ty::Hash {
            key: std::sync::Arc::new(untyped_or_nil.clone()),
            value: std::sync::Arc::new(untyped_or_nil),
        })]
    );
}

#[test]
fn object_truthiness_and_nested_concern_class_methods_owner_precedence() {
    let app = analyze_tree(&[
        (
            "app/models/concerns/billing/taggable.rb",
            r#"module Billing
  module Taggable
    extend ActiveSupport::Concern

    class_methods do
      #: -> String
      def billing_tag
        "billing"
      end
    end
  end
end
"#,
        ),
        (
            "app/lib/taggable/class_methods.rb",
            r#"module Taggable
  class ClassMethods
    def unrelated_top_marker
      42
    end
  end
end
"#,
        ),
        (
            "app/lib/billing/consumer.rb",
            r#"module Billing
  class Consumer
    #: (Taggable::ClassMethods) -> String
    def read_tag(klass)
      klass.billing_tag
    end

    def object_and
      value = false #: Object
      value && 7
    end

    def basic_object_and
      value = false #: BasicObject
      value && 7
    end

    def object_or
      value = false #: Object
      value || 7
    end
  end
end
"#,
        ),
    ]);
    let errors = error_messages(&app);
    assert!(errors.is_empty(), "unexpected errors:\n{}", errors.join("\n"));
    assert_eq!(send_types_in(&app, "Billing::Consumer", "billing_tag"), vec![Some(Ty::Str)]);

    let consumer = app
        .library_classes
        .iter()
        .find(|c| c.name.0.as_str() == "Billing::Consumer")
        .expect("Billing::Consumer");
    let method_ret = |name: &str| {
        consumer
            .methods
            .iter()
            .find(|m| m.name.as_str() == name)
            .and_then(|m| m.body.ty.clone())
    };
    let object_ty = Ty::Class {
        id: roundhouse::ident::ClassId(roundhouse::ident::Symbol::from("Object")),
        args: vec![].into(),
    };
    let basic_ty = Ty::Class {
        id: roundhouse::ident::ClassId(roundhouse::ident::Symbol::from("BasicObject")),
        args: vec![].into(),
    };
    assert_eq!(method_ret("object_and"), Some(Ty::Union { variants: vec![Ty::Int, object_ty.clone()].into() }));
    assert_eq!(method_ret("basic_object_and"), Some(Ty::Union { variants: vec![Ty::Int, basic_ty].into() }));
    assert_eq!(method_ret("object_or"), Some(Ty::Union { variants: vec![Ty::Int, object_ty].into() }));
}
