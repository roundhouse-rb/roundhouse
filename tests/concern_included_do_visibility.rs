//! `private` / `protected` inside a concern's `included do … end` block
//! are applied, not rejected as dynamic.
//!
//! `included do … end` runs under `class_eval` on the includer, so
//! `private` there is as static as a `private` written directly in a
//! class body — but `reject_dynamic_declarations` flagged ANY marker
//! call found below the class body (an `included do` block is a call's
//! block), which failed the whole file's ingest: `conditional or
//! dynamic visibility declarations are not modeled`, cascading into
//! `include not supported (all targets): Gadget includes unresolved
//! GadgetTools`. The module was dropped whole, not because of anything
//! `polish`/`shine` do, but because `private` appears below the class
//! body at all.
//!
//! Splicing `included do`'s defs onto the includer's emitted body (with
//! visibility) is covered by `included_do_defs_are_spliced_into_the_model_body`
//! and `emit_and_run::defs_in_an_included_block_run_on_the_includer`. The
//! regression proof in the marker tests here is ingest succeeding where it
//! used to fail loud, which is what `src/ingest/visibility.rs` controls.

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::ingest::ingest_app_from_tree;

fn tree(files: &[(&str, &str)]) -> HashMap<PathBuf, Vec<u8>> {
    files.iter().map(|(p, c)| (PathBuf::from(*p), c.as_bytes().to_vec())).collect()
}

const SCHEMA: &str =
    "ActiveRecord::Schema.define do\n  create_table \"gadgets\", force: :cascade do |t|\n  end\nend\n";

fn gadget_tools(included_body: &str) -> String {
    format!(
        "module GadgetTools\n  extend ActiveSupport::Concern\n\n  included do\n{included_body}\n  end\nend\n"
    )
}

fn gadget_app(
    included_body: &str,
) -> Result<roundhouse::App, roundhouse::ingest::IngestError> {
    ingest_app_from_tree(tree(&[
        ("db/schema.rb", SCHEMA),
        (
            "app/models/gadget.rb",
            "class Gadget < ApplicationRecord\n  include GadgetTools\nend\n",
        ),
        ("app/models/concerns/gadget_tools.rb", &gadget_tools(included_body)),
    ]))
}

/// The bare-marker form: `private` with no arguments switches the
/// default for the defs that follow it, same as in an ordinary class
/// body.
#[test]
fn included_do_bare_private_is_applied_not_rejected() {
    gadget_app("    def polish = \"#{shine}!\"\n\n    private\n\n    def shine = \"shiny\"\n")
        .expect("GadgetTools ingests: `private` inside `included do` is applied, not rejected");
}

/// The named-argument form: `private :x` after the fact.
#[test]
fn included_do_named_private_is_applied_not_rejected() {
    gadget_app("    def polish = \"#{shine}!\"\n    def shine = \"shiny\"\n    private :shine\n")
        .expect(
            "GadgetTools ingests: `private :shine` inside `included do` is applied, not rejected",
        );
}

/// `protected`, the third marker the task calls out alongside `private`.
#[test]
fn included_do_protected_is_applied_not_rejected() {
    gadget_app("    def polish = \"#{shine}!\"\n\n    protected\n\n    def shine = \"shiny\"\n")
        .expect("GadgetTools ingests: `protected` inside `included do` is applied, not rejected");
}

/// Thor's command-annotation DSL (`desc`, `long_desc`, `option`, …)
/// describes the next command and defines no methods — a bare marker
/// is still applied alongside one, the same as alongside a plain `def`.
/// This is the Mastodon shape (`lib/mastodon/cli/federation.rb`:
/// `included do; desc …; long_desc …; def self_destruct; …; private;
/// def domain_match_confirmed?; …; end; end`) `marker_mixed_with_unmodeled_call`
/// otherwise rejected: not because `desc`/`long_desc` generate
/// anything, just because they weren't on its allowlist. Like the three
/// `included_do_*_is_applied_not_rejected` tests above, the regression
/// proof available today is ingest succeeding where it used to fail loud.
#[test]
fn included_do_marker_coexists_with_bare_thor_annotations() {
    gadget_app(
        "    desc \"polish\", \"Polish it\"\n    long_desc \"explains polishing in depth\"\n    \
         option :force, type: :boolean\n    def polish = shine\n\n    private\n\n    def shine = \"shiny\"\n",
    )
    .expect("GadgetTools ingests: Thor annotations beside `private` are not an unmodeled call");
}

/// Other dynamic or conditional visibility inside `included do … end`
/// still fails loud — this fix only recognizes the static `private` /
/// `protected` forms, not a marker guarded by a runtime condition.
#[test]
fn included_do_dynamic_visibility_stays_rejected() {
    let err = gadget_app(
        "    def polish = \"#{shine}!\"\n\n    if Rails.env.test?\n      private\n    end\n\n    def shine = \"shiny\"\n",
    )
    .expect_err("conditional visibility inside included do stays rejected");
    assert!(
        format!("{err:?}").contains("not modeled"),
        "expected a not-modeled visibility error, got: {err:?}"
    );
}

/// A marker coexisting with some OTHER call this file's visibility
/// tracking does not itself attribute a method to (`delegate`, here)
/// stays rejected too: accepting it silently would risk shipping the
/// delegated method PUBLIC once something downstream splices it onto
/// the includer, since nothing here verifies `delegate`'s visibility.
/// Same shape `tests/attachment_model_lowering.rs`'s
/// `a_private_delegate_in_an_included_block_is_rejected_at_ingest`
/// already covers on a real concern; this is the generic-fixture
/// companion.
#[test]
fn included_do_marker_mixed_with_an_untracked_call_stays_rejected() {
    let err = gadget_app("    private\n\n    delegate :shine, to: :tool\n")
        .expect_err("a marker mixed with an untracked declaration stays rejected");
    assert!(
        format!("{err:?}").contains("not modeled"),
        "expected a not-modeled visibility error, got: {err:?}"
    );
}

/// An explicit `self.` receiver is the includer, same as no receiver at
/// all — `self.delegate` must be caught exactly like a bare `delegate`
/// call. Fails on b6379ca9 (the receiver check skipped it, so this
/// ingested and would have shipped `shine` public once something
/// downstream splices the delegate onto the includer).
#[test]
fn included_do_marker_mixed_with_a_self_qualified_untracked_call_stays_rejected() {
    let err = gadget_app("    private\n\n    self.delegate :shine, to: :tool\n")
        .expect_err("a marker mixed with a self-qualified untracked declaration stays rejected");
    assert!(
        format!("{err:?}").contains("not modeled"),
        "expected a not-modeled visibility error, got: {err:?}"
    );
}

/// An includer guard (`if`/`unless`) around the untracked call is no
/// safer than writing it directly in the block. Fails on b6379ca9 (the
/// walker only looked at direct, receiverless top-level statements, so
/// a `delegate` nested inside an `if` passed through unseen).
#[test]
fn included_do_marker_mixed_with_an_untracked_call_inside_a_conditional_stays_rejected() {
    let err = gadget_app(
        "    private\n\n    if true\n      delegate :shine, to: :tool\n    end\n",
    )
    .expect_err("a marker mixed with a conditionally-guarded untracked declaration stays rejected");
    assert!(
        format!("{err:?}").contains("not modeled"),
        "expected a not-modeled visibility error, got: {err:?}"
    );
}

/// `included do`'s plain defs land on the includer's own emitted body,
/// with their visibility. That they run is
/// `emit_and_run::defs_in_an_included_block_run_on_the_includer`.
#[test]
fn included_do_defs_are_spliced_into_the_model_body() {
    use roundhouse::emit::ruby;

    let app = gadget_app("    def polish = \"#{shine}!\"\n\n    private\n\n    def shine = \"shiny\"\n")
        .expect("ingest");
    let files = ruby::emit_lowered_models(&app);
    let gadget_rb = files
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("app/models/gadget.rb"))
        .map(|f| f.content.clone())
        .expect("gadget.rb");
    assert!(gadget_rb.contains("def polish") && gadget_rb.contains("def shine"), "{gadget_rb}");
    assert!(gadget_rb.contains("private :shine") && !gadget_rb.contains("private :polish"), "{gadget_rb}");
}

/// Named visibility (`private :parts=, :part_ids=`) inside `included do`
/// targeting association writers generated by `has_many` (including a constant
/// association name `ASSOCIATION_NAME = :parts`) is carried to every including
/// model as `INHERITED_VISIBILITY` rather than dropping the whole concern.
#[test]
fn included_do_named_private_for_has_many_writers_is_carried_and_enforced() {
    use roundhouse::analyze::{diagnose, Analyzer, DiagnosticKind};
    use roundhouse::emit::ruby;

    let schema = r#"ActiveRecord::Schema.define do
  create_table "gadgets", force: :cascade do |t|
  end
  create_table "parts", force: :cascade do |t|
    t.integer "gadget_id"
  end
end
"#;
    let concern = r#"module GadgetAttachable
  extend ActiveSupport::Concern

  ASSOCIATION_NAME = :parts

  included do
    has_many ASSOCIATION_NAME, class_name: "Part", dependent: :destroy

    private :parts=, :part_ids

    before_validation :normalize_parts
  end

  def normalize_parts
    nil
  end

  def assign_internally(list)
    self.parts = list
  end
end
"#;
    let app_tree = tree(&[
        ("db/schema.rb", schema),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\nend\n"),
        ("app/models/part.rb", "class Part < ApplicationRecord\n  belongs_to :gadget\nend\n"),
        ("app/models/gadget.rb", "class Gadget < ApplicationRecord\n  include GadgetAttachable\nend\n"),
        ("app/models/concerns/gadget_attachable.rb", concern),
        (
            "app/lib/external_caller.rb",
            "class ExternalCaller\n  #: (Gadget) -> void\n  def break_encapsulation(g)\n    g.parts = []\n  end\nend\n",
        ),
    ]);

    let mut app = ingest_app_from_tree(app_tree).expect("concern with named private on has_many ingests");
    assert!(
        app.library_classes.iter().any(|c| c.name.0.as_str() == "GadgetAttachable"),
        "GadgetAttachable must be ingested"
    );
    let gadget_model = app.models.iter().find(|m| m.name.0.as_str() == "Gadget").expect("Gadget model");
    assert!(
        gadget_model.associations().any(|a| a.name().as_str() == "parts"),
        "has_many ASSOCIATION_NAME must resolve and splice onto Gadget"
    );

    Analyzer::new(&app).analyze(&mut app);
    let diags = diagnose(&app);
    assert!(
        !diags.iter().any(|d| matches!(&d.kind, DiagnosticKind::Unsupported { construct, .. } if construct.as_str() == "include")),
        "include GadgetAttachable must resolve cleanly: {diags:#?}"
    );
    assert!(
        diags.iter().any(|d| matches!(&d.kind, DiagnosticKind::SendDispatchFailed { method, .. } if method.as_str() == "parts=")
            && d.message.contains("private method")),
        "external call to private `parts=` must be refused by check: {diags:#?}"
    );

    let files = ruby::emit_lowered_models(&app);
    let gadget_rb = files
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("app/models/gadget.rb"))
        .map(|f| f.content.clone())
        .expect("gadget.rb");
    assert!(
        gadget_rb.contains("private :part_ids"),
        "lowered Gadget must mark synthesized `part_ids` private:\n{gadget_rb}"
    );
    assert!(
        !gadget_rb.contains("private :parts\n"),
        "reader `parts` must remain public:\n{gadget_rb}"
    );
}

#[test]
fn included_do_forward_ref_and_nested_singleton_named_markers_stay_rejected() {
    let forward = gadget_app("    private :shine\n    def shine = \"shiny\"\n")
        .expect_err("forward reference to a later def in included do stays rejected");
    assert!(format!("{forward:?}").contains("not modeled"), "{forward:?}");

    let nested = gadget_app("    class << self\n      private :parts=\n    end\n")
        .expect_err("named marker inside nested class << self in included do stays rejected");
    assert!(format!("{nested:?}").contains("not modeled"), "{nested:?}");
}

#[test]
fn included_do_visibility_review_regressions() {
    use roundhouse::analyze::{diagnose, Analyzer, DiagnosticKind};
    use roundhouse::emit::ruby;

    let schema = r#"ActiveRecord::Schema.define do
  create_table "gadgets", force: :cascade do |t|
  end
  create_table "parts", force: :cascade do |t|
    t.integer "gadget_id"
  end
  create_table "spares", force: :cascade do |t|
    t.integer "gadget_id"
  end
end
"#;

    // 1. Association constant assigned AFTER has_many must bind to the earlier
    // enclosing Catalog::ASSOCIATION_NAME (:parts), not the later local :spares,
    // and without an enclosing binding must remain unbound.
    let late_const = ingest_app_from_tree(tree(&[
        ("db/schema.rb", schema),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\nend\n"),
        (
            "app/models/gadget.rb",
            "module Catalog\n  ASSOCIATION_NAME = :parts\n\n  class Gadget < ApplicationRecord\n    has_many ASSOCIATION_NAME\n    ASSOCIATION_NAME = :spares\n  end\nend\n",
        ),
        (
            "app/models/orphan_gadget.rb",
            "class OrphanGadget < ApplicationRecord\n  self.table_name = \"gadgets\"\n  has_many ASSOCIATION_NAME\n  ASSOCIATION_NAME = :spares\nend\n",
        ),
    ]))
    .expect("ingest late const");
    let gadget = late_const.models.iter().find(|m| m.name.0.as_str() == "Catalog::Gadget").unwrap();
    assert!(
        gadget.associations().any(|a| a.name().as_str() == "parts"),
        "has_many must bind to enclosing Catalog::ASSOCIATION_NAME (:parts)"
    );
    assert!(
        !gadget.associations().any(|a| a.name().as_str() == "spares"),
        "later constant assignment must not bind has_many to :spares"
    );
    let orphan = late_const.models.iter().find(|m| m.name.0.as_str() == "OrphanGadget").unwrap();
    assert!(
        !orphan.associations().any(|a| a.name().as_str() == "spares"),
        "later constant assignment with no enclosing binding must not bind has_many"
    );

    // 2. Repeated include, include A, B hook order, concern-only target,
    // ancestor-only model target, and later def redefinition.
    let app_tree = tree(&[
        ("db/schema.rb", schema),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\nend\n"),
        (
            "app/lib/hide_token.rb",
            "module HideToken\n  extend ActiveSupport::Concern\n  included do\n    private :token\n  end\nend\n",
        ),
        (
            "app/lib/show_token.rb",
            "module ShowToken\n  extend ActiveSupport::Concern\n  included do\n    public :token\n  end\nend\n",
        ),
        (
            "app/lib/concern_owned.rb",
            "module ConcernOwned\n  extend ActiveSupport::Concern\n  included do\n    private :secret_helper\n  end\n  def secret_helper\n    \"shh\"\n  end\nend\n",
        ),
        // Superclass includes HideToken; subclass repeats it after defining public `token`.
        (
            "app/lib/parent_tool.rb",
            "class ParentTool\n  def token\n    \"p\"\n  end\n  include HideToken\nend\n",
        ),
        (
            "app/lib/child_tool.rb",
            "class ChildTool < ParentTool\n  def token\n    \"c\"\n  end\n  include HideToken\nend\n",
        ),
        // `include HideToken, ShowToken`: ShowToken's hook runs first, then HideToken -> private.
        (
            "app/lib/ordered_tool.rb",
            "class OrderedTool\n  def token\n    \"o\"\n  end\n  include HideToken, ShowToken\nend\n",
        ),
        // Later `def token` after `include HideToken` stays public.
        (
            "app/lib/redefined_tool.rb",
            "class RedefinedTool\n  def token\n    \"first\"\n  end\n  include HideToken\n  def token\n    \"second\"\n  end\nend\n",
        ),
        // Concern-only method made private locally on includer.
        (
            "app/lib/uses_concern_owned.rb",
            "class UsesConcernOwned\n  include ConcernOwned\nend\n",
        ),
        // Model ancestor-only target: Base#token stays public, Gadget#token becomes private.
        (
            "app/models/base_gadget.rb",
            "class BaseGadget < ApplicationRecord\n  self.abstract_class = true\n  def token\n    \"base\"\n  end\nend\n",
        ),
        (
            "app/models/gadget.rb",
            "class Gadget < BaseGadget\n  include HideToken\nend\n",
        ),
        (
            "app/lib/probe.rb",
            concat!(
                "class Probe\n",
                "  #: (ChildTool, OrderedTool, RedefinedTool, UsesConcernOwned, BaseGadget, Gadget) -> void\n",
                "  def check(child, ordered, redefined, uses_concern, base_g, sub_g)\n",
                "    child.token\n",
                "    ordered.token\n",
                "    redefined.token\n",
                "    uses_concern.secret_helper\n",
                "    base_g.token\n",
                "    sub_g.token\n",
                "  end\n",
                "end\n",
            ),
        ),
    ]);

    let mut app = ingest_app_from_tree(app_tree).expect("ingest review regressions");
    Analyzer::new(&app).analyze(&mut app);
    let diags = diagnose(&app);
    let priv_error = |class: &str, method: &str| {
        diags.iter().any(|d| {
            matches!(&d.kind, DiagnosticKind::SendDispatchFailed { method: m, .. } if m.as_str() == method)
                && d.message.contains("private method")
                && d.message.contains(class)
        })
    };

    assert!(!priv_error("ChildTool", "token"), "repeated include must not re-run hook on ChildTool: {diags:#?}");
    assert!(priv_error("OrderedTool", "token"), "include HideToken, ShowToken must end private: {diags:#?}");
    assert!(!priv_error("RedefinedTool", "token"), "later def after include must stay public: {diags:#?}");
    assert!(priv_error("UsesConcernOwned", "secret_helper"), "concern-only target must be private on includer: {diags:#?}");
    assert!(!priv_error("BaseGadget", "token"), "ancestor BaseGadget#token must stay public: {diags:#?}");
    assert!(priv_error("Gadget", "token"), "subclass Gadget#token must be private: {diags:#?}");

    let model_files = ruby::emit_lowered_models(&app);
    let gadget_rb = model_files
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("app/models/gadget.rb"))
        .map(|f| f.content.clone())
        .expect("gadget.rb");
    assert!(
        gadget_rb.contains("private :token"),
        "emitted Gadget subclass must emit `private :token` for ancestor-only target:\n{gadget_rb}"
    );
    let base_rb = model_files
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("app/models/base_gadget.rb"))
        .map(|f| f.content.clone())
        .expect("base_gadget.rb");
    assert!(
        !base_rb.contains("private :token"),
        "emitted BaseGadget ancestor must remain public:\n{base_rb}"
    );
}

#[test]
fn included_do_visibility_second_round_regressions() {
    use roundhouse::analyze::{diagnose, Analyzer, DiagnosticKind};
    use roundhouse::emit::ruby;

    let schema = r#"ActiveRecord::Schema.define do
  create_table "gadgets", force: :cascade do |t|
    t.integer "status"
  end
  create_table "parts", force: :cascade do |t|
    t.integer "gadget_id"
  end
end
"#;

    let app_tree = tree(&[
        ("db/schema.rb", schema),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\nend\n"),
        ("app/models/part.rb", "class Part < ApplicationRecord\n  belongs_to :gadget\nend\n"),
        (
            "app/lib/hide_token.rb",
            "module HideToken\n  extend ActiveSupport::Concern\n  included do\n    private :token\n  end\nend\n",
        ),
        (
            "app/lib/show_token.rb",
            "module ShowToken\n  extend ActiveSupport::Concern\n  included do\n    public :token\n  end\nend\n",
        ),
        // [12] Plain module whose self.included hook includes HideToken
        (
            "app/lib/loader.rb",
            "module Loader\n  def self.included(base)\n    base.include(HideToken)\n  end\nend\n",
        ),
        // [13] Concern declaring module-body dependency `include HideToken`
        (
            "app/lib/outer_concern.rb",
            "module OuterConcern\n  extend ActiveSupport::Concern\n  include HideToken\n  included do\n    def extra\n      1\n    end\n  end\nend\n",
        ),
        // [11] Mixed visibility marker: `helper` resolved public, only `base_helper` carried
        (
            "app/lib/mixed_marker.rb",
            "module MixedMarker\n  extend ActiveSupport::Concern\n  included do\n    def helper\n      1\n    end\n    private :helper, :base_helper\n    public :helper\n  end\nend\n",
        ),
        // [10] Class-method visibility narrowing observed by class-body constants
        (
            "app/lib/hide_build.rb",
            "module HideBuild\n  extend ActiveSupport::Concern\n  included do\n    private_class_method :build\n  end\nend\n",
        ),
        (
            "app/lib/base_builder.rb",
            "class BaseBuilder\n  def self.build\n    1\n  end\nend\n",
        ),
        (
            "app/lib/sub_builder.rb",
            "class SubBuilder < BaseBuilder\n  BEFORE = respond_to?(:build)\n  include HideBuild\n  HAS_BUILD = respond_to?(:build)\nend\n",
        ),
        // [14] Reopened subclass: superclass already included HideToken
        (
            "app/lib/parent_tool.rb",
            "class ParentTool\n  def token\n    \"parent\"\n  end\n  include HideToken\nend\n",
        ),
        (
            "app/lib/a_reopened_child.rb",
            "class ReopenedChild < ParentTool\nend\n",
        ),
        (
            "app/lib/b_reopened_child.rb",
            "class ReopenedChild\n  def token\n    \"public\"\n  end\n  include HideToken\nend\n",
        ),
        // [12] Synthetic include from Loader stays at Loader's position (after ShowToken)
        (
            "app/lib/hook_order_tool.rb",
            "class HookOrderTool\n  def token\n    \"x\"\n  end\n  include ShowToken\n  include Loader\nend\n",
        ),
        // [13] Module-body dependency HideToken runs when OuterConcern is included
        (
            "app/lib/dep_tool.rb",
            "class DepTool\n  def token\n    \"x\"\n  end\n  include OuterConcern\nend\n",
        ),
        // [15] Local `public :token` after `include HideToken` on a library class
        (
            "app/lib/override_tool.rb",
            "class OverrideTool\n  def token\n    \"x\"\n  end\n  include HideToken\n  public :token\nend\n",
        ),
        // [16] Deferred concern association constant defined AFTER `included do`
        (
            "app/models/concerns/deferred_assoc.rb",
            "module DeferredAssoc\n  extend ActiveSupport::Concern\n  included do\n    has_many ASSOCIATION_NAME, class_name: \"Part\"\n  end\n  ASSOCIATION_NAME = :parts\nend\n",
        ),
        // [17] HideActive concern + enum after/before include
        (
            "app/models/concerns/hide_active.rb",
            "module HideActive\n  extend ActiveSupport::Concern\n  included do\n    private :active?\n  end\nend\n",
        ),
        (
            "app/models/base_gadget.rb",
            "class BaseGadget < ApplicationRecord\n  self.abstract_class = true\n  def base_helper\n    \"b\"\n  end\n  def active?\n    false\n  end\nend\n",
        ),
        // [8] Model `include HideToken, ShowToken`: ShowToken first, HideToken last -> private
        (
            "app/models/ordered_model.rb",
            "class OrderedModel < BaseGadget\n  self.table_name = \"gadgets\"\n  def token\n    \"m\"\n  end\n  include HideToken, ShowToken\nend\n",
        ),
        // [9] Model local `public :token` after `include HideToken` -> public
        (
            "app/models/override_model.rb",
            "class OverrideModel < BaseGadget\n  self.table_name = \"gadgets\"\n  def token\n    \"m\"\n  end\n  include HideToken\n  public :token\nend\n",
        ),
        // [11] & [16] Mixed marker + deferred association constant
        (
            "app/models/mixed_model.rb",
            "class MixedModel < BaseGadget\n  self.table_name = \"gadgets\"\n  include MixedMarker\n  include DeferredAssoc\nend\n",
        ),
        // [17a] Enum AFTER include HideActive -> active? stays public
        (
            "app/models/enum_after_model.rb",
            "class EnumAfterModel < BaseGadget\n  self.table_name = \"gadgets\"\n  include HideActive\n  enum :status, %i[active]\nend\n",
        ),
        // [17b] Enum BEFORE include HideActive -> active? becomes private
        (
            "app/models/enum_before_model.rb",
            "class EnumBeforeModel < BaseGadget\n  self.table_name = \"gadgets\"\n  enum :status, %i[active]\n  include HideActive\nend\n",
        ),
        (
            "app/lib/probe2.rb",
            concat!(
                "class Probe2\n",
                "  #: (OrderedModel, OverrideModel, MixedModel, EnumAfterModel, EnumBeforeModel, HookOrderTool, DepTool, ReopenedChild, OverrideTool) -> void\n",
                "  def check(ord_m, ovr_m, mix_m, enum_after, enum_before, hook_t, dep_t, reop_c, ovr_t)\n",
                "    ord_m.token\n",
                "    ovr_m.token\n",
                "    mix_m.helper\n",
                "    mix_m.base_helper\n",
                "    enum_after.active?\n",
                "    enum_before.active?\n",
                "    hook_t.token\n",
                "    dep_t.token\n",
                "    reop_c.token\n",
                "    ovr_t.token\n",
                "  end\n",
                "end\n",
            ),
        ),
    ]);

    let mut app = ingest_app_from_tree(app_tree).expect("ingest second-round regressions");

    // [16] Deferred constant association resolved
    let mixed_model = app.models.iter().find(|m| m.name.0.as_str() == "MixedModel").expect("MixedModel");
    assert!(
        mixed_model.associations().any(|a| a.name().as_str() == "parts"),
        "[16] deferred ASSOCIATION_NAME = :parts after included do must resolve"
    );

    Analyzer::new(&app).analyze(&mut app);
    let diags = diagnose(&app);
    let priv_error = |class: &str, method: &str| {
        diags.iter().any(|d| {
            matches!(&d.kind, DiagnosticKind::SendDispatchFailed { method: m, .. } if m.as_str() == method)
                && d.message.contains("private method")
                && d.message.contains(class)
        })
    };

    assert!(priv_error("OrderedModel", "token"), "[8] model include HideToken, ShowToken must end private: {diags:#?}");
    assert!(!priv_error("OverrideModel", "token"), "[9] model later public :token must stay public: {diags:#?}");
    assert!(!priv_error("MixedModel", "helper"), "[11] mixed marker helper must stay public: {diags:#?}");
    assert!(priv_error("MixedModel", "base_helper"), "[11] mixed marker base_helper must be private: {diags:#?}");
    assert!(!priv_error("EnumAfterModel", "active?"), "[17] enum after include HideActive must stay public: {diags:#?}");
    assert!(priv_error("EnumBeforeModel", "active?"), "[17] enum before include HideActive must be private: {diags:#?}");
    assert!(priv_error("HookOrderTool", "token"), "[12] synthetic Loader include must stay after ShowToken: {diags:#?}");
    assert!(priv_error("DepTool", "token"), "[13] module-body dependency HideToken must run on DepTool: {diags:#?}");
    assert!(!priv_error("ReopenedChild", "token"), "[14] reopened subclass must inherit ParentTool's HideToken and not rerun hook: {diags:#?}");
    assert!(!priv_error("OverrideTool", "token"), "[15] library class later public :token must stay public: {diags:#?}");

    // Verify emitted Ruby for [9], [10], [15], [17]
    let model_files = ruby::emit_lowered_models(&app);
    let find_file = |files: &[roundhouse::emit::EmittedFile], suffix: &str| -> String {
        files
            .iter()
            .find(|f| f.path.to_string_lossy().ends_with(suffix))
            .map(|f| f.content.clone())
            .unwrap_or_else(|| {
                let paths: Vec<_> = files.iter().map(|f| f.path.display().to_string()).collect();
                panic!("missing emitted file {suffix}; have: {paths:?}")
            })
    };
    let ovr_m_rb = find_file(&model_files, "app/models/override_model.rb");
    assert!(!ovr_m_rb.contains("private :token"), "[9] emitted OverrideModel must keep token public:\n{ovr_m_rb}");
    let enum_after_rb = find_file(&model_files, "app/models/enum_after_model.rb");
    assert!(!enum_after_rb.contains("private :active?"), "[17] emitted EnumAfterModel must keep active? public:\n{enum_after_rb}");
    let enum_before_rb = find_file(&model_files, "app/models/enum_before_model.rb");
    assert!(enum_before_rb.contains("private :active?"), "[17] emitted EnumBeforeModel must mark active? private:\n{enum_before_rb}");

    let lib_files = ruby::emit_library(&app);
    let ovr_t_rb = find_file(&lib_files, "override_tool.rb");
    assert!(!ovr_t_rb.contains("private :token"), "[15] emitted OverrideTool must keep token public:\n{ovr_t_rb}");

    // [10] SubBuilder must emit `private_class_method :build` between BEFORE and HAS_BUILD
    let sub_builder_rb = find_file(&lib_files, "sub_builder.rb");
    let before_pos = sub_builder_rb.find("BEFORE =").expect("BEFORE in sub_builder.rb");
    let priv_pos = sub_builder_rb.find("private_class_method :build").expect("private_class_method :build in sub_builder.rb");
    let has_build_pos = sub_builder_rb.find("HAS_BUILD =").expect("HAS_BUILD in sub_builder.rb");
    assert!(
        before_pos < priv_pos && priv_pos < has_build_pos,
        "[10] private_class_method :build must sit between BEFORE and HAS_BUILD:\n{sub_builder_rb}"
    );
}

#[test]
fn included_do_visibility_third_round_regressions() {
    use roundhouse::analyze::{diagnose, Analyzer, DiagnosticKind};
    use roundhouse::emit::ruby;

    let schema = r#"ActiveRecord::Schema.define do
  create_table "gadgets", force: :cascade do |t|
  end
  create_table "parts", force: :cascade do |t|
    t.integer "gadget_id"
  end
end
"#;

    let app_tree = tree(&[
        ("db/schema.rb", schema),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\nend\n"),
        ("app/models/part.rb", "class Part < ApplicationRecord\n  belongs_to :gadget\nend\n"),
        (
            "app/lib/hide_token.rb",
            "module HideToken\n  extend ActiveSupport::Concern\n  included do\n    private :token\n  end\nend\n",
        ),
        (
            "app/lib/show_token.rb",
            "module ShowToken\n  extend ActiveSupport::Concern\n  included do\n    public :token\n  end\nend\n",
        ),
        (
            "app/lib/hide_token_writer.rb",
            "module HideTokenWriter\n  extend ActiveSupport::Concern\n  included do\n    private :token=\n  end\nend\n",
        ),
        (
            "app/lib/hide_parts.rb",
            "module HideParts\n  extend ActiveSupport::Concern\n  included do\n    private :parts\n  end\nend\n",
        ),
        (
            "app/lib/hide_build.rb",
            "module HideBuild\n  extend ActiveSupport::Concern\n  included do\n    private_class_method :build\n  end\nend\n",
        ),
        // [CR#9] Concern defines class_methods { def build } + included { private_class_method :build }
        (
            "app/lib/builder_concern.rb",
            "module BuilderConcern\n  extend ActiveSupport::Concern\n  class_methods do\n    def build\n      1\n    end\n  end\n  included do\n    private_class_method :build\n  end\nend\n",
        ),
        (
            "app/lib/copied_builder_tool.rb",
            "class CopiedBuilderTool\n  include BuilderConcern\nend\n",
        ),
        // [CR#10] Class extends Provider before including HideBuild; module singleton methods on plain include do NOT satisfy private_class_method
        (
            "app/lib/provider.rb",
            "module Provider\n  def build\n    1\n  end\nend\n",
        ),
        (
            "app/lib/extended_builder_tool.rb",
            "class ExtendedBuilderTool\n  extend Provider\n  include HideBuild\nend\n",
        ),
        (
            "app/lib/singleton_only_mod.rb",
            "module SingletonOnlyMod\n  def self.build\n    1\n  end\nend\n",
        ),
        (
            "app/lib/non_extended_tool.rb",
            "class NonExtendedTool\n  include SingletonOnlyMod\n  include HideBuild\nend\n",
        ),
        // [CR#11] Inherited association method `parts` hidden by concern on model subclass and library subclass
        (
            "app/models/parent_gadget.rb",
            "class ParentGadget < ApplicationRecord\n  self.abstract_class = true\n  has_many :parts, foreign_key: :gadget_id\n  def token\n    \"p\"\n  end\n  def token=(v)\n    @token = v\n  end\nend\n",
        ),
        (
            "app/models/hidden_parts_model.rb",
            "class HiddenPartsModel < ParentGadget\n  self.table_name = \"gadgets\"\n  include HideParts\nend\n",
        ),
        (
            "app/models/concrete_gadget.rb",
            "class ConcreteGadget < ApplicationRecord\n  self.table_name = \"gadgets\"\n  has_many :parts, foreign_key: :gadget_id\nend\n",
        ),
        (
            "app/lib/hidden_parts_lib.rb",
            "class HiddenPartsLib < ConcreteGadget\n  include HideParts\nend\n",
        ),
        // [CR#12] Nested model hook before resuming calling hook: A depends on C (public), B runs include C; private :token
        (
            "app/models/concerns/dep_a.rb",
            "module DepA\n  extend ActiveSupport::Concern\n  include ShowToken\nend\n",
        ),
        (
            "app/models/concerns/hook_b.rb",
            "module HookB\n  extend ActiveSupport::Concern\n  included do\n    include ShowToken\n    private :token\n  end\nend\n",
        ),
        (
            "app/models/nested_hook_model.rb",
            "class NestedHookModel < ParentGadget\n  self.table_name = \"gadgets\"\n  include DepA, HookB\nend\n",
        ),
        // [CR#13] Equal-span class_eval loop orders separate statements forward
        (
            "app/lib/hide_loader.rb",
            "module HideLoader\n  def self.included(base)\n    base.include(HideToken)\n  end\nend\n",
        ),
        (
            "app/lib/show_loader.rb",
            "module ShowLoader\n  def self.included(base)\n    base.include(ShowToken)\n  end\nend\n",
        ),
        (
            "app/lib/loop_order_tool.rb",
            "class LoopOrderTool\n  def token\n    \"l\"\n  end\n  %w[HideLoader ShowLoader].each { |m| class_eval(\"include #{m}\") }\nend\n",
        ),
        // [CR#14] Hook origin recorded even when a later direct include names HideToken
        (
            "app/lib/early_hook_tool.rb",
            "class EarlyHookTool\n  def token\n    \"e\"\n  end\n  include HideLoader\n  public :token\n  include HideToken\nend\n",
        ),
        // [CR#15] Class-variable initializer alongside captured local `private :token`
        (
            "app/lib/cvar_marker_tool.rb",
            "class CvarMarkerTool\n  @@cache = nil\n  def token\n    1\n  end\n  private :token\nend\n",
        ),
        // [CR#16] Plain wrapper module's dependency hook does NOT replay onto including class
        (
            "app/lib/concern_owned.rb",
            "module ConcernOwned\n  extend ActiveSupport::Concern\n  included do\n    private :secret_helper\n  end\n  def secret_helper\n    \"shh\"\n  end\nend\n",
        ),
        (
            "app/lib/plain_wrapper.rb",
            "module PlainWrapper\n  include ConcernOwned\nend\n",
        ),
        (
            "app/lib/wrapped_tool.rb",
            "class WrappedTool\n  def secret_helper\n    \"public\"\n  end\n  include PlainWrapper\nend\n",
        ),
        // [CR#17] Later model attr_reader / attr_writer stays public; earlier one becomes private
        (
            "app/models/attr_after_model.rb",
            "class AttrAfterModel < ParentGadget\n  self.table_name = \"gadgets\"\n  include HideToken\n  include HideTokenWriter\n  attr_reader :token\n  attr_writer :token\nend\n",
        ),
        (
            "app/models/attr_before_model.rb",
            "class AttrBeforeModel < ParentGadget\n  self.table_name = \"gadgets\"\n  attr_reader :token\n  attr_writer :token\n  include HideToken\n  include HideTokenWriter\nend\n",
        ),
        (
            "app/lib/probe3.rb",
            concat!(
                "class Probe3\n",
                "  #: (NestedHookModel, LoopOrderTool, EarlyHookTool, CvarMarkerTool, WrappedTool, AttrAfterModel, AttrBeforeModel) -> void\n",
                "  def check(nested_m, loop_t, early_t, cvar_t, wrapped_t, attr_after, attr_before)\n",
                "    nested_m.token\n",
                "    loop_t.token\n",
                "    early_t.token\n",
                "    cvar_t.token\n",
                "    wrapped_t.secret_helper\n",
                "    attr_after.token\n",
                "    attr_after.token = \"x\"\n",
                "    attr_before.token\n",
                "    attr_before.token = \"x\"\n",
                "  end\n",
                "end\n",
            ),
        ),
    ]);

    let mut app = ingest_app_from_tree(app_tree).expect("ingest third-round regressions");
    Analyzer::new(&app).analyze(&mut app);
    let diags = diagnose(&app);
    let priv_error = |class: &str, method: &str| {
        diags.iter().any(|d| {
            matches!(&d.kind, DiagnosticKind::SendDispatchFailed { method: m, .. } if m.as_str() == method)
                && d.message.contains("private method")
                && d.message.contains(class)
        })
    };

    assert!(priv_error("NestedHookModel", "token"), "[CR#12] NestedHookModel#token must end private: {diags:#?}");
    assert!(!priv_error("LoopOrderTool", "token"), "[CR#13] class_eval loop HideLoader then ShowLoader must end public: {diags:#?}");
    assert!(!priv_error("EarlyHookTool", "token"), "[CR#14] HideLoader ran before public :token; later include HideToken must not rerun: {diags:#?}");
    assert!(priv_error("CvarMarkerTool", "token"), "[CR#15] CvarMarkerTool#token must be private: {diags:#?}");
    assert!(!priv_error("WrappedTool", "secret_helper"), "[CR#16] plain PlainWrapper must not replay ConcernOwned hook onto WrappedTool: {diags:#?}");
    assert!(!priv_error("AttrAfterModel", "token"), "[CR#17] later attr_reader :token must stay public: {diags:#?}");
    assert!(!priv_error("AttrAfterModel", "token="), "[CR#17] later attr_writer :token must stay public: {diags:#?}");
    assert!(priv_error("AttrBeforeModel", "token"), "[CR#17] earlier attr_reader :token must become private: {diags:#?}");
    assert!(priv_error("AttrBeforeModel", "token="), "[CR#17] earlier attr_writer :token must become private: {diags:#?}");

    let model_files = ruby::emit_lowered_models(&app);
    let lib_files = ruby::emit_library(&app);
    let find_file = |files: &[roundhouse::emit::EmittedFile], suffix: &str| -> String {
        files
            .iter()
            .find(|f| f.path.to_string_lossy().ends_with(suffix))
            .map(|f| f.content.clone())
            .unwrap_or_else(|| {
                let paths: Vec<_> = files.iter().map(|f| f.path.display().to_string()).collect();
                panic!("missing emitted file {suffix}; have: {paths:?}")
            })
    };

    // [CR#9] Copied concern class method must be defined BEFORE private_class_method :build
    let copied_rb = find_file(&lib_files, "copied_builder_tool.rb");
    let def_pos = copied_rb.find("def self.build").expect("def self.build in copied_builder_tool.rb");
    let priv_pos = copied_rb.find("private_class_method :build").expect("private_class_method :build in copied_builder_tool.rb");
    assert!(
        def_pos < priv_pos,
        "[CR#9] def self.build must precede private_class_method :build:\n{copied_rb}"
    );
    assert_eq!(
        copied_rb.matches("def self.build").count(),
        1,
        "[CR#9] def self.build must not be emitted twice:\n{copied_rb}"
    );

    // [CR#10] Extended module method must be kept and follow `extend Provider`; plain include singleton method must be dropped
    let ext_rb = find_file(&lib_files, "extended_builder_tool.rb");
    let ext_pos = ext_rb.find("extend Provider").expect("extend Provider in extended_builder_tool.rb");
    let ext_priv_pos = ext_rb.find("private_class_method :build").expect("private_class_method :build in extended_builder_tool.rb");
    assert!(
        ext_pos < ext_priv_pos,
        "[CR#10] extend Provider must precede private_class_method :build:\n{ext_rb}"
    );
    let non_ext_rb = find_file(&lib_files, "non_extended_tool.rb");
    assert!(
        !non_ext_rb.contains("private_class_method :build"),
        "[CR#10] ordinary include's singleton method must not satisfy private_class_method :build:\n{non_ext_rb}"
    );

    // [CR#11] Inherited association `parts` stays carried on both model and library subclasses
    let hidden_model_rb = find_file(&model_files, "app/models/hidden_parts_model.rb");
    assert!(
        hidden_model_rb.contains("private :parts"),
        "[CR#11] model subclass must emit private :parts for inherited association:\n{hidden_model_rb}"
    );
    let hidden_lib_rb = find_file(&lib_files, "hidden_parts_lib.rb");
    assert!(
        hidden_lib_rb.contains("private :parts"),
        "[CR#11] library subclass must emit private :parts for inherited association:\n{hidden_lib_rb}"
    );

    // [CR#17] Emitted AttrAfterModel keeps token/token= public; AttrBeforeModel marks both private
    let attr_after_rb = find_file(&model_files, "app/models/attr_after_model.rb");
    assert!(!attr_after_rb.contains("private :token"), "[CR#17] emitted AttrAfterModel must keep token/token= public:\n{attr_after_rb}");
    let attr_before_rb = find_file(&model_files, "app/models/attr_before_model.rb");
    assert!(attr_before_rb.contains("private :token\n"), "[CR#17] emitted AttrBeforeModel must mark token private:\n{attr_before_rb}");
    assert!(attr_before_rb.contains("private :token="), "[CR#17] emitted AttrBeforeModel must mark token= private:\n{attr_before_rb}");
}
