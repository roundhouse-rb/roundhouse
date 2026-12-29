//! Unknown body items recognized as Rails markers. Most Unknowns stay
//! dropped (they're emitter responsibility or future-lowerer work), but
//! a small set carry semantics that translate cleanly into method
//! definitions on the lowered class.
//!
//! Lifecycle callbacks, both forms: symbol-form declarations
//! (`before_save :check_session_token` — ingested as
//! `ModelBodyItem::Callback`) lower to self-calls inside a `def
//! hook_name` override of the runtime Base's no-op hook, and
//! block-form ones (`after_create_commit { … }` — Unknown body items,
//! parse_callback rejects them) lower to `def hook_name; <block-
//! body>; end`. Multiple sources can target the same hook (either
//! callback form + broadcasts_to expansion + dependent: :destroy
//! cascade); when this lowering finds an existing method with the
//! matching name it folds the new body into that method's Seq,
//! preserving source order across sources.

use crate::dialect::{AccessorKind, MethodDef, MethodReceiver, Model, ModelBodyItem, Param, Touch};
use crate::schema::Schema;
use crate::effect::EffectSet;
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::{Symbol, VarId};
use crate::span::Span;
use crate::ty::Ty;

use super::{fn_sig, seq, with_ty};

/// Per-model `dom_prefix` instance method returning the snake_case
/// model name as a String literal. Used by
/// `ActionView::ViewHelpers.dom_id(record)` to build CSS-id strings
/// at transpile time rather than via runtime introspection
/// (`record.class.name.downcase` previously). Skipped for abstract
/// models (`primary_abstract_class` marker present) — those are never
/// instantiated, and ApplicationRecord's lowered shape is tested
/// against the abstract-marker-only baseline.
pub(super) fn push_dom_prefix_method(methods: &mut Vec<MethodDef>, model: &Model) {
    if is_primary_abstract_class(model) {
        return;
    }
    // Rails' `param_key` for a namespaced model joins the segments with
    // `_` (`Admin::Widget` -> `admin_widget`), never `admin::widget`.
    // Honor an explicit `def self.model_name; ActiveModel::Name.new(self, nil, "..."); end`
    // override (form objects like `LoopForm` answering as `"Loop"`).
    let model_name_str = crate::app::explicit_model_name_of_methods(model.methods())
        .unwrap_or(model.name.0.as_str());
    let prefix = model_name_str
        .split("::")
        .map(crate::naming::snake_case)
        .collect::<Vec<_>>()
        .join("_");
    // An STI base's rows belong to subclasses, and Rails' dom_class
    // answers the SUBCLASS (`Rooms::Open` rows are `rooms_open`, on
    // the page and in every broadcast target). Hydration here is
    // base-classed, so the base's prefix dispatches on the type
    // column — the same stamp the subclass constructors write and
    // `sti_scope`'s relation rewrites filter by. A row whose type
    // names no known subclass (or a plain base row) keeps the base's
    // own prefix, which is also Rails' answer for a base-classed row.
    let body = if model.sti_subclass_names.is_empty() {
        Expr::new(
            Span::synthetic(),
            ExprNode::Lit { value: Literal::Str { value: prefix } },
        )
    } else {
        let mut arms: Vec<crate::expr::Arm> = model
            .sti_subclass_names
            .iter()
            .map(|sub| {
                let fqn = sub.0.as_str();
                let dom_class = fqn
                    .split("::")
                    .map(crate::naming::snake_case)
                    .collect::<Vec<_>>()
                    .join("_");
                crate::expr::Arm {
                    pattern: crate::expr::Pattern::Lit {
                        value: Literal::Str { value: fqn.to_string() },
                    },
                    guard: None,
                    body: with_ty(
                        Expr::new(
                            Span::synthetic(),
                            ExprNode::Lit { value: Literal::Str { value: dom_class } },
                        ),
                        Ty::Str,
                    ),
                }
            })
            .collect();
        arms.push(crate::expr::Arm {
            pattern: crate::expr::Pattern::Wildcard,
            guard: None,
            body: with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Lit { value: Literal::Str { value: prefix } },
                ),
                Ty::Str,
            ),
        });
        Expr::new(
            Span::synthetic(),
            ExprNode::Case {
                scrutinee: Expr::new(
                    Span::synthetic(),
                    ExprNode::Ivar { name: Symbol::from("type") },
                ),
                arms,
            },
        )
    };
    methods.push(MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from("dom_prefix"),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body: with_ty(body, Ty::Str),
        signature: Some(fn_sig(vec![], Ty::Str)),
        effects: EffectSet::default(),
        enclosing_class: Some(model.name.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
            mutates_self: false,
            block_param: None,
    });
}

/// Per-model `to_param` — Rails gives every `ActiveRecord::Base` one
/// (`id&.to_s`), and every URL helper stringifies a record through it.
/// Runs AFTER `push_user_methods` with a skip on an existing instance
/// method of the name, so a model's own override wins (lobsters'
/// `User#to_param` answers the username). Skipped for abstract models
/// like the other instance-shaped synthesizers.
///
/// `@id.to_s` of the declared key's slot (`self.primary_key = ...`), nil for an unsaved record where the slot holds a nil
/// till then (#1478). A strict target's slot holds 0 or "", so there it is that text.
pub(super) fn push_to_param_method(methods: &mut Vec<MethodDef>, model: &Model, table: Option<&crate::schema::Table>) {
    if is_primary_abstract_class(model) {
        return;
    }
    if methods
        .iter()
        .any(|m| m.name.as_str() == "to_param" && m.receiver == MethodReceiver::Instance)
    {
        return;
    }
    // `@cityhash` under `self.primary_key = "cityhash"`, or under a composite table whose key a reopen or ancestor declared.
    let key = model.primary_key.clone().or_else(|| composite_key(table)).unwrap_or_else(|| Symbol::from("id"));
    let nil_until_saved = table.is_some_and(|t| t.columns.iter().any(|c| c.name == key && c.nil_until_saved));
    let of_key = |method: &str, ty: Ty| {
        let slot = Expr::new(Span::synthetic(), ExprNode::Ivar { name: key.clone() });
        let send = ExprNode::Send { recv: Some(slot), method: Symbol::from(method), args: Vec::new(), block: None, parenthesized: false };
        with_ty(Expr::new(Span::synthetic(), send), ty)
    };
    let text = of_key("to_s", Ty::Str);
    let (body, returns) = if nil_until_saved {
        let returns = Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
        let nil = with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }), Ty::Nil);
        let node = ExprNode::If { cond: of_key("nil?", Ty::Bool), then_branch: nil, else_branch: text };
        (with_ty(Expr::new(Span::synthetic(), node), returns.clone()), returns)
    } else {
        (text, Ty::Str)
    };
    methods.push(MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from("to_param"),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body,
        signature: Some(fn_sig(vec![], returns)),
        effects: EffectSet::default(),
        enclosing_class: Some(model.name.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    });
}

/// Per-model `dom_record_key` — the identity half of `dom_id`, as one
/// String. Rails' `dom_id` derives it from `record.to_key.join("_")`,
/// which a model may override: campfire's `Message#to_key` answers
/// `[client_message_id]`, and that is the mechanism by which a
/// broadcast row carries the SAME dom id the sender's optimistic
/// client-side echo minted — Turbo's append then replaces the echo
/// instead of standing a duplicate beside it. The runtime's `dom_id`
/// used `record.id` directly, so every message id on the emitted lanes
/// diverged from Rails and the sender's tab could show its message
/// twice (found by `scripts/campfire-compare`).
///
/// Synthesized rather than read dynamically because the strict targets
/// want one String per model, not `Array[Integer] | Array[String?]`
/// unioning across a poly slot: a model with its own `to_key` gets
/// `to_key.join("_")` (typed by ITS return), everything else gets
/// `@id.to_s`. Runs after `push_user_methods` so the check can see the
/// model's own `to_key` in the accumulated list.
pub(super) fn push_dom_record_key_method(methods: &mut Vec<MethodDef>, model: &Model) {
    if is_primary_abstract_class(model) {
        return;
    }
    let has_to_key = methods
        .iter()
        .any(|m| m.name.as_str() == "to_key" && m.receiver == MethodReceiver::Instance);
    let body = if has_to_key {
        // `to_key.join("_")` — Rails' record_key_for_dom_id, on the
        // model's own answer.
        ExprNode::Send {
            recv: Some(Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: None,
                    method: Symbol::from("to_key"),
                    args: Vec::new(),
                    block: None,
                    parenthesized: false,
                },
            )),
            method: Symbol::from("join"),
            args: vec![Expr::new(
                Span::synthetic(),
                ExprNode::Lit { value: Literal::Str { value: "_".to_string() } },
            )],
            block: None,
            parenthesized: false,
        }
    } else {
        ExprNode::Send {
            recv: Some(Expr::new(
                Span::synthetic(),
                ExprNode::Ivar { name: Symbol::from("id") },
            )),
            method: Symbol::from("to_s"),
            args: Vec::new(),
            block: None,
            parenthesized: false,
        }
    };
    methods.push(MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from("dom_record_key"),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body: with_ty(Expr::new(Span::synthetic(), body), Ty::Str),
        signature: Some(fn_sig(vec![], Ty::Str)),
        effects: EffectSet::default(),
        enclosing_class: Some(model.name.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    });
}

/// `dom_key_text`, what runtime/spinel/record_identifier_spinel.rb's `dom_id` names a record by: the model's own `to_key`, or
/// its id. An unsaved record's id is nil, or 0 where the column's type holds no nil.
pub(crate) fn dom_key_text(model: &Model, methods: &[MethodDef]) -> Option<MethodDef> {
    if is_primary_abstract_class(model) || methods.iter().any(|m| m.name.as_str() == "dom_key_text") {
        return None;
    }
    let own_key = methods.iter().any(|m| m.name.as_str() == "to_key" && m.receiver == MethodReceiver::Instance);
    let body = if own_key {
        "    key = to_key\n    return \"\" if key.nil?\n    return \"\" unless key.all?\n    key.join(\"_\")\n"
    } else {
        "    text = @id.to_s\n    text == \"0\" && !@persisted ? \"\" : text\n"
    };
    let source = format!("class {}\n  def dom_key_text\n{body}  end\nend\n", model.name.0.as_str());
    let (parsed, _) = crate::ingest::prism::scope(|| crate::ingest::ingest_library_classes(source.as_bytes(), "<dom_key_text>"));
    let mut method = parsed.ok()?.into_iter().next()?.into_methods().into_iter().next()?;
    method.signature = Some(fn_sig(vec![], Ty::Str));
    Some(method)
}

/// Primary abstract bases omit instance-shaped synthesis, unless a later
/// literal marker makes them concrete. Intermediate abstract bases still
/// emit methods for their concrete children to inherit.
///
/// A primary base is one marked `primary_abstract_class`, or an abstract
/// class directly under `ActiveRecord::Base` — `self.abstract_class =
/// true` on `ApplicationRecord`, the spelling Rails generated before 7.0
/// and still accepts. Either way it has no table and no `id`, so a
/// synthesized `to_param` reading `@id` has nothing to read.
fn is_primary_abstract_class(model: &Model) -> bool {
    let marked_primary = model.body.iter().any(|item| {
        if let ModelBodyItem::Unknown { expr, .. } = item {
            if let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node {
                return args.is_empty() && method.as_str() == "primary_abstract_class";
            }
        }
        false
    });
    let under_base = model
        .parent
        .as_ref()
        .is_some_and(|p| matches!(p.0.as_str(), "ActiveRecord::Base" | "::ActiveRecord::Base"));
    (marked_primary || under_base) && is_abstract_class(model)
}

/// `self.abstract_class = true` or `= false`: a literal write
/// [`is_abstract_class`] reads.
pub(super) fn is_literal_abstract_class_write(expr: &crate::expr::Expr) -> bool {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*expr.node else {
        return false;
    };
    matches!(&*recv.node, ExprNode::SelfRef)
        && method.as_str() == "abstract_class="
        && matches!(args.as_slice(), [arg] if matches!(&*arg.node, ExprNode::Lit { value: Literal::Bool { .. } }))
}

/// Literal abstract markers take effect in declaration order. Admission
/// requires a concrete includer; production separately checks whether
/// the model is a primary base before suppressing inherited methods.
pub(crate) fn is_abstract_class(model: &Model) -> bool {
    let mut abstract_class = false;
    for item in &model.body {
        if let ModelBodyItem::Unknown { expr, .. } = item {
            if let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node {
                if args.is_empty() && method.as_str() == "primary_abstract_class" {
                    abstract_class = true;
                }
            } else if let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*expr.node {
                if matches!(&*recv.node, ExprNode::SelfRef) && method.as_str() == "abstract_class=" {
                    if let [arg] = args.as_slice() {
                        if let ExprNode::Lit { value: Literal::Bool { value } } = &*arg.node {
                            abstract_class = *value;
                        }
                    }
                }
            }
        }
    }
    abstract_class
}

/// `attr_accessor :vote` / `attr_reader :x` / `attr_writer :y` on a model
/// — virtual (non-column) attributes Rails backs with plain ivars. Lower
/// each to a getter `def name; @name; end` and/or setter `def name=(value);
/// @name = value; end`. No schema/RBS anchors the type, so they stay
/// Untyped (fine for the dynamic targets; strict targets gain a typed
/// virtual-attribute story when an app that uses them is brought up there).
/// Skips any name a column/def/association already defined, and skips
/// abstract base classes.
/// The symbols in `X = %i[a b c]` in effect at `before_idx` in this model's
/// own body (evaluating assignments in body order up to `before_idx`). Empty
/// when unassigned before `before_idx`, reassigned to a non-literal expression,
/// or mutated before `before_idx`.
fn const_symbol_array_at(model: &Model, path: &[Symbol], before_idx: usize) -> Vec<Symbol> {
    let Some(wanted) = path.last() else { return Vec::new() };
    let limit = before_idx.min(model.body.len());
    let mut resolved: Option<Vec<Symbol>> = None;
    for item in &model.body[..limit] {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        match &*expr.node {
            ExprNode::Assign { target: LValue::Const { path: target }, value }
                if target.last() == Some(wanted) =>
            {
                // `%i(a b).freeze` is the same list; `freeze` returns its receiver.
                let value = match &*value.node {
                    ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
                        if method.as_str() == "freeze" && args.is_empty() =>
                    {
                        recv
                    }
                    _ => value,
                };
                if let ExprNode::Array { elements, .. } = &*value.node {
                    // `attr_accessor` takes a Symbol or a String name (`%w[a b]`).
                    // Any other element raises `TypeError` there, so treat as unresolved.
                    resolved = elements
                        .iter()
                        .map(|e| match &*e.node {
                            ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
                            ExprNode::Lit { value: Literal::Str { value } } => {
                                Some(Symbol::from(value.as_str()))
                            }
                            _ => None,
                        })
                        .collect::<Option<Vec<_>>>();
                } else {
                    resolved = None;
                }
            }
            ExprNode::OpAssign { target: LValue::Const { path: target }, .. }
                if target.last() == Some(wanted) =>
            {
                resolved = None;
            }
            ExprNode::MultiAssign { targets, .. }
                if targets.iter().any(|t| matches!(t, LValue::Const { path: target } if target.last() == Some(wanted))) =>
            {
                resolved = None;
            }
            ExprNode::Send { recv: Some(recv), method, .. }
                if matches!(&*recv.node, ExprNode::Const { path: target } if target.last() == Some(wanted))
                    && matches!(
                        method.as_str(),
                        "<<" | "push" | "append" | "concat" | "pop" | "shift" | "unshift"
                            | "prepend" | "delete" | "delete_at" | "clear" | "replace"
                            | "insert" | "[]="
                    ) =>
            {
                resolved = None;
            }
            _ => {
                // Any nested write/mutation (e.g. `if cond; NAMES = [:other]; end`)
                // leaves the value at `before_idx` unknown.
                fn touches_const(e: &Expr, wanted: &Symbol) -> bool {
                    let direct = match &*e.node {
                        ExprNode::Assign { target: LValue::Const { path: target }, .. }
                        | ExprNode::OpAssign { target: LValue::Const { path: target }, .. } => {
                            target.last() == Some(wanted)
                        }
                        ExprNode::MultiAssign { targets, .. } => targets.iter().any(|t| {
                            matches!(t, LValue::Const { path: target } if target.last() == Some(wanted))
                        }),
                        ExprNode::Send { recv: Some(recv), method, .. } => {
                            matches!(&*recv.node, ExprNode::Const { path: target } if target.last() == Some(wanted))
                                && matches!(
                                    method.as_str(),
                                    "<<" | "push" | "append" | "concat" | "pop" | "shift" | "unshift"
                                        | "prepend" | "delete" | "delete_at" | "clear" | "replace"
                                        | "insert" | "[]="
                                )
                        }
                        _ => false,
                    };
                    if direct {
                        return true;
                    }
                    let mut hit = false;
                    e.node.for_each_child(&mut |child| {
                        if !hit && touches_const(child, wanted) {
                            hit = true;
                        }
                    });
                    hit
                }
                if touches_const(expr, wanted) {
                    resolved = None;
                }
            }
        }
    }
    resolved.unwrap_or_default()
}

/// The names one `attr_accessor` / `attr_reader` / `attr_writer` call at
/// `item_idx` in `model.body` declares, splat included.
pub(super) fn accessor_names_at(model: &Model, args: &[Expr], item_idx: usize) -> Vec<Symbol> {
    let mut names: Vec<Symbol> = Vec::new();
    for arg in args {
        match &*arg.node {
            ExprNode::Lit { value: Literal::Sym { value } } => names.push(value.clone()),
            ExprNode::Splat { value } => {
                if let ExprNode::Const { path } = &*value.node {
                    names.extend(const_symbol_array_at(model, path, item_idx));
                }
            }
            _ => {}
        }
    }
    names
}

/// The names one `attr_accessor` / `attr_reader` / `attr_writer` call
/// declares, splat included (resolving constants across the full model body).
pub(crate) fn accessor_names(model: &Model, args: &[Expr]) -> Vec<Symbol> {
    accessor_names_at(model, args, model.body.len())
}

/// Instance method names (readers and/or `=` writers) declared by the single
/// `attr_accessor` / `attr_reader` / `attr_writer` model body item at `item_idx`.
pub(crate) fn body_item_accessor_methods_at(model: &Model, item_idx: usize) -> Vec<String> {
    let Some(ModelBodyItem::Unknown { expr, .. }) = model.body.get(item_idx) else {
        return Vec::new();
    };
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else {
        return Vec::new();
    };
    let (want_reader, want_writer) = match method.as_str() {
        "attr_accessor" => (true, true),
        "attr_reader" => (true, false),
        "attr_writer" => (false, true),
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    for name in accessor_names_at(model, args, item_idx) {
        if want_reader {
            out.push(name.as_str().to_string());
        }
        if want_writer {
            out.push(format!("{}=", name.as_str()));
        }
    }
    out
}

/// Every attribute this model declares through the `attr_*` family, in
/// declaration order. The constructor `ActiveModel::Model` supplies
/// assigns exactly these.
///
/// `pub(crate)` because `lower::as_json_poro` needs the same list and
/// must not re-derive it: the splat expansion below is the only place
/// that knows `attr_accessor *ATTRIBUTES` names four fields, and a
/// second copy of that would go stale the first time either moved.
pub(crate) fn declared_attr_names(model: &Model) -> Vec<Symbol> {
    let mut out: Vec<Symbol> = Vec::new();
    for (idx, item) in model.body.iter().enumerate() {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else {
            continue;
        };
        if !matches!(method.as_str(), "attr_accessor" | "attr_reader" | "attr_writer") {
            continue;
        }
        for name in accessor_names_at(model, args, idx) {
            if !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

/// The names `attr_reader`/`attr_accessor` (readers) or `attr_writer`/`attr_accessor` (writers) declare.
pub(crate) fn attr_declared(model: &Model, readers: bool) -> Vec<Symbol> {
    let mut out: Vec<Symbol> = Vec::new();
    for (idx, item) in model.body.iter().enumerate() {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { continue };
        let wanted = match method.as_str() {
            "attr_accessor" => true,
            "attr_reader" => readers,
            "attr_writer" => !readers,
            _ => false,
        };
        if wanted {
            out.extend(accessor_names_at(model, args, idx));
        }
    }
    out
}

pub(crate) fn readonly_attr_types(model: &Model) -> crate::det::HashMap<Symbol, Ty> {
    let mut readers = crate::det::HashSet::default();
    let mut writers = crate::det::HashSet::default();
    for (idx, item) in model.body.iter().enumerate() {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { continue };
        let names = accessor_names_at(model, args, idx);
        match method.as_str() {
            "attr_reader" => readers.extend(names),
            "attr_accessor" | "attr_writer" => writers.extend(names),
            _ => {}
        }
    }
    let mut writes = crate::det::HashMap::default();
    let mut unknown_writes = crate::det::HashSet::default();
    fn collect_unknown(expr: &Expr, out: &mut crate::det::HashSet<Symbol>) {
        match &*expr.node {
            ExprNode::Assign { target: LValue::Ivar { name }, value }
            | ExprNode::OpAssign { target: LValue::Ivar { name }, value, .. }
                if value.ty.as_ref().is_none_or(Ty::mentions_unknown)
                    || value.decisions & crate::expr::CLASS_OBJECT_VALUE != 0 =>
            {
                out.insert(name.clone());
            }
            ExprNode::MultiAssign { targets, .. } => {
                out.extend(targets.iter().filter_map(|t| match t {
                    LValue::Ivar { name } => Some(name.clone()),
                    _ => None,
                }));
            }
            _ => {}
        }
        expr.node.for_each_child(&mut |e| collect_unknown(e, out));
    }
    for method in model.methods().filter(|m| m.receiver == MethodReceiver::Instance) {
        crate::analyze::extract_ivar_assignments(&method.body, &mut writes);
        collect_unknown(&method.body, &mut unknown_writes);
    }
    readers.into_iter().filter_map(|name| {
        if writers.contains(&name) || unknown_writes.contains(&name)
            || crate::lower::model_to_library::model_defines_instance_method(model, &name)
            || crate::lower::model_to_library::model_defines_instance_method(model, &Symbol::from(format!("{}=", name.as_str())))
        {
            return None;
        }
        let ty = writes.remove(&name)?;
        if !matches!(ty.peel_nilable(), Ty::Class { .. }) {
            return None;
        }
        Some((name, crate::analyze::union_of(ty, Ty::Nil)))
    }).collect()
}

pub(super) fn push_attr_accessor_methods(methods: &mut Vec<MethodDef>, model: &Model) {
    // Not skipped for a primary abstract base, as column methods are: an accessor reads no table, and its children inherit it.
    let reader_types = readonly_attr_types(model);
    for (idx, item) in model.body.iter().enumerate() {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else {
            continue;
        };
        let (want_reader, want_writer) = match method.as_str() {
            "attr_accessor" => (true, true),
            "attr_reader" => (true, false),
            "attr_writer" => (false, true),
            _ => continue,
        };
        // `attr_accessor *ATTRIBUTES` — the splat form, which campfire's
        // `Opengraph::Metadata` uses to name its four fields from the
        // constant right above it. Expanded from that constant's own
        // literal in this class body: a model has no `constants` map
        // (an `X = [...]` lands in `ModelBodyItem::Unknown`), so the
        // fold reads the assignment where it sits. Unexpanded, the
        // class emitted NO accessors at all and every read of `title`
        // was a NoMethodError.
        //
        // A `def` of the same name REPLACES the accessor — Ruby's last
        // definition wins, and `attr_accessor :foo` is a definition.
        // Checking only `methods` is not enough: without yielding here,
        // an accessor pushed for a name the model defines is later
        // eligible for replacement by `push_user_methods` only when it
        // still has the bare-ivar attr_* shape; skipping the push when
        // `model_defines_instance_method` is the primary gate so the
        // app's memo body is what `methods` carries.
        //
        // Measured on campfire's `Opengraph::Location`, which declares
        // `attr_accessor :url, :parsed_url` and then memoizes
        // `def parsed_url; @parsed_url ||= URI.parse(url); end`. With the
        // accessor winning, `parsed_url` was permanently nil, so
        // `validate_url` failed for every URL and `valid?` was false
        // throughout the subsystem — 9 of its own tests, none of which
        // named a missing method: they read as bare assertion failures.
        //
        // `model_defines_instance_method` is the same yield the temporal
        // writer in `schema.rs` already performs, and what
        // `push_synth_instance_method` documents as the rule for every
        // late synthesizer. This one never got it.
        let names = accessor_names_at(model, args, idx);
        for name in &names {
            let setter = Symbol::from(format!("{}=", name.as_str()));
            let defines = |n: &Symbol| {
                crate::lower::model_to_library::model_defines_instance_method(model, n)
            };
            if want_reader && !defines(name) && !methods.iter().any(|m| m.name == *name) {
                methods.push(MethodDef {
                    visibility: crate::dialect::MethodVisibility::Public,
                    unsupported_formals: None,
                    has_anonymous_block: false,
                    name_span: crate::span::Span::synthetic(),
                    name: name.clone(),
                    receiver: MethodReceiver::Instance,
                    params: Vec::new(),
                    body: reader_types.get(name).map_or_else(
                        || Expr::new(expr.span, ExprNode::Ivar { name: name.clone() }),
                        |ty| with_ty(Expr::new(expr.span, ExprNode::Ivar { name: name.clone() }), ty.clone()),
                    ),
                    signature: reader_types.get(name).map(|ty| fn_sig(Vec::new(), ty.clone())),
                    effects: EffectSet::default(),
                    enclosing_class: Some(model.name.0.clone()),
                    kind: AccessorKind::AttributeReader,
                    is_async: false,
                    mutates_self: false,
                    block_param: None,
                });
            }
            if want_writer && !defines(&setter) && !methods.iter().any(|m| m.name == setter) {
                let value = Symbol::from("value");
                methods.push(MethodDef {
                    visibility: crate::dialect::MethodVisibility::Public,
                    unsupported_formals: None,
                    has_anonymous_block: false,
                    name_span: crate::span::Span::synthetic(),
                    name: setter,
                    receiver: MethodReceiver::Instance,
                    params: vec![Param::positional(value.clone())],
                    body: Expr::new(
                        expr.span,
                        ExprNode::Assign {
                            target: LValue::Ivar { name: name.clone() },
                            value: Expr::new(expr.span, ExprNode::Var { id: VarId(0), name: value }),
                        },
                    ),
                    signature: None,
                    effects: EffectSet::default(),
                    enclosing_class: Some(model.name.0.clone()),
                    kind: AccessorKind::AttributeWriter,
                    is_async: false,
                    mutates_self: true,
                    block_param: None,
                });
            }
        }
    }
}

/// Whether `attribute :name, :<ty>` over a column of `col` keeps that
/// column's storage and reader. Rails' declared type replaces the
/// column's everywhere (Rails 8.1.4: `attribute :enabled, :string` over a
/// boolean column reads `"true"` back, and `:boolean` over a string column
/// casts `"yes"` to true), but only a model's writer takes the attribute's
/// cast here: the reader, hydration, the SQL escape and
/// `read_attribute`/`write_attribute` follow the column. So the
/// attribute's cast applies only where the two agree, which is the
/// column's own type:
///
/// | column | attribute type |
/// |---|---|
/// | string, text | `:string` |
/// | integer, bigint | `:integer` |
/// | float | `:float` |
/// | decimal | `:decimal` |
/// | boolean | `:boolean` |
/// | datetime | `:datetime` |
///
/// Any other pair keeps the column's cast and is reported, and so does an
/// array column (`t.bigint "tag_ids", array: true`): its value is an
/// Array, whose element type is not the column's.
pub(crate) fn attribute_matches_column(ty: &str, col: &crate::schema::Column) -> bool {
    use crate::schema::ColumnType;
    !col.array
        && matches!(
        (ty, &col.col_type),
        ("string" | "text", ColumnType::String { .. } | ColumnType::Text)
            | ("integer", ColumnType::Integer | ColumnType::BigInt)
            | ("float", ColumnType::Float)
            | ("decimal", ColumnType::Decimal { .. })
            | ("boolean", ColumnType::Boolean)
            | ("date", ColumnType::Date)
            | ("datetime", ColumnType::DateTime)
    )
}

pub(crate) struct AttributeApiDecl<'a> {
    pub name: &'a Symbol,
    pub ty: Option<&'a Symbol>,
    pub options: Option<&'a Expr>,
}

pub(crate) fn attribute_api_decl(args: &[Expr]) -> Option<AttributeApiDecl<'_>> {
    let (name, ty, options) = match args {
        [name] => (name, None, None),
        [name, ty] if matches!(&*ty.node, ExprNode::Lit { value: Literal::Sym { .. } }) => {
            (name, Some(ty), None)
        }
        [name, options] => (name, None, Some(options)),
        [name, ty, options] => (name, Some(ty), Some(options)),
        _ => return None,
    };
    let ExprNode::Lit { value: Literal::Sym { value: name } } = &*name.node else { return None };
    let ty = match ty {
        Some(ty) => {
            let ExprNode::Lit { value: Literal::Sym { value } } = &*ty.node else { return None };
            Some(value)
        }
        None => None,
    };
    if let Some(options) = options {
        attribute_api_default(options)?;
        if ty.is_none()
            && matches!(&*options.node, ExprNode::Hash { entries, .. }
                if entries.iter().any(|(_, value)| matches!(&*value.node, ExprNode::Lit { value: Literal::Str { .. } })))
        {
            return None;
        }
    }
    Some(AttributeApiDecl { name, ty, options })
}

/// `attribute :name, default: v` (with or without a type) beside the
/// model's own `def name=`.
/// Rails applies the default without that writer, and the writer's `super`
/// reaches the attribute's generated one; here a source `def` replaces a
/// generated writer or is dropped by it, so the declaration stays unclaimed
/// and reported.
pub(crate) fn default_beside_source_writer(body: &[ModelBodyItem], args: &[Expr]) -> bool {
    let Some(decl) = attribute_api_decl(args) else { return false };
    if !has_app_options(decl.options) {
        return false;
    }
    let setter = format!("{}=", decl.name.as_str());
    body.iter().any(|item| {
        matches!(item, ModelBodyItem::Method { method, .. }
            if method.name.as_str() == setter && method.receiver == MethodReceiver::Instance)
    })
}

/// The option `ingest::tableless_inheritance` adds to an `attribute` copied down from an abstract parent whose accessors
/// stay the parent's: the child lists the attribute but synthesizes no accessor for it.
pub(crate) const PARENT_ACCESSORS: &str = "__parent_accessors";

/// Options the app wrote on an `attribute` (a `default:`), not the copy-down marker alone.
pub(crate) fn has_app_options(options: Option<&Expr>) -> bool {
    options.is_some_and(|o| match &*o.node {
        ExprNode::Hash { entries, .. } => entries
            .iter()
            .any(|(k, _)| !matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == PARENT_ACCESSORS)),
        _ => true,
    })
}

/// The `attribute`s declared with [`PARENT_ACCESSORS`], with which of their accessors the parent defines itself (its
/// value: `:reader`, `:writer` or `:both`).
pub(crate) fn parent_accessor_attributes(body: &[ModelBodyItem]) -> Vec<(Symbol, bool, bool)> {
    body.iter()
        .filter_map(|item| {
            let ModelBodyItem::Unknown { expr, .. } = item else { return None };
            let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { return None };
            if method.as_str() != "attribute" {
                return None;
            }
            let kind = args.iter().find_map(|a| match &*a.node {
                ExprNode::Hash { entries, .. } => entries.iter().find_map(|(k, v)| {
                    let is_marker = matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == PARENT_ACCESSORS);
                    match &*v.node {
                        ExprNode::Lit { value: Literal::Sym { value } } if is_marker => Some(value.as_str().to_string()),
                        _ => None,
                    }
                }),
                _ => None,
            })?;
            let decl = attribute_api_decl(args)?;
            Some((decl.name.clone(), kind != "writer", kind != "reader"))
        })
        .collect()
}

/// The parent's own reader of an attribute copied down with [`PARENT_ACCESSORS`]: the child's reader, by inheritance.
fn parent_reader(model: &Model, name: &Symbol) -> bool {
    parent_accessor_attributes(&model.body).iter().any(|(n, reader, _)| n == name && *reader)
}

pub(crate) fn attribute_api_decls(body: &[ModelBodyItem]) -> Vec<(Symbol, Option<Symbol>)> {
    let mut out = Vec::new();
    for item in body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else {
            continue;
        };
        if method.as_str() != "attribute" || default_beside_source_writer(body, args) {
            continue;
        }
        let Some(decl) = attribute_api_decl(args) else { continue };
        out.push((decl.name.clone(), decl.ty.cloned()));
    }
    out
}

/// The `default:` of an `attribute` declaration, when
/// this lowering reads it: `Some(None)` for `nil` (no default), `Some(Some(
/// e))` for a literal (`true`, `false`, a number, a String, a Symbol) or a
/// zero-arity lambda's body. `None` for any other option or default.
pub(crate) fn attribute_api_default(options: &Expr) -> Option<Option<Expr>> {
    let ExprNode::Hash { entries, .. } = &*options.node else { return None };
    // Not an option of the app's: the copy-down marker (`PARENT_ACCESSORS`) says nothing of a default.
    let entries: Vec<&(Expr, Expr)> = entries
        .iter()
        .filter(|(k, _)| !matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == PARENT_ACCESSORS))
        .collect();
    if entries.is_empty() {
        return Some(None);
    }
    let [(key, value)] = entries.as_slice() else { return None };
    if !matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "default") {
        return None;
    }
    match &*value.node {
        ExprNode::Lit { value: Literal::Nil } => Some(None),
        ExprNode::Lit {
            value: Literal::Bool { .. } | Literal::Int { .. } | Literal::Float { .. } | Literal::Str { .. } | Literal::Sym { .. },
        } => Some(Some(value.clone())),
        ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. }
            if params.is_empty() && extra_params.is_empty() =>
        {
            Some(Some(body.clone()))
        }
        _ => None,
    }
}

/// Each `attribute` declaration with a default this lowering
/// reads (`attribute_api_default`), as `(name, the literal or lambda body)`.
pub(crate) fn attribute_api_defaults(body: &[ModelBodyItem]) -> Vec<(Symbol, Expr)> {
    let mut out = Vec::new();
    for item in body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else {
            continue;
        };
        if method.as_str() != "attribute" || default_beside_source_writer(body, args) {
            continue;
        }
        let Some(decl) = attribute_api_decl(args) else { continue };
        if let Some(Some(default)) = decl.options.and_then(attribute_api_default) {
            out.push((decl.name.clone(), default));
        }
    }
    out
}

/// The flag a defaulted attribute's reader and writer share: set once the
/// default has been applied or the attribute written.
pub(crate) fn default_applied_ivar(name: &Symbol) -> Symbol {
    Symbol::from(format!("{}_default_applied", name.as_str()))
}

/// The default-applying read of an `attribute` whose reader the model defines itself: what `[]` reads there.
pub(crate) fn stored_reader_name(model: &Model, name: &Symbol) -> Symbol {
    // Not a name the model defines itself: its method would answer there, and the default would be read from nowhere.
    let mut stored = format!("__stored_{}", name.as_str());
    let declared = attr_declared(model, true);
    // Nor another attribute's stored read: `a`'s, stepped past a method, would otherwise be `a_`'s.
    let others: Vec<String> = attribute_api_defaults(&model.body)
        .iter()
        .filter(|(n, _)| n != name && source_defines_reader(model, n))
        .map(|(n, _)| format!("__stored_{}", n.as_str()))
        .collect();
    while crate::lower::model_to_library::model_defines_instance_method(model, &Symbol::from(stored.as_str()))
        || declared.iter().any(|d| d.as_str() == stored)
        || others.iter().any(|o| *o == stored)
    {
        stored.push('_');
    }
    Symbol::from(stored)
}

/// Whether `[]` reads `name` through `stored_reader_name`: a declared default beside the model's own reader.
pub(crate) fn reads_through_stored_reader(model: &Model, name: &Symbol) -> bool {
    source_defines_reader(model, name) && attribute_api_defaults(&model.body).iter().any(|(n, _)| n == name)
}

/// The class method that answers a model attribute's default.
pub(crate) fn default_method_name(name: &Symbol) -> Symbol {
    Symbol::from(format!("__default_{}", name.as_str()))
}

/// `attr` is an `attribute :attr, :boolean` whose reader and writer are the
/// synthesized ones (the model defines neither itself), so its value is
/// what `push_attribute_api_methods`' Boolean cast stores.
pub(crate) fn synthesized_boolean_attribute(model: &Model, attr: &Symbol) -> bool {
    let setter = Symbol::from(format!("{}=", attr.as_str()));
    attribute_api_decls(&model.body).iter().any(|(name, ty)| name == attr && ty.as_ref().is_some_and(|ty| ty.as_str() == "boolean"))
        && !crate::lower::model_to_library::model_defines_instance_method(model, attr)
        && !crate::lower::model_to_library::model_defines_instance_method(model, &setter)
}

/// `attribute :name, :type` — typed virtual attributes (lobsters'
/// `attribute :mod_note, :boolean` on Message, `:is_unread` on the
/// SQL-view-backed ReplyingComment). Reader is a typed ivar read;
/// the `:boolean` writer applies Rails 8.1.4's Type::Boolean cast via
/// `to_s`, inline so every target compiles it: `"0" / "f" / "F" /
/// "false" / "FALSE" / "off" / "OFF"` (and `false`, `0`, `:off`) →
/// false; anything else → true. On the ruby family `""` (and nil, whose
/// `to_s` it is) → nil, as Rails casts it, and the reader is `bool?`. A
/// strict target keeps a non-nil `Bool` field, so there nil and `""` are
/// still `false`. The form roundtrip assigns "0"/"1" strings, and an
/// uncast write would leave "0" truthy. Other types assign verbatim. A custom method in the model body wins (the
/// synthesizers run before `push_user_methods`, which drops
/// collisions — same dance as attr_accessor).
fn nilable_bool() -> Ty {
    Ty::Union { variants: vec![Ty::Bool, Ty::Nil].into() }
}

/// Does the model body `def name` as an instance method?
pub(super) fn source_defines_reader(model: &Model, name: &Symbol) -> bool {
    model.body.iter().any(|item| {
        matches!(item, crate::dialect::ModelBodyItem::Method { method, .. }
            if method.name == *name && method.receiver == MethodReceiver::Instance)
    }) || parent_reader(model, name)
}

pub(super) fn push_attribute_api_methods(
    methods: &mut Vec<MethodDef>,
    model: &Model,
    models: &[Model],
    runtime_relation: super::RuntimeRelation,
    table: Option<&crate::schema::Table>,
) {
    let keeps_nil = runtime_relation == super::RuntimeRelation::Present;
    let bool_ty = || if keeps_nil { nilable_bool() } else { Ty::Bool };
    if is_primary_abstract_class(model) {
        return;
    }
    let defaults = attribute_api_defaults(&model.body);
    let parents = parent_accessor_attributes(&model.body);
    let decls = attribute_api_decls(&model.body);
    for (name, ty_sym) in decls.iter().cloned() {
        // An accessor the parent defines itself is the child's by inheritance: not synthesized over it.
        let (parent_has_reader, parent_has_writer) =
            parents.iter().find(|(n, _, _)| *n == name).map(|(_, r, w)| (*r, *w)).unwrap_or((false, false));
        let is_bool = ty_sym.as_ref().is_some_and(|ty| ty.as_str() == "boolean");
        let setter = Symbol::from(format!("{}=", name.as_str()));
        let default = defaults.iter().find(|(n, _)| *n == name).map(|(_, d)| d.clone());
        // `attribute :x, :type, default: v` (Rails 8.1.4): the default is
        // applied on the attribute's first read, through the writer (so it
        // is cast as an assigned value is), and kept; a write before that
        // read means it is never read. The value is a class method's body,
        // so a lambda runs with the class as `self` and a String literal is
        // a fresh String each time.
        //
        // A reader the model defines itself is what Rails reads, default or
        // not. The default-applying reader would replace it (only a bare
        // `@name` read yields to a source `def`), so that attribute keeps
        // the plain reader instead.
        // Beside a reader the model defines itself, the default-applying read goes under its own name: Rails applies the
        // default to the attribute's storage, which `[]` and `read_attribute` read (`stored_reader_name`).
        let reader_name = if source_defines_reader(model, &name) { stored_reader_name(model, &name) } else { name.clone() };
        // A writer the model has of its own (`attr_writer :nick`) does not stop the stored read: that writer is not the
        // attribute's, so the default is set on the storage directly.
        let own_writer = methods.iter().any(|m| m.name == setter) || parent_has_writer;
        if let Some(default) = &default
            && !methods.iter().any(|m| m.name == reader_name)
            && (reader_name != name || !own_writer)
            && (reader_name == name || reads_through_stored_reader(model, &name))
        {
            let applied = default_applied_ivar(&name);
            let default_method = default_method_name(&name);
            methods.push(MethodDef {
                visibility: crate::dialect::MethodVisibility::Public,
                unsupported_formals: None,
                has_anonymous_block: false,
                name_span: crate::span::Span::synthetic(),
                name: default_method.clone(),
                receiver: MethodReceiver::Class,
                params: Vec::new(),
                body: default.clone(),
                signature: None,
                effects: EffectSet::default(),
                enclosing_class: Some(model.name.0.clone()),
                kind: AccessorKind::Method,
                is_async: false,
                mutates_self: false,
                block_param: None,
            });
            let class_of_self = Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(Expr::new(Span::synthetic(), ExprNode::SelfRef)),
                    method: Symbol::from("class"),
                    args: vec![],
                    block: None,
                    parenthesized: false,
                },
            );
            let read_default = Expr::new(
                Span::synthetic(),
                ExprNode::Send { recv: Some(class_of_self), method: default_method, args: vec![], block: None, parenthesized: false },
            );
            let apply = if own_writer {
                let assign = |target: Symbol, value: Expr| Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Ivar { name: target }, value });
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Seq {
                        exprs: vec![
                            assign(name.clone(), read_default),
                            assign(applied.clone(), Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: true } })),
                        ],
                    },
                )
            } else {
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(Expr::new(Span::synthetic(), ExprNode::SelfRef)),
                        method: setter.clone(),
                        args: vec![read_default],
                        block: None,
                        parenthesized: false,
                    },
                )
            };
            let not_applied = Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(Expr::new(Span::synthetic(), ExprNode::Ivar { name: applied.clone() })),
                    method: Symbol::from("!"),
                    args: vec![],
                    block: None,
                    parenthesized: false,
                },
            );
            let read = Expr::new(Span::synthetic(), ExprNode::Ivar { name: name.clone() });
            let read = if is_bool { with_ty(read, bool_ty()) } else { read };
            methods.push(MethodDef {
                visibility: crate::dialect::MethodVisibility::Public,
                unsupported_formals: None,
                has_anonymous_block: false,
                name_span: crate::span::Span::synthetic(),
                name: reader_name.clone(),
                receiver: MethodReceiver::Instance,
                params: Vec::new(),
                body: Expr::new(
                    Span::synthetic(),
                    ExprNode::Seq {
                        exprs: vec![
                            Expr::new(
                                Span::synthetic(),
                                ExprNode::If {
                                    cond: not_applied,
                                    then_branch: apply,
                                    else_branch: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
                                },
                            ),
                            read,
                        ],
                    },
                ),
                signature: if is_bool { Some(super::fn_sig(vec![], bool_ty())) } else { None },
                effects: EffectSet::default(),
                enclosing_class: Some(model.name.0.clone()),
                kind: AccessorKind::AttributeReader,
                is_async: false,
                mutates_self: true,
                block_param: None,
            });
        }
        if !methods.iter().any(|m| m.name == name) && !parent_has_reader {
            methods.push(MethodDef {
                visibility: crate::dialect::MethodVisibility::Public,
                unsupported_formals: None,
                has_anonymous_block: false,
                name_span: crate::span::Span::synthetic(),
                name: name.clone(),
                receiver: MethodReceiver::Instance,
                params: Vec::new(),
                body: if is_bool {
                    with_ty(Expr::new(Span::synthetic(), ExprNode::Ivar { name: name.clone() }), bool_ty())
                } else {
                    Expr::new(Span::synthetic(), ExprNode::Ivar { name: name.clone() })
                },
                signature: if is_bool {
                    Some(super::fn_sig(vec![], bool_ty()))
                } else {
                    None
                },
                effects: EffectSet::default(),
                enclosing_class: Some(model.name.0.clone()),
                kind: AccessorKind::AttributeReader,
                is_async: false,
                mutates_self: false,
                block_param: None,
            });
        }
        if !methods.iter().any(|m| m.name == setter) && !parent_has_writer {
            let value = Symbol::from("value");
            let value_ref = Expr::new(
                Span::synthetic(),
                ExprNode::Var { id: VarId(0), name: value.clone() },
            );
            let body = if is_bool {
                // s = value.to_s
                // @name = if s == "" then nil            (ruby family)
                //         elsif s == "0" || s == "f" || … || s == "OFF" then false
                //         else true end
                let s = Symbol::from("s");
                let s_ref = |_: ()| {
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::Var { id: VarId(0), name: s.clone() },
                    )
                };
                let to_s = Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(value_ref),
                        method: Symbol::from("to_s"),
                        args: vec![],
                        block: None,
                        parenthesized: false,
                    },
                );
                let assign_s = Expr::new(
                    Span::synthetic(),
                    ExprNode::Assign {
                        target: LValue::Var { id: VarId(0), name: s.clone() },
                        value: to_s,
                    },
                );
                let eq = |lit: &str| {
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::Send {
                            recv: Some(s_ref(())),
                            method: Symbol::from("=="),
                            args: vec![Expr::new(
                                Span::synthetic(),
                                ExprNode::Lit { value: Literal::Str { value: lit.to_string() } },
                            )],
                            block: None,
                            parenthesized: false,
                        },
                    )
                };
                let or = |left: Expr, right: Expr| {
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::BoolOp {
                            op: crate::expr::BoolOpKind::Or,
                            surface: crate::expr::BoolOpSurface::Symbol,
                            left,
                            right,
                        },
                    )
                };
                let falsey = ["f", "F", "false", "FALSE", "off", "OFF"].into_iter().fold(eq("0"), |acc, lit| or(acc, eq(lit)));
                let cast_present = with_ty(Expr::new(
                    Span::synthetic(),
                    ExprNode::If {
                        cond: falsey,
                        then_branch: with_ty(
                            Expr::new(
                                Span::synthetic(),
                                ExprNode::Lit { value: Literal::Bool { value: false } },
                            ),
                            Ty::Bool,
                        ),
                        else_branch: with_ty(
                            Expr::new(
                                Span::synthetic(),
                                ExprNode::Lit { value: Literal::Bool { value: true } },
                            ),
                            Ty::Bool,
                        ),
                    },
                ), Ty::Bool);
                let cast = if keeps_nil {
                    with_ty(
                        Expr::new(
                            Span::synthetic(),
                            ExprNode::If {
                                cond: eq(""),
                                then_branch: with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }), Ty::Nil),
                                else_branch: cast_present,
                            },
                        ),
                        nilable_bool(),
                    )
                } else {
                    cast_present
                };
                let assign = Expr::new(
                    Span::synthetic(),
                    ExprNode::Assign {
                        target: LValue::Ivar { name: name.clone() },
                        value: cast,
                    },
                );
                Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![assign_s, assign] })
            } else {
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Assign {
                        target: LValue::Ivar { name: name.clone() },
                        // Not cast here: the ruby family's emit casts an attribute writer's value (`cast_param_reads`).
                        value: value_ref,
                    },
                )
            };
            methods.push(MethodDef {
                visibility: crate::dialect::MethodVisibility::Public,
                unsupported_formals: None,
                has_anonymous_block: false,
                name_span: crate::span::Span::synthetic(),
                name: setter,
                receiver: MethodReceiver::Instance,
                params: vec![Param::positional(value)],
                // A defaulted attribute's write marks the default as read.
                body: if default.is_some() {
                    let mark = Expr::new(
                        Span::synthetic(),
                        ExprNode::Assign {
                            target: LValue::Ivar { name: default_applied_ivar(&name) },
                            value: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: true } }),
                        },
                    );
                    Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![body, mark] })
                } else {
                    body
                },
                signature: None,
                effects: EffectSet::default(),
                enclosing_class: Some(model.name.0.clone()),
                kind: AccessorKind::AttributeWriter,
                is_async: false,
                mutates_self: true,
                block_param: None,
            });
        }
    }
    let declared_names: Vec<Symbol> = model
        .body
        .iter()
        .filter_map(|item| {
            let ModelBodyItem::Unknown { expr, .. } = item else { return None };
            let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else {
                return None;
            };
            if method.as_str() != "attribute" {
                return None;
            }
            attribute_api_decl(args).map(|d| d.name.clone())
        })
        .collect();
    if !declared_names.is_empty() && !is_abstract_class(model) {
        let mut names: Vec<String> = Vec::new();
        if let Some(t) = table {
            for col in &t.columns {
                names.push(col.name.as_str().to_string());
            }
        }
        for name in &declared_names {
            let s = name.as_str();
            if !names.iter().any(|existing| existing == s) {
                names.push(s.to_string());
            }
        }
        let array_lit = || {
            let elems: Vec<Expr> = names
                .iter()
                .map(|n| {
                    with_ty(
                        Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Str { value: n.clone() } }),
                        Ty::Str,
                    )
                })
                .collect();
            with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Array { elements: elems, style: crate::expr::ArrayStyle::Brackets },
                ),
                Ty::Array { elem: std::sync::Arc::new(Ty::Str) },
            )
        };
        let array_ty = || Ty::Array { elem: std::sync::Arc::new(Ty::Str) };
        let ancestor_defines_attr_names = |recv: MethodReceiver| -> bool {
            let mut visited = crate::det::HashSet::default();
            let mut cur = model.parent.as_ref();
            while let Some(parent_id) = cur {
                if !visited.insert(parent_id.0.as_str()) {
                    break;
                }
                let Some(parent_model) = models.iter().find(|m| {
                    m.name.0.as_str().trim_start_matches("::") == parent_id.0.as_str().trim_start_matches("::")
                }) else {
                    break;
                };
                if parent_model.body.iter().any(|item| {
                    matches!(item, ModelBodyItem::Method { method, .. }
                        if method.receiver == recv && method.name.as_str() == "attribute_names")
                }) {
                    return true;
                }
                cur = parent_model.parent.as_ref();
            }
            false
        };
        let defines_class_attr_names = methods
            .iter()
            .any(|m| m.receiver == MethodReceiver::Class && m.name.as_str() == "attribute_names")
            || model.body.iter().any(|item| {
                matches!(item, ModelBodyItem::Method { method, .. }
                    if method.receiver == MethodReceiver::Class && method.name.as_str() == "attribute_names")
            })
            || ancestor_defines_attr_names(MethodReceiver::Class);
        if !defines_class_attr_names {
            methods.push(MethodDef {
                visibility: crate::dialect::MethodVisibility::Public,
                unsupported_formals: None,
                has_anonymous_block: false,
                name_span: Span::synthetic(),
                name: Symbol::from("attribute_names"),
                receiver: MethodReceiver::Class,
                params: Vec::new(),
                body: array_lit(),
                signature: Some(super::fn_sig(vec![], array_ty())),
                effects: EffectSet::default(),
                enclosing_class: Some(model.name.0.clone()),
                kind: AccessorKind::Method,
                is_async: false,
                mutates_self: false,
                block_param: None,
            });
        }
        let defines_inst_attr_names = methods
            .iter()
            .any(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == "attribute_names")
            || model.body.iter().any(|item| {
                matches!(item, ModelBodyItem::Method { method, .. }
                    if method.receiver == MethodReceiver::Instance && method.name.as_str() == "attribute_names")
            })
            || ancestor_defines_attr_names(MethodReceiver::Instance);
        // `ActiveModel::Attributes#attributes`, the values under String names. Not on a strict target: they are of many types.
        let defines_attributes = methods.iter().any(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == "attributes")
            || model.methods().any(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == "attributes");
        if table.is_none() && model.parent.is_none() && runtime_relation == super::RuntimeRelation::Present && !defines_attributes {
            let entries = attribute_api_decls(&model.body)
                .into_iter()
                .map(|(name, _)| {
                    // Not the class's own reader over it, which `attributes` does not ask.
                    let read = if source_defines_reader(model, &name) {
                        ExprNode::Ivar { name: name.clone() }
                    } else {
                        ExprNode::Send { recv: Some(Expr::new(Span::synthetic(), ExprNode::SelfRef)), method: name.clone(), args: vec![], block: None, parenthesized: false }
                    };
                    (crate::lower::typing::lit_str(name.as_str().to_string()), Expr::new(Span::synthetic(), read))
                })
                .collect();
            let ty = Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Untyped) };
            methods.push(MethodDef {
                visibility: crate::dialect::MethodVisibility::Public,
                unsupported_formals: None,
                has_anonymous_block: false,
                name_span: Span::synthetic(),
                name: Symbol::from("attributes"),
                receiver: MethodReceiver::Instance,
                params: Vec::new(),
                body: Expr::new(Span::synthetic(), ExprNode::Hash { entries, kwargs: false }),
                signature: Some(super::fn_sig(vec![], ty)),
                effects: EffectSet::default(),
                enclosing_class: Some(model.name.0.clone()),
                kind: AccessorKind::Method,
                is_async: false,
                mutates_self: false,
                block_param: None,
            });
        }
        if table.is_none() && !defines_inst_attr_names {
            methods.push(MethodDef {
                visibility: crate::dialect::MethodVisibility::Public,
                unsupported_formals: None,
                has_anonymous_block: false,
                name_span: Span::synthetic(),
                name: Symbol::from("attribute_names"),
                receiver: MethodReceiver::Instance,
                params: Vec::new(),
                body: array_lit(),
                signature: Some(super::fn_sig(vec![], array_ty())),
                effects: EffectSet::default(),
                enclosing_class: Some(model.name.0.clone()),
                kind: AccessorKind::Method,
                is_async: false,
                mutates_self: false,
                block_param: None,
            });
        }
    }
}

/// `primary_abstract_class` marks a model as the abstract base of a Rails
/// app. Lowered to `def self.abstract?; true; end` — the explicit form
/// spinel-blog's runtime expects.
pub(super) fn push_unknown_marker_methods(methods: &mut Vec<MethodDef>, model: &Model) {
    for item in &model.body {
        if let ModelBodyItem::Unknown { expr, .. } = item {
            if let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node {
                if args.is_empty() && method.as_str() == "primary_abstract_class" {
                    methods.push(MethodDef {
                        visibility: crate::dialect::MethodVisibility::Public,
                        unsupported_formals: None,
                        has_anonymous_block: false,
                        name_span: crate::span::Span::synthetic(),
                        name: Symbol::from("abstract?"),
                        receiver: MethodReceiver::Class,
                        params: Vec::new(),
                        body: with_ty(
                            Expr::new(
                                expr.span,
                                ExprNode::Lit { value: Literal::Bool { value: true } },
                            ),
                            Ty::Bool,
                        ),
                        signature: Some(fn_sig(vec![], Ty::Bool)),
                        effects: EffectSet::default(),
                        enclosing_class: Some(model.name.0.clone()),
                        kind: AccessorKind::AttributeReader,
                        is_async: false,
            mutates_self: false,
            block_param: None,
                    });
                }
            }
        }
    }
}

/// `self.<col> ||= value` (string column) → `if self.<col>.blank?
/// then self.<col> = value end` — see the call-site note in
/// `push_block_callback`. Recursive over the whole body; only fires
/// for `LValue::Attr` targets on `self` naming a schema string
/// column.
fn rewrite_column_or_assign(e: &mut Expr, model: &Model) {
    use crate::expr::{LValue, OpAssignOp};
    let hit = match &*e.node {
        ExprNode::OpAssign {
            target: LValue::Attr { recv, name },
            op: OpAssignOp::OrOr,
            value,
        } if matches!(&*recv.node, ExprNode::SelfRef)
            && matches!(model.attributes.fields.get(name), Some(crate::ty::Ty::Str)) =>
        {
            Some((name.clone(), value.clone()))
        }
        _ => None,
    };
    if let Some((name, value)) = hit {
        let span = e.span;
        let self_read = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(Expr::new(span, ExprNode::SelfRef)),
                method: name.clone(),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        );
        // Grounded rather than spelled `blank?`: `lower::blank` runs
        // before this pass, so a synthesized send is never lowered and
        // never reported. The match above already established the
        // column is `Ty::Str`, which is the grounding's precondition.
        // See `blank::synthesized_string_blank`.
        let blank = crate::lower::blank::synthesized_string_blank(span, self_read);
        let assign = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(Expr::new(span, ExprNode::SelfRef)),
                method: Symbol::from(format!("{}=", name.as_str())),
                args: vec![value],
                block: None,
                parenthesized: false,
            },
        );
        *e.node = ExprNode::If {
            cond: blank,
            then_branch: assign,
            else_branch: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
        };
        e.ty = None;
        return;
    }
    e.node.for_each_child_mut(&mut |c| rewrite_column_or_assign(c, model));
}

/// Look up an existing `Method` named `hook_name` and append `call` to
/// its body's Seq, OR push a new method with `call` as the body. The
/// fold preserves source order; broadcasts_to runs first so its calls
/// lead any block-form callback bodies that the next pass would add.
pub(crate) fn fold_into_or_push(methods: &mut Vec<MethodDef>, model: &Model, hook_name: &str, call: Expr) {
    fold_into_or_push_at(methods, model, hook_name, call, false, Some(fn_sig(vec![], Ty::Nil)));
}

fn fold_into_or_push_at(
    methods: &mut Vec<MethodDef>,
    model: &Model,
    hook_name: &str,
    call: Expr,
    prepend: bool,
    signature: Option<Ty>,
) {
    let hook = Symbol::from(hook_name);
    if let Some(existing) = methods.iter_mut().find(|m| m.name == hook) {
        let existing_stmts = match &*existing.body.node {
            ExprNode::Seq { exprs } => exprs.clone(),
            _ => vec![existing.body.clone()],
        };
        let new_stmts = match &*call.node {
            ExprNode::Seq { exprs } => exprs.clone(),
            _ => vec![call],
        };
        let mut stmts = Vec::with_capacity(existing_stmts.len() + new_stmts.len());
        if prepend {
            stmts.extend(new_stmts);
            stmts.extend(existing_stmts);
        } else {
            stmts.extend(existing_stmts);
            stmts.extend(new_stmts);
        }
        existing.body = seq(stmts);
    } else {
        methods.push(MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: crate::span::Span::synthetic(),
            name: hook,
            receiver: MethodReceiver::Instance,
            params: Vec::new(),
            body: call,
            signature,
            effects: EffectSet::default(),
            enclosing_class: Some(model.name.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        });
    }
}


/// `belongs_to :creator, class_name: "User", default: -> { Current.user }`
/// → a `before_validation` statement:
///
///   self.creator = Current.user if @creator_id.nil? || @creator_id == 0
///
/// Rails registers this as a `before_validation` at declaration time
/// (`Builder::BelongsTo.add_default_callbacks`), whose body is
/// `association(name).default(&block)` — "write the block's value when
/// the reader is nil". Without it every `Message.create!` that did not
/// name a creator failed the presence validation the SAME declaration
/// installs, which reads as the app being wrong about its own model:
/// campfire creates messages, rooms and boosts from `Current.user`
/// alone in seven tests.
///
/// The guard is on the FOREIGN KEY, not the reader. `creator.nil?`
/// would issue a SELECT on every validation (the reader is the
/// row-loading one), and the two agree by construction — the synthesized
/// writer stores 0 for nil, which is the same pair `inline_belongs_to_
/// check` tests in validations.rs.
///
/// The ASSIGNMENT goes through the writer rather than the ivar, because
/// the default lambda yields a RECORD (`Current.user`) and `creator=`
/// is what turns one into an id — including the nil case, which it
/// stores as 0 and the validation then rejects, exactly as Rails
/// rejects a default that evaluated to nil.
fn push_belongs_to_defaults(methods: &mut Vec<MethodDef>, model: &Model) {
    for assoc in model.declared_associations() {
        let crate::dialect::Association::BelongsTo { name, default: Some(default), .. } = assoc else {
            continue;
        };
        // Not this declaration's own key: the writer it assigns through is the last declaration's.
        let Some(crate::dialect::Association::BelongsTo { foreign_key, .. }) = model.associations().find(|a| a.name() == name)
        else {
            continue;
        };
        let span = default.span;
        let fk = Expr::new(span, ExprNode::Ivar { name: foreign_key.clone() });
        let unset = Expr::new(
            span,
            ExprNode::BoolOp {
                op: crate::expr::BoolOpKind::Or,
                surface: crate::expr::BoolOpSurface::default(),
                left: Expr::new(
                    span,
                    ExprNode::Send {
                        recv: Some(fk.clone()),
                        method: Symbol::from("nil?"),
                        args: vec![],
                        block: None,
                        parenthesized: false,
                    },
                ),
                right: Expr::new(
                    span,
                    ExprNode::Send {
                        recv: Some(fk),
                        method: Symbol::from("=="),
                        args: vec![Expr::new(span, ExprNode::Lit { value: Literal::Int { value: 0 } })],
                        block: None,
                        parenthesized: false,
                    },
                ),
            },
        );
        let assign = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(Expr::new(span, ExprNode::SelfRef)),
                method: Symbol::from(format!("{}=", name.as_str())),
                args: vec![default.clone()],
                block: None,
                parenthesized: false,
            },
        );
        let stmt = Expr::new(
            span,
            ExprNode::If {
                cond: unset,
                then_branch: assign,
                else_branch: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
            },
        );
        fold_into_or_push(methods, model, "before_validation", stmt);
    }
}

/// Per-model `cache_key` / `cache_key_with_version` — the identity a
/// fragment cache keys on.
///
///   def cache_key
///     return "messages/new" if new_record?
///     "messages/#{@id}"
///   end
///
///   def cache_key_with_version
///     "#{cache_key}-#{@updated_at_raw}"
///   end
///
/// THE TABLE NAME, NOT THE CLASS NAME, and that is a deliberate
/// divergence from Rails. Rails builds the prefix from `model_name
/// .cache_key`, so a `Rooms::Open` keys under `rooms/opens` while the
/// `Room` holding the same row keys under `rooms` — two entries for
/// one row. This emit hydrates an association's records as the BASE
/// class ([[project_campfire_compare_harness]], the STI dom_id
/// finding), so a class-derived prefix would make the key depend on
/// which read reached the row. The table name is the row's identity
/// and does not move.
///
/// THE VERSION IS `<col>_raw`, THE STORED TEXT, not Rails'
/// `updated_at.utc.to_fs(:usec)`. Both change exactly when the row's
/// timestamp changes, which is the whole contract; the raw text needs
/// no clock, no zone conversion and no strftime, and those are three
/// things that would each need an arm in nine emitters to agree on.
/// The key is never compared against a key Rails wrote — this store
/// is ours — so the FORMAT is free and only the invalidation matters.
///
/// A model with no `updated_at` column gets `cache_key_with_version ==
/// cache_key`, matching Rails, where `cache_version` is nil and the
/// suffix is dropped. Such a record can only be invalidated by its key
/// changing, which is Rails' exposure too.
pub(super) fn push_cache_key_methods(methods: &mut Vec<MethodDef>, model: &Model, schema: &Schema) {
    if is_primary_abstract_class(model) {
        return;
    }
    // NO TABLE, NO KEY — and for an STI subclass that is the point, not
    // a gap. `Rooms::Open`'s `table` is the class-derived `opens`, which
    // is in no schema; every schema-driven synthesizer here skips it for
    // the same reason and the subclass inherits the base's. Emitting one
    // anyway would key the SAME ROW under `opens/1` when a `Rooms::Open`
    // read reached it and `rooms/1` when a `Room` read did — the exact
    // two-entries-for-one-row split the table-name prefix exists to
    // avoid. A tableless model has no row to cache and falls out here
    // too.
    let Some(table) = schema.tables.get(&model.table.0) else { return };
    // A hand-written `cache_key` wins, as everywhere else here.
    if methods.iter().any(|m| {
        m.name.as_str() == "cache_key" && m.receiver == MethodReceiver::Instance
    }) {
        return;
    }
    let span = Span::synthetic();
    let table_name = model.table.0.as_str().to_string();

    // Rails' own answer for an unsaved record. Not a useful entry, but
    // a STABLE string, and the alternative is every unsaved record of a
    // class sharing the key `"<table>/0"` — a silent wrong-bytes
    // collision, which is the one failure mode this whole pass is
    // arranged to avoid.
    //
    // `self.persisted?`, NOT `new_record?`, and with an explicit
    // receiver. Only `persisted?` is synthesized per model on every
    // target (rust emits it as `self.id != 0`); `new_record?` lives on
    // the runtime Base, which a rust struct and a go struct do not
    // inherit — the first cut spelled it as a bare `new_record?` and
    // broke four CI jobs with `cannot find function new_record_pred`
    // and `undefined: NewRecord`. The explicit `self` is the spelling
    // `functionalize::mutation_to_struct_return` already uses for the
    // same call.
    //
    // An if-EXPRESSION rather than an early return: both arms are
    // String, so the strict targets get one typed value out of one
    // construct.
    let persisted = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(Expr::new(span, ExprNode::SelfRef)),
            method: Symbol::from("persisted?"),
            args: Vec::new(),
            block: None,
            parenthesized: false,
        },
    );
    let key_body = with_ty(
        Expr::new(
            span,
            ExprNode::StringInterp {
                parts: vec![
                    crate::expr::InterpPart::Text { value: format!("{table_name}/") },
                    crate::expr::InterpPart::Expr {
                        expr: Expr::new(span, ExprNode::Ivar { name: Symbol::from("id") }),
                    },
                ],
            },
        ),
        Ty::Str,
    );
    let unsaved = with_ty(
        Expr::new(
            span,
            ExprNode::Lit { value: Literal::Str { value: format!("{table_name}/new") } },
        ),
        Ty::Str,
    );
    let key = with_ty(
        Expr::new(
            span,
            ExprNode::If {
                cond: persisted.clone(),
                then_branch: key_body,
                else_branch: unsaved,
            },
        ),
        Ty::Str,
    );
    methods.push(str_method(model, "cache_key", key));

    // THE MODEL'S OWN `cache_version` DECIDES THE VERSION, as in Rails,
    // whose `cache_key_with_version` is `"#{cache_key}-#{cache_version}"`
    // (or `cache_key` alone when that answers nil). The `updated_at` fast
    // path below reads the column directly and would skip an override:
    // campfire's `Message#cache_version` answers its trigger-maintained
    // `presentation_version`, which moves on edits that leave the
    // message's `updated_at` alone (a creator renamed by foreign SQL), and
    // keyed by `updated_at` the old fragment was served after them.
    if methods.iter().any(|m| {
        m.name.as_str() == "cache_version" && m.receiver == MethodReceiver::Instance
    }) {
        methods.push(str_method(model, "cache_key_with_version", versioned_by_cache_version(span, &table_name, persisted)));
        return;
    }

    // `updated_at` decides the version. Read through the `<col>_raw`
    // storage ivar (`col_storage_name`), which for a temporal column is
    // the ISO-8601 text as stored — the public reader would parse it
    // back into a Time only for us to format it again.
    let version_ivar = table
        .columns
        .iter()
        .find(|c| c.name.as_str() == "updated_at")
        .map(super::schema::col_storage_name);

    let versioned = match version_ivar {
        Some(ivar) => {
            // One interpolation, not `"#{cache_key}-#{raw}"`. The warm
            // collection-cache key walks every record; composing through
            // `cache_key` allocated a prefix string that was thrown away.
            let persisted_version = with_ty(
                Expr::new(
                    span,
                    ExprNode::StringInterp {
                        parts: vec![
                            crate::expr::InterpPart::Text {
                                value: format!("{table_name}/"),
                            },
                            crate::expr::InterpPart::Expr {
                                expr: Expr::new(span, ExprNode::Ivar { name: Symbol::from("id") }),
                            },
                            crate::expr::InterpPart::Text { value: "-".to_string() },
                            crate::expr::InterpPart::Expr {
                                expr: Expr::new(span, ExprNode::Ivar { name: ivar.clone() }),
                            },
                        ],
                    },
                ),
                Ty::Str,
            );
            let unsaved_version = with_ty(
                Expr::new(
                    span,
                    ExprNode::StringInterp {
                        parts: vec![
                            crate::expr::InterpPart::Text {
                                value: format!("{table_name}/new-"),
                            },
                            crate::expr::InterpPart::Expr {
                                expr: Expr::new(span, ExprNode::Ivar { name: ivar }),
                            },
                        ],
                    },
                ),
                Ty::Str,
            );
            with_ty(
                Expr::new(
                    span,
                    ExprNode::If {
                        cond: persisted,
                        then_branch: persisted_version,
                        else_branch: unsaved_version,
                    },
                ),
                Ty::Str,
            )
        }
        None => with_ty(
            Expr::new(
                span,
                ExprNode::Send {
                    recv: None,
                    method: Symbol::from("cache_key"),
                    args: Vec::new(),
                    block: None,
                    parenthesized: false,
                },
            ),
            Ty::Str,
        ),
    };
    methods.push(str_method(model, "cache_key_with_version", versioned));
}

/// Rails' `cache_key_with_version` over the model's own `cache_version`:
///
///   version = cache_version
///   version.nil? ? cache_key : "#{cache_key}-#{version}"
///
/// with the synthesized `cache_key` spelled out in the joined arm, as
/// the `updated_at` path does: `persisted? ? "<table>/#{@id}-#{version}"
/// : "<table>/new-#{version}"`, one String rather than the key's and
/// then the joined one, for every element of a cached collection.
fn versioned_by_cache_version(span: Span, table_name: &str, persisted: Expr) -> Expr {
    let version = Symbol::from("version");
    let call = |recv: Option<Expr>, method: &str| {
        Expr::new(
            span,
            ExprNode::Send {
                recv,
                method: Symbol::from(method),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        )
    };
    let read = || Expr::new(span, ExprNode::Var { id: VarId(0), name: version.clone() });
    let assign = Expr::new(
        span,
        ExprNode::Assign {
            target: LValue::Var { id: VarId(0), name: version.clone() },
            value: call(Some(Expr::new(span, ExprNode::SelfRef)), "cache_version"),
        },
    );
    let interp = |parts: Vec<crate::expr::InterpPart>| {
        with_ty(Expr::new(span, ExprNode::StringInterp { parts }), Ty::Str)
    };
    let joined = with_ty(
        Expr::new(
            span,
            ExprNode::If {
                cond: persisted,
                then_branch: interp(vec![
                    crate::expr::InterpPart::Text { value: format!("{table_name}/") },
                    crate::expr::InterpPart::Expr {
                        expr: Expr::new(span, ExprNode::Ivar { name: Symbol::from("id") }),
                    },
                    crate::expr::InterpPart::Text { value: "-".to_string() },
                    crate::expr::InterpPart::Expr { expr: read() },
                ]),
                else_branch: interp(vec![
                    crate::expr::InterpPart::Text { value: format!("{table_name}/new-") },
                    crate::expr::InterpPart::Expr { expr: read() },
                ]),
            },
        ),
        Ty::Str,
    );
    let pick = with_ty(
        Expr::new(
            span,
            ExprNode::If {
                cond: call(Some(read()), "nil?"),
                then_branch: with_ty(call(None, "cache_key"), Ty::Str),
                else_branch: joined,
            },
        ),
        Ty::Str,
    );
    seq(vec![assign, pick])
}

/// A no-arg instance method returning String — the shape both cache-key
/// methods share.
fn str_method(model: &Model, name: &str, body: Expr) -> MethodDef {
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from(name),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body,
        signature: Some(fn_sig(vec![], Ty::Str)),
        effects: EffectSet::default(),
        enclosing_class: Some(model.name.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// `belongs_to :message, touch: true` → the parent's `updated_at` is
/// stamped on four of this record's hooks:
///
///   def after_create
///     __touch_message = message
///     __touch_message.touch_later unless __touch_message.nil?
///   end
///
/// and the same in `after_update`, `after_destroy` and `after_touch`.
/// That is Rails' own registration set (`Builder::BelongsTo
/// .add_touch_callbacks`), and `after_touch` is the one that matters
/// most here: it is what makes the cascade transitive, so campfire's
/// Boost → Message → Room chain moves all three rows. `Base#touch`
/// fires it (runtime/ruby/active_record/base.rb).
///
/// THE LOCAL IS NOT A CONVENIENCE. The belongs_to reader is the
/// row-LOADING one and its signature is `Target | nil` whatever
/// `optional:` says, so a bare `message.touch unless message.nil?`
/// would issue the SELECT twice and read as a nilable receiver at the
/// call. Binding once and guarding the local is the shape
/// `attached.rs` already uses for the same reason.
///
/// Rails guards the update hook with `if: :saved_changes?` and skips
/// the touch when nothing actually changed. The update hook here asks
/// `_wrote_on_update?`: the ruby-family runtime skips an update with
/// nothing pending and answers from `saved_changes`; a strict target's
/// `save` writes the whole row every time and answers true.
fn push_belongs_to_touches(methods: &mut Vec<MethodDef>, model: &Model) {
    for assoc in model.declared_associations() {
        let crate::dialect::Association::BelongsTo { name, touch: Some(touch), .. } = assoc else {
            continue;
        };
        let span = Span::synthetic();
        let local = Symbol::from(format!("__touch_{}", name.as_str()));
        let read_local =
            || Expr::new(span, ExprNode::Var { id: VarId(0), name: local.clone() });

        let bind = Expr::new(
            span,
            ExprNode::Assign {
                target: LValue::Var { id: VarId(0), name: local.clone() },
                value: Expr::new(
                    span,
                    ExprNode::Send {
                        recv: None,
                        method: name.clone(),
                        args: vec![],
                        block: None,
                        parenthesized: false,
                    },
                ),
            },
        );

        let mut guarded = Vec::new();
        // `touch: :last_message_at` stamps that column ALONGSIDE
        // `updated_at`. Written through the column WRITER and with
        // `ActiveSupport.db_now` for the same two reasons `column_ops`
        // spells it that way: the writer is what formats a temporal
        // value for storage, and `db_now` is the single clock the
        // `touch` below stamps `updated_at` from, so both columns
        // carry one instant and `travel_to` moves both.
        if let Touch::Column(col) = touch {
            guarded.push(Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(read_local()),
                    method: Symbol::from(format!("{}=", col.as_str())),
                    args: vec![Expr::new(
                        span,
                        ExprNode::Send {
                            recv: Some(Expr::new(
                                span,
                                ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] },
                            )),
                            method: Symbol::from("db_now"),
                            args: vec![],
                            block: None,
                            parenthesized: false,
                        },
                    )],
                    block: None,
                    parenthesized: false,
                },
            ));
        }
        // A stamped column has to reach the row with the timestamp, so
        // that form finishes with `touch_written`, at once.
        // The bare form is Rails' `touch_later`: inside the save's
        // transaction the parent is stamped once, just before COMMIT,
        // however many of this record's hooks (and its siblings') asked
        // (runtime/ruby/active_record/connection.rb); outside one, and on
        // a strict target (base.rb), it is `touch`, which writes
        // `updated_at` alone, as Rails' does.
        let (finish, args) = match touch {
            Touch::Column(col) => ("touch_written_for_child", vec![crate::lower::column_ops::column_names(span, std::slice::from_ref(col))]),
            _ => ("touch_later", vec![]),
        };
        guarded.push(Expr::new(
            span,
            ExprNode::Send {
                recv: Some(read_local()),
                method: Symbol::from(finish),
                args,
                block: None,
                parenthesized: false,
            },
        ));

        let stmt = Expr::new(
            span,
            ExprNode::If {
                cond: Expr::new(
                    span,
                    ExprNode::Send {
                        recv: Some(read_local()),
                        method: Symbol::from("nil?"),
                        args: vec![],
                        block: None,
                        parenthesized: false,
                    },
                ),
                then_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
                else_branch: seq(guarded),
            },
        );

        for hook in ["after_create", "after_update", "after_destroy", "after_touch"] {
            let body = seq(vec![bind.clone(), stmt.clone()]);
            let body = if hook == "after_update" {
                Expr::new(
                    span,
                    ExprNode::If {
                        cond: Expr::new(
                            span,
                            ExprNode::Send {
                                recv: None,
                                method: Symbol::from("_wrote_on_update?"),
                                args: vec![],
                                block: None,
                                parenthesized: false,
                            },
                        ),
                        then_branch: body,
                        else_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
                    },
                )
            } else {
                body
            };
            fold_into_or_push(methods, model, hook, body);
        }
    }
}

/// `belongs_to :board, counter_cache: true` (or `:custom_count`) → updates the
/// parent table's counter column on `after_create`, `after_destroy`, and
/// `after_update` (when the foreign key changed) via `Target.update_counters`.
fn push_belongs_to_counter_caches(
    methods: &mut Vec<MethodDef>,
    model: &Model,
    runtime_relation: super::RuntimeRelation,
) {
    if runtime_relation != super::RuntimeRelation::Present {
        return;
    }
    for (idx, assoc) in model.associations().enumerate() {
        let crate::dialect::Association::BelongsTo {
            name,
            target,
            foreign_key,
            foreign_type,
            polymorphic,
            polymorphic_targets,
            primary_key,
            counter_cache: Some(cc),
            ..
        } = assoc
        else {
            continue;
        };
        if *polymorphic && polymorphic_targets.is_empty() {
            continue;
        }
        let span = Span::synthetic();
        let counter_col = match cc {
            crate::dialect::CounterCache::Default => {
                Symbol::from(format!("{}_count", crate::naming::rails_table_name(model.name.0.as_str())))
            }
            crate::dialect::CounterCache::Column(col) => col.clone(),
        };
        let target_const = |cid: &crate::ident::ClassId| {
            let path: Vec<Symbol> = cid
                .0
                .as_str()
                .trim_start_matches("::")
                .split("::")
                .filter(|s| !s.is_empty())
                .map(Symbol::from)
                .collect();
            Expr::new(span, ExprNode::Const { path })
        };
        let target_update_call = |cid: &crate::ident::ClassId, id_var: Expr, delta: i64| {
            if let Some(pk) = primary_key {
                let where_hash = Expr::new(
                    span,
                    ExprNode::Hash {
                        entries: vec![(
                            Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: pk.clone() } }),
                            id_var,
                        )],
                        kwargs: false,
                    },
                );
                let rel = Expr::new(
                    span,
                    ExprNode::Send {
                        // Not `Target.where`: its default scope would leave out the parent it hides, which Rails still counts.
                        recv: Some(Expr::new(
                            span,
                            ExprNode::Send {
                                recv: Some(target_const(cid)),
                                method: Symbol::from("unscoped"),
                                args: Vec::new(),
                                block: None,
                                parenthesized: false,
                            },
                        )),
                        method: Symbol::from("where"),
                        args: vec![where_hash],
                        block: None,
                        parenthesized: true,
                    },
                );
                let column = format!("\"{}\"", counter_col.as_str().replace('"', "\"\""));
                let sign = if delta >= 0 { '+' } else { '-' };
                let sql_expr = format!("{column} = COALESCE({column}, 0) {sign} {}", delta.abs());
                Expr::new(
                    span,
                    ExprNode::Send {
                        recv: Some(rel),
                        method: Symbol::from("update_all"),
                        args: vec![Expr::new(span, ExprNode::Lit { value: Literal::Str { value: sql_expr } })],
                        block: None,
                        parenthesized: true,
                    },
                )
            } else {
                let counters_hash = Expr::new(
                    span,
                    ExprNode::Hash {
                        entries: vec![(
                            Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: counter_col.clone() } }),
                            Expr::new(span, ExprNode::Lit { value: Literal::Int { value: delta } }),
                        )],
                        kwargs: false,
                    },
                );
                Expr::new(
                    span,
                    ExprNode::Send {
                        recv: Some(target_const(cid)),
                        method: Symbol::from("update_counters"),
                        args: vec![id_var, counters_hash],
                        block: None,
                        parenthesized: true,
                    },
                )
            }
        };
        let non_blank_id_cond = |tmp_var: &dyn Fn() -> Expr| {
            let not_nil = Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(Expr::new(
                        span,
                        ExprNode::Send {
                            recv: Some(tmp_var()),
                            method: Symbol::from("nil?"),
                            args: Vec::new(),
                            block: None,
                            parenthesized: false,
                        },
                    )),
                    method: Symbol::from("!"),
                    args: Vec::new(),
                    block: None,
                    parenthesized: false,
                },
            );
            let not_zero = Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(tmp_var()),
                    method: Symbol::from("!="),
                    args: vec![Expr::new(span, ExprNode::Lit { value: Literal::Int { value: 0 } })],
                    block: None,
                    parenthesized: false,
                },
            );
            Expr::new(
                span,
                ExprNode::BoolOp {
                    op: crate::expr::BoolOpKind::And,
                    surface: crate::expr::BoolOpSurface::Symbol,
                    left: not_nil,
                    right: not_zero,
                },
            )
        };
        let fk_ivar = || Expr::new(span, ExprNode::Ivar { name: foreign_key.clone() });
        let saved_change_call = |col: &Symbol| {
            Expr::new(
                span,
                ExprNode::Send {
                    recv: None,
                    method: Symbol::from("saved_change_to_attribute?"),
                    args: vec![Expr::new(
                        span,
                        ExprNode::Lit { value: Literal::Str { value: col.as_str().to_string() } },
                    )],
                    block: None,
                    parenthesized: true,
                },
            )
        };
        let prev_attr_call = |col: &Symbol| {
            Expr::new(
                span,
                ExprNode::Send {
                    recv: None,
                    method: Symbol::from("attribute_previously_was"),
                    args: vec![Expr::new(
                        span,
                        ExprNode::Lit { value: Literal::Str { value: col.as_str().to_string() } },
                    )],
                    block: None,
                    parenthesized: true,
                },
            )
        };

        if *polymorphic {
            let type_col = foreign_type
                .clone()
                .unwrap_or_else(|| Symbol::from(format!("{}_type", name.as_str())));
            let type_ivar = || Expr::new(span, ExprNode::Ivar { name: type_col.clone() });
            let poly_delta_call = |type_expr: Expr, id_expr: Expr, delta: i64, tag: &str| {
                let id_tmp = Symbol::from(format!("__cc_id_{idx}_{tag}"));
                let type_tmp = Symbol::from(format!("__cc_type_{idx}_{tag}"));
                let id_var = || Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: id_tmp.clone() });
                let type_var = || Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: type_tmp.clone() });
                let bind_id = Expr::new(
                    span,
                    ExprNode::Assign {
                        target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: id_tmp.clone() },
                        value: id_expr,
                    },
                );
                let bind_type = Expr::new(
                    span,
                    ExprNode::Assign {
                        target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: type_tmp.clone() },
                        value: type_expr,
                    },
                );
                let mut dispatch = Expr::new(span, ExprNode::Lit { value: Literal::Nil });
                for t in polymorphic_targets.iter().rev() {
                    let eq = Expr::new(
                        span,
                        ExprNode::Send {
                            recv: Some(type_var()),
                            method: Symbol::from("=="),
                            args: vec![Expr::new(span, ExprNode::Lit { value: Literal::Str { value: t.0.as_str().to_string() } })],
                            block: None,
                            parenthesized: false,
                        },
                    );
                    dispatch = Expr::new(
                        span,
                        ExprNode::If {
                            cond: eq,
                            then_branch: target_update_call(t, id_var(), delta),
                            else_branch: dispatch,
                        },
                    );
                }
                seq(vec![
                    bind_id,
                    bind_type,
                    Expr::new(
                        span,
                        ExprNode::If {
                            cond: non_blank_id_cond(&id_var),
                            then_branch: dispatch,
                            else_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
                        },
                    ),
                ])
            };
            fold_into_or_push(methods, model, "after_create", poly_delta_call(type_ivar(), fk_ivar(), 1, "c"));
            fold_into_or_push(methods, model, "after_destroy", poly_delta_call(type_ivar(), fk_ivar(), -1, "d"));
            let changed = Expr::new(
                span,
                ExprNode::BoolOp {
                    op: crate::expr::BoolOpKind::Or,
                    surface: crate::expr::BoolOpSurface::Symbol,
                    left: saved_change_call(foreign_key),
                    right: saved_change_call(&type_col),
                },
            );
            let update_body = Expr::new(
                span,
                ExprNode::If {
                    cond: changed,
                    then_branch: seq(vec![
                        poly_delta_call(prev_attr_call(&type_col), prev_attr_call(foreign_key), -1, "u_old"),
                        poly_delta_call(type_ivar(), fk_ivar(), 1, "u_new"),
                    ]),
                    else_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
                },
            );
            fold_into_or_push(methods, model, "after_update", update_body);
        } else {
            let delta_call = |id_expr: Expr, delta: i64, tag: &str| {
                let tmp = Symbol::from(format!("__cc_id_{idx}_{tag}"));
                let tmp_var = || Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: tmp.clone() });
                let bind = Expr::new(
                    span,
                    ExprNode::Assign {
                        target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: tmp.clone() },
                        value: id_expr,
                    },
                );
                seq(vec![
                    bind,
                    Expr::new(
                        span,
                        ExprNode::If {
                            cond: non_blank_id_cond(&tmp_var),
                            then_branch: target_update_call(target, tmp_var(), delta),
                            else_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
                        },
                    ),
                ])
            };
            fold_into_or_push(methods, model, "after_create", delta_call(fk_ivar(), 1, "c"));
            fold_into_or_push(methods, model, "after_destroy", delta_call(fk_ivar(), -1, "d"));
            let update_body = Expr::new(
                span,
                ExprNode::If {
                    cond: saved_change_call(foreign_key),
                    then_branch: seq(vec![
                        delta_call(prev_attr_call(foreign_key), -1, "u_old"),
                        delta_call(fk_ivar(), 1, "u_new"),
                    ]),
                    else_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
                },
            );
            fold_into_or_push(methods, model, "after_update", update_body);
        }
    }
}

/// Lifecycle hook names that appear as block-form Unknown items. Names
/// not in this set fall through to plain Unknown (they're future
/// lowerer or emit work). Includes the `_commit` variants Rails sugar
/// adds beyond the raw `after_commit` hook in `CallbackHook`, plus
/// `after_initialize` (fires on construction AND hydration — the
/// runtime hook call is appended by `synth_initialize` / the
/// hydration factories when a model declares it). The concern-items
/// ingest asks `block_callback_shape`, which reads this list.
pub(super) const BLOCK_CALLBACK_HOOKS: &[&str] = &[
    "after_initialize",
    "before_validation",
    "after_validation",
    "before_save",
    "after_save",
    "before_create",
    "after_create",
    "before_update",
    "after_update",
    "before_destroy",
    "after_destroy",
    "after_commit",
    "after_rollback",
    "after_create_commit",
    "after_update_commit",
    "after_destroy_commit",
    "after_save_commit",
    "after_touch",
];

fn names_dependent(assoc: &crate::dialect::Association) -> bool {
    use crate::dialect::{Association, Dependent};
    matches!(assoc, Association::HasMany { dependent, .. } | Association::HasOne { dependent, .. } if !matches!(dependent, Dependent::None))
}

/// Lower lifecycle callbacks — both the symbol-form declarations
/// ingest recognized (`ModelBodyItem::Callback`, e.g. `before_save
/// :check_session_token`) and the block-form ones that surface as
/// Unknown items — into `def <hook>` overrides of the runtime Base's
/// no-op hooks. One body walk so declaration order is preserved
/// across both forms when they target the same hook.
pub(super) fn push_callback_methods(
    methods: &mut Vec<MethodDef>,
    model: &Model,
    stems: &crate::lower::view_to_library::PartialStems,
    through_joins: &super::associations::ThroughJoins,
    runtime_relation: super::RuntimeRelation,
) {
    // AHEAD of the declared callbacks: Rails registers the
    // `belongs_to … default:` callback when the association is
    // declared, and campfire declares its associations above its
    // callbacks. A user callback that reads `creator` therefore sees
    // the default already applied, which is the order that matters.
    push_belongs_to_defaults(methods, model);
    push_belongs_to_touches(methods, model);
    push_belongs_to_counter_caches(methods, model, runtime_relation);
    for (at, item) in model.body.iter().enumerate() {
        match item {
            ModelBodyItem::Association { assoc, .. } => {
                // Not at the last declaration, nor by this one's option: Rails adds the callback at the first `dependent:`, and it asks the last.
                if !names_dependent(assoc) || model.body[..at].iter().any(|earlier| {
                    matches!(earlier, ModelBodyItem::Association { assoc: other, .. } if other.name() == assoc.name() && names_dependent(other))
                }) {
                    continue;
                }
                let Some((span, last)) = model.spanned_associations().find(|(_, a)| a.name() == assoc.name()) else { continue };
                if let Some(stmt) = super::associations::dependent_destroy_stmt(
                    methods,
                    model,
                    last,
                    span,
                    through_joins,
                    runtime_relation,
                ) {
                    let stmt = match model.dependent_guards.get(assoc.name()) {
                        Some(guard) => Expr::new(span, ExprNode::If { cond: guard.clone(), then_branch: stmt, else_branch: super::nil_lit() }),
                        None => stmt,
                    };
                    fold_into_or_push(methods, model, "before_destroy", stmt);
                }
            }
            ModelBodyItem::Callback { callback, .. } => {
                push_symbol_callback(methods, model, callback, item.span());
                for on in &callback.also_on {
                    let one = crate::dialect::Callback { on: Some(*on), also_on: Vec::new(), ..callback.clone() };
                    push_symbol_callback(methods, model, &one, item.span());
                }
            }
            ModelBodyItem::Unknown { expr, .. } => {
                push_block_callback(methods, model, expr, stems, runtime_relation);
            }
            _ => {}
        }
    }
}

/// Symbol-form callback → self-calls folded into the hook override.
/// `on:` restrictions lower structurally: `after_commit ..., on:
/// :create` targets the runtime's `after_create_commit` hook, and
/// validation hooks get a `new_record?` guard (accurate at validation
/// time — the insert hasn't happened yet). `if:`/`unless:` conditions
/// wrap the body in the guard they name. Ingest already rejected every
/// (hook, on) pair this match doesn't cover.
fn push_symbol_callback(
    methods: &mut Vec<MethodDef>,
    model: &Model,
    cb: &crate::dialect::Callback,
    span: Span,
) {
    use crate::dialect::{CallbackHook as Hook, CallbackOn as On};

    let hook_name = match (cb.hook, cb.on) {
        (Hook::AfterCommit, Some(On::Create)) => "after_create_commit",
        (Hook::AfterCommit, Some(On::Update)) => "after_update_commit",
        (Hook::AfterCommit, Some(On::Destroy)) => "after_destroy_commit",
        (hook, _) => hook_method_name(hook),
    };
    let self_call = |name: &Symbol| {
        Expr::new(
            span,
            ExprNode::Send {
                recv: None,
                method: name.clone(),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        )
    };

    // `if:` / `unless:` — a target runs only when the condition holds,
    // exactly as Rails. The condition was already negated for `unless:`
    // at ingest. Rails registers each target of `before_save :a, :b,
    // if: :c` as its own callback with the condition, so it is asked
    // again before each target: one that changes it skips the next.
    let guarded = |call: Expr| match &cb.condition {
        Some(cond) => Expr::new(
            span,
            ExprNode::If {
                cond: cond.clone(),
                then_branch: seq(vec![call]),
                else_branch: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
            },
        ),
        None => call,
    };
    let wrap_target = |target: &Symbol| -> Option<Expr> {
        let call = guarded(self_call(target));
        if matches!(cb.hook, Hook::BeforeValidation | Hook::AfterValidation) && cb.on.is_some() {
            // Validations never run on destroy; ingest rejects this.
            let on = cb.on?;
            guard_validation_on(model, call, on, span)
        } else {
            Some(call)
        }
    };
    if cb.prepend {
        // ActiveSupport prepends each target in turn (`filters.each { |f| prepend(f) }`),
        // so `before_destroy :a, :b, prepend: true` runs `:b`, then `:a`, then existing hooks.
        for target in &cb.targets {
            let Some(stmt) = wrap_target(target) else { return };
            fold_into_or_push_at(methods, model, hook_name, stmt, true, Some(fn_sig(vec![], Ty::Nil)));
        }
        return;
    }
    let mut body = match cb.targets.as_slice() {
        [only] => guarded(self_call(only)),
        targets => seq(targets.iter().map(|t| guarded(self_call(t))).collect()),
    };
    if matches!(cb.hook, Hook::BeforeValidation | Hook::AfterValidation) && cb.on.is_some() {
        // Validations never run on destroy; ingest rejects this.
        let Some(on) = cb.on else { return };
        let Some(guarded) = guard_validation_on(model, body, on, span) else { return };
        body = guarded;
    }
    for hook in lifecycle_hooks(hook_name) {
        if model.commit_callbacks_reversed && is_transaction_hook(hook) && cb.targets.len() > 1 {
            // Not the declaration as one unit: Rails registers each target as its own callback, so the reverse runs them backwards too.
            for target in &cb.targets {
                fold_callback(methods, model, hook, guarded(self_call(target)));
            }
            continue;
        }
        fold_callback(methods, model, hook, body.clone());
    }
}

/// The class in a helper name, one to one: `Admin_Post` and `Admin::Post` (or `AdminPost`) must not share a helper,
/// or the subclass's would replace the one its parent's hook calls.
fn callback_owner_tag(class: &str) -> String {
    let mut out = String::new();
    let mut chars = class.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '_' => out.push_str("__"),
            ':' if chars.peek() == Some(&':') => {
                chars.next();
                out.push_str("_0");
            }
            c if c.is_ascii_uppercase() => {
                out.push('_');
                out.push(c.to_ascii_lowercase());
            }
            c => out.push(c),
        }
    }
    out
}

/// A block's `next`, which leaves the block, is the `return` of the method it becomes; not one of a loop or inner block.
fn next_as_return(e: &mut Expr) {
    match &*e.node {
        ExprNode::Lambda { .. } | ExprNode::While { .. } => {}
        ExprNode::Next { value } => {
            let value = value.clone().unwrap_or_else(|| Expr::new(e.span, ExprNode::Lit { value: Literal::Nil }));
            *e = Expr::new(e.span, ExprNode::Return { value });
        }
        _ => e.node.for_each_child_mut(&mut next_as_return),
    }
}

fn is_transaction_hook(hook: &str) -> bool {
    matches!(hook, "after_create_commit" | "after_update_commit" | "after_destroy_commit" | "after_rollback")
}

/// `fold_into_or_push`, except that a model whose transaction callbacks run in reverse declared order takes each new one
/// AHEAD of those already folded.
fn fold_callback(methods: &mut Vec<MethodDef>, model: &Model, hook: &str, call: Expr) {
    if !(model.commit_callbacks_reversed && is_transaction_hook(hook)) {
        return fold_into_or_push(methods, model, hook, call);
    }
    let name = Symbol::from(hook);
    let Some(existing) = methods.iter_mut().find(|m| m.name == name) else {
        return fold_into_or_push(methods, model, hook, call);
    };
    let mut stmts = match &*call.node {
        ExprNode::Seq { exprs } => exprs.clone(),
        _ => vec![call],
    };
    match &*existing.body.node {
        ExprNode::Seq { exprs } => stmts.extend(exprs.iter().cloned()),
        _ => stmts.push(existing.body.clone()),
    }
    existing.body = seq(stmts);
}

// Not the runtime's `after_commit`/`after_save_commit`: it fires them after every lifecycle hook, out of Rails' declared order.
pub(crate) fn lifecycle_hooks(hook_name: &str) -> Vec<&str> {
    match hook_name {
        "after_commit" => vec!["after_create_commit", "after_update_commit", "after_destroy_commit"],
        "after_save_commit" => vec!["after_create_commit", "after_update_commit"],
        other => vec![other],
    }
}

/// Whether `class` or an ancestor among `models` overrides the runtime hook `hook` with its callbacks.
pub(crate) fn model_chain_defines_hook(models: &[Model], class: &crate::ident::ClassId, hook: &str) -> bool {
    let mut at = Some(class);
    while let Some(id) = at {
        let Some(model) = models.iter().find(|m| &m.name == id) else { return false };
        let mut methods: Vec<MethodDef> = Vec::new();
        super::push_broadcasts_methods(&mut methods, model, &Default::default());
        crate::lower::secure_token::push_secure_token_methods(&mut methods, model);
        push_callback_methods(
            &mut methods,
            model,
            &Default::default(),
            &Default::default(),
            super::RuntimeRelation::Present,
        );
        if methods.iter().chain(model.methods()).any(|m| m.name.as_str() == hook) {
            return true;
        }
        at = model.parent.as_ref();
    }
    false
}

/// The hooks the runtime fires, which a subclass's override has to chain to its parent's with `super`.
pub(super) const RUNTIME_CALLBACK_HOOKS: &[&str] = &[
    "after_initialize",
    "before_validation",
    "after_validation",
    "before_save",
    "after_save",
    "before_create",
    "after_create",
    "before_update",
    "after_update",
    "before_destroy",
    "after_destroy",
    "after_commit",
    "after_rollback",
    "after_create_commit",
    "after_update_commit",
    "after_destroy_commit",
    "after_save_commit",
    "after_touch",
];

/// `super()` ahead of a hook a parent also defines: Rails runs a parent's callbacks before the child's, and an override alone dropped them.
pub(super) fn chain_parent_hooks(methods: &mut [MethodDef], reversed: bool, parent_defines: impl Fn(&Symbol) -> bool) {
    for method in methods.iter_mut() {
        if method.receiver != MethodReceiver::Instance
            || !method.name_span.is_synthetic()
            || !RUNTIME_CALLBACK_HOOKS.contains(&method.name.as_str())
            || !parent_defines(&method.name)
        {
            continue;
        }
        let call = Expr::new(Span::synthetic(), ExprNode::Super { args: Some(Vec::new()), block: None });
        let mut stmts = match &*method.body.node {
            ExprNode::Seq { exprs } => exprs.clone(),
            _ => vec![method.body.clone()],
        };
        if reversed && is_transaction_hook(method.name.as_str()) {
            // Not ahead of the body: the parent's, declared first, run last in reverse order.
            stmts.push(call);
        } else {
            stmts.insert(0, call);
        }
        method.body = seq(stmts);
    }
}

/// A class with validations and no superclass: `create` and `update` are contexts it is given, and not what a missing one
/// stands for, whatever it answers to `persisted?`. Not a subclass: its chain may end in a gem's record this cannot see.
pub(super) fn is_active_model_only(model: &Model) -> bool {
    model.parent.is_none()
}

/// Wrap a validation-hook body in the `persisted?` guard its `on:`
/// restriction lowers to — accurate at validation time, since the
/// insert hasn't happened yet. `on: :destroy` has no reading here
/// (validations never run on destroy) and returns None: drop the
/// callback rather than run it in the wrong circumstances.
fn guard_validation_on(
    model: &Model,
    body: Expr,
    on: crate::dialect::CallbackOn,
    span: Span,
) -> Option<Expr> {
    use crate::dialect::CallbackOn as On;

    // Not `persisted?` outside Active Record: the context is the one `valid?` was given, or none.
    if is_active_model_only(model) {
        let context = match on {
            On::Create => "create",
            On::Update => "update",
            On::Destroy => return None,
        };
        let read = ExprNode::Send { recv: Some(Expr::new(span, ExprNode::SelfRef)), method: Symbol::from("validation_context"), args: vec![], block: None, parenthesized: false };
        let given = Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from(context) } });
        let cond = ExprNode::Send { recv: Some(Expr::new(span, read)), method: Symbol::from("=="), args: vec![given], block: None, parenthesized: false };
        let nil = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil });
        let mut guarded = Expr::new(span, ExprNode::If { cond: Expr::new(span, cond), then_branch: body, else_branch: nil });
        guarded.inherit_span(span);
        return Some(guarded);
    }

    // `self.persisted?`, not a bare `new_record?`: `persisted?` is
    // synthesized per model on every target, while `new_record?` lives on
    // the runtime Base, which a rust or go struct does not inherit (rust
    // read the bare call as a free `new_record_pred()`, go as a missing
    // `self.NewRecord` field). Same spelling as the cache-key marker above.
    let persisted = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(Expr::new(span, ExprNode::SelfRef)),
            method: Symbol::from("persisted?"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let cond = match on {
        On::Create => Expr::new(
            span,
            ExprNode::Send {
                recv: Some(persisted),
                method: Symbol::from("!"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        ),
        On::Update => persisted,
        On::Destroy => return None,
    };
    let mut guarded = Expr::new(
        span,
        ExprNode::If {
            cond,
            then_branch: body,
            else_branch: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
        },
    );
    guarded.inherit_span(span);
    Some(guarded)
}

/// The runtime Base hook method a `CallbackHook` overrides when no
/// `on:` remap applies. Names match the no-op definitions in
/// `runtime/ruby/active_record/base.rb`.
fn hook_method_name(hook: crate::dialect::CallbackHook) -> &'static str {
    use crate::dialect::CallbackHook as Hook;
    match hook {
        Hook::BeforeValidation => "before_validation",
        Hook::AfterValidation => "after_validation",
        Hook::BeforeSave => "before_save",
        Hook::AfterSave => "after_save",
        Hook::BeforeCreate => "before_create",
        Hook::AfterCreate => "after_create",
        Hook::BeforeUpdate => "before_update",
        Hook::AfterUpdate => "after_update",
        Hook::BeforeDestroy => "before_destroy",
        Hook::AfterDestroy => "after_destroy",
        Hook::AfterCommit => "after_commit",
        Hook::AfterSaveCommit => "after_save_commit",
        Hook::AfterRollback => "after_rollback",
        Hook::AfterInitialize => "after_initialize",
        Hook::AfterTouch => "after_touch",
    }
}

/// Parsed shape of a block-form or lambda-argument lifecycle callback
/// (`before_save -> { … }, if: -> { … }`, `after_commit on: %i[create update] do … end`).
pub(crate) struct BlockCallbackShape<'a> {
    pub callback: &'a Expr,
    pub hook_name: &'static str,
    pub on: Option<crate::dialect::CallbackOn>,
    pub condition: Option<Expr>,
    pub prepend: bool,
}

#[derive(Clone, Copy)]
enum BlockCallbackOn {
    Single(crate::dialect::CallbackOn),
    SaveCommit,
    AllCommit,
}

fn block_callback_on_value(value: &Expr, hook: &str) -> Option<BlockCallbackOn> {
    use crate::dialect::CallbackOn as On;
    match &*value.node {
        ExprNode::Lit { value: Literal::Sym { value } } => match value.as_str() {
            "create" => Some(BlockCallbackOn::Single(On::Create)),
            "update" => Some(BlockCallbackOn::Single(On::Update)),
            "destroy" => Some(BlockCallbackOn::Single(On::Destroy)),
            _ => None,
        },
        ExprNode::Array { elements, .. } if hook == "after_commit" && !elements.is_empty() => {
            let mut names = Vec::with_capacity(elements.len());
            for e in elements {
                let ExprNode::Lit { value: Literal::Sym { value } } = &*e.node else { return None };
                names.push(value.as_str());
            }
            names.sort();
            names.dedup();
            match names.as_slice() {
                ["create", "destroy", "update"] => Some(BlockCallbackOn::AllCommit),
                ["create", "update"] => Some(BlockCallbackOn::SaveCommit),
                ["create"] => Some(BlockCallbackOn::Single(On::Create)),
                ["update"] => Some(BlockCallbackOn::Single(On::Update)),
                ["destroy"] => Some(BlockCallbackOn::Single(On::Destroy)),
                _ => None,
            }
        }
        _ => None,
    }
}

fn block_callback_condition_expr(value: &Expr) -> Option<Expr> {
    fn has_escape_or_jump(e: &Expr, bound: &mut Vec<Symbol>, record: Option<&Symbol>) -> bool {
        match &*e.node {
            ExprNode::Return { .. }
            | ExprNode::Next { .. }
            | ExprNode::Break { .. }
            | ExprNode::Redo
            | ExprNode::Retry => return true,
            ExprNode::Var { name, .. } => return !bound.iter().any(|b| b == name),
            ExprNode::Defined { operand } => {
                // `defined?(r)` evaluates to `"local-variable"` in the parameterized
                // lambda (vs `"self"` if rewritten to `self`, or `nil` if left as `r`),
                // so decline bare record-parameter `defined?` and still inspect the
                // operand for outer-local captures (`defined?(outer)`).
                if let Some(rec) = record
                    && matches!(&*operand.node, ExprNode::Var { name, .. } if name == rec)
                {
                    return true;
                }
                return has_escape_or_jump(operand, bound, record);
            }
            ExprNode::Send { recv: None, method, args, block: None, .. }
                if method.as_str() == "defined?" && args.len() == 1 =>
            {
                let operand = &args[0];
                if let Some(rec) = record
                    && matches!(&*operand.node, ExprNode::Var { name, .. } if name == rec)
                {
                    return true;
                }
                return has_escape_or_jump(operand, bound, record);
            }
            ExprNode::Assign { target: LValue::Var { .. }, .. }
            | ExprNode::OpAssign { target: LValue::Var { .. }, .. } => return true,
            ExprNode::MultiAssign { targets, .. }
                if targets.iter().any(|t| matches!(t, LValue::Var { .. })) =>
            {
                return true;
            }
            ExprNode::BeginRescue { rescues, .. }
                if rescues.iter().any(|r| r.binding.is_some()) =>
            {
                return true;
            }
            ExprNode::CaseMatch { .. }
            | ExprNode::MatchPredicate { .. }
            | ExprNode::MatchRequired { .. }
            | ExprNode::Let { .. } => return true,
            ExprNode::Lambda {
                params,
                extra_params,
                rest_param,
                block_param,
                block_locals,
                body,
                ..
            } => {
                for p in extra_params {
                    if let Some(d) = &p.default
                        && has_escape_or_jump(d, bound, record)
                    {
                        return true;
                    }
                }
                let mark = bound.len();
                bound.extend(params.iter().cloned());
                bound.extend(extra_params.iter().map(|p| p.name.clone()));
                if let Some(r) = rest_param {
                    bound.push(r.clone());
                }
                if let Some(b) = block_param {
                    bound.push(b.clone());
                }
                bound.extend(block_locals.iter().cloned());
                let shadowed = record.is_some_and(|rec| bound[mark..].iter().any(|b| b == rec));
                let inner_record = if shadowed { None } else { record };
                let bad = has_escape_or_jump(body, bound, inner_record);
                bound.truncate(mark);
                return bad;
            }
            _ => {}
        }
        let mut bad = false;
        e.node.for_each_child(&mut |c| {
            if !bad && has_escape_or_jump(c, bound, record) {
                bad = true;
            }
        });
        bad
    }
    match &*value.node {
        ExprNode::Lit { value: Literal::Sym { value: method } } => Some(Expr::new(
            value.span,
            ExprNode::Send {
                recv: None,
                method: method.clone(),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        )),
        ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. }
            if extra_params.is_empty() =>
        {
            match params.as_slice() {
                [] => {
                    let mut bound = Vec::new();
                    (!has_escape_or_jump(body, &mut bound, None)).then(|| body.clone())
                }
                [record] if !rebinds(body, record) => {
                    let mut bound = vec![record.clone()];
                    (!has_escape_or_jump(body, &mut bound, Some(record)))
                        .then(|| record_as_self(body, record))
                }
                _ => None,
            }
        }
        ExprNode::Send { recv: None, method, args, block: Some(block), .. }
            if args.is_empty() && matches!(method.as_str(), "lambda" | "proc") =>
        {
            block_callback_condition_expr(block)
        }
        _ => None,
    }
}

fn block_callback_options(
    arg: &Expr,
    hook: &str,
) -> Option<(Option<BlockCallbackOn>, Option<Expr>, bool)> {
    let ExprNode::Hash { entries, .. } = &*arg.node else { return None };
    let mut on: Option<BlockCallbackOn> = None;
    let mut if_cond: Option<Expr> = None;
    let mut unless_cond: Option<Expr> = None;
    let mut prepend = false;
    for (k, v) in entries {
        let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else { return None };
        match key.as_str() {
            "on" => {
                if on.is_some() {
                    return None;
                }
                on = Some(block_callback_on_value(v, hook)?);
            }
            "if" => {
                if if_cond.is_some() {
                    return None;
                }
                if_cond = Some(block_callback_condition_expr(v)?);
            }
            "unless" => {
                if unless_cond.is_some() {
                    return None;
                }
                unless_cond = Some(block_callback_condition_expr(v)?);
            }
            "prepend" => {
                let ExprNode::Lit { value: Literal::Bool { value: flag } } = &*v.node else {
                    return None;
                };
                if *flag
                    && !matches!(
                        hook,
                        "before_validation"
                            | "before_save"
                            | "before_create"
                            | "before_update"
                            | "before_destroy"
                    )
                {
                    return None;
                }
                prepend = *flag;
            }
            _ => return None,
        }
    }
    let negate = |c: Expr| {
        let span = c.span;
        Expr::new(
            span,
            ExprNode::Send {
                recv: Some(c),
                method: Symbol::from("!"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        )
    };
    let condition = match (if_cond, unless_cond) {
        (None, None) => None,
        (Some(c), None) => Some(c),
        (None, Some(c)) => Some(negate(c)),
        (Some(a), Some(b)) => Some(Expr::new(
            a.span,
            ExprNode::BoolOp {
                op: crate::expr::BoolOpKind::And,
                surface: crate::expr::BoolOpSurface::Symbol,
                left: a,
                right: negate(b),
            },
        )),
    };
    Some((on, condition, prepend))
}

/// Rails means the same thing by both of these, and so does this —
///
/// ```text
/// after_create_commit { room.receive(self) }      # a BLOCK
/// after_create_commit -> { room.receive(self) }   # a lambda ARG
/// ```
///
/// — campfire's `Message` writes the second, and for three sessions
/// this function matched only the first, so `room.receive(self)` never
/// ran and every message's push was silently skipped.
///
/// THE FOUR LINES WERE NEVER THE PROBLEM. Folding the lambda form used
/// to take the campfire suite from 154 passing to ZERO: `receive`
/// reaches `push_later`, whose `Room::PushMessageJob.perform_later`
/// ran INLINE, so every message a FIXTURE loads ran
/// `Room::MessagePusher`, whose `Push::Subscription.joins(user:
/// :memberships)` is a nested join the association registry cannot
/// resolve and which RAISES rather than answer the wrong rows. Rails'
/// own tests never reach it because their adapter is `:test`, which
/// enqueues without running. That divergence landed first
/// (`lower::job_class_side`'s adapter gate + `ActiveJob::ENQUEUE_ONLY`),
/// and with it in place this widening is what it always looked like.
///
/// A lambda WITH PARAMETERS (`->(record) { … }`) still declines: Rails
/// `instance_exec`s the zero-arity form, so `self` is the record, but
/// passes the record as an ARGUMENT to the other and leaves `self` as
/// the declaring context. Two different bindings, and only one of them
/// is the shape this splices into a hook method body.
/// Can a block callback's extra parameters be bound from their defaults
/// alone? True for a block without them, and for one whose parameters are
/// all optional (`|key: 7|`, `|x = 1|`): `Proc#arity` is 0, so Rails'
/// `ActiveSupport::Callbacks` `instance_exec`s it with no argument and
/// every default applies. A keyword rest, or a required parameter beside
/// them, changes the arity or the binding and is declined.
pub(super) fn block_defaults_bindable(block: &Expr) -> bool {
    match &*block.node {
        ExprNode::Lambda { params, rest_param, extra_params, body, .. } => {
            // Rails runs a one-parameter block with the record as both `self` and its argument
            if let [record] = params.as_slice() {
                return rest_param.is_none() && extra_params.is_empty() && !rebinds(body, record);
            }
            if !params.is_empty() || rest_param.is_some() {
                return false;
            }
            if extra_params.is_empty() {
                return true;
            }
            // A default may read an earlier parameter (`|a: 1, b: a|`),
            // which the hook binds first; a local of the enclosing
            // scope (`|key: prefix|`) has no binding inside the hook.
            let mut bound: Vec<&Symbol> = Vec::new();
            extra_params.iter().all(|p| {
                let ok = !p.rest
                    && p.default.as_ref().is_some_and(|d| reads_only(d, &bound));
                bound.push(&p.name);
                ok
            })
        }
        _ => false,
    }
}

/// The block-form / lambda-argument callback `push_block_callback`
/// lowers, as (callback lambda, hook name, `on:` restriction), or `None`
/// when it declines the shape. `model_to_library`'s unlowered-DSL report
/// claims a callback exactly when this answers `Some`, so the two cannot
/// disagree about which callbacks become hooks.
pub(crate) fn block_callback_shape(
    expr: &Expr,
) -> Option<BlockCallbackShape<'_>> {
    let ExprNode::Send { recv: None, method, args, block, .. } = &*expr.node else {
        return None;
    };
    let hook = method.as_str();
    let &hook_static = BLOCK_CALLBACK_HOOKS.iter().find(|&&h| h == hook)?;
    // The callback body is a BLOCK or a LAMBDA ARGUMENT (see the
    // doc comment). Either way what follows it is the option hash,
    // so both spellings share one option parse below.
    let (callback, opt_args): (&Expr, &[Expr]) = match (block.as_ref(), &args[..]) {
        // A block declaring optional/keyword parameters binds names
        // the spliced hook body has none for, unless every one has a
        // default: Rails runs an arity-0 block with `instance_exec`
        // and no argument, so `before_save { |key: 7| … }` sees
        // `key == 7` (bound below). Anything else stays dynamic.
        (Some(b), _) if !block_defaults_bindable(b) => return None,
        (Some(b), rest) => (b, rest),
        (None, [first, rest @ ..]) if matches!(
            &*first.node,
            ExprNode::Lambda { params, rest_param, extra_params, .. }
                if params.is_empty() && rest_param.is_none() && extra_params.is_empty()
        ) => {
            (first, rest)
        }
        _ => return None,
    };
    let (parsed_on, condition, prepend) = match opt_args {
        [] => (None, None, false),
        [opts] => block_callback_options(opts, hook)?,
        _ => return None,
    };
    // Same structural lowering as the symbol form: after_commit
    // retargets the per-lifecycle hook, validation hooks keep
    // their name and gain a `new_record?` guard below. Rails
    // doesn't accept `on:` on the remaining hooks.
    let (hook_name, on) = match (hook_static, parsed_on) {
        (h, None) => (h, None),
        ("after_commit", Some(BlockCallbackOn::AllCommit)) => ("after_commit", None),
        ("after_commit", Some(BlockCallbackOn::SaveCommit)) => ("after_save_commit", None),
        ("after_commit", Some(BlockCallbackOn::Single(crate::dialect::CallbackOn::Create))) => {
            ("after_create_commit", Some(crate::dialect::CallbackOn::Create))
        }
        ("after_commit", Some(BlockCallbackOn::Single(crate::dialect::CallbackOn::Update))) => {
            ("after_update_commit", Some(crate::dialect::CallbackOn::Update))
        }
        ("after_commit", Some(BlockCallbackOn::Single(crate::dialect::CallbackOn::Destroy))) => {
            ("after_destroy_commit", Some(crate::dialect::CallbackOn::Destroy))
        }
        ("before_validation" | "after_validation", Some(BlockCallbackOn::Single(on))) => (hook_static, Some(on)),
        _ => return None,
    };
    Some(BlockCallbackShape { callback, hook_name, on, condition, prepend })
}

/// Whether a nested block or lambda binds `name` again.
fn rebinds(expr: &Expr, name: &Symbol) -> bool {
    crate::lower::rebinds_local(expr, name.as_str())
}

/// The body with each read of the record parameter as `self`.
fn record_as_self(body: &Expr, record: &Symbol) -> Expr {
    fn swap(e: &mut Expr, record: &Symbol) {
        match &mut *e.node {
            ExprNode::Var { name, .. } if name == record => {
                *e.node = ExprNode::SelfRef;
            }
            ExprNode::Defined { operand } => swap(operand, record),
            _ => e.node.for_each_child_mut(&mut |c| swap(c, record)),
        }
    }
    let mut out = body.clone();
    swap(&mut out, record);
    out
}

/// Does `expr` read no local but those in `bound`? (A nested lambda's
/// own parameters are locals it binds itself.)
fn reads_only(expr: &Expr, bound: &[&Symbol]) -> bool {
    match &*expr.node {
        ExprNode::Var { name, .. } => bound.contains(&name),
        ExprNode::Lambda { .. } => false,
        _ => {
            let mut ok = true;
            expr.node.for_each_child(&mut |c| ok = ok && reads_only(c, bound));
            ok
        }
    }
}

pub(crate) fn collect_local_names(expr: &Expr, names: &mut crate::det::HashSet<Symbol>) {
    match &*expr.node {
        ExprNode::Var { name, .. } => {
            names.insert(name.clone());
        }
        ExprNode::Assign { target: LValue::Var { name, .. }, .. } => {
            names.insert(name.clone());
        }
        ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => {
            names.insert(name.clone());
        }
        ExprNode::MultiAssign { targets, .. } => {
            names.extend(targets.iter().filter_map(|target| match target {
                LValue::Var { name, .. } => Some(name.clone()),
                _ => None,
            }));
        }
        ExprNode::Lambda { params, rest_param, extra_params, block_param, .. } => {
            names.extend(params.iter().cloned());
            names.extend(rest_param.iter().cloned());
            names.extend(extra_params.iter().map(|p| p.name.clone()));
            names.extend(block_param.iter().cloned());
        }
        _ => {}
    }
    expr.node.for_each_child(&mut |child| collect_local_names(child, names));
}

fn fresh_callback_local(
    span: Span,
    index: usize,
    occupied: &mut crate::det::HashSet<Symbol>,
) -> Symbol {
    let base = format!("__roundhouse_callback_{}_{}", span.start, index);
    let mut suffix = 0;
    loop {
        let name = Symbol::from(format!("{base}_{suffix}"));
        if occupied.insert(name.clone()) {
            return name;
        }
        suffix += 1;
    }
}

/// Rename callback-local references while respecting nested lambda bindings.
/// Unshadowed nested lambdas deliberately follow the renamed outer binding so
/// each folded callback closure retains its own value.
fn rename_callback_locals(expr: &mut Expr, renames: &crate::det::HashMap<Symbol, Symbol>) {
    match &mut *expr.node {
        ExprNode::Var { name, .. } => {
            if let Some(replacement) = renames.get(name) {
                *name = replacement.clone();
            }
        }
        ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => {
            if let LValue::Var { name, .. } = target {
                if let Some(replacement) = renames.get(name) {
                    *name = replacement.clone();
                }
            }
            expr.node.for_each_child_mut(&mut |child| rename_callback_locals(child, renames));
        }
        ExprNode::MultiAssign { targets, .. } => {
            for target in targets {
                if let LValue::Var { name, .. } = target {
                    if let Some(replacement) = renames.get(name) {
                        *name = replacement.clone();
                    }
                }
            }
            expr.node.for_each_child_mut(&mut |child| rename_callback_locals(child, renames));
        }
        ExprNode::Lambda { params, rest_param, extra_params, block_param, body, .. } => {
            let visible: crate::det::HashMap<Symbol, Symbol> = renames
                .iter()
                .filter(|(name, _)| {
                    !params.contains(name)
                        && rest_param.as_ref() != Some(name)
                        && !extra_params.iter().any(|p| &p.name == *name)
                        && block_param.as_ref() != Some(name)
                })
                .map(|(name, replacement)| (name.clone(), replacement.clone()))
                .collect();
            for param in extra_params {
                if let Some(default) = &mut param.default {
                    rename_callback_locals(default, &visible);
                }
            }
            rename_callback_locals(body, &visible);
        }
        _ => expr.node.for_each_child_mut(&mut |child| rename_callback_locals(child, renames)),
    }
}

fn push_block_callback(
    methods: &mut Vec<MethodDef>,
    model: &Model,
    expr: &Expr,
    stems: &crate::lower::view_to_library::PartialStems,
    runtime_relation: super::RuntimeRelation,
) {
    {
        let Some(BlockCallbackShape { callback, hook_name, on, condition, prepend }) = block_callback_shape(expr) else {
            return;
        };
        let hook = match &*expr.node {
            ExprNode::Send { method, .. } => method.as_str(),
            _ => return,
        };
        let ExprNode::Lambda { body: lambda_body, extra_params, params, .. } = &*callback.node else {
            return;
        };
        let record_body;
        let lambda_body = match params.as_slice() {
            [record] => {
                record_body = record_as_self(lambda_body, record);
                &record_body
            }
            _ => lambda_body,
        };
        // `|key: 7, x = 1|` (see `block_defaults_bindable`): bind each
        // default as a local ahead of the body.
        let lambda_body = if extra_params.is_empty() {
            lambda_body.clone()
        } else {
            let mut occupied = crate::det::HashSet::default();
            for method in methods.iter() {
                occupied.extend(method.params.iter().map(|p| p.name.clone()));
                if let Some(param) = &method.block_param {
                    occupied.insert(param.name.clone());
                }
                collect_local_names(&method.body, &mut occupied);
            }
            collect_local_names(lambda_body, &mut occupied);
            for param in extra_params {
                occupied.insert(param.name.clone());
                if let Some(default) = &param.default {
                    collect_local_names(default, &mut occupied);
                }
            }
            let renames: crate::det::HashMap<Symbol, Symbol> = extra_params
                .iter()
                .enumerate()
                .map(|(index, param)| {
                    (
                        param.name.clone(),
                        fresh_callback_local(expr.span, index, &mut occupied),
                    )
                })
                .collect();
            let mut body = lambda_body.clone();
            rename_callback_locals(&mut body, &renames);
            let mut stmts: Vec<Expr> = extra_params
                .iter()
                .filter_map(|p| {
                    p.default.as_ref().map(|d| {
                        let mut default = d.clone();
                        rename_callback_locals(&mut default, &renames);
                        Expr::new(
                            d.span,
                            ExprNode::Assign {
                                target: LValue::Var {
                                    id: VarId(0),
                                    name: renames[&p.name].clone(),
                                },
                                value: default,
                            },
                        )
                    })
                })
                .collect();
            match &*body.node {
                ExprNode::Seq { exprs } => stmts.extend(exprs.iter().cloned()),
                _ => stmts.push(body),
            }
            seq(stmts)
        };
        let lambda_body = &lambda_body;

        // Translate Rails-API broadcast calls (`assoc.broadcast_replace_to(...)`
        // etc.) inside the block body to spinel-shape `Broadcasts.<action>(...)`
        // calls. Other content passes through unchanged.
        let mut lambda_body = super::broadcasts::rewrite_rails_broadcast_calls(
            lambda_body.clone(),
            model,
            stems,
        );
        // `self.<col> ||= v` on a string column → blank-guarded assign.
        // Rails' new-record attributes are nil, so `||=` means "set
        // unless set"; a strict target's storage defaults string slots to
        // "" (it assigns every field), which is truthy and
        // would starve the idiom (lobsters' Token concern generates
        // its unique token exactly this way in after_initialize).
        // Blank-on-"" IS the faithful reading of "unset" under the
        // ""-default storage model.
        // Not on the Ruby family, which holds nil there and must keep an assigned "".
        if runtime_relation != super::RuntimeRelation::Present {
            rewrite_column_or_assign(&mut lambda_body, model);
        }
        // The rewrite synthesizes wrapper nodes; whatever it left
        // span-less attributes to the hook declaration. Source subtrees
        // spliced through keep their exact spans.
        lambda_body.inherit_span(expr.span);

        if let Some(cond) = condition {
            lambda_body = Expr::new(
                expr.span,
                ExprNode::If {
                    cond,
                    then_branch: lambda_body,
                    else_branch: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
                },
            );
        }

        if matches!(hook, "before_validation" | "after_validation") {
            if let Some(on) = on {
                let Some(guarded) = guard_validation_on(model, lambda_body, on, expr.span) else {
                    return;
                };
                lambda_body = guarded;
            }
        }

        let lifecycles = lifecycle_hooks(hook_name);
        if lifecycles.iter().any(|h| is_transaction_hook(h)) {
            // Not inlined into the lifecycle's hook: its locals would meet the other callbacks', and a `return` would skip them.
            let prefix = format!("__commit_callback{}_", callback_owner_tag(model.name.0.as_str()));
            let mut lambda_body = lambda_body;
            next_as_return(&mut lambda_body);
            // Not a count of the prefix: a method the model writes may already hold the next number.
            let name = (0..)
                .map(|n| Symbol::from(format!("{prefix}{n}")))
                .find(|name| !methods.iter().any(|m| &m.name == name))
                .expect("an unused helper name");
            methods.push(MethodDef {
                visibility: crate::dialect::MethodVisibility::Public,
                unsupported_formals: None,
                has_anonymous_block: false,
                name_span: crate::span::Span::synthetic(),
                name: name.clone(),
                receiver: MethodReceiver::Instance,
                params: Vec::new(),
                body: lambda_body,
                // Not left to inference: its value is never read, and a strict target typed it from a tail that
                // answers nothing (Go returned `Broadcasts_replace(…)`, a func with no value).
                signature: Some(fn_sig(vec![], Ty::Nil)),
                effects: EffectSet::default(),
                enclosing_class: Some(model.name.0.clone()),
                kind: AccessorKind::Method,
                is_async: false,
                mutates_self: false,
                block_param: None,
            });
            for hook in lifecycles {
                // Not receiverless: the method is synthesized here, after the index a strict emitter reads a bare
                // call's owner from (Rust wrote `__commit_callback_comment_0()` with no `self.`).
                let call = Expr::new(
                    expr.span,
                    ExprNode::Send {
                        recv: Some(Expr::new(expr.span, ExprNode::SelfRef)),
                        method: name.clone(),
                        args: vec![],
                        block: None,
                        parenthesized: false,
                    },
                );
                fold_callback(methods, model, hook, call);
            }
            return;
        }
        fold_into_or_push_at(methods, model, hook_name, lambda_body, prepend, None);
    }
}

/// The column `ingest::app::key_composite_tables` keyed a composite table
/// on: it was declared by the model, a reopen of it, or a model ancestor.
fn composite_key(table: Option<&crate::schema::Table>) -> Option<Symbol> {
    let table = table.filter(|t| !t.primary_key_columns.is_empty())?;
    table.columns.iter().find(|c| c.primary_key).map(|c| c.name.clone())
}
