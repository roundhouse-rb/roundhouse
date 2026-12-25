//! `normalizes :email_address, with: ->(e) { e.strip.downcase }` (Rails
//! 7.1) — the declaration the Rails 8 authentication generator puts on
//! every `User`.
//!
//! Rails applies the normalization in two places, and both matter for a
//! sign-in form:
//!
//!   - on assignment: `User.new(email_address: " A@B.C ").email_address`
//!     is `"a@b.c"`, and so is what gets saved;
//!   - to the matching keyword of a finder: `User.find_by(email_address:
//!     " A@B.C ")` finds that row, which is what lets a user sign in with
//!     the capitalization they typed.
//!
//! The lambda becomes one synthesized class method,
//! `Model._normalize_<attr>(value)`, with the lambda's body inlined over
//! `value` and nil passed through (Rails' `apply_to_nil: false`
//! default). The column writer calls it, and the finder rewrite below
//! wraps the keyword's value in it — one copy of the body, and the
//! value expression evaluated once.
//!
//! DIVERGENCE: hydration assigns through the same column writer, so a
//! row loaded from the database is normalized too, where Rails leaves an
//! existing row's value alone until it is reassigned. The two agree for
//! every row written by the app after the declaration.
//!
//! `apply_to_nil: true` drops the nil pass-through: an assigned nil is
//! normalized too (`->(t) { t.to_s }` makes it ""). `normalize_value_for
//! (:attr, value)` on the model (a class method, `self.class.` in an
//! instance method, a scope) is the same call as the column writer's.
//!
//! Not reproduced, and left alone rather than half-applied: a `with:`
//! that is not a one-parameter lambda literal.

use crate::det::HashMap;

use indexmap::IndexMap;

use crate::app::App;
use crate::dialect::{AccessorKind, MethodDef, MethodReceiver, Model, ModelBodyItem, Param};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol, VarId};
use crate::span::Span;
use crate::ty::Ty;

/// The normalizing class method's name for `attr`.
pub(crate) fn normalizer_name(attr: &Symbol) -> Symbol {
    Symbol::from(format!("_normalize_{}", attr.as_str()))
}

/// Every attribute `model` declares a reproducible normalization for,
/// with the lambda's parameter and body, in declaration order (an
/// `IndexMap`: a repeated `normalizes :attr` keeps its first position
/// but the later declaration's body wins, same as a Ruby `Hash`).
pub(crate) fn normalizations(model: &Model) -> IndexMap<Symbol, (Symbol, Expr, bool)> {
    let const_lists = model_const_symbol_lists(model);
    let mut out = IndexMap::new();
    for item in &model.body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let Some((attrs, param, body, apply_to_nil)) = reproducible(expr, &model.name, &const_lists) else { continue };
        for attr in attrs {
            out.insert(attr, (param.clone(), body.clone(), apply_to_nil));
        }
    }
    out
}

/// Resolve a constant path that refers to a constant defined directly on
/// `model_name` (either unqualified `COLUMNS` or qualified `MappingLoop::COLUMNS`
/// after `qualify_constants`).
fn model_const_name<'a>(path: &'a [Symbol], model_name: &ClassId) -> Option<&'a Symbol> {
    if path.len() == 1 {
        return Some(&path[0]);
    }
    let owner_segs: Vec<&str> = model_name.0.as_str().split("::").collect();
    if path.len() == owner_segs.len() + 1
        && path[..owner_segs.len()]
            .iter()
            .zip(owner_segs.iter())
            .all(|(p, o)| p.as_str() == *o)
    {
        return path.last();
    }
    None
}

/// Collect model-body constants initialized to literal arrays of strings/symbols
/// (including `.freeze` and splats of earlier such constants), so
/// `normalizes(*COLUMNS, with: ->(v) { ... })` resolves its attribute list.
fn model_const_symbol_lists(model: &Model) -> HashMap<Symbol, Vec<Symbol>> {
    fn extract_list(expr: &Expr, model_name: &ClassId, known: &HashMap<Symbol, Vec<Symbol>>) -> Option<Vec<Symbol>> {
        match &*expr.node {
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if method.as_str() == "freeze" && args.is_empty() =>
            {
                extract_list(r, model_name, known)
            }
            ExprNode::Const { path } => {
                let name = model_const_name(path, model_name)?;
                known.get(name).cloned()
            }
            ExprNode::Array { elements, .. } => {
                let mut out = Vec::new();
                for el in elements {
                    match &*el.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => out.push(value.clone()),
                        ExprNode::Lit { value: Literal::Str { value } } => out.push(Symbol::from(value.as_str())),
                        ExprNode::Splat { value } => out.extend(extract_list(value, model_name, known)?),
                        _ => return None,
                    }
                }
                Some(out)
            }
            _ => None,
        }
    }
    let mut lists = HashMap::default();
    for item in &model.body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        if let ExprNode::Assign { target: crate::expr::LValue::Const { path }, value } = &*expr.node
            && let Some(cname) = model_const_name(path, &model.name)
            && let Some(syms) = extract_list(value, &model.name, &lists)
        {
            lists.insert(cname.clone(), syms);
        }
    }
    lists
}

/// Is `expr` a `normalizes` call this lowering applies in full: one it
/// reproduces, every attribute of which is a column (the normalizer is
/// generated for columns only)? The model path claims exactly these;
/// any other `normalizes` stays a reported gap.
pub(crate) fn lowers_call(model: &Model, expr: &Expr, is_column: impl Fn(&Symbol) -> bool) -> bool {
    let const_lists = model_const_symbol_lists(model);
    reproducible(expr, &model.name, &const_lists).is_some_and(|(attrs, ..)| !attrs.is_empty() && attrs.iter().all(is_column))
}

/// A `normalizes :a, :b, with: ->(x) { … }, apply_to_nil: <bool>` call
/// with a one-parameter lambda literal and no other option: its
/// attributes, the lambda's parameter and body, and `apply_to_nil`.
fn reproducible(expr: &Expr, model_name: &ClassId, const_lists: &HashMap<Symbol, Vec<Symbol>>) -> Option<(Vec<Symbol>, Symbol, Expr, bool)> {
    let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { return None };
    if method.as_str() != "normalizes" {
        return None;
    }
    let mut attrs = Vec::new();
    let mut with = None;
    let mut apply_to_nil = false;
    for arg in args {
        match &*arg.node {
            ExprNode::Lit { value: Literal::Sym { value } } => attrs.push(value.clone()),
            ExprNode::Lit { value: Literal::Str { value } } => attrs.push(Symbol::from(value.as_str())),
            ExprNode::Splat { value } => match &*value.node {
                ExprNode::Const { path } => {
                    let cname = model_const_name(path, model_name)?;
                    attrs.extend(const_lists.get(cname)?.iter().cloned());
                }
                ExprNode::Array { elements, .. } => {
                    for el in elements {
                        match &*el.node {
                            ExprNode::Lit { value: Literal::Sym { value } } => attrs.push(value.clone()),
                            ExprNode::Lit { value: Literal::Str { value } } => attrs.push(Symbol::from(value.as_str())),
                            _ => return None,
                        }
                    }
                }
                _ => return None,
            },
            ExprNode::Hash { entries, .. } => {
                for (k, v) in entries {
                    let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else { return None };
                    match (key.as_str(), &*v.node) {
                        ("with", ExprNode::Lambda { params, rest_param: None, extra_params, body, .. })
                            if params.len() == 1 && extra_params.is_empty() =>
                        {
                            with = Some((params[0].clone(), body.clone()));
                        }
                        ("apply_to_nil", ExprNode::Lit { value: Literal::Bool { value } }) => apply_to_nil = *value,
                        _ => return None,
                    }
                }
            }
            _ => return None,
        }
    }
    let (param, body) = with?;
    if has_nested_lambda_default_next(&body) {
        return None;
    }
    Some((attrs, param, body, apply_to_nil))
}

/// `Model._normalize_<attr>(value)` for each normalized attribute that
/// is one of the model's columns: `value.nil? ? nil : <body>`, or the
/// body alone under `apply_to_nil: true`. With `cast` (the ruby family),
/// a String or Integer column's value is first cast by its type
/// (`ActiveRecord::Type::String#cast`), as Rails casts before it
/// normalizes: assignment, a finder keyword and `normalize_value_for`
/// all reach it through here. An enum column's value is cast by the enum
/// instead (`enum_input`): the lambda gets the label, whether the write
/// named the label or its stored value.
pub(crate) fn push_normalize_methods(
    methods: &mut Vec<MethodDef>,
    model: &Model,
    columns: &HashMap<Symbol, Ty>,
    cast: bool,
    enum_input: &dyn Fn(&Symbol, Expr, &Symbol) -> Option<(Expr, Expr)>,
) {
    let type_class = |ty: &Ty| match ty {
        Ty::Str => Some("String"),
        Ty::Int => Some("Integer"),
        Ty::Union { variants } => variants.iter().find_map(|v| match v {
            Ty::Str => Some("String"),
            Ty::Int => Some("Integer"),
            _ => None,
        }),
        _ => None,
    };
    for (attr, (param, body, apply_to_nil)) in normalizations(model) {
        let Some(col_ty) = columns.get(&attr) else { continue };
        let name = normalizer_name(&attr);
        if methods.iter().any(|m| m.receiver == MethodReceiver::Class && m.name == name) {
            continue;
        }
        let value = Symbol::from("value");
        let read_value = || synthetic(ExprNode::Var { id: VarId(0), name: value.clone() });
        let send = |recv: Expr, method: &str, args: Vec<Expr>| {
            synthetic(ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block: None, parenthesized: false })
        };
        let lambda_with = |input: Expr| {
            let mut normalized = body.clone();
            if let ExprNode::Var { name: target, .. } = &*input.node {
                rename_param(&mut normalized, &param, target);
            } else {
                crate::lower::case_lambda::subst(&mut normalized, &param, &input);
            }
            next_to_return(&mut normalized);
            normalized
        };
        let nil_lit = || synthetic(ExprNode::Lit { value: Literal::Nil });
        let str_lit = |v: &str| synthetic(ExprNode::Lit { value: Literal::Str { value: v.to_string() } });
        let assign = |name: &Symbol, v: Expr| {
            synthetic(ExprNode::Assign { target: crate::expr::LValue::Var { id: VarId(0), name: name.clone() }, value: v })
        };
        let if_nil = |cond_on: Expr, then_branch: Expr, else_branch: Expr| {
            synthetic(ExprNode::If { cond: send(cond_on, "nil?", vec![]), then_branch, else_branch })
        };
        // The value the lambda sees is cast by the column's type, as Rails
        // casts it; nil stays nil:
        // - a String column's non-nil value goes into a String local
        //   (`true` → "t", `false` → "f", else `to_s`), which keeps what the
        //   lambda calls on it lowered (`squish`). Under `apply_to_nil` the
        //   nil branch runs the lambda on the nil itself.
        // - an Integer column's goes through
        //   `ActiveRecord::Type::Integer.new.cast(value)` (blank is nil).
        let cast_value = Symbol::from("cast_value");
        let read_cast = || synthetic(ExprNode::Var { id: VarId(0), name: cast_value.clone() });
        let stored_value = Symbol::from("stored_value");
        let enum_cast = if cast { enum_input(&attr, read_value(), &stored_value) } else { None };
        let is_enum = enum_cast.is_some();
        let body = match if cast { type_class(col_ty) } else { None } {
            _ if is_enum => {
                let (stored, label) = enum_cast.expect("is_enum");
                let normalized = lambda_with(read_cast());
                let guarded = if apply_to_nil { normalized } else { if_nil(read_cast(), nil_lit(), normalized) };
                synthetic(ExprNode::Seq { exprs: vec![assign(&stored_value, stored), assign(&cast_value, label), guarded] })
            }
            Some("String") => {
                let as_string = synthetic(ExprNode::If {
                    cond: send(read_value(), "==", vec![synthetic(ExprNode::Lit { value: Literal::Bool { value: true } })]),
                    then_branch: str_lit("t"),
                    else_branch: synthetic(ExprNode::If {
                        cond: send(read_value(), "==", vec![synthetic(ExprNode::Lit { value: Literal::Bool { value: false } })]),
                        then_branch: str_lit("f"),
                        else_branch: send(read_value(), "to_s", vec![]),
                    }),
                });
                let present = synthetic(ExprNode::Seq { exprs: vec![assign(&cast_value, as_string), lambda_with(read_cast())] });
                let absent = if apply_to_nil { lambda_with(read_value()) } else { nil_lit() };
                if_nil(read_value(), absent, present)
            }
            Some(type_name) => {
                let type_object = send(
                    synthetic(ExprNode::Const {
                        path: vec![Symbol::from("ActiveRecord"), Symbol::from("Type"), Symbol::from(type_name)],
                    }),
                    "new",
                    vec![],
                );
                let mut cast_call = send(type_object, "cast", vec![read_value()]);
                if let ExprNode::Send { parenthesized, .. } = &mut *cast_call.node {
                    *parenthesized = true;
                }
                let normalized = lambda_with(read_cast());
                let guarded = if apply_to_nil { normalized } else { if_nil(read_cast(), nil_lit(), normalized) };
                synthetic(ExprNode::Seq { exprs: vec![assign(&cast_value, cast_call), guarded] })
            }
            None => {
                let normalized = lambda_with(read_value());
                if apply_to_nil { normalized } else { if_nil(read_value(), nil_lit(), normalized) }
            }
        };
        methods.push(MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: Span::synthetic(),
            name,
            receiver: MethodReceiver::Class,
            params: vec![Param::positional(value.clone())],
            body,
            // An enum's takes a label, a Symbol or a stored value, and answers whatever the lambda does.
            signature: Some(if is_enum {
                super::model_to_library::fn_sig(vec![(value, Ty::Untyped)], Ty::Untyped)
            } else {
                super::model_to_library::fn_sig(vec![(value, col_ty.clone())], col_ty.clone())
            }),
            effects: crate::effect::EffectSet::default(),
            enclosing_class: Some(model.name.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        });
    }
}

/// A finder condition's normalizing class method on an enum column:
/// the stored value, since the condition is compared with the column.
/// `Model._normalize_<attr>` answers what the lambda did, a label.
pub(crate) fn condition_name(attr: &Symbol) -> Symbol {
    Symbol::from(format!("_normalize_{}_condition", attr.as_str()))
}

/// The local an enum writer holds its normalized value in, so the nil
/// check and the cast read one call's answer.
pub(crate) const NORMALIZED_LOCAL: &str = "normalized";

/// The column writer's right-hand side for a normalized attribute:
/// `Model._normalize_<attr>(value)`.
pub(crate) fn normalized_write(model: &Model, attr: &Symbol, value: Expr) -> Option<Expr> {
    if !normalizations(model).contains_key(attr) {
        return None;
    }
    Some(call_normalizer(&model.name, attr, value))
}

pub(crate) fn call_normalizer(model: &ClassId, attr: &Symbol, value: Expr) -> Expr {
    call_named(model, normalizer_name(attr), value)
}

fn call_named(model: &ClassId, method: Symbol, value: Expr) -> Expr {
    // The model's constant, a synthesized class reference: no source span
    // (the value's would make the resolver look for a constant there).
    let mut model_ref = Expr::new(
        Span::synthetic(),
        ExprNode::Const { path: model.0.as_str().split("::").map(Symbol::from).collect() },
    );
    model_ref.decisions |= crate::expr::RESOLVED_CLASS_REF;
    let mut e = Expr::new(
        value.span,
        ExprNode::Send {
            recv: Some(model_ref),
            method,
            args: vec![value.clone()],
            block: None,
            parenthesized: true,
        },
    );
    e.ty = value.ty.clone();
    e
}

/// Finder keywords: `Model.find_by(email_address: v)` (and `find_by!`,
/// `where`, `exists?`, `find_or_create_by`, `find_or_initialize_by`, on
/// the class or a relation over it) normalize `v` the way assignment
/// would. Runs after every pass that synthesizes a `find_by`
/// (`authenticate_by` expands into one).
pub fn apply_normalizes_finder_lowering(app: &mut App, target: crate::build_target::BuildTarget) {
    // Only the attributes `push_normalize_methods` writes a normalizer
    // for: the model's columns. Another one (an `attr_accessor`) has no
    // `_normalize_<attr>` to call.
    let schema = &app.schema;
    let normalized: HashMap<ClassId, Vec<Symbol>> = app
        .models
        .iter()
        .filter_map(|m| {
            let table = schema.tables.get(&m.table.0);
            let attrs: Vec<Symbol> = normalizations(m)
                .into_keys()
                .filter(|a| table.is_some_and(|t| t.columns.iter().any(|c| &c.name == a)))
                .collect();
            (!attrs.is_empty()).then(|| (m.name.clone(), attrs))
        })
        .collect();
    if normalized.is_empty() {
        return;
    }
    // Only the targets whose normalizer answers a label (`push_normalize_methods`' `cast`).
    let enums: HashMap<ClassId, Vec<Symbol>> = if target.has_runtime_relation() {
        app.models.iter().map(|m| (m.name.clone(), m.enums.keys().cloned().collect())).collect()
    } else {
        HashMap::default()
    };
    let mut lists: HashMap<Symbol, Option<ClassId>> = HashMap::default();
    for assoc in app.models.iter().flat_map(|m| m.associations()) {
        if let crate::dialect::Association::HasMany { name, target, .. } = assoc {
            lists
                .entry(name.clone())
                .and_modify(|held| *held = held.take().filter(|held| held == target))
                .or_insert_with(|| Some(target.clone()));
        }
    }
    let runtime_dispatch = matches!(
        target,
        crate::build_target::BuildTarget::Ruby | crate::build_target::BuildTarget::Jruby
    );
    super::for_each_owned_hook_body(app, &mut |owner, body| rewrite(body, &normalized, &enums, &lists, owner, runtime_dispatch));
    super::for_each_test_body(app, &mut |body| rewrite(body, &normalized, &enums, &lists, None, runtime_dispatch));
}

const FINDERS: &[&str] =
    &["find_by", "find_by!", "where", "exists?", "find_or_create_by", "find_or_create_by!", "find_or_initialize_by", "create_or_find_by", "create_or_find_by!"];

fn rewrite(
    e: &mut Expr,
    normalized: &HashMap<ClassId, Vec<Symbol>>,
    enums: &HashMap<ClassId, Vec<Symbol>>,
    lists: &HashMap<Symbol, Option<ClassId>>,
    owner: Option<&ClassId>,
    runtime_dispatch: bool,
) {
    e.node.for_each_child_mut(&mut |c| rewrite(c, normalized, enums, lists, owner, runtime_dispatch));
    if let Some(call) = normalize_value_for(e, normalized, owner) {
        *e = call;
        return;
    }
    let ExprNode::Send { recv: Some(r), method, args, .. } = &mut *e.node else { return };
    if !FINDERS.contains(&method.as_str()) {
        return;
    }
    let class = match r.ty.as_ref() {
        Some(Ty::Class { id, .. }) => id.clone(),
        Some(Ty::Relation { of }) => of.clone(),
        Some(Ty::Array { elem }) if matches!(&**elem, Ty::Class { .. }) => {
            let Ty::Class { id, .. } = &**elem else { return };
            id.clone()
        }
        _ => match &*r.node {
            ExprNode::Const { path } => {
                ClassId(Symbol::from(path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::")))
            }
            // An owner of no known type: every model that has a list of the name has the one kind of record in it.
            ExprNode::Send { recv: Some(_), method, args, block: None, .. }
                if args.is_empty() && matches!(r.ty, None | Some(Ty::Var { .. } | Ty::Untyped)) =>
            {
                let Some(Some(target)) = lists.get(method) else { return };
                target.clone()
            }
            _ => return,
        },
    };
    let Some(attrs) = normalized.get(&class) else { return };
    for arg in args.iter_mut() {
        let ExprNode::Hash { entries, .. } = &mut *arg.node else { continue };
        for (k, v) in entries.iter_mut() {
            let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else { continue };
            if !attrs.contains(key) || is_normalizer_call(v) {
                continue;
            }
            let method = if enums.get(&class).is_some_and(|e| e.contains(key)) { condition_name(key) } else { normalizer_name(key) };
            *v = normalize_condition(&class, &method, v.clone(), runtime_dispatch);
        }
    }
}

/// `normalize_value_for(:attr, value)` on a model that normalizes
/// `attr` — receiver-less or `self.` in its own class methods and
/// scopes, `self.class.` in its instance methods, or the model's
/// constant — as `Model._normalize_<attr>(value)`. Another attribute is
/// left alone (Rails casts it by its type there).
fn normalize_value_for(e: &Expr, normalized: &HashMap<ClassId, Vec<Symbol>>, owner: Option<&ClassId>) -> Option<Expr> {
    let ExprNode::Send { recv, method, args, .. } = &*e.node else { return None };
    if method.as_str() != "normalize_value_for" || args.len() != 2 {
        return None;
    }
    let ExprNode::Lit { value: Literal::Sym { value: attr } } = &*args[0].node else { return None };
    let class = match recv.as_ref().map(|r| &*r.node) {
        None | Some(ExprNode::SelfRef) => owner?.clone(),
        Some(ExprNode::Send { recv: Some(inner), method, args, .. })
            if method.as_str() == "class" && args.is_empty() && matches!(&*inner.node, ExprNode::SelfRef) =>
        {
            owner?.clone()
        }
        Some(ExprNode::Const { path }) => {
            ClassId(Symbol::from(path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::")))
        }
        _ => return None,
    };
    if !normalized.get(&class)?.contains(attr) {
        return None;
    }
    let mut call = call_normalizer(&class, attr, args[1].clone());
    call.span = e.span;
    Some(call)
}

/// Already wrapped — the rewrite must be idempotent, since a body can be
/// visited twice (a concern's copy and its includer's).
/// A finder condition's value as Rails normalizes it: a scalar through
/// the attribute's normalizer, an Array element by element. A nil
/// element stays nil, since a finder never normalizes nil, not even
/// under `apply_to_nil: true` (`where(note: [nil])` is `"note" IS
/// NULL`). Before, the whole Array went to the normalizer, which
/// normalized its `to_s`.
fn normalize_condition(model: &ClassId, method: &Symbol, value: Expr, runtime_dispatch: bool) -> Expr {
    if let ExprNode::Range { begin, end, exclusive } = &*value.node {
        let norm_bound = |b: &Expr| {
            if matches!(&*b.node, ExprNode::Lit { value: Literal::Nil }) || is_normalizer_call(b) {
                b.clone()
            } else {
                call_named(model, method.clone(), b.clone())
            }
        };
        let mut range = Expr::new(
            value.span,
            ExprNode::Range {
                begin: begin.as_ref().map(norm_bound),
                end: end.as_ref().map(norm_bound),
                exclusive: *exclusive,
            },
        );
        range.ty = value.ty.clone();
        return range;
    }
    if let ExprNode::Array { elements, style } = &*value.node
        && !elements.iter().any(|e| matches!(&*e.node, ExprNode::Splat { .. }))
    {
        let elements = elements
            .iter()
            .map(|e| {
                if matches!(&*e.node, ExprNode::Lit { value: Literal::Nil }) || is_normalizer_call(e) {
                    e.clone()
                } else {
                    call_named(model, method.clone(), e.clone())
                }
            })
            .collect();
        let mut array = Expr::new(value.span, ExprNode::Array { elements, style: style.clone() });
        array.ty = value.ty.clone();
        return array;
    }
    let Some(Ty::Array { elem }) = value.ty.clone() else {
        let known_scalar = matches!(
            value.ty.as_ref(),
            Some(Ty::Str | Ty::Int | Ty::Float | Ty::Bool | Ty::Sym | Ty::Date | Ty::Time)
        );
        if runtime_dispatch && !known_scalar {
            let span = value.span;
            let name = Symbol::from("element");
            let read = Expr::new(span, ExprNode::Var { id: VarId(0), name: name.clone() });
            let block = Expr::new(
                span,
                ExprNode::Lambda {
                    extra_params: Vec::new(),
                    params: vec![name],
                    rest_param: None,
                    block_param: None,
                    block_locals: Vec::new(),
                    body: call_named(model, method.clone(), read),
                    block_style: crate::expr::BlockStyle::Brace,
                },
            );
            let ty = value.ty.clone();
            let mut dispatched = Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(Expr::new(
                        span,
                        ExprNode::Const { path: vec![Symbol::from("ActiveRecord"), Symbol::from("Base")] },
                    )),
                    method: Symbol::from("_rh_normalize_condition"),
                    args: vec![value],
                    block: Some(block),
                    parenthesized: true,
                },
            );
            dispatched.ty = ty;
            return dispatched;
        }
        return call_named(model, method.clone(), value);
    };
    // `titles.map { |element| Model._normalize_title(element) }`, with
    // a nil guard when an element can be nil.
    let span = value.span;
    let name = Symbol::from("element");
    let mut read = Expr::new(span, ExprNode::Var { id: VarId(0), name: name.clone() });
    read.ty = Some(elem.as_ref().clone());
    let normalized = call_named(model, method.clone(), read.clone());
    let can_be_nil = match elem.as_ref() {
        Ty::Nil | Ty::Untyped => true,
        Ty::Union { variants } => variants.contains(&Ty::Nil),
        _ => false,
    };
    let body = if can_be_nil {
        let mut nil_check = Expr::new(
            span,
            ExprNode::Send { recv: Some(read), method: Symbol::from("nil?"), args: vec![], block: None, parenthesized: false },
        );
        nil_check.ty = Some(Ty::Bool);
        let mut if_ = Expr::new(
            span,
            ExprNode::If {
                cond: nil_check,
                then_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
                else_branch: normalized,
            },
        );
        if_.ty = Some(elem.as_ref().clone());
        if_
    } else {
        normalized
    };
    let block = Expr::new(
        span,
        ExprNode::Lambda {
            extra_params: Vec::new(),
            params: vec![name],
            rest_param: None,
            block_param: None,
            block_locals: Vec::new(),
            body,
            block_style: crate::expr::BlockStyle::Brace,
        },
    );
    let ty = value.ty.clone();
    let mut map = Expr::new(
        span,
        ExprNode::Send { recv: Some(value), method: Symbol::from("map"), args: vec![], block: Some(block), parenthesized: false },
    );
    map.ty = ty;
    map
}

fn rename_param(e: &mut Expr, param: &Symbol, target: &Symbol) {
    if param == target {
        return;
    }
    fn rename_lvalue(lv: &mut crate::expr::LValue, param: &Symbol, target: &Symbol) {
        match lv {
            crate::expr::LValue::Var { name, .. } if name == param => *name = target.clone(),
            crate::expr::LValue::Attr { recv, .. } => rename_param(recv, param, target),
            crate::expr::LValue::Index { recv, index } => {
                rename_param(recv, param, target);
                rename_param(index, param, target);
            }
            _ => {}
        }
    }
    match &mut *e.node {
        ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, body, .. } => {
            let shadowed = params.contains(param)
                || rest_param.as_ref() == Some(param)
                || extra_params.iter().any(|p| &p.name == param)
                || block_param.as_ref() == Some(param)
                || block_locals.contains(param);
            if !shadowed {
                for p in extra_params.iter_mut() {
                    if let Some(d) = &mut p.default {
                        rename_param(d, param, target);
                    }
                }
                rename_param(body, param, target);
            }
            return;
        }
        ExprNode::Let { name, value, body, .. } => {
            rename_param(value, param, target);
            if name != param {
                rename_param(body, param, target);
            }
            return;
        }
        ExprNode::Var { name, .. } if name == param => {
            *name = target.clone();
            return;
        }
        ExprNode::Assign { target: lv, value } | ExprNode::OpAssign { target: lv, value, .. } => {
            rename_param(value, param, target);
            rename_lvalue(lv, param, target);
            return;
        }
        ExprNode::MultiAssign { targets, value } => {
            rename_param(value, param, target);
            for lv in targets {
                rename_lvalue(lv, param, target);
            }
            return;
        }
        _ => {}
    }
    e.node.for_each_child_mut(&mut |c| rename_param(c, param, target));
}

fn is_normalizer_call(e: &Expr) -> bool {
    matches!(
        &*e.node,
        ExprNode::Send { method, .. }
            if method.as_str().starts_with("_normalize_") || method.as_str() == "_rh_normalize_condition"
    )
}

/// Whether `expr` contains a `next` inside a nested lambda's parameter
/// default that targets the enclosing normalizer lambda. Rewriting such a
/// `next` to `return` would exit the nested lambda rather than the outer
/// normalizer, so `reproducible` declines the declaration as unsupported.
fn has_nested_lambda_default_next(expr: &Expr) -> bool {
    match &*expr.node {
        ExprNode::While { .. } => false,
        ExprNode::Lambda { extra_params, .. } => extra_params
            .iter()
            .any(|p| p.default.as_ref().is_some_and(contains_outer_next)),
        _ => {
            let mut found = false;
            expr.node.for_each_child(&mut |child| {
                if !found && has_nested_lambda_default_next(child) {
                    found = true;
                }
            });
            found
        }
    }
}

fn contains_outer_next(expr: &Expr) -> bool {
    match &*expr.node {
        ExprNode::Next { .. } => true,
        ExprNode::While { .. } => false,
        ExprNode::Lambda { extra_params, .. } => extra_params
            .iter()
            .any(|p| p.default.as_ref().is_some_and(contains_outer_next)),
        _ => {
            let mut found = false;
            expr.node.for_each_child(&mut |child| {
                if !found && contains_outer_next(child) {
                    found = true;
                }
            });
            found
        }
    }
}

/// Rewrite top-level `next` in a `normalizes` lambda body to `return`
/// before inlining it into `def self._normalize_<attr>(value)`: a
/// lambda's own `next` returns from the lambda, whereas inside a `def`
/// without an enclosing block it is a Ruby syntax error (`Invalid next`).
/// Nested lambdas/blocks and `while`/`until` loops (including loop
/// predicates) own their own `next` and are not entered.
fn next_to_return(expr: &mut Expr) {
    match &mut *expr.node {
        ExprNode::Lambda { .. } | ExprNode::While { .. } => {}
        ExprNode::Next { value } => {
            let ret_val = match value.take() {
                Some(mut v) => {
                    next_to_return(&mut v);
                    v
                }
                None => synthetic(ExprNode::Lit { value: Literal::Nil }),
            };
            *expr.node = ExprNode::Return { value: ret_val };
        }
        _ => {
            expr.node.for_each_child_mut(&mut next_to_return);
        }
    }
}

fn synthetic(node: ExprNode) -> Expr {
    Expr::new(Span::synthetic(), node)
}
