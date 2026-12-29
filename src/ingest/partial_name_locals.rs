//! `<%= render top %>` in a partial whose callers hand it the partial's name (`render "shared/box", top: "shelves/head"`).
//! Where every caller writes the name out, or nil, the render is a choice between those partials, each rendered as if it
//! were written there.

use crate::app::App;
use crate::dialect::{ControllerBodyItem, ModelBodyItem};
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::{Symbol, VarId};
use crate::span::Span;

pub(super) fn expand(app: &mut App) {
    let mut found: Vec<(usize, Symbol, Vec<String>)> = Vec::new();
    for (at, view) in app.views.iter().enumerate() {
        if !view.name.as_str().rsplit('/').next().is_some_and(|base| base.starts_with('_')) {
            continue;
        }
        let mut locals = Vec::new();
        rendered_locals(&view.body, &mut locals);
        // Not a local the partial writes itself, nor a method a helper answers, nor the record `object:` and `collection:` give.
        let record = view.name.as_str().rsplit('/').next().unwrap_or_default().trim_start_matches('_');
        let helper = |local: &Symbol| app.library_classes.iter().any(|lc| lc.name.0.as_str().ends_with("Helper") && lc.methods().any(|m| m.name == *local));
        locals.retain(|local| local.as_str() != record && !assigns(&view.body, local) && !helper(local));
        for local in locals {
            let declared = view.strict_locals.iter().flatten().find(|param| param.name == local).and_then(|param| param.default.as_ref());
            if let Some(names) = handed_names(app, view.name.as_str(), &local, declared) {
                found.push((at, local, names));
            }
        }
    }
    for (at, local, names) in found {
        rewrite(&mut app.views[at].body, &local, &names);
    }
}

/// `x` of `render x`, a bare name.
fn rendered(e: &Expr) -> Option<&Symbol> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*e.node else { return None };
    let [arg] = args.as_slice() else { return None };
    match (method.as_str(), &*arg.node) {
        ("render", ExprNode::Send { recv: None, method: name, args, block: None, .. }) if args.is_empty() => Some(name),
        ("render", ExprNode::Var { name, .. }) => Some(name),
        _ => None,
    }
}

fn rendered_locals(e: &Expr, out: &mut Vec<Symbol>) {
    if let Some(name) = appended(e).and_then(rendered)
        && !out.contains(name)
    {
        out.push(name.clone());
    }
    e.node.for_each_child(&mut |c| rendered_locals(c, out));
}

/// What `_buf = _buf + (x).to_s` shows.
fn appended(e: &Expr) -> Option<&Expr> {
    let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &*e.node else { return None };
    let ExprNode::Send { recv: Some(_), method, args, .. } = &*value.node else { return None };
    if name.as_str() != "_buf" || method.as_str() != "+" {
        return None;
    }
    let shown = args.first()?;
    match &*shown.node {
        ExprNode::Send { recv: Some(inner), method, args, block: None, .. } if method.as_str() == "to_s" && args.is_empty() => Some(inner),
        _ => Some(shown),
    }
}

fn assigns(e: &Expr, local: &Symbol) -> bool {
    let names = |target: &LValue| matches!(target, LValue::Var { name, .. } if name == local);
    let mut found = match &*e.node {
        ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => names(target),
        ExprNode::MultiAssign { targets, .. } => targets.iter().any(names),
        ExprNode::Lambda { .. } => crate::lower::nested_hidden_id::binds(e, local),
        // Whatever its pattern binds.
        ExprNode::MatchRequired { .. } | ExprNode::CaseMatch { .. } | ExprNode::MatchPredicate { .. } => true,
        _ => false,
    };
    e.node.for_each_child(&mut |c| found |= assigns(c, local));
    found
}

/// What the renders of a partial hand it under one name.
struct Handed {
    names: Vec<String>,
    /// Whether any hands it something: a partial nothing renders is left alone.
    given: bool,
    /// Whether every one of them is written out.
    known: bool,
}

/// Every name a render of `partial` hands it as `local`, or `None` where one of them is not written out.
fn handed_names(app: &App, partial: &str, local: &Symbol, declared: Option<&Expr>) -> Option<Vec<String>> {
    let mut handed = Handed { names: Vec::new(), given: false, known: true };
    for view in &app.views {
        let dir = view.name.as_str().rsplit_once('/').map(|(dir, _)| dir);
        scan(&view.body, dir, partial, local, &mut handed);
    }
    let mut outside = |body: &Expr| scan(body, None, partial, local, &mut handed);
    for controller in &app.controllers {
        for item in &controller.body {
            match item {
                ControllerBodyItem::Action { action, .. } => outside(&action.body),
                ControllerBodyItem::ClassMethod { method, .. } => outside(&method.body),
                // A `rescue_from` block among them.
                ControllerBodyItem::Unknown { expr, .. } => outside(expr),
                _ => {}
            }
        }
    }
    app.library_classes.iter().flat_map(|lc| lc.methods()).for_each(|m| outside(&m.body));
    for item in app.models.iter().flat_map(|model| &model.body) {
        match item {
            ModelBodyItem::Method { method, .. } => outside(&method.body),
            ModelBodyItem::Unknown { expr, .. } => outside(expr),
            _ => {}
        }
    }
    // What a render that leaves it out gets.
    if let Some(default) = declared {
        handed.known &= names_in(default, &mut handed.names);
    }
    (handed.known && handed.given).then_some(handed.names)
}

fn entry<'a>(entries: &'a [(Expr, Expr)], key: &str) -> Option<&'a Expr> {
    // The last of a key written twice, as Ruby keeps.
    entries.iter().rev().find(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == key)).map(|(_, v)| v)
}

fn scan(e: &Expr, dir: Option<&str>, partial: &str, local: &Symbol, handed: &mut Handed) {
    e.node.for_each_child(&mut |c| scan(c, dir, partial, local, handed));
    let ExprNode::Send { method, args, .. } = &*e.node else { return };
    if !matches!(method.as_str(), "render" | "render_to_string") {
        return;
    }
    let hash = |arg: Option<&'_ Expr>| -> Option<Vec<(Expr, Expr)>> {
        match arg.map(|a| &*a.node) {
            Some(ExprNode::Hash { entries, .. }) => Some(entries.clone()),
            _ => None,
        }
    };
    let options = hash(args.first());
    // The partial's name where it is written, and the locals.
    let (name, given) = match &options {
        Some(options) => {
            let Some(name) = entry(options, "partial").or_else(|| entry(options, "layout")) else { return };
            let given = match entry(options, "locals") {
                None => Some(Vec::new()),
                locals => hash(locals),
            };
            (Some(name.clone()), given)
        }
        None => (args.first().cloned(), args.get(1).map_or(Some(Vec::new()), |_| hash(args.get(1)))),
    };
    let named = name.as_ref().and_then(|name| match &*name.node {
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.as_str()),
        _ => None,
    });
    let (target, base) = partial.rsplit_once('/').unwrap_or(("", partial));
    let same = |written: &str| match written.rsplit_once('/') {
        Some((d, n)) => d.trim_start_matches('/') == target && base.strip_prefix('_') == Some(n),
        None => base.strip_prefix('_') == Some(written) && dir == Some(target),
    };
    if named.is_some_and(|written| !same(written)) {
        // A name without a directory may still be this one: Rails looks in the controller's and its ancestors' directories.
        handed.known &= named != base.strip_prefix('_');
        return;
    }
    // `object: x, as: :top` hands it under that name.
    if options.as_ref().and_then(|options| entry(options, "as")).is_some_and(|name| {
        matches!(&*name.node, ExprNode::Lit { value: Literal::Sym { value } } if value == local) || !matches!(&*name.node, ExprNode::Lit { .. })
    }) {
        handed.known = false;
        return;
    }
    let Some(given) = given else {
        // Locals that are not written out may hold any name; a render of something unnamed may be of another partial.
        handed.known &= named.is_none();
        return;
    };
    // Under a String key Rails leaves the local nil, where the lowering of a render reads it.
    if given.iter().any(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Str { value } } if value == local.as_str())) {
        handed.known = false;
        return;
    }
    let splat = given.iter().any(|(k, _)| matches!(&*k.node, ExprNode::KeywordSplat { .. })) || given.iter().any(|(_, v)| matches!(&*v.node, ExprNode::KeywordSplat { .. }));
    match entry(&given, local.as_str()) {
        Some(value) => {
            handed.given = true;
            handed.known &= names_in(value, &mut handed.names);
        }
        None => handed.known &= !(splat && named.is_some()),
    }
}

/// The names `value` may be: written out, nil, or a choice of those. Not one without a directory: Rails looks for that under
/// the controller of the page.
fn names_in(value: &Expr, names: &mut Vec<String>) -> bool {
    match &*value.node {
        ExprNode::Lit { value: Literal::Nil } => true,
        ExprNode::Lit { value: Literal::Str { value } } if value.contains('/') => {
            if !names.contains(value) {
                names.push(value.clone());
            }
            true
        }
        ExprNode::If { then_branch, else_branch, .. } => names_in(then_branch, names) && names_in(else_branch, names),
        _ => false,
    }
}

fn rewrite(e: &mut Expr, local: &Symbol, names: &[String]) {
    if appended(e).and_then(rendered) == Some(local) {
        *e = choice(e, names);
        return;
    }
    e.node.for_each_child_mut(&mut |c| rewrite(c, local, names));
}

fn send(span: Span, recv: Option<Expr>, method: &str, args: Vec<Expr>) -> Expr {
    Expr::new(span, ExprNode::Send { recv, method: Symbol::from(method), args, block: None, parenthesized: true })
}

fn choice(stmt: &Expr, names: &[String]) -> Expr {
    let span = stmt.span;
    let text = |value: &str| Expr::new(span, ExprNode::Lit { value: Literal::Str { value: value.to_string() } });
    let shown = appended(stmt).expect("asked by the caller");
    let ExprNode::Send { args, .. } = &*shown.node else { unreachable!("`rendered` asks for a call") };
    let local = &args[0];
    let buf = || Expr::new(span, ExprNode::Var { id: VarId(0), name: Symbol::from("_buf") });
    // Anything else is the nil a caller hands: no partial, as Rails says.
    let none = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("ArgumentError")] });
    let raised = send(span, None, "raise", vec![none, text("'nil' is not an ActiveModel-compatible object. It must implement #to_partial_path.")]);
    names.iter().rev().fold(raised, |rest, name| {
        let rendered = send(span, Some(send(span, None, "render", vec![text(name)])), "to_s", Vec::new());
        let append = Expr::new(
            span,
            ExprNode::Assign { target: LValue::Var { id: VarId(0), name: Symbol::from("_buf") }, value: send(span, Some(buf()), "+", vec![rendered]) },
        );
        Expr::new(span, ExprNode::If { cond: send(span, Some(local.clone()), "==", vec![text(name)]), then_branch: append, else_branch: rest })
    })
}
