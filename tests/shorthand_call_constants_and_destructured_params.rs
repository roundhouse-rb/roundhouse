//! Tests for:
//! 1. Resolving constant references inside shorthand `.()` / `&.(...)` calls
//!    (workaround for Rubydex v0.4.2 returning early when `message_loc()` is None).
//! 2. Desugaring destructured positional method parameters (`def f((a, b, c))`)
//!    across controllers, models, and library classes.

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::analyze::{diagnose, Analyzer};
use roundhouse::diagnostic::Severity;

fn app_from_files(files: &[(&str, &str)]) -> roundhouse::App {
    let tree: HashMap<PathBuf, Vec<u8>> = files
        .iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest tree");
    Analyzer::new(&app).analyze(&mut app);
    app
}

fn error_messages(app: &roundhouse::App) -> Vec<String> {
    let mut msgs: Vec<String> = app
        .routes
        .diagnostics
        .iter()
        .chain(diagnose(app).iter())
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.message.clone())
        .collect();
    msgs.sort();
    msgs
}

#[test]
fn constants_inside_shorthand_dot_paren_calls_resolve_cleanly() {
    let app = app_from_files(&[
        (
            "config/routes.rb",
            r##"
Rails.application.routes.draw do
  get "/jwt", to: "tokens#show"
end
"##,
        ),
        (
            "app/services/signer.rb",
            r##"
module Signer
  class BadKey < StandardError; end
  ALG = "RS256"

  def self.build_token(key_pem)
    encode = ->(part) { Base64.urlsafe_encode64(part, padding: false) }
    header = encode.(JSON.generate(alg: ALG, typ: "JWT"))
    digest = encode.(OpenSSL::Digest.new("SHA256").hexdigest(header))
    raise BadKey, "bad" if digest.empty?
    "#{header}.#{digest}"
  end
end
"##,
        ),
        (
            "app/controllers/tokens_controller.rb",
            r##"
class TokensController < ApplicationController
  def show
    render plain: Signer.build_token("pem")
  end
end
"##,
        ),
    ]);

    assert_eq!(
        error_messages(&app),
        Vec::<String>::new(),
        "expected JSON, OpenSSL::Digest, and lexical constants inside fn.(...) to resolve"
    );
}

#[test]
fn destructured_positional_params_work_across_controller_model_and_service() {
    let app = app_from_files(&[
        (
            "db/schema.rb",
            r##"
ActiveRecord::Schema[8.0].define(version: 1) do
  create_table "items" do |t|
    t.string "name", null: false
  end
end
"##,
        ),
        (
            "config/routes.rb",
            r##"
Rails.application.routes.draw do
  get "/items", to: "items#index"
end
"##,
        ),
        (
            "app/models/item.rb",
            r##"
class Item < ApplicationRecord
  def format_pair((left, right))
    "#{left}:#{right}"
  end

  def first_only((head))
    head
  end

  def with_default((a, b), c = a)
    [a, b, c]
  end
end
"##,
        ),
        (
            "app/services/formatter.rb",
            r##"
class Formatter
  def self.combine((a, b), suffix)
    "#{a}-#{b}-#{suffix}"
  end

  def self.single((head))
    head
  end

  def self.with_default((a, b), c = a)
    [a, b, c]
  end
end
"##,
        ),
        (
            "app/controllers/items_controller.rb",
            r##"
class ItemsController < ApplicationController
  def index
    _head = first_item(["alpha", "beta"])
    _def = with_dep_default(["x", "y"])
    render_failure([401, "invalid_key", "Unknown key"])
  end

  private

  def render_failure((status, code, message))
    render json: { error: { code: code, detail: message } }, status: status
  end

  def first_item((head))
    head
  end

  def with_dep_default((a, b), c = a)
    [a, b, c]
  end
end
"##,
        ),
    ]);

    assert_eq!(
        error_messages(&app),
        Vec::<String>::new(),
        "expected destructured positional params to ingest and analyze cleanly"
    );
    let ctrl = app
        .controllers
        .iter()
        .find(|c| c.name.0.as_str() == "ItemsController")
        .expect("ItemsController");
    let helper = ctrl
        .actions()
        .find(|a| a.name.as_str() == "render_failure")
        .expect("render_failure helper");
    assert_eq!(helper.params.fields.len(), 1);

    // Emit model, service, and controller to Ruby and execute their destructured methods!
    let mut app_for_emit = app;
    let model_lc = roundhouse::lower::lower_model_to_library_class(&app_for_emit.models[0], &app_for_emit.schema);
    let ctrl_lc = roundhouse::lower::lower_controller_to_library_class(&app_for_emit.controllers[0]);
    app_for_emit.library_classes.push(model_lc);
    app_for_emit.library_classes.push(ctrl_lc);
    let emitted = roundhouse::emit::ruby::emit_library(&app_for_emit);
    let fmt_rb = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("formatter.rb"))
        .expect("formatter.rb")
        .content
        .clone();
    let item_rb = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("item.rb"))
        .expect("item.rb")
        .content
        .clone();
    let ctrl_rb = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("items_controller.rb"))
        .expect("items_controller.rb")
        .content
        .clone();

    let strip_reqs = |s: &str| {
        s.lines()
            .filter(|l| !l.trim_start().starts_with("require_relative"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let script = format!(
        r#"
module ActiveRecord
  class Base
    def self.table_name=(*); end
    def self.columns=(*); end
  end
end
class ApplicationRecord < ActiveRecord::Base; end
module ActionController
  class Base
    attr_accessor :rendered
    def render(*args, **kwargs); @rendered = [args, kwargs]; end
  end
end
class ApplicationController < ActionController::Base; end

{fmt}
{item}
{ctrl}

raise "service combine" unless Formatter.combine(["p", "q"], "r") == "p-q-r"
raise "service single" unless Formatter.single([11, 22]) == 11
raise "service default omitted" unless Formatter.with_default([1, 2]) == [1, 2, nil]
raise "service default supplied" unless Formatter.with_default([1, 2], 9) == [1, 2, 9]

it = Item.allocate
raise "model pair" unless it.format_pair(["left", "right"]) == "left:right"
raise "model single" unless it.first_only(["only", "extra"]) == "only"
raise "model default omitted" unless it.with_default([3, 4]) == [3, 4, nil]
raise "model default supplied" unless it.with_default([3, 4], 7) == [3, 4, 7]

c = ItemsController.allocate
raise "ctrl single" unless c.send(:first_item, ["head", "tail"]) == "head"
raise "ctrl default omitted" unless c.send(:with_dep_default, ["x", "y"]) == ["x", "y", nil]
raise "ctrl default supplied" unless c.send(:with_dep_default, ["x", "y"], "z") == ["x", "y", "z"]
puts "ALL OK"
"#,
        fmt = strip_reqs(&fmt_rb),
        item = strip_reqs(&item_rb),
        ctrl = strip_reqs(&ctrl_rb),
    );
    let out = std::process::Command::new("ruby")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("ruby is on PATH");
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("ALL OK"),
        "emitted controller/model/service execution failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

#[test]
fn whitespace_shorthand_calls_and_scoped_const_lookup_semantics() {
    let app = app_from_files(&[
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/probe\", to: \"probes#show\"\nend\n",
        ),
        (
            "config/initializers/mark.rb",
            "MARK = \"top\"\n",
        ),
        (
            "app/services/lookup_probe.rb",
            r##"
module A
  class B
    def self.tag = "root_a_b"
  end
end

class Base
  MARK = 42
  class B
    def self.tag = "base_b"
  end
end

module M
  class A < Base; end

  def self.via_owner(f)
    f.(A::B).tag
  end

  def self.via_root(f)
    f.(::A::B).tag
  end
end

class Child < Base
  def read_mark(f)
    f.(MARK)
  end
end

module Outer
  Marker = "outer"
  module Inner
    CALL = ->(x) { x }
    EARLY = CALL. (Marker)
    Marker = "inner"

    def self.late(f)
      f&. (Marker)
    end
  end
end

module RebindProbe
  class First
    def only_first = 1
  end
  class Second
    def only_second = 2
  end
  Core = First
  Core &&= Second

  def self.run(f)
    f.(Core.new)
  end

  def self.run_normal(f)
    f.call(Core.new)
  end
end

module WhitespaceProbe
  def self.encode(f, val)
    a = f. (JSON.generate(val))
    b = f&. (JSON.generate(val))
    "#{a}:#{b}"
  end
end
"##,
        ),
        (
            "app/controllers/probes_controller.rb",
            r##"
class ProbesController < ApplicationController
  def show
    id = ->(x) { x }
    _a = M.via_owner(id)
    _b = M.via_root(id)
    _c = Child.new.read_mark(id)
    _d = Outer::Inner::EARLY
    _e = Outer::Inner.late(id)
    _f = RebindProbe.run(id)
    _g = WhitespaceProbe.encode(id, { ok: true })
    render plain: "ok"
  end
end
"##,
        ),
    ]);

    assert_eq!(
        error_messages(&app),
        Vec::<String>::new(),
        "expected whitespace shorthand calls and scoped lookups to resolve without errors"
    );

    // Check that M.via_owner resolves A::B to Base::B (not ::A::B) and M.via_root resolves ::A::B to A::B.
    let m_lc = app
        .library_classes
        .iter()
        .find(|lc| lc.name.0.as_str() == "M")
        .expect("M");
    let via_owner = m_lc.methods.iter().find(|m| m.name.as_str() == "via_owner").expect("via_owner");
    let via_root = m_lc.methods.iter().find(|m| m.name.as_str() == "via_root").expect("via_root");
    let owner_debug = format!("{:#?}", via_owner.body);
    let root_debug = format!("{:#?}", via_root.body);
    assert!(
        owner_debug.contains("Base::B"),
        "expected M.via_owner's f.(A::B) to resolve to Base::B, got:\n{owner_debug}"
    );
    assert!(
        root_debug.contains("A::B") && !root_debug.contains("Base::B"),
        "expected M.via_root's f.(::A::B) to resolve to A::B, got:\n{root_debug}"
    );

    // Check Child#read_mark resolves MARK to Base::MARK (Int), not top-level MARK (Str).
    let child_lc = app
        .library_classes
        .iter()
        .find(|lc| lc.name.0.as_str() == "Child")
        .expect("Child");
    let read_mark = child_lc.methods.iter().find(|m| m.name.as_str() == "read_mark").expect("read_mark");
    let mark_debug = format!("{:#?}", read_mark.body);
    assert!(
        mark_debug.contains("Int") && !mark_debug.contains("Str"),
        "expected Child#read_mark f.(MARK) to resolve Base::MARK (Int), not ::MARK (Str):\n{mark_debug}"
    );

    // Check RebindProbe.run keeps Core as RebindProbe::Core (not rewritten to RebindProbe::First),
    // matching the normal `f.call(Core.new)` path under the alias-rebind guard.
    let emitted = roundhouse::emit::ruby::emit_library(&app);
    let rebind_rb = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("rebind_probe.rb"))
        .map(|f| f.content.as_str())
        .expect("rebind_probe.rb");
    assert!(
        rebind_rb.contains("RebindProbe::Core.new")
            && !rebind_rb.contains("RebindProbe::First.new"),
        "expected rebindable ConstantAlias Core to stay RebindProbe::Core.new (not First.new):\n{rebind_rb}"
    );

    // Check Outer::Inner::EARLY roots Marker to Outer::Marker (load-order check) while late keeps Inner::Marker.
    let inner_rb = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("outer/inner.rb"))
        .map(|f| f.content.as_str())
        .expect("outer/inner.rb");
    assert!(
        inner_rb.contains("Outer::Marker"),
        "expected Outer::Inner::EARLY to root Marker to Outer::Marker:\n{inner_rb}"
    );
}

#[test]
fn destructured_with_anonymous_rest_and_single_element_emission() {
    let app = app_from_files(&[
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/probe\", to: \"probes#show\"\nend\n",
        ),
        (
            "app/services/unpacker.rb",
            r##"
class Unpacker
  def self.target(*items)
    items
  end

  def self.with_rest((a, b), *)
    [a, b, target(*)]
  end

  def self.single((only))
    only
  end

  def self.with_dep_default((a, b), c = a)
    [a, b, c]
  end

  def self.with_dep_kw((a, b), req:, d: b)
    [a, b, req, d]
  end
end
"##,
        ),
        (
            "app/controllers/probes_controller.rb",
            r##"
class ProbesController < ApplicationController
  def show
    _x = Unpacker.with_rest([1, 2], 3, 4)
    _y = Unpacker.single([10, 20])
    _z = Unpacker.with_dep_default([5, 6])
    _w = Unpacker.with_dep_kw([5, 6], req: 1)
    render plain: "ok"
  end
end
"##,
        ),
    ]);

    assert_eq!(error_messages(&app), Vec::<String>::new());
    let emitted = roundhouse::emit::ruby::emit_library(&app);
    let unpacker_rb = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("unpacker.rb"))
        .map(|f| f.content.as_str())
        .expect("unpacker.rb");
    // Single-element destructure emits trailing comma `only, = __mt_...`.
    assert!(
        unpacker_rb.contains("only, = __mt_"),
        "expected single-element destructure to emit trailing comma:\n{unpacker_rb}"
    );
    // Anonymous rest alongside destructuring keeps both the destructured temp param and the rest param.
    assert!(
        unpacker_rb.contains("def self.with_rest(__mt_")
            && unpacker_rb.contains("a, b = __mt_"),
        "expected with_rest((a, b), *) to keep positional temp and unpacking:\n{unpacker_rb}"
    );

    // Execute the emitted Ruby directly under CRuby to verify runtime values!
    let script = format!(
        r#"
{unpacker_rb}
raise "with_rest" unless Unpacker.with_rest([1, 2], 3, 4) == [1, 2, [3, 4]]
raise "single" unless Unpacker.single([10, 20]) == 10
raise "dep_default omitted" unless Unpacker.with_dep_default([5, 6]) == [5, 6, nil]
raise "dep_default supplied" unless Unpacker.with_dep_default([5, 6], 7) == [5, 6, 7]
raise "dep_kw omitted" unless Unpacker.with_dep_kw([5, 6], req: 1) == [5, 6, 1, nil]
raise "dep_kw supplied" unless Unpacker.with_dep_kw([5, 6], req: 1, d: 8) == [5, 6, 1, 8]
puts "ALL OK"
"#
    );
    let out = std::process::Command::new("ruby")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("ruby is on PATH");
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("ALL OK"),
        "emitted Unpacker failed at runtime:\nstdout: {}\nstderr: {}\ncode:\n{unpacker_rb}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

#[test]
fn shorthand_call_resolves_basic_object_qualified_ancestor_and_blocks_singleton_ancestors() {
    let app = app_from_files(&[
        (
            "config/routes.rb",
            r##"
Rails.application.routes.draw do
  get "/check", to: "probes#show"
end
"##,
        ),
        (
            "app/services/basic_lookup.rb",
            r##"
class BasicObject
  BASIC_MARK = "from_basic"
end

class BareSub < BasicObject
end

class BasicLookup
  def self.fetch
    id = ->(v) { v }
    id.(BareSub::BASIC_MARK)
  end
end
"##,
        ),
        (
            "app/controllers/probes_controller.rb",
            r##"
class ProbesController < ApplicationController
  def show
    render plain: BasicLookup.fetch
  end
end
"##,
        ),
    ]);
    assert_eq!(error_messages(&app), Vec::<String>::new());

    let singleton_app = app_from_files(&[
        (
            "config/routes.rb",
            r##"
Rails.application.routes.draw do
  get "/check", to: "child_holders#show"
end
"##,
        ),
        (
            "app/controllers/base_holders_controller.rb",
            r##"
class BaseHoldersController < ApplicationController
  class InheritedErr < StandardError; end
  ONLY_BASE = 42
end
"##,
        ),
        (
            "app/controllers/child_holders_controller.rb",
            r##"
class ChildHoldersController < BaseHoldersController
  def self.ordinary_read(fn)
    fn.(ONLY_BASE)
  end

  class << self
    def singleton_read_val(fn)
      fn.(ONLY_BASE)
    end

    def singleton_read_err(fn)
      fn.(InheritedErr)
    end
  end

  def show
    id = ->(v) { v }
    _a = self.class.ordinary_read(id)
    _b = self.class.singleton_read_val(id)
    _c = self.class.singleton_read_err(id)
    render plain: "ok"
  end
end
"##,
        ),
    ]);
    let child = singleton_app
        .controllers
        .iter()
        .find(|c| c.name.0.as_str() == "ChildHoldersController")
        .expect("ChildHoldersController");
    let ordinary = child
        .class_methods()
        .find(|m| m.name.as_str() == "ordinary_read")
        .expect("ordinary_read");
    let ordinary_arg_ty = match &*ordinary.body.node {
        roundhouse::expr::ExprNode::Send { args, .. } => args[0].ty.clone(),
        other => panic!("expected Send body for ordinary_read, got {other:#?}"),
    };
    assert_eq!(
        ordinary_arg_ty,
        Some(roundhouse::ty::Ty::Int),
        "expected def self.ordinary_read outside class << self to resolve BaseHoldersController::ONLY_BASE as Int"
    );
    let singleton_val = child
        .class_methods()
        .find(|m| m.name.as_str() == "singleton_read_val")
        .expect("singleton_read_val");
    let singleton_arg_ty = match &*singleton_val.body.node {
        roundhouse::expr::ExprNode::Send { args, .. } => args[0].ty.clone(),
        other => panic!("expected Send body for singleton_read_val, got {other:#?}"),
    };
    assert_ne!(
        singleton_arg_ty,
        Some(roundhouse::ty::Ty::Int),
        "expected ONLY_BASE inside class << self shorthand call not to resolve via BaseHoldersController::ONLY_BASE"
    );
    let singleton_err = child
        .class_methods()
        .find(|m| m.name.as_str() == "singleton_read_err")
        .expect("singleton_read_err");
    let err_debug = format!("{:#?}", singleton_err.body);
    assert!(
        err_debug.contains("uninitialized constant #<Class:ChildHoldersController>::InheritedErr"),
        "expected InheritedErr inside class << self shorthand call to trigger SINGLETON_NAME_ERROR:\n{err_debug}"
    );
}

#[test]
fn nested_destructured_method_param_with_reordered_duplicate_underscore_is_refused() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/check\", to: \"probes#show\"\nend\n",
        ),
        (
            "app/services/dup_unpack.rb",
            "class DupUnpack\n  def self.bad(((_a, _b), _a))\n    _a\n  end\nend\n",
        ),
        (
            "app/controllers/probes_controller.rb",
            "class ProbesController < ApplicationController\n  def show\n    render plain: DupUnpack.bad([[1, 2], 3]).to_s\n  end\nend\n",
        ),
    ]
    .into_iter()
    .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
    .collect();

    let res = roundhouse::ingest::ingest_app_from_tree(tree);
    let refused = match res {
        Err(e) => e.to_string().contains("out of source order"),
        Ok(mut app) => {
            Analyzer::new(&app).analyze(&mut app);
            app.routes
                .diagnostics
                .iter()
                .chain(diagnose(&app).iter())
                .any(|d| d.message.contains("out of source order"))
        }
    };
    assert!(
        refused,
        "expected def self.bad(((_a, _b), _a)) to be refused as out-of-source-order nested rewrite"
    );
}

#[test]
fn spinel_tree_keeps_a_default_reading_a_destructured_param_parseable() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        ("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n"),
        ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
        (
            "app/models/pair_default.rb",
            "class PairDefault\n  def self.f((a, b), c = a)\n    [a, b, c]\n  end\nend\n",
        ),
    ]
    .iter()
    .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
    .collect();
    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest tree");
    roundhouse::session::analyze_and_lower(&mut app);
    let files = roundhouse::project::target_files(&app, std::path::Path::new("fixtures/tiny-blog"), roundhouse::project::BuildTarget::Spinel)
        .expect("spinel emit");
    let (_, source) = files
        .iter()
        .find(|(p, _)| p.ends_with("models/pair_default.rb"))
        .expect("pair_default emitted");
    assert!(source.contains("#<SPINEL_SOURCE>"), "the spinel tree carries source markers:\n{source}");
    let dir = std::env::temp_dir().join(format!("rh-pair-default-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("pair_default.rb");
    std::fs::write(&path, source).unwrap();
    let out = std::process::Command::new("ruby").arg("-c").arg(&path).output().expect("ruby is on PATH");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.status.success(), "emitted model does not parse:\n{source}\n{}", String::from_utf8_lossy(&out.stderr));
}
