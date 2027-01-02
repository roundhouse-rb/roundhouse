//! ActiveSupport blank-predicate lowering: ground `blank?` /
//! `present?` / `presence` by the receiver's *static* type so every
//! target compiles the site without an `Object` monkey-patch.
//!
//! ActiveSupport ships these as core_ext reopens of `Object`/`String`
//! (`respond_to?(:empty?) ? !!empty? : !self`) — a shape only the
//! CRuby overlay can host. Every other target either can't reopen
//! builtins (transpiled runtimes) or can't dispatch a user-defined
//! method on an untyped value at all (spinel AOT). The types the
//! analyzer already stamped make the dynamic dispatch unnecessary at
//! almost every site, so this pass rewrites, per receiver type:
//!
//!   String        Ruby family: `ActiveSupport.blank?(r)`; other targets:
//!                 `(r || "").strip.empty?` (see below)
//!   Array/Hash    blank? → `r.empty?`
//!   Class w/ own  left as-is when the app class defines the
//!   definition    predicate itself; grounded via `empty?` when it
//!                 defines that (`ActiveRecord::Relation` included)
//!   A record      blank? → `r.nil?` on the Ruby family, or
//!                 `ActiveSupport.blank?(r)` where the model, an ancestor of
//!                 it or a module of the app answers `nil?` (a null object);
//!                 left as the call it came in as where a class of the app
//!                 declares the predicate itself above the model, which is
//!                 the answer Ruby dispatches to
//!   other Class / blank? → `false` (a non-nil value with no `empty?`
//!   Int/Float/    is never blank — matches AS, where `0` and
//!   Sym/Time      `Time.now` are present)
//!   Bool          blank? → `!r` (`false` is blank)
//!   T | Nil       nil-check composed with the T grounding
//!
//! `present?` is the negation; `presence` is `blank? ? nil : r`
//! (an `If` node), or just `r` where T is never blank.
//!
//! ## String whitespace by target
//!
//! ActiveSupport's `String#blank?` is a whitespace match — the regex is
//! `\A[[:space:]]*\z` — and not `empty?`, so `" ".blank?` is TRUE in
//! Rails where a bare `empty?` answers false. campfire's bot API is the
//! site that priced it: a boost posted with a body of three spaces was
//! accepted and stored where Rails answers 422.
//!
//! Ruby, JRuby and Spinel use the shared runtime predicate, including
//! Unicode whitespace and the encoded-regexp fallback. A typed String
//! must agree with the same value passed through an untyped receiver.
//! In particular, Ruby's `strip` strips NUL and leaves NBSP, reversing
//! Rails' answer for both. Other targets retain their native trim
//! lowering; their whitespace sets depend on the target's library.
//!
//! The nil guard is this `|| ""`, and it is already in the IR. A column
//! typed `String` can still be nil once nullable hydration runs, and
//! `nil.strip` would raise before any later wrap could answer. The
//! guard sits on the value for the other targets, so their form is
//! `(r || "").strip.empty?`; the Ruby-family helper handles nil itself.
//! Emitters print that node. Ruby does not wrap `empty?` again on the
//! way out.
//!
//! View conditions have no receiver type, so they do not call this
//! string form. `blank?` / `present?` there become `(recv || "").empty?`
//! — the same nil guard, without `strip`, because an array, hash, or
//! relation answers `blank?` with `empty?` and has no `strip`. `any?`,
//! `empty?` and `none?` stay a collection `empty?`. This pass still
//! does not walk view bodies. The other view emitters match the
//! original predicate names.
//!
//! Residue policy: a receiver the pass can't ground — `untyped`, an
//! open inference var, a multi-variant union — keeps its dynamic call
//! and gets a `blank_unlowered` warning naming the site. That list is
//! the ledger: on CRuby the overlay still serves the call at runtime;
//! on AOT/strict targets each entry is a named per-target gap instead
//! of a silent compile error. Same policy when a form that must
//! re-evaluate (or drop) the receiver meets a receiver with effects:
//! skip and report rather than change evaluation order.
//!
//! Test-module and fixture bodies are not walked (they run on CRuby
//! where the overlay serves the dynamic call); extendable when a
//! strict-target test lane needs it. View bodies are not walked
//! either — see the note in [`apply_blank_lowering`].

use crate::app::App;
use crate::build_target::BuildTarget;
use crate::diagnostic::{Diagnostic, DiagnosticKind};
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::{ClassId, Symbol, VarId};
use crate::ty::Ty;
use crate::det::HashSet;

/// Rewrite blank-predicate sends across every typed body in the app.
/// Runs after `Analyzer::analyze` (receiver types must be stamped) and
/// before any emitter. Returns the residue diagnostics — sites left as
/// dynamic dispatch, with the reason.
pub fn apply_blank_lowering(app: &mut App) -> Vec<Diagnostic> {
    apply_blank_lowering_for(app, BuildTarget::Ruby)
}

pub(crate) fn apply_blank_lowering_for(app: &mut App, target: BuildTarget) -> Vec<Diagnostic> {
    let defs = definitions_for(app, target);
    let mut diags = Vec::new();

    // View bodies are deliberately NOT walked (`for_each_hook_body`
    // excludes them). `view_to_library::predicates` builds
    // `(recv || "").empty?` for `blank?` / `present?` with no `strip`:
    // a template receiver is untyped, and `strip` on an array raises.
    // The python/rust view emitters still match the ORIGINAL names;
    // rewriting under them breaks the ones with closed vocabularies
    // (python's unemittable-cond fallback is a silent `False`; the
    // flash-notice smoke caught it).
    super::for_each_sided_hook_body(app, &mut |owner, side, body| {
        let instance_owner = if side == Some(crate::dialect::MethodReceiver::Class) {
            None
        } else {
            owner
        };
        walk(body, instance_owner, &received_vars(body), &defs, &mut diags);
    });

    super::for_each_test_body(app, &mut |body| {
        walk(body, None, &received_vars(body), &defs, &mut diags);
    });

    diags
}

fn definitions_for(app: &App, target: BuildTarget) -> AppDefinitions {
    let mut defs = AppDefinitions::collect(app, matches!(target, BuildTarget::Ruby | BuildTarget::Jruby | BuildTarget::Spinel));
    // Not on CRuby, whose Array, Hash and Relation answer it, nor for an app whose own class may be the receiver.
    defs.asks_compact_blank_at_runtime = target == BuildTarget::Spinel
        && !app.library_classes.iter().flat_map(|c| c.methods()).any(|m| m.name.as_str() == "compact_blank")
        && !app.models.iter().flat_map(|m| m.methods()).any(|m| m.name.as_str() == "compact_blank");
    defs
}

/// `compact_blank` in the templates, which [`apply_blank_lowering`] does not walk. Spinel cannot dispatch it on an
/// Array or a Hash.
pub(crate) fn apply_compact_blank_in_views(app: &mut App) -> Vec<Diagnostic> {
    let defs = definitions_for(app, BuildTarget::Spinel);
    let mut diags = Vec::new();
    for view in &mut app.views {
        walk_compact_blank(&mut view.body, &defs, &mut diags);
    }
    diags
}

fn walk_compact_blank(expr: &mut Expr, defs: &AppDefinitions, diags: &mut Vec<Diagnostic>) {
    expr.node.for_each_child_mut(&mut |child| walk_compact_blank(child, defs, diags));
    try_rewrite_compact_blank(expr, defs, diags);
}

/// Ground the blank predicates in ONE already-typed body.
///
/// The app-wide pass above cannot serve test bodies: a test body is
/// typed by `lower::test_module_to_library`, which runs at EMIT time
/// against a registry it builds itself (fixture helpers, route
/// helpers, the Minitest surface), so when `apply_blank_lowering` runs
/// every receiver in a test body is still `Untyped` and every site can
/// only be declined. Walking them there produced 34 honest declines
/// and not one grounding. This entry point is how the test lowering
/// asks the same question at the point where the answer exists.
///
/// Diagnostics go to the emit-time sink, the way every other lowering
/// that runs this late reports (`lower::time_current`,
/// `view_to_library`).
pub(crate) fn ground_body(body: &mut Expr, defs: &AppDefinitions) -> bool {
    let mut diags = Vec::new();
    let changed = walk(body, None, &received_vars(body), defs, &mut diags);
    for d in diags {
        crate::emit::diagnostics::push(d);
    }
    changed
}

/// Ground the predicates in the VALUE positions of one lowered,
/// already-typed jbuilder body (`json.note(widget.note.presence ||
/// "none")`).
///
/// [`apply_blank_lowering`] walks no view body, so a predicate in a
/// jbuilder value stayed a dynamic call: on CRuby the overlay serves
/// it, on Spinel it raised `undefined method 'presence' for nil`. The
/// grounding is the one every app body gets, `Runtime` arm included,
/// so an untyped receiver becomes `ActiveSupport.presence(x)`.
///
/// Everything inside a value counts, the condition of a ternary or an
/// `if` there included (`json.flag(note.present? ? "y" : "n")`): the
/// grounded predicate answers a Boolean, which any condition takes.
/// Template-level `if` / `unless` conditions are grounded the same way:
/// jbuilder never runs the ERB view-condition rewrite
/// (`view_to_library::predicates`), and Spinel has no `String#present?`
/// / `NilClass#present?`, so leaving the call dynamic is a NameError.
pub(crate) fn ground_jbuilder_values(body: &mut Expr, defs: &AppDefinitions) -> bool {
    fn walk(
        expr: &mut Expr,
        in_value: bool,
        received: &HashSet<VarId>,
        defs: &AppDefinitions,
        diags: &mut Vec<Diagnostic>,
    ) -> bool {
        if !in_value {
            match &mut *expr.node {
                ExprNode::If { cond, then_branch, else_branch } => {
                    // Condition is a value for blank predicates; branches
                    // stay template-shaped (pairs / nested ifs).
                    let cond_changed = walk(cond, true, received, defs, diags);
                    let then_changed = walk(then_branch, false, received, defs, diags);
                    let else_changed = walk(else_branch, false, received, defs, diags);
                    return cond_changed || then_changed || else_changed;
                }
                ExprNode::Seq { exprs } => {
                    let mut changed = false;
                    for e in exprs {
                        changed |= walk(e, false, received, defs, diags);
                    }
                    return changed;
                }
                _ => {}
            }
        }
        let mut changed = false;
        expr.node.for_each_child_mut(&mut |c| {
            if walk(c, true, received, defs, diags) {
                changed = true;
            }
        });
        if try_rewrite(expr, None, received, defs, diags) {
            changed = true;
        }
        changed
    }
    let mut diags = Vec::new();
    let received = received_vars(body);
    let changed = walk(body, false, &received, defs, &mut diags);
    for d in diags {
        crate::emit::diagnostics::push(d);
    }
    changed
}

/// Which classes define their own `blank?`/`present?`/`presence`
/// (leave the dispatch alone) or an `empty?` (ground through it).
/// Keyed by the class name's last segment — the same resolution
/// `Ty::Class` receivers get elsewhere.
pub(crate) struct AppDefinitions {
    own_predicate: HashSet<String>,
    own_empty: HashSet<String>,
    /// The models, on the Ruby family: there a value typed as a record is
    /// asked whether it is nil, where the others declare it as one.
    records: HashSet<ClassId>,
    /// The models whose `nil?` the app answers itself: a `nil?` of their
    /// own body, one they inherit from a class of the app, or one a module
    /// of the app declares. A `blank?` or `present?` on a record of such a
    /// model is grounded through the shared runtime predicate — where the
    /// app answers nothing else for it, which is what the two sets below
    /// are for — and that is Rails' own answer.
    /// Not a subset of `records`: the two are read for different questions,
    /// and a model with its own `nil?` is only in this one.
    nil_overridden: HashSet<ClassId>,
    /// The models a class of the app declares `blank?` for above the model
    /// itself, and those it declares `present?` for. An INHERITED method is
    /// invisible to `own_predicate`, which holds the class that declares one
    /// under its own name, so this is what the grounding arm asks before it
    /// answers over a record: where the app declares the predicate, Ruby
    /// dispatches to it and the call is left standing. One predicate says
    /// nothing about the other — `ActiveRecord::Core` declares both, and an
    /// app that overrides `blank?` leaves `present?` as Rails has it — so
    /// they are two sets. `presence` needs neither: the arm does not take
    /// it. Both are empty where `nil_overridden` is, which is the only thing
    /// read beside them.
    blank_dispatch: HashSet<ClassId>,
    present_dispatch: HashSet<ClassId>,
    /// `(Model, column)` pairs held nilable at `@<col>_raw` for a presence
    /// check (`validations::hold_unset_presence_columns`), whose public getter
    /// returns a non-nil fallback (`0`). `blank?` / `present?` / `presence`
    /// on such a column must inspect `<col>_raw` instead of constant-folding
    /// against the non-nil `Int`/`Float` getter type.
    held_unset: HashSet<(ClassId, Symbol)>,
    /// `ActiveSupport::CurrentAttributes` subclasses (flattened by
    /// `ingest::current_attributes`). Attributes whose writes happen dynamically
    /// or via `Current.set(...)` can type as `Ty::Nil` statically; reading a
    /// blank predicate on them must dispatch at runtime rather than fold to
    /// `AlwaysNil`.
    current_attributes: HashSet<String>,
    runtime_strings: bool,
    asks_compact_blank_at_runtime: bool,
}

/// The names an ancestry is asked for: `nil?` for the null-object
/// question, and below it, for each predicate, the methods whose
/// declaration above a model means the app answers that predicate there.
const NIL_Q: &[&str] = &["nil?"];
/// The predicate alone, which is the only name whose answer Ruby takes
/// from the app for this call. A class that declares it up the chain
/// answers it, so the call is left where it is. An `empty?` up there is
/// NOT that answer: `ActiveRecord::Core` declares `blank?` and `present?`,
/// so a record never reaches `Object#blank?` and its `empty?` is never
/// asked — which is what the shared predicate's record arm now says too.
const BLANK_OWN: &[&str] = &["blank?"];
const PRESENT_OWN: &[&str] = &["present?"];

/// The same walk over the analyzer's class registry, whose `ClassInfo`
/// carries the parent it resolves inherited calls through. A class the
/// registry does not hold ends the walk, so the framework's own classes
/// above the app's abstract parent are not asked.
fn registry_chain_declares(
    classes: &crate::det::HashMap<ClassId, crate::analyze::ClassInfo>,
    model: &ClassId,
    names: &[&str],
) -> bool {
    let wanted: Vec<Symbol> = names.iter().map(|n| Symbol::from(*n)).collect();
    let mut at = Some(model.clone());
    let mut seen: HashSet<ClassId> = HashSet::default();
    while let Some(name) = at {
        if !seen.insert(name.clone()) {
            return false;
        }
        let bare = name.0.as_str().trim_start_matches("::");
        let Some(info) = classes
            .get(&name)
            .or_else(|| classes.iter().find(|(id, _)| id.0.as_str().trim_start_matches("::") == bare).map(|(_, i)| i))
        else {
            return false;
        };
        if wanted.iter().any(|n| info.instance_methods.contains_key(n)) {
            return true;
        }
        at = info.parent.clone();
    }
    false
}

/// Whether a model or a class of the app above it declares one of `names`:
/// its own body's, or one it inherits from a class of the app, an abstract
/// parent's (`ApplicationRecord`'s) above all. Ruby resolves the call
/// through the ancestors, so a method declared up there answers for every
/// model under it, and a record of a model whose parent declares `nil?` is
/// a null object as much as one whose own body declares it. The walk stops
/// at a class the app does not declare, and at a parent it has already
/// seen, so however deep the chain is it is read to the end and a cycle in
/// the ingested data cannot spin. A parent is matched with its root off,
/// since the ingest records one either way: both as `lower::rooted_constants`
/// does it, whose parent walk this follows.
fn chain_declares(app: &App, model: &ClassId, names: &[&str]) -> bool {
    let mut at = Some(model.clone());
    let mut seen: HashSet<ClassId> = HashSet::default();
    while let Some(name) = at {
        if !seen.insert(name.clone()) {
            return false;
        }
        let bare = name.0.as_str().trim_start_matches("::");
        let same = |id: &ClassId| id.0.as_str().trim_start_matches("::") == bare;
        let as_model = app.models.iter().find(|m| same(&m.name));
        if as_model.is_some_and(|m| m.methods().any(|method| names.contains(&method.name.as_str()))) {
            return true;
        }
        let as_class = app.library_classes.iter().find(|lc| same(&lc.name));
        if as_class.is_some_and(|lc| lc.methods().any(|method| names.contains(&method.name.as_str()))) {
            return true;
        }
        at = as_model.and_then(|m| m.parent.clone()).or_else(|| as_class.and_then(|lc| lc.parent.clone()));
    }
    false
}

impl AppDefinitions {
    /// Same question asked of a class REGISTRY rather than an `App` —
    /// which class defines its own blank-predicate (leave the dispatch
    /// alone) or its own `empty?` (ground through it).
    ///
    /// The test lowering needs this because it has no `App`: it builds
    /// its registry itself, at emit time, and that is also the first
    /// moment a test body HAS types (see `ground_body`).
    pub(crate) fn from_class_registry(
        classes: &crate::det::HashMap<crate::ident::ClassId, crate::analyze::ClassInfo>,
        ruby_family: bool,
    ) -> Self {
        let mut own_predicate = HashSet::default();
        let mut own_empty = HashSet::default();
        for (id, info) in classes {
            let last = id.0.as_str().rsplit("::").next().unwrap_or(id.0.as_str()).to_string();
            for name in info.instance_methods.keys() {
                match name.as_str() {
                    "blank?" | "present?" | "presence" => {
                        own_predicate.insert(last.clone());
                    }
                    "empty?" => {
                        own_empty.insert(last.clone());
                    }
                    _ => {}
                }
            }
        }
        let nil_q = crate::ident::Symbol::from("nil?");
        let a_module_answers_nil =
            classes.values().any(|info| info.is_module && info.instance_methods.contains_key(&nil_q));
        let records = if ruby_family && !a_module_answers_nil {
            classes
                .iter()
                .filter(|(_, info)| info.active_record_model && !info.instance_methods.contains_key(&nil_q))
                .map(|(id, _)| id.clone())
                .collect()
        } else {
            HashSet::default()
        };
        let nil_overridden = if ruby_family {
            classes
                .iter()
                .filter(|(id, info)| {
                    info.active_record_model
                        && (a_module_answers_nil || registry_chain_declares(classes, id, NIL_Q))
                })
                .map(|(id, _)| id.clone())
                .collect()
        } else {
            HashSet::default()
        };
        // Only over `nil_overridden`: nothing else is ever looked up here,
        // and an app with no null object walks no chain at all.
        let declared_above = |own: &[&str]| -> HashSet<ClassId> {
            nil_overridden
                .iter()
                .filter(|id| registry_chain_declares(classes, id, own))
                .cloned()
                .collect()
        };
        let blank_dispatch = declared_above(BLANK_OWN);
        let present_dispatch = declared_above(PRESENT_OWN);
        let current_attributes: HashSet<String> = classes
            .iter()
            .filter(|(_, info)| info.is_current_attributes)
            .map(|(id, _)| id.0.as_str().trim_start_matches("::").to_string())
            .collect();
        Self {
            own_predicate,
            own_empty,
            records,
            nil_overridden,
            blank_dispatch,
            present_dispatch,
            held_unset: HashSet::default(),
            current_attributes,
            runtime_strings: true,
            asks_compact_blank_at_runtime: false,
        }
    }

    pub(crate) fn collect(app: &App, runtime_strings: bool) -> Self {
        let mut own_predicate = HashSet::default();
        let mut own_empty = HashSet::default();
        let mut note = |class: &str, method: &str| {
            let last = class.rsplit("::").next().unwrap_or(class).to_string();
            match method {
                "blank?" | "present?" | "presence" => {
                    own_predicate.insert(last);
                }
                "empty?" => {
                    own_empty.insert(last);
                }
                _ => {}
            }
        };
        for model in &app.models {
            for method in model.methods() {
                note(model.name.0.as_str(), method.name.as_str());
            }
        }
        for lc in &app.library_classes {
            for method in lc.methods() {
                note(lc.name.0.as_str(), method.name.as_str());
            }
        }
        let held_unset: HashSet<(ClassId, Symbol)> =
            super::validations::held_unset_columns(&app.models, &app.schema)
                .into_iter()
                .collect();
        // A model that answers `nil?` itself is a null object, and so is one
        // whose ancestor or whose module answers it: `nil_overridden` holds
        // them, and the predicate on such a record goes to the shared runtime
        // one rather than to a nil test of the app's own. A module's `nil?`
        // is the including model's too and sits in a library class of its
        // own, which neither the model's methods nor its ancestors name, so
        // one anywhere in the app covers every record.
        let a_module_answers_nil = app
            .library_classes
            .iter()
            .any(|lc| lc.is_module && lc.methods().any(|method| method.name.as_str() == "nil?"));
        let records = if runtime_strings && !a_module_answers_nil {
            app.models
                .iter()
                .filter(|m| !m.methods().any(|method| method.name.as_str() == "nil?"))
                .map(|m| m.name.clone())
                .collect()
        } else {
            HashSet::default()
        };
        let nil_overridden = if runtime_strings {
            app.models
                .iter()
                .filter(|m| a_module_answers_nil || chain_declares(app, &m.name, NIL_Q))
                .map(|m| m.name.clone())
                .collect()
        } else {
            HashSet::default()
        };
        // Which models a class of the app declares the PREDICATE for above
        // them. An inherited one is invisible to `own_predicate`, which holds
        // the class that declares it under its own name, and the null-object
        // idiom is to declare it beside the `nil?` (`def blank? = nil?`):
        // there Rails answers through that `blank?`, so the call has to
        // reach it. Only over `nil_overridden`: nothing else is looked up
        // here, and an app with no null object walks no chain at all.
        let declared_above = |own: &[&str]| -> HashSet<ClassId> {
            nil_overridden.iter().filter(|id| chain_declares(app, id, own)).cloned().collect()
        };
        let blank_dispatch = declared_above(BLANK_OWN);
        let present_dispatch = declared_above(PRESENT_OWN);
        let current_attributes: HashSet<String> = app
            .current_attribute_classes
            .iter()
            .map(|id| id.0.as_str().trim_start_matches("::").to_string())
            .collect();
        Self {
            own_predicate,
            own_empty,
            records,
            nil_overridden,
            blank_dispatch,
            present_dispatch,
            held_unset,
            current_attributes,
            runtime_strings,
            asks_compact_blank_at_runtime: false,
        }
    }
}

/// How a receiver type grounds the predicate.
enum Grounding {
    /// `empty?` applies (strings and collections). `whitespace` marks
    /// the non-Ruby STRING case, whose test is `strip.empty?` — see
    /// the module header. A collection's is not: `[nil].blank?` is
    /// false in Rails and `" ".blank?` is true, and one `empty_form`
    /// for both would have to be wrong about one of them.
    Container { nilable: bool, whitespace: bool },
    /// Never blank when non-nil (numbers, symbols, times, plain
    /// objects without `empty?`).
    NeverBlank { nilable: bool },
    /// Truthiness is the answer (`false` is blank).
    BoolLike,
    /// The receiver is statically nil.
    AlwaysNil,
    /// The class defines the predicate itself — normal dispatch.
    OwnDispatch,
    /// No static type, or a Ruby-family String: use the ruby-family
    /// runtime predicate, which branches on the value instead. The
    /// receiver becomes an argument, so it is evaluated exactly once —
    /// that is why this arm needs no effect-free gate.
    Runtime,
    /// Can't ground; leave the call and report.
    Skip(&'static str),
}

fn reads_id(r: &Expr) -> bool {
    matches!(&*r.node, ExprNode::Send { method, args, block: None, .. } if method.as_str() == "id" && args.is_empty())
        && matches!(r.ty, Some(Ty::Int))
}

/// `params[:x]` / `@params["x"]` — one index read off the request
/// parameters, whatever spelling the lowering has left it in.
fn is_params_read(r: &Expr) -> bool {
    let ExprNode::Send { recv: Some(inner), method, args, block: None, .. } = &*r.node else {
        return false;
    };
    if method.as_str() != "[]" || args.len() != 1 {
        return false;
    }
    match &*inner.node {
        ExprNode::Ivar { name } => name.as_str() == "params",
        ExprNode::Send { recv: None, method, args, block: None, .. } => {
            method.as_str() == "params" && args.is_empty()
        }
        _ => false,
    }
}

/// True when `r` is a zero-arg attribute read on a `CurrentAttributes` class
/// (e.g. `Current.config_operation_id` or an implicit-self read inside `Current`).
fn is_current_attributes_read(r: &Expr, owner: Option<&ClassId>, defs: &AppDefinitions) -> bool {
    if defs.current_attributes.is_empty() {
        return false;
    }
    let ExprNode::Send { recv, args, block: None, .. } = &*r.node else {
        return false;
    };
    if !args.is_empty() {
        return false;
    }
    match recv.as_ref() {
        Some(inner) => match &*inner.node {
            ExprNode::Const { path } => {
                let joined = path
                    .iter()
                    .map(|s| s.as_str())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("::");
                if defs.current_attributes.contains(&joined) {
                    return true;
                }
                if !path.first().is_some_and(|s| s.as_str().is_empty())
                    && let Some(owner_id) = owner
                {
                    let mut prefix = owner_id.0.as_str().trim_start_matches("::");
                    loop {
                        let candidate = format!("{prefix}::{joined}");
                        if defs.current_attributes.contains(&candidate) {
                            return true;
                        }
                        match prefix.rsplit_once("::") {
                            Some((parent, _)) => prefix = parent,
                            None => break,
                        }
                    }
                }
                false
            }
            ExprNode::SelfRef => owner.is_some_and(|o| {
                defs.current_attributes.contains(o.0.as_str().trim_start_matches("::"))
            }),
            _ => false,
        },
        None => owner.is_some_and(|o| {
            defs.current_attributes.contains(o.0.as_str().trim_start_matches("::"))
        }),
    }
}

fn classify(ty: Option<&Ty>, defs: &AppDefinitions) -> Grounding {
    use Grounding::*;
    // An UNSTAMPED receiver is the same ignorance as an `untyped` one,
    // and takes the same answer: the runtime predicate branches on the
    // value. A has_many extension method's parameter is the case —
    // campfire's `revise(granted: [], revoked: [])` reads
    // `granted.present?`, its typer never runs over the extension's
    // body, and a bare User handed in by the test had no `present?`
    // arm on spinel ("undefined method 'present?' for an instance of
    // User") where `ActiveSupport.present?` answers true, as Rails'
    // `Object#present?` does for any record.
    let Some(t) = ty else { return Runtime };
    match t {
        Ty::Str if defs.runtime_strings => Runtime,
        Ty::Str => Container { nilable: false, whitespace: true },
        Ty::Array { .. } | Ty::Hash { .. } | Ty::Tuple { .. } => {
            Container { nilable: false, whitespace: false }
        }
        Ty::Int | Ty::Float | Ty::Sym | Ty::Time | Ty::Record { .. } => {
            NeverBlank { nilable: false }
        }
        Ty::Bool => BoolLike,
        Ty::Nil => AlwaysNil,
        Ty::Class { id, .. } => {
            let raw = id.0.as_str();
            let last = raw.rsplit("::").next().unwrap_or(raw);
            let trimmed = raw.trim_start_matches("::");
            if trimmed == "UserAgent::Version" {
                // `UserAgent::Version#nil?` returns true for blank strings
                // while `UserAgent::Version#blank?` is Rails' `Object#blank?`
                // (`false`). Checked BEFORE `own_predicate` / `own_empty`
                // (keyed by last segment) so an app class like
                // `Catalog::Version` defining `empty?` or `blank?` cannot
                // hijack `UserAgent::Version`.
                Runtime
            } else if defs.own_predicate.contains(last)
                || matches!(trimmed, "ActionText::Content" | "ActionText::RichText" | "ActionText::EncryptedRichText" | "Paperclip::Attachment")
            {
                // `ActionText::Content#blank?` and `ActionText::RichText#blank?`
                // are RUNTIME methods that track plain text / attachments, not
                // object non-nilness. The app's class registry often misses
                // them when a single runtime file is the fixture under test
                // (framework_tests_ruby), and folding to NeverBlank made
                // `rich_text.blank?` / `content.blank?` emit as `false` — wrong
                // for an empty body.
                OwnDispatch
            } else if last == "Relation"
                || last == "Errors"
                || (defs.own_empty.contains(last) && !defs.records.contains(id))
            {
                // Registry classes the analyzer types but the app
                // doesn't define: ActiveRecord::Relation and
                // ActiveModel::Errors both answer `empty?` (the
                // transpiled runtime's `errors` reader is an Array).
                // Folding either to never-blank would render
                // errors_for-style guards unconditionally.
                //
                // A RECORD that declares `empty?` is not one of them,
                // however it would answer: `ActiveRecord::Core` declares
                // the predicates, so Rails answers them from there and
                // never asks a record's `empty?`. Reading its answer here
                // made `article.blank?` true for a record that is there.
                Container { nilable: false, whitespace: false }
            } else if last == "ParamValue" || matches!(trimmed, "Object" | "BasicObject") {
                // Not a fold nor the method: a request value is a string, a hash or an array,
                // and `Object` / `BasicObject` is Ruby's top type (e.g. a sentinel default
                // `UNCHANGED = Object.new.freeze` on a parameter callers also pass `nil` or `""`
                // to). Only the runtime predicate answers safely for every value.
                Runtime
            } else {
                NeverBlank { nilable: false }
            }
        }
        Ty::Union { variants } => {
            // `String | Content` used to fall through to Runtime, and
            // `compact_blank` then rejected through `ActiveSupport.blank?`,
            // which does not call `Content#blank?`. Any arm that owns the
            // predicate keeps the dynamic path, including a nilable
            // `Content | Nil`.
            if variants.iter().any(|v| {
                !matches!(v, Ty::Nil)
                    && matches!(classify(Some(v), defs), OwnDispatch | Skip(_))
            }) {
                return Skip("union includes a class with its own predicate");
            }
            let has_nil = variants.iter().any(|v| matches!(v, Ty::Nil));
            let non_nil: Vec<&Ty> = variants.iter().filter(|v| !matches!(v, Ty::Nil)).collect();
            if !has_nil || non_nil.len() != 1 {
                return Runtime;
            }
            match classify(Some(non_nil[0]), defs) {
                Container { whitespace, .. } => Container { nilable: true, whitespace },
                NeverBlank { .. } => NeverBlank { nilable: true },
                // `Bool | Nil`: `!r` and `r ? true : nil` already
                // treat nil and false alike, so plain BoolLike forms
                // stay correct.
                BoolLike => BoolLike,
                AlwaysNil => AlwaysNil,
                Runtime => Runtime,
                OwnDispatch | Skip(_) => unreachable!("own-predicate unions returned above"),
            }
        }
        Ty::Untyped | Ty::Var { .. } => Runtime,
        _ => Runtime,
    }
}

/// A receiver that is safe to re-evaluate or drop: an effect-free
/// chain of reads. Zero-arg sends ride the analyzer's effect
/// annotations — an AR write (`save`, `destroy`) carries effects and
/// fails this test, a memoized column reader doesn't. Shared purity
/// gate for the hook passes (blank grounding, update-kwargs inlining).
pub(crate) fn is_effect_free_reader(e: &Expr) -> bool {
    if !e.effects.is_pure() {
        return false;
    }
    match &*e.node {
        ExprNode::Lit { .. }
        | ExprNode::Var { .. }
        | ExprNode::Ivar { .. }
        | ExprNode::SelfRef
        | ExprNode::Const { .. } => true,
        // `reload` hits the database and mutates the receiver's attributes in
        // place, so re-evaluating `record.reload` would discard writes or run
        // extra queries (e.g. `record.reload.update!(a: 1, b: 2)`).
        ExprNode::Send { recv, args, block: None, method, .. } if args.is_empty() => {
            method.as_str() != "reload" && recv.as_ref().map_or(true, is_effect_free_reader)
        }
        // Indexed reads (`params[:preview]`, `cookies[COOKIE]`) are
        // reads all the same — pure receiver + pure index re-evaluate
        // safely. Other with-args sends stay conservative.
        ExprNode::Send { recv, args, block: None, method, .. }
            if method.as_str() == "[]" =>
        {
            recv.as_ref().map_or(true, is_effect_free_reader)
                && args.iter().all(is_effect_free_reader)
        }
        _ => false,
    }
}

/// The locals of one body whose first occurrence in source order is a read,
/// not an assignment: a parameter (method or block), even one the body later
/// reassigns (`raw = [raw] if raw.is_a?(String)`). An assignment binds its
/// name after its value ran; a multiple assignment and an `||=` bind it too.
fn received_vars(body: &Expr) -> HashSet<VarId> {
    fn visit(e: &Expr, seen: &mut HashSet<VarId>, out: &mut HashSet<VarId>) {
        match &*e.node {
            ExprNode::Var { id, .. } => {
                if seen.insert(*id) {
                    out.insert(*id);
                }
            }
            ExprNode::Assign { target, value } | ExprNode::OpAssign { target, value, .. } => {
                visit(value, seen, out);
                if let LValue::Var { id, .. } = target {
                    seen.insert(*id);
                }
            }
            ExprNode::MultiAssign { targets, value } => {
                visit(value, seen, out);
                for t in targets {
                    if let LValue::Var { id, .. } = t {
                        seen.insert(*id);
                    }
                }
            }
            _ => e.node.for_each_child(&mut |c| visit(c, seen, out)),
        }
    }
    let mut out = HashSet::default();
    visit(body, &mut HashSet::default(), &mut out);
    out
}

fn walk(
    expr: &mut Expr,
    owner: Option<&ClassId>,
    received: &HashSet<VarId>,
    defs: &AppDefinitions,
    diags: &mut Vec<Diagnostic>,
) -> bool {
    let mut changed = false;
    expr.node.for_each_child_mut(&mut |c| {
        if walk(c, owner, received, defs, diags) {
            changed = true;
        }
    });
    if try_rewrite(expr, owner, received, defs, diags) {
        changed = true;
    }
    if try_rewrite_compact_blank(expr, defs, diags) {
        changed = true;
    }
    changed
}

/// The three predicates, owned so no borrow of the Send node outlives
/// the decision phase.
#[derive(Clone, Copy, PartialEq)]
enum Pred {
    Blank,
    Present,
    Presence,
}

fn try_rewrite(
    expr: &mut Expr,
    owner: Option<&ClassId>,
    received: &HashSet<VarId>,
    defs: &AppDefinitions,
    diags: &mut Vec<Diagnostic>,
) -> bool {
    use Grounding::*;

    // If the receiver reads a column held nilable in `@<col>_raw` for a
    // presence validation (`unset_until_assigned`), redirect the read to
    // `<col>_raw` (typed `T | Nil`) before classifying so `position.blank?`
    // grounds to `position_raw.nil?` instead of folding to `false`.
    if !defs.held_unset.is_empty()
        && let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &mut *expr.node
        && matches!(method.as_str(), "blank?" | "present?" | "presence")
        && args.is_empty()
        && let ExprNode::Send { recv: inner_recv, method: col, args: inner_args, block: None, .. } = &mut *r.node
        && inner_args.is_empty()
    {
        let recv_owner: Option<&ClassId> = match inner_recv.as_ref() {
            None => owner,
            Some(ir) if matches!(&*ir.node, ExprNode::SelfRef) => owner,
            Some(ir) => match ir.ty.as_ref() {
                Some(Ty::Class { id, .. }) => Some(id),
                _ => None,
            },
        };
        if recv_owner.is_some_and(|o| defs.held_unset.contains(&(o.clone(), col.clone()))) {
            *col = Symbol::from(format!("{}_raw", col.as_str()));
            if let Some(ty) = r.ty.take() {
                r.ty = Some(match ty {
                    Ty::Union { mut variants } => {
                        if !variants.iter().any(|v| matches!(v, Ty::Nil)) {
                            variants.push(Ty::Nil);
                        }
                        Ty::Union { variants }
                    }
                    Ty::Nil => Ty::Nil,
                    other => Ty::Union { variants: vec![other, Ty::Nil].into() },
                });
            }
        }
    }

    // Decision phase: everything read out of the node is owned before
    // any mutation.
    let (pred, grounding, recv_ty, pure_recv) = {
        let ExprNode::Send { recv: Some(r), method, args, block, .. } = &*expr.node else {
            return false;
        };
        let pred = match method.as_str() {
            "blank?" => Pred::Blank,
            "present?" => Pred::Present,
            "presence" => Pred::Presence,
            _ => return false,
        };
        if !args.is_empty() || block.is_some() {
            return false;
        }
        // A `params[:x]` read is typed `String?`, and for a form field
        // that is what it is — but campfire's `params[:attachment]` is
        // an UploadedFile when a file was posted, and the String
        // grounding's `strip` on one is a NoMethodError. Rails'
        // `Object#blank?` branches on the VALUE, and so does the
        // runtime predicate: hand it the read.
        let grounding = if is_params_read(r) { Grounding::Runtime } else { classify(r.ty.as_ref(), defs) };
        let grounding = if matches!(grounding, Grounding::AlwaysNil)
            && is_current_attributes_read(r, owner, defs)
        {
            Grounding::Runtime
        } else {
            grounding
        };
        // Not the column's Integer: an unsaved record's `id` is nil in the Ruby family.
        let grounding = match grounding {
            Grounding::NeverBlank { nilable: false } if defs.runtime_strings && reads_id(r) => Grounding::NeverBlank { nilable: true },
            other => other,
        };
        // An IVAR read keeps its nil arm whatever its stamp says. An
        // unassigned ivar reads nil, and the controller-wide ivar
        // environment strips Nil on purpose (the find-then-guard idiom,
        // `analyze/mod.rs`), so a non-nil stamp there is not a proof.
        // A blank predicate is how the app spells that nil guard:
        // campfire's `CachedResponses#perform_caching` reads
        // `@response_cache_version.present?`, which a detached
        // `ApplicationController.new` never assigned, and grounding it
        // as `!@response_cache_version.empty?` raised on nil.
        let grounding = match (grounding, &*r.node) {
            (Grounding::Container { nilable: false, whitespace }, ExprNode::Ivar { .. }) => {
                Grounding::Container { nilable: true, whitespace }
            }
            (Grounding::NeverBlank { nilable: false }, ExprNode::Ivar { .. }) => {
                Grounding::NeverBlank { nilable: true }
            }
            (g, _) => g,
        };
        // A RECEIVED variable keeps its nil arm too. A parameter's type is
        // the join of the argument types the analyzer typed at its call
        // sites, and an argument it could not type adds nothing to it: when
        // one caller passes `Array(x)` and another passes `body["errors"]`,
        // the parameter is `Array`, and `raw.present?` folded to
        // `!raw.empty?` raises on the nil the second hands in. Likewise,
        // narrowing a call-site-inferred `User | Nil` in the `else` of
        // `person.is_a?(User)` yields `AlwaysNil` even when a dynamic/test
        // caller passes a `String`; keep runtime dispatch rather than
        // folding `person.present?` to constant `false`.
        let received_var = matches!(&*r.node, ExprNode::Var { id, .. } if received.contains(id));
        let grounding = match (grounding, received_var) {
            (Grounding::Container { nilable: false, whitespace }, true) => {
                Grounding::Container { nilable: true, whitespace }
            }
            (Grounding::AlwaysNil, true) => Grounding::Runtime,
            (g, _) => g,
        };
        // A record is asked, where the answer was folded to a constant. Its
        // type is no proof: `relation.find { … }` is typed as `find(id)`,
        // which raises where the block's answers nil, and of a parameter's
        // callers one hands in a record and another what has no type. How
        // that nil is asked is the next question, see `nil_overridden`.
        let read = is_effect_free_reader(r);
        let grounding = match (grounding, r.ty.as_ref()) {
            (Grounding::NeverBlank { nilable: false }, Some(Ty::Class { id, .. })) if read && defs.records.contains(id) => {
                Grounding::NeverBlank { nilable: true }
            }
            (g, _) => g,
        };
        // A model whose `nil?` the app answers cannot be asked it: a record
        // answers `present?` with `true` and `blank?` with `false` by
        // ActiveRecord's own definition (`active_record/core.rb`), whatever
        // it says about `nil?`, so a nil test answers for the null object
        // rather than for whether the record is there. The shared runtime
        // predicate is what the untyped receivers already use, it asks
        // neither `nil?` nor an `equal?` the app could reopen as readily,
        // and it answers for the nil a record's type does not rule out as
        // well as for the record. A nilable receiver is `Article | Nil`, so
        // the type is read with `Nil` out. `presence` is left alone: it is
        // the value itself either way.
        //
        // Twice narrowed, because twice the app may answer for itself.
        // Only where this file would otherwise answer: a NILABLE receiver,
        // whose nil arm is written whatever its effects, or an effect-free
        // one, which folds. An EFFECTFUL non-nilable receiver —
        // `Article.create!(attrs).blank?` — falls through the purity gate
        // below and keeps the call it came with, and on this family that
        // call reaches the real method.
        // And where the app DECLARES this predicate above the model, the
        // call is left for Ruby to dispatch: one declared there overrides
        // ActiveRecord's, and that is the answer Rails gives
        // (`blank_dispatch`, `present_dispatch`).
        let declared_above =
            if matches!(pred, Pred::Blank) { &defs.blank_dispatch } else { &defs.present_dispatch };
        let null_object = match non_nil_ty(r) {
            Ty::Class { ref id, .. } if defs.nil_overridden.contains(id) => {
                Some(declared_above.contains(id))
            }
            _ => None,
        };
        let grounding = match (grounding, pred, null_object) {
            // A class of the app declares the predicate above the model, so
            // Ruby takes the answer from there and the call has to reach it.
            // That is what `OwnDispatch` is, and what this pass already
            // answers for a model that declares one in its own body: an
            // inherited one is the same answer, one class further up.
            (_, Pred::Blank | Pred::Present, Some(true)) => Grounding::OwnDispatch,
            // A null object's record otherwise: the app answers `nil?` for
            // it, so the nil test this pass would write reads THAT answer,
            // which Rails never consults for these two. The shared predicate
            // answers ActiveRecord's own — `false` for a record, by the arm
            // that asks whether the value is one — and asks the app nothing.
            (Grounding::NeverBlank { nilable }, Pred::Blank | Pred::Present, Some(false))
                if nilable || read =>
            {
                Grounding::Runtime
            }
            (g, _, _) => g,
        };
        (pred, grounding, r.ty.clone(), read)
    };
    // An ASSIGNMENT receiver — lobsters' login does
    // `if (rd = session[:redirect_to]).present?` — is not re-evaluable,
    // but it does not need to be. The multi-occurrence groundings all
    // short-circuit (`!x.nil? && !x.empty?`), so the assignment can run
    // once in the FIRST position and every later position can read the
    // name it just bound. Only when the assigned VALUE is itself an
    // effect-free reader: `(x = save!).present?` must still refuse.
    let assign_handle: Option<Expr> = {
        let ExprNode::Send { recv: Some(r), .. } = &*expr.node else { return false };
        match &*r.node {
            ExprNode::Assign { target, value } if is_effect_free_reader(value) => match target {
                LValue::Var { id, name } => Some(mk(
                    r.span,
                    ExprNode::Var { id: *id, name: name.clone() },
                    r.ty.clone().unwrap_or(Ty::Untyped),
                )),
                LValue::Ivar { name } => Some(mk(
                    r.span,
                    ExprNode::Ivar { name: name.clone() },
                    r.ty.clone().unwrap_or(Ty::Untyped),
                )),
                _ => None,
            },
            _ => None,
        }
    };
    // The handle stands in for a RE-READ, and only the forms that read the
    // receiver more than once need one. The folds do the opposite: they drop
    // the receiver, and an assignment cannot be dropped, because the write
    // goes with it — `(@selected = article).present?` became a bare `true`
    // and `@selected` kept its old value, with nothing reported. So the
    // handle does not make an assignment pure for those; the assignment
    // stays the receiver and the runtime predicate takes it as an argument,
    // which reads it exactly once and keeps the write.
    //
    // Only where an assignment is an EXPRESSION that carries the value it
    // writes, which is the Ruby family and the family the runtime predicate
    // is written for. Rust answers `()` for one and Swift answers nothing at
    // all, so `ActiveSupport.present?(self.selected = found)` does not
    // compile there, and Elixir's emitter renders an assignment in a value
    // position as its value alone and drops the write. There the fold
    // stands, as it did, and the dropped write is reported instead of
    // silently taken.
    let folds_recv = matches!(
        (&grounding, pred),
        (NeverBlank { nilable: false }, Pred::Blank | Pred::Present) | (AlwaysNil, _)
    );
    let carries_the_write = defs.runtime_strings;
    let assigned_recv = assign_handle.is_some() && folds_recv && carries_the_write;
    let pure_recv = pure_recv || (assign_handle.is_some() && !assigned_recv);
    let method_name = match pred {
        Pred::Blank => "blank?",
        Pred::Present => "present?",
        Pred::Presence => "presence",
    };
    if assign_handle.is_some() && folds_recv && !carries_the_write {
        diags.push(crate::lower::residue_diagnostic(
            "blank",
            "assignment-receiver",
            expr.span,
            "the fold drops the receiver",
            format!(
                "`{method_name}` is answered from the receiver's type, which drops the receiver — \
                 and the receiver is an assignment, so its write is not made. This target has no \
                 expression that both writes and carries the value written, so the write cannot be \
                 kept in the argument of the shared predicate as the Ruby family's is; assign on a \
                 line of its own and ask the predicate of the name."
            ),
        ));
    }

    match &grounding {
        OwnDispatch => return false,
        Skip(reason) => {
            diags.push(unlowered(expr, recv_ty.as_ref(), method_name, reason));
            return false;
        }
        // The receiver moves into argument position, so it is read once
        // however impure it is — the effect-free gate below does not
        // apply and neither does the assignment-receiver handle.
        Runtime => {
            let span = expr.span;
            let leading_blank_line = expr.leading_blank_line;
            let old = std::mem::replace(&mut *expr.node, ExprNode::SelfRef);
            let ExprNode::Send { recv: Some(r), .. } = old else { unreachable!() };
            let ret = match pred {
                Pred::Blank | Pred::Present => Ty::Bool,
                Pred::Presence => nullable(non_nil_ty(&r)),
            };
            *expr = runtime_predicate(span, r, pred, ret);
            expr.leading_blank_line = leading_blank_line;
            return true;
        }
        _ => {}
    }

    // Forms that evaluate the receiver more than once (or fold it
    // away) demand an effect-free reader; the single-eval forms
    // (`(r || "").strip.empty?`, `r.nil?`, `!r`, `r ? true : nil`, plain `r`)
    // don't.
    let needs_pure = match (&grounding, pred) {
        (Container { .. }, Pred::Presence) => true,
        (Container { nilable: true, .. }, _) => true,
        (NeverBlank { nilable: false }, Pred::Blank | Pred::Present) => true,
        (AlwaysNil, _) => true,
        _ => false,
    };
    // An effectful receiver of a BUILTIN grounding — campfire's
    // `room.users.without(u).pluck(:name).to_sentence.presence`, a DB
    // read typed Str — cannot be spelled twice, and used to be left as
    // the dynamic dispatch the strict targets have no answer for. It
    // takes the RUNTIME form instead: the receiver moves into argument
    // position, read once, and `ActiveSupport.presence` branches on the
    // value — the same answer the typed rewrite would give, one call
    // slower, never wrong for a String, Array, Hash, number or nil.
    //
    // NOT for a receiver typed as a CLASS. Its `NeverBlank` is the
    // guess that the class has no predicate of its own, made from the
    // app's definitions alone — and a RUNTIME class can have one:
    // `ActionText::Content#blank?` tracks the plain text, where the
    // runtime helper's `to_s.strip.empty?` would read the markup and
    // call `<div></div>` present. Such a receiver keeps the dispatch it
    // always had, which on the ruby family reaches the real method.
    let builtin_recv = !matches!(
        recv_ty.as_ref().map(non_nil_of),
        Some(Ty::Class { .. }) | None
    );
    // An assignment receiver of a fold takes it too, whatever the type: the
    // argument position is where a receiver that must not be dropped belongs,
    // and for a record the helper answers what ActiveRecord answers.
    if needs_pure && !pure_recv && (builtin_recv || assigned_recv) {
        let span = expr.span;
        let leading_blank_line = expr.leading_blank_line;
        let old = std::mem::replace(&mut *expr.node, ExprNode::SelfRef);
        let ExprNode::Send { recv: Some(r), .. } = old else { unreachable!() };
        let ret = match pred {
            Pred::Blank | Pred::Present => Ty::Bool,
            Pred::Presence => nullable(non_nil_ty(&r)),
        };
        *expr = runtime_predicate(span, r, pred, ret);
        expr.leading_blank_line = leading_blank_line;
        return true;
    }
    // A `.reload` call on an effect-free reader (`record.reload.present?`):
    // `is_effect_free_reader` excludes `reload` so multi-occurrence rewrites
    // never re-run it, but for a non-nil `NeverBlank` model predicate we can
    // still evaluate `reload` exactly once and lower via `nil?` (`!r.nil?` /
    // `r.nil?`) without dropping the reload or falling back to dynamic dispatch
    // that strict targets cannot compile.
    let is_reload_on_pure = {
        let ExprNode::Send { recv: Some(r), .. } = &*expr.node else { unreachable!() };
        matches!(
            &*r.node,
            ExprNode::Send { recv, method, args, block: None, .. }
                if method.as_str() == "reload"
                    && args.is_empty()
                    && recv.as_ref().map_or(true, is_effect_free_reader)
        )
    };
    if needs_pure
        && !pure_recv
        && is_reload_on_pure
        && matches!(grounding, NeverBlank { nilable: false })
        && matches!(pred, Pred::Blank | Pred::Present)
    {
        let span = expr.span;
        let leading_blank_line = expr.leading_blank_line;
        let old = std::mem::replace(&mut *expr.node, ExprNode::SelfRef);
        let ExprNode::Send { recv: Some(r), .. } = old else { unreachable!() };
        *expr = rewrite_never_blank(span, r, pred, true);
        expr.span = span;
        expr.leading_blank_line = leading_blank_line;
        return true;
    }
    if needs_pure && !pure_recv {
        diags.push(unlowered(
            expr,
            recv_ty.as_ref(),
            method_name,
            "receiver has effects; not safely re-evaluable",
        ));
        return false;
    }

    // Take ownership of the receiver; the placeholder node is
    // immediately overwritten below.
    let span = expr.span;
    let leading_blank_line = expr.leading_blank_line;
    let old = std::mem::replace(&mut *expr.node, ExprNode::SelfRef);
    let ExprNode::Send { recv: Some(r), .. } = old else { unreachable!() };

    // Occurrences after the first read `later` — the same expression for a
    // pure receiver, the assigned NAME for an assignment receiver.
    let later = assign_handle.unwrap_or_else(|| r.clone());
    let replacement = match grounding {
        Container { nilable, whitespace } => {
            rewrite_emptyable(span, r, later, pred, nilable, whitespace)
        }
        NeverBlank { nilable } => rewrite_never_blank(span, r, pred, nilable),
        BoolLike => rewrite_bool(span, r, pred),
        AlwaysNil => match pred {
            Pred::Blank => lit_bool(span, true),
            Pred::Present => lit_bool(span, false),
            Pred::Presence => lit_nil(span),
        },
        OwnDispatch | Runtime | Skip(_) => unreachable!(),
    };

    *expr = replacement;
    expr.span = span;
    expr.leading_blank_line = leading_blank_line;
    true
}

/// `Array#compact_blank` / `Hash#compact_blank` — ActiveSupport's
/// `reject(&:blank?)` (Array) and `reject { |_k, v| v.blank? }` (Hash).
/// Same problem the three predicates have: a core_ext reopen only the
/// CRuby overlay could host.
///
/// An Array grounds through the ELEMENT type, a Hash through the VALUE
/// type, using the answer `classify` gives so `[a, b].compact_blank`
/// and `a.blank?` cannot disagree. campfire's `User#title` is
/// `[ name, bio ].compact_blank.join(" – ")`; its
/// `SetCurrentRequest#default_url_options` is
/// `{ host:, protocol: }.compact_blank` — a Hash of nilable Strings,
/// which used to file residue ("receiver is not a typed Array") and
/// then fail AOT (`unsupported call: compact_blank`).
///
/// An element/value type with no `empty?` grounding (an open inference
/// var, untyped, a multi-variant union) still rewrites: the reject
/// body calls `ActiveSupport.blank?`, the same runtime predicate an
/// untyped `blank?` send already takes. A class with its own
/// predicate keeps residue — `ActiveSupport.blank?` would read
/// markup where `ActionText::Content#blank?` reads plain text.
fn try_rewrite_compact_blank(
    expr: &mut Expr,
    defs: &AppDefinitions,
    diags: &mut Vec<Diagnostic>,
) -> bool {
    // Which of an Array and a Hash a parameter holds is known when the request comes.
    if let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*expr.node
        && method.as_str() == "compact_blank"
        && args.is_empty()
        && (r.ty.as_ref().is_some_and(crate::analyze::is_param_value)
            || defs.asks_compact_blank_at_runtime && (matches!(r.ty, None | Some(Ty::Untyped | Ty::Var { .. }))
                    || matches!(&r.ty, Some(Ty::Class { id, .. }) if id.0.as_str() == "ActionController::Parameters")))
    {
        let value = r.clone();
        *expr.node = ExprNode::Send {
            recv: Some(Expr::new(expr.span, ExprNode::Const { path: vec![Symbol::new("ActiveSupport")] })),
            method: Symbol::new("compact_blank"),
            args: vec![value],
            block: None,
            parenthesized: true,
        };
        return true;
    }
    enum Shape {
        Array { elem: Ty },
        Hash { key: Ty, value: Ty },
    }
    let (shape, grounding, recv_ty) = {
        let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*expr.node else {
            return false;
        };
        if method.as_str() != "compact_blank" || !args.is_empty() {
            return false;
        }
        let shape = match r.ty.as_ref() {
            Some(Ty::Array { elem }) => Shape::Array { elem: (**elem).clone() },
            Some(Ty::Hash { key, value }) => Shape::Hash {
                key: (**key).clone(),
                value: (**value).clone(),
            },
            // The String-keyed Hash an indifferent one runs as (`params.permit(…).to_h.compact_blank`).
            Some(ty) if let Some(value) = crate::analyze::indifferent::value_of(ty) => Shape::Hash { key: Ty::Str, value: value.clone() },
            _ => {
                diags.push(unlowered(
                    expr,
                    r.ty.as_ref(),
                    "compact_blank",
                    "receiver is not a typed Array or Hash",
                ));
                return false;
            }
        };
        let inner = match &shape {
            Shape::Array { elem } => elem.clone(),
            Shape::Hash { value, .. } => value.clone(),
        };
        (shape, classify(Some(&inner), defs), r.ty.clone())
    };

    let inner_ty = match &shape {
        Shape::Array { elem } => elem.clone(),
        Shape::Hash { value, .. } => value.clone(),
    };
    let cond_body = match grounding {
        Grounding::Container { nilable, whitespace } => {
            compact_blank_container_cond(expr.span, inner_ty.clone(), nilable, whitespace)
        }
        Grounding::OwnDispatch | Grounding::Skip(_) => {
            diags.push(unlowered(
                expr,
                recv_ty.as_ref(),
                "compact_blank",
                "element type has no `empty?` grounding",
            ));
            return false;
        }
        _ => {
            // Untyped / open-var / never-blank / bool: the runtime
            // predicate branches on the value. campfire's helper
            // `[ author.name, author.bio ].compact_blank` is an Array
            // whose element is still an inference var.
            runtime_predicate(
                expr.span,
                compact_blank_value_var(expr.span, inner_ty.clone()),
                Pred::Blank,
                Ty::Bool,
            )
        }
    };

    let span = expr.span;
    let leading_blank_line = expr.leading_blank_line;
    let old = std::mem::replace(&mut *expr.node, ExprNode::SelfRef);
    let ExprNode::Send { recv: Some(r), .. } = old else { unreachable!() };

    let (params, out_ty) = match shape {
        Shape::Array { elem } => (
            vec![Symbol::new("__cb")],
            Ty::Array { elem: std::sync::Arc::new(non_nil(&elem)) },
        ),
        Shape::Hash { key, value } => (
            vec![Symbol::new("_k"), Symbol::new("__cb")],
            Ty::Hash { key: std::sync::Arc::new(key), value: std::sync::Arc::new(non_nil(&value)) },
        ),
    };
    let block = mk(
        span,
        ExprNode::Lambda { extra_params: Vec::new(), rest_param: None,
            params,
            block_param: None,
            block_locals: Vec::new(),
            body: cond_body,
            block_style: Default::default(),
        },
        Ty::Untyped,
    );
    *expr = mk(
        span,
        ExprNode::Send {
            recv: Some(r),
            method: Symbol::new("reject"),
            args: vec![],
            block: Some(block),
            parenthesized: false,
        },
        out_ty,
    );
    expr.leading_blank_line = leading_blank_line;
    true
}

fn compact_blank_value_var(span: crate::span::Span, ty: Ty) -> Expr {
    mk(
        span,
        ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::new("__cb") },
        ty,
    )
}

/// The ELEMENT/VALUE emptiness test, by the same rule `a.blank?` takes —
/// `compact_blank` is documented as `reject(&:blank?)`, so an Array of
/// Strings must reject a whitespace-only one. campfire's `User#title`
/// is `[ name, bio ].compact_blank.join(" – ")`.
fn compact_blank_container_cond(
    span: crate::span::Span,
    elem_ty: Ty,
    nilable: bool,
    whitespace: bool,
) -> Expr {
    let param = |ty: Ty| compact_blank_value_var(span, ty);
    let empty_form = if whitespace { blank_str } else { plain_empty };
    if nilable {
        bool_op(
            span,
            crate::expr::BoolOpKind::Or,
            nil_check(span, param(elem_ty.clone())),
            empty_form(span, param(non_nil(&elem_ty))),
        )
    } else {
        empty_form(span, param(elem_ty))
    }
}

/// The non-nil half of a nilable type — what survives the reject.
fn non_nil(t: &Ty) -> Ty {
    match t {
        Ty::Union { variants } => {
            let mut kept: Vec<Ty> =
                variants.iter().filter(|v| !matches!(v, Ty::Nil)).cloned().collect();
            match kept.len() {
                0 => Ty::Untyped,
                1 => kept.remove(0),
                _ => Ty::Union { variants: kept.into() },
            }
        }
        other => other.clone(),
    }
}

/// Shared shape for the two `empty?`-style groundings. `empty_form`
/// builds the "is empty" test for a non-nil receiver.
fn rewrite_emptyable(
    span: crate::span::Span,
    r: Expr,
    later: Expr,
    pred: Pred,
    nilable: bool,
    whitespace: bool,
) -> Expr {
    let empty_form = if whitespace { blank_str } else { plain_empty };
    let value_ty = non_nil_ty(&r);
    match (pred, nilable) {
        (Pred::Blank, false) => empty_form(span, r),
        (Pred::Present, false) => not(span, empty_form(span, r)),
        (Pred::Blank, true) => bool_op(
            span,
            crate::expr::BoolOpKind::Or,
            nil_check(span, r),
            empty_form(span, later),
        ),
        // `!r.nil? && !((r || "").strip.empty?)` — the `!` is a unary
        // send around the string form, so no `!`-around-`||` precedence
        // hazard reaches any emitter.
        (Pred::Present, true) => bool_op(
            span,
            crate::expr::BoolOpKind::And,
            not(span, nil_check(span, r)),
            not(span, empty_form(span, later)),
        ),
        // presence: `<blank-form> ? nil : r`
        (Pred::Presence, false) => {
            let cond = empty_form(span, r);
            if_expr(span, cond, lit_nil(span), later, nullable(value_ty))
        }
        (Pred::Presence, true) => {
            let cond = bool_op(
                span,
                crate::expr::BoolOpKind::Or,
                nil_check(span, r),
                empty_form(span, later.clone()),
            );
            if_expr(span, cond, lit_nil(span), later, nullable(value_ty))
        }
    }
}

fn rewrite_never_blank(span: crate::span::Span, r: Expr, pred: Pred, nilable: bool) -> Expr {
    match (pred, nilable) {
        // Purity was already required for the folds.
        (Pred::Blank, false) => lit_bool(span, false),
        (Pred::Present, false) => lit_bool(span, true),
        (Pred::Blank, true) => nil_check(span, r),
        (Pred::Present, true) => not(span, nil_check(span, r)),
        // presence of a never-blank value is the value itself —
        // nil stays nil, everything else is present.
        (Pred::Presence, _) => r,
    }
}

fn rewrite_bool(span: crate::span::Span, r: Expr, pred: Pred) -> Expr {
    match pred {
        // `false.blank?` is true in AS; `!r` also sends nil (the
        // nilable case) to true.
        Pred::Blank => not(span, r),
        Pred::Present => {
            let inner = not(span, r);
            not(span, inner)
        }
        // presence: only `true` is present, so the kept value is the
        // literal — single evaluation.
        Pred::Presence => {
            let value_ty = nullable(Ty::Bool);
            if_expr(span, r, lit_bool(span, true), lit_nil(span), value_ty)
        }
    }
}

/// `ActiveSupport.<pred>(<recv>)` — the value-branching predicate the
/// ruby-family runtime supplies (`runtime/ruby/active_support_ext.rb`)
/// for receivers with no static type to ground on.
/// The type with its `nil` variant removed — `T` for `T | nil`, the
/// type itself otherwise. What a grounding was classified from.
fn non_nil_of(ty: &Ty) -> Ty {
    match ty {
        Ty::Union { variants } => {
            let non_nil: Vec<&Ty> = variants.iter().filter(|v| !matches!(v, Ty::Nil)).collect();
            if non_nil.len() == 1 { non_nil[0].clone() } else { ty.clone() }
        }
        other => other.clone(),
    }
}

fn runtime_predicate(span: crate::span::Span, r: Expr, pred: Pred, ret: Ty) -> Expr {
    let name = match pred {
        Pred::Blank => "blank?",
        Pred::Present => "present?",
        Pred::Presence => "presence",
    };
    let recv = mk(
        span,
        ExprNode::Const { path: vec![Symbol::new("ActiveSupport")] },
        Ty::Untyped,
    );
    mk(
        span,
        ExprNode::Send {
            recv: Some(recv),
            method: Symbol::new(name),
            args: vec![r],
            block: None,
            parenthesized: true,
        },
        ret,
    )
}

// ---- node builders ------------------------------------------------------

fn mk(span: crate::span::Span, node: ExprNode, ty: Ty) -> Expr {
    let mut e = Expr::new(span, node);
    e.ty = Some(ty);
    e
}

fn send0(span: crate::span::Span, recv: Expr, name: &str, ty: Ty) -> Expr {
    mk(
        span,
        ExprNode::Send {
            recv: Some(recv),
            method: Symbol::new(name),
            args: vec![],
            block: None,
            parenthesized: false,
        },
        ty,
    )
}

fn plain_empty(span: crate::span::Span, r: Expr) -> Expr {
    send0(span, r, "empty?", Ty::Bool)
}

/// `(left || "")`. `result_ty` is `String` on the typed string arm,
/// where the value after the guard is a string. A view passes
/// `Untyped`: the receiver may be an array, and a `String` stamp would
/// describe a collection as a string.
pub(crate) fn or_empty_string(span: crate::span::Span, left: Expr, result_ty: Ty) -> Expr {
    mk(
        span,
        ExprNode::BoolOp {
            op: crate::expr::BoolOpKind::Or,
            surface: crate::expr::BoolOpSurface::Symbol,
            left,
            right: mk(
                span,
                ExprNode::Lit { value: Literal::Str { value: String::new() } },
                Ty::Str,
            ),
        },
        result_ty,
    )
}

/// `(r || "").strip.empty?` — ActiveSupport's `String#blank?`, which is a
/// whitespace match and not `empty?`. See the module header for why it
/// is `strip` rather than the `/\A[[:space:]]*\z/` Rails writes, and
/// for the one divergence that leaves.
///
/// The `|| ""` is the nil guard. It belongs on the value, before
/// `strip`: `(r.strip || "").empty?` would raise `nil.strip` before the
/// guard could answer. The `BoolOp` is stamped `String` because that is
/// what the guard yields, and `strip` resolves on that stamp. The left
/// operand keeps the receiver's own type, so a nilable string stays
/// nilable for an emitter that lowers `||` through `Option`.
fn blank_str(span: crate::span::Span, r: Expr) -> Expr {
    let guarded = or_empty_string(span, r, Ty::Str);
    plain_empty(span, send0(span, guarded, "strip", Ty::Str))
}

/// The grounded form a LATER pass must synthesize instead of spelling
/// `blank?` itself, for a blankness guard on a string COLUMN.
///
/// THIS PASS HAS ALREADY RUN by the time `model_to_library` synthesizes
/// a method body, so a `blank?` send built there is never grounded and
/// never reported either — `blank_unlowered` only names sites this pass
/// walked. It reaches the emitters as a bare dynamic dispatch: harmless
/// on the CRuby overlay, which monkey-patches `Object`, and a runtime
/// `NoMethodError: undefined method 'blank?' for an instance of String`
/// on spinel, where it compiled fine and failed on the first request
/// that ran the callback.
///
/// Two callers, both guarding a column the schema types `Ty::Str`:
///
/// * `lower::secure_token` — `has_secure_token`'s `before_create`.
/// * `model_to_library::markers::rewrite_column_or_assign` — a
///   `self.<col> ||= v` on a string column.
///
/// ## Why the RUNTIME predicate and not `blank_str`
///
/// Because a string column does not mean a String value here. Rails
/// type-casts on assignment, so `create!(client_message_id: 999)` into
/// a `t.string` stores `"999"`; this runtime's generated writer is a
/// bare `@col = value`, so the attribute still holds the Integer when
/// `before_create` runs. campfire's own suite does exactly that
/// (`users/sidebars_controller_test.rb:17`), and grounding this guard
/// to `blank_str`'s `(r || "").strip.empty?` turned that into
/// `undefined method 'strip' for an instance of Integer` — a test that
/// had been green.
///
/// **A schema type describes the COLUMN, not what the attribute holds
/// before the INSERT.** The bare `blank?` tolerated the Integer only
/// because ActiveSupport reopens `Object`; `ActiveSupport.blank?` is
/// that same value-branching predicate as a call the strict targets can
/// resolve, and it carries the identical whitespace rule (`" "` is
/// blank), so a synthesized site and a source-written one still agree.
///
/// The uncast attribute is a divergence in its own right and is
/// ledgered separately — fixing it belongs in the writer, not here.
pub(crate) fn synthesized_string_blank(span: crate::span::Span, recv: Expr) -> Expr {
    runtime_predicate(span, recv, Pred::Blank, Ty::Bool)
}

fn nil_check(span: crate::span::Span, r: Expr) -> Expr {
    send0(span, r, "nil?", Ty::Bool)
}

fn not(span: crate::span::Span, e: Expr) -> Expr {
    send0(span, e, "!", Ty::Bool)
}

fn bool_op(span: crate::span::Span, op: crate::expr::BoolOpKind, l: Expr, r: Expr) -> Expr {
    mk(
        span,
        ExprNode::BoolOp { op, surface: Default::default(), left: l, right: r },
        Ty::Bool,
    )
}

fn if_expr(span: crate::span::Span, cond: Expr, t: Expr, e: Expr, ty: Ty) -> Expr {
    mk(span, ExprNode::If { cond, then_branch: t, else_branch: e }, ty)
}

fn lit_bool(span: crate::span::Span, value: bool) -> Expr {
    mk(span, ExprNode::Lit { value: Literal::Bool { value } }, Ty::Bool)
}

fn lit_nil(span: crate::span::Span) -> Expr {
    mk(span, ExprNode::Lit { value: Literal::Nil }, Ty::Nil)
}

/// The receiver's type with the `Nil` variant stripped — what
/// `presence` yields on the kept branch.
fn non_nil_ty(r: &Expr) -> Ty {
    match r.ty.as_ref() {
        Some(Ty::Union { variants }) => {
            let non_nil: Vec<Ty> =
                variants.iter().filter(|v| !matches!(v, Ty::Nil)).cloned().collect();
            match non_nil.len() {
                1 => non_nil.into_iter().next().unwrap(),
                _ => Ty::Union { variants: non_nil.into() },
            }
        }
        Some(t) => t.clone(),
        None => Ty::Untyped,
    }
}

fn nullable(t: Ty) -> Ty {
    crate::analyze::union_of(t, Ty::Nil)
}

fn unlowered(expr: &Expr, recv_ty: Option<&Ty>, method: &str, reason: &str) -> Diagnostic {
    let recv_ty = recv_ty.cloned().unwrap_or(Ty::Untyped);
    let kind = DiagnosticKind::BlankUnlowered {
        method: Symbol::new(method),
        recv_ty: recv_ty.clone(),
        reason: Symbol::new(reason),
    };
    Diagnostic {
        span: expr.span,
        severity: Diagnostic::default_severity(&kind),
        kind,
        message: format!(
            "`{method}` on receiver typed {recv_ty:?} left as dynamic dispatch ({reason}) — \
             the CRuby overlay serves it at runtime; AOT/strict targets cannot compile it"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_defs() -> AppDefinitions {
        AppDefinitions {
            own_predicate: HashSet::default(),
            own_empty: HashSet::default(),
            records: HashSet::default(),
            nil_overridden: HashSet::default(),
            blank_dispatch: HashSet::default(),
            present_dispatch: HashSet::default(),
            held_unset: HashSet::default(),
            current_attributes: HashSet::default(),
            runtime_strings: false,
            asks_compact_blank_at_runtime: false,
        }
    }

    #[test]
    fn user_agent_version_routes_to_runtime_even_when_app_version_defines_empty_or_blank() {
        let mut defs = empty_defs();
        // Simulate an app class `Catalog::Version` defining `empty?` and
        // another `App::Version` defining `blank?`: both insert `"Version"`
        // into the last-segment sets, which must not hijack `UserAgent::Version`.
        defs.own_empty.insert("Version".to_string());
        defs.own_predicate.insert("Version".to_string());

        let version_ty = Ty::Class {
            id: ClassId(Symbol::from("UserAgent::Version")),
            args: vec![].into(),
        };
        let rooted_version_ty = Ty::Class {
            id: ClassId(Symbol::from("::UserAgent::Version")),
            args: vec![].into(),
        };
        let nullable_version_ty = Ty::Union {
            variants: vec![version_ty.clone(), Ty::Nil].into(),
        };
        let catalog_version_ty = Ty::Class {
            id: ClassId(Symbol::from("Catalog::Version")),
            args: vec![].into(),
        };

        assert!(matches!(classify(Some(&version_ty), &defs), Grounding::Runtime));
        assert!(matches!(classify(Some(&rooted_version_ty), &defs), Grounding::Runtime));
        assert!(matches!(classify(Some(&nullable_version_ty), &defs), Grounding::Runtime));
        assert!(matches!(classify(Some(&catalog_version_ty), &defs), Grounding::OwnDispatch));

        defs.own_predicate.clear();
        assert!(matches!(classify(Some(&version_ty), &defs), Grounding::Runtime));
        assert!(matches!(classify(Some(&nullable_version_ty), &defs), Grounding::Runtime));
        assert!(matches!(
            classify(Some(&catalog_version_ty), &defs),
            Grounding::Container { nilable: false, whitespace: false }
        ));
    }
}
