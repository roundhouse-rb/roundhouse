//! Query options for the route helpers' `.rbs` (#1652), read off the emitted calls and not the source's: a lowered view can lose a type, and the `to_s` with it.

use std::cell::RefCell;
use std::collections::BTreeMap;

use crate::App;
use crate::dialect::{LibraryClass, LibraryFunction};
use crate::emit::EmittedFile;
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;
use crate::span::{FileId, Span};
use crate::ty::{ParamKind, Ty};

#[derive(Default)]
struct Seen {
    args: BTreeMap<Symbol, Vec<(Symbol, Ty, Span)>>,
    helpers: Vec<LibraryFunction>,
}

thread_local! {
    static SEEN: RefCell<Option<Seen>> = const { RefCell::new(None) };
}

pub(crate) fn covering_calls<T>(app: &App, emit: impl FnOnce() -> T) -> (T, Option<EmittedFile>) {
    let previous = SEEN.replace(Some(Seen::default()));
    let out = emit();
    let seen = SEEN.replace(previous).unwrap_or_default();
    (out, sidecar(app, seen))
}

pub(super) fn note_classes(lcs: &[LibraryClass]) {
    note(lcs.iter().flat_map(|lc| lc.methods()).map(|m| &m.body));
}

pub(super) fn note_helpers(funcs: &[LibraryFunction]) {
    note(funcs.iter().map(|f| &f.body));
    SEEN.with_borrow_mut(|seen| {
        if let Some(seen) = seen {
            seen.helpers = funcs.to_vec();
        }
    });
}

fn note<'a>(bodies: impl Iterator<Item = &'a Expr>) {
    fn walk(e: &Expr, seen: &mut Seen) {
        if let ExprNode::Send { recv: Some(recv), method, args, .. } = &*e.node
            && method.as_str().ends_with("_path")
            && matches!(&*recv.node, ExprNode::Const { path } if path.last().is_some_and(|name| name.as_str() == "RouteHelpers"))
        {
            // Not the segments: their projection (`article.id`) is left untyped, and `string_segment_demand` reads them.
            if let Some(ExprNode::Hash { entries, kwargs: true }) = args.last().map(|a| &*a.node) {
                let to = seen.args.entry(method.clone()).or_default();
                for (key, value) in entries {
                    if let ExprNode::Lit { value: Literal::Sym { value: key } } = &*key.node {
                        to.push((key.clone(), passed(value), value.span));
                    }
                }
            }
        }
        e.node.for_each_child(&mut |c| walk(c, seen));
    }
    SEEN.with_borrow_mut(|seen| {
        if let Some(seen) = seen {
            bodies.for_each(|body| walk(body, seen));
        }
    });
}

fn passed(value: &Expr) -> Ty {
    let both = |a: &Expr, b: &Expr| crate::analyze::union_of(passed(a), passed(b));
    // Not by the type alone: a test's projection writes its `to_s` and `id` without one.
    match (&*value.node, &value.ty) {
        (ExprNode::Array { elements, .. }, _) => {
            let elem = elements.iter().map(passed).reduce(crate::analyze::union_of).unwrap_or(Ty::Bottom);
            Ty::Array { elem: elem.into() }
        }
        (_, Some(ty)) if !ty.has_unknown_arm() => ty.clone(),
        (ExprNode::BoolOp { left, right, .. }, _) => both(left, right),
        (ExprNode::If { then_branch, else_branch, .. }, _) => both(then_branch, else_branch),
        // Not untyped: a request sends text, or the Array or Hash the helper cannot write.
        (ExprNode::Send { recv: Some(recv), method, args, .. }, _) if is_request_params(recv) => match (method.as_str(), args.as_slice()) {
            ("[]" | "dig", _) | ("fetch", [_]) => Ty::Str,
            ("fetch", [_, default]) => crate::analyze::union_of(Ty::Str, passed(default)),
            _ => Ty::Untyped,
        },
        (ExprNode::Send { recv: Some(_), method, args, .. }, _) if args.is_empty() && matches!(method.as_str(), "to_s" | "to_param") => Ty::Str,
        (ExprNode::Send { recv: Some(_), method, args, .. }, _) if args.is_empty() && method.as_str() == "id" => Ty::Int,
        (_, ty) => ty.clone().unwrap_or(Ty::Untyped),
    }
}

fn is_request_params(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Ivar { name } => name.as_str() == "params",
        ExprNode::Send { method, args, .. } if method.as_str() == "params" => args.is_empty(),
        ExprNode::Send { recv: Some(recv), method, .. } => method.as_str() == "[]" && is_request_params(recv),
        _ => false,
    }
}

fn sidecar(app: &App, seen: Seen) -> Option<EmittedFile> {
    let Seen { args, mut helpers } = seen;
    let mut analyzed: Option<crate::det::HashMap<Span, Ty>> = None;
    let mut changed = false;
    for f in &mut helpers {
        let (Some(args), Some(Ty::Fn(signature))) = (args.get(&f.name), &mut f.signature) else { continue };
        let mut params = signature.params.to_vec();
        for (key, ty, span) in args {
            let Some(param) = params.iter_mut().find(|p| p.name == *key && matches!(p.kind, ParamKind::Keyword { .. })) else { continue };
            let passed = if ty.has_unknown_arm() && span.file != FileId(0) {
                analyzed.get_or_insert_with(|| analyzed_types(app)).get(span).unwrap_or(ty)
            } else {
                ty
            };
            if let Some(wider) = widened(&param.ty, passed) {
                param.ty = wider.into();
                changed = true;
            }
        }
        signature.params = params.into();
    }
    changed.then(|| super::library::emit_rbs_sidecar_from_funcs(&helpers, std::path::Path::new("app/route_helpers.rb")))
}

fn analyzed_types(app: &App) -> crate::det::HashMap<Span, Ty> {
    fn walk(e: &Expr, out: &mut crate::det::HashMap<Span, Ty>) {
        if let ExprNode::Send { method, args, .. } = &*e.node
            && (method.as_str().ends_with("_path") || method.as_str().ends_with("_url"))
        {
            if let Some(ExprNode::Hash { entries, kwargs: true }) = args.last().map(|a| &*a.node) {
                out.extend(entries.iter().filter_map(|(_, value)| Some((value.span, value.ty.clone()?))));
            }
        }
        e.node.for_each_child(&mut |c| walk(c, out));
    }
    let mut out = crate::det::HashMap::default();
    crate::lower::routes_to_library::for_each_route_call_site(app, &mut |body| walk(body, &mut out));
    out
}

fn widened(declared: &Ty, passed: &Ty) -> Option<Ty> {
    if let (Ty::Array { elem: declared }, Ty::Array { elem: passed }) = (declared.peel_nilable(), passed) {
        let list = Ty::Array { elem: widened(declared, passed)?.into() };
        return Some(crate::analyze::union_of(list, Ty::Nil));
    }
    // Not an Array or Hash under a scalar's key: the helper writes its `to_s`, which is reported, and Spinel's refusal is all that stops it.
    let container = |t: &Ty| matches!(t, Ty::Array { .. } | Ty::Hash { .. } | Ty::Tuple { .. });
    if covers(declared, passed) || container(passed) || matches!(passed, Ty::Union { variants } if variants.iter().any(container)) {
        return None;
    }
    Some(if passed.has_unknown_arm() { Ty::Untyped } else { crate::analyze::union_of(declared.clone(), passed.clone()) })
}

fn covers(declared: &Ty, passed: &Ty) -> bool {
    match (declared, passed) {
        (Ty::Untyped, _) | (_, Ty::Bottom) => true,
        (_, Ty::Union { variants }) => variants.iter().all(|t| covers(declared, t)),
        (Ty::Union { variants }, _) => variants.iter().any(|t| covers(t, passed)),
        _ => declared == passed,
    }
}
