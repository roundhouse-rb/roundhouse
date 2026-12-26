//! `render_to_string(html: …)` as the string it answers, where nothing asks whether that string is html-safe.
//!
//! Rails answers a SafeBuffer: `render html:` of it later sends it as it is, and a view writes it unescaped. No runtime
//! marker carries that past a value here, so the call is answered only where every use is in the same action and is
//! either text (interpolated, or the `plain:`, `body:`, `json:` or `xml:` of a render) or the `html:` of a render,
//! which is told so where it stands. Any other use leaves the call as written, for `rewrites` to refuse. The markup a
//! `render_to_string` of a template answers is told the same way to the `html:` it reaches.

use crate::det::HashSet;
use crate::expr::{Expr, ExprNode, InterpPart, LValue, Literal};
use crate::ident::Symbol;
use crate::ty::Ty;

use super::rewrites::{html_escape_call, unwrap_html_safe};

#[derive(Clone, Copy, PartialEq)]
enum Use {
    /// A statement, whose value nobody reads.
    Dropped,
    /// Read for its characters alone.
    Text,
    /// The `html:` of a render.
    Markup,
    Unknown,
}

/// What a String answers of its characters, marked or not.
const ASKS: &[&str] = &["present?", "blank?", "nil?", "empty?", "length", "size", "!"];

#[derive(Default)]
struct Locals {
    /// Assigned a rendered string.
    held: HashSet<Symbol>,
    /// Assigned, or bound, something else too.
    mixed: HashSet<Symbol>,
    /// Read where the html-safe mark could tell.
    seen: HashSet<Symbol>,
}

impl Locals {
    fn holds_markup(&self, name: &Symbol) -> bool {
        self.held.contains(name) && !self.mixed.contains(name)
    }
}

/// `answers`: whether the body's own value is read (a method's, not an action's). `formals`: its parameters, which hold
/// what a caller gave until they are written.
pub(super) fn settle(
    body: &Expr,
    answers: bool,
    formals: &[Symbol],
    module_name: Option<&str>,
    view_ivars: &super::ViewIvarMap,
) -> Option<Expr> {
    let ctx = FormatCtx { module_name, view_ivars };
    if !names_one(body, ctx) {
        return None;
    }
    let mut out = body.clone();
    let mut locals = Locals { mixed: formals.iter().cloned().collect(), ..Default::default() };
    let whole = if answers { Use::Unknown } else { Use::Dropped };
    walk(&mut out, whole, &mut locals, ctx, false);
    walk(&mut out, whole, &mut locals, ctx, true);
    Some(out)
}

#[derive(Clone, Copy)]
struct FormatCtx<'a> {
    module_name: Option<&'a str>,
    view_ivars: &'a super::ViewIvarMap,
}

fn names_one(e: &Expr, ctx: FormatCtx<'_>) -> bool {
    let mut found = rendered(e).is_some() || renders_template(e, ctx);
    e.node.for_each_child(&mut |c| found = found || names_one(c, ctx));
    found
}

fn option_name(key: &Expr) -> &str {
    match &*key.node {
        ExprNode::Lit { value: Literal::Sym { value } } => value.as_str(),
        _ => "",
    }
}

fn lit_name(e: &Expr) -> Option<&str> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.as_str()),
        _ => None,
    }
}

/// `render_to_string` of a template or a partial, whose markup Rails answers html-safe.
fn renders_template(e: &Expr, ctx: FormatCtx<'_>) -> bool {
    let ExprNode::Send { recv: None, method, args, .. } = &*e.node else { return false };
    let html = |v: &Expr| match &*v.node {
        ExprNode::Array { elements, .. } => elements.iter().all(|e| option_name(e) == "html"),
        _ => option_name(v) == "html",
    };
    let given = |arg: &Expr| match &*arg.node {
        ExprNode::Hash { entries, .. } => entries.iter().all(|(key, value)| match option_name(key) {
            "" | "plain" | "body" | "json" | "xml" | "html" => false,
            // A template of another format can answer a plain String (a JSON one does).
            "format" | "formats" => html(value),
            _ => true,
        }),
        ExprNode::Lit { .. } => true,
        _ => false,
    };
    if !(method.as_str() == "render_to_string" && !args.is_empty() && args.iter().all(given)) {
        return false;
    }
    // Check whether an unqualified template target will resolve to a JSON-only
    // jbuilder fallback in `rewrites.rs` (which returns a plain String, not HTML-safe).
    let mut has_explicit_format = false;
    let mut is_partial = false;
    let mut target_name: Option<&str> = args.first().and_then(lit_name);
    for arg in args {
        if let ExprNode::Hash { entries, .. } = &*arg.node {
            for (k, v) in entries {
                match option_name(k) {
                    "format" | "formats" => has_explicit_format = true,
                    "partial" => is_partial = true,
                    "action" | "template" => {
                        if let Some(n) = lit_name(v) {
                            target_name = Some(n);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    if !has_explicit_format && !is_partial && let Some(raw_target) = target_name {
        if raw_target.ends_with(".json") {
            return false;
        }
        let (target_mod, stem) = match raw_target.rsplit_once('/') {
            Some((dir, stem)) => (
                Some(crate::naming::camelize_path(&crate::naming::snake_case(dir))),
                stem,
            ),
            None => (ctx.module_name.map(str::to_string), raw_target),
        };
        if let Some(render_module) = target_mod {
            let html_exists = ctx.view_ivars.contains_key(&(render_module.clone(), stem.to_string()));
            let json_exists = ctx.view_ivars.contains_key(&(render_module, format!("{stem}_json")));
            if !html_exists && json_exists {
                return false;
            }
        }
    }
    true
}

/// The string `render_to_string(html: value)` answers, when the call says nothing else and `value` shows whether Rails escapes it.
fn rendered(e: &Expr) -> Option<Expr> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*e.node else { return None };
    let [options] = args.as_slice() else { return None };
    let ExprNode::Hash { entries, .. } = &*options.node else { return None };
    if method.as_str() != "render_to_string" {
        return None;
    }
    let mut value = None;
    for (key, given) in entries {
        match option_name(key) {
            "html" if value.is_none() => value = Some(given),
            "layout" if matches!(&*given.node, ExprNode::Lit { value: Literal::Nil | Literal::Bool { value: false } }) => {}
            _ => return None,
        }
    }
    let value = value?;
    let is_text = |v: &Expr| {
        matches!(v.ty.as_ref(), Some(Ty::Str)) || matches!(&*v.node, ExprNode::Lit { value: Literal::Str { .. } } | ExprNode::StringInterp { .. })
    };
    let mut text = match unwrap_html_safe(value) {
        Some(marked) if is_text(&marked) => marked,
        Some(_) => return None,
        // Not any String: one a helper or a model's method answers may be html-safe already, which its type does not say.
        None if matches!(&*value.node, ExprNode::Lit { value: Literal::Str { .. } } | ExprNode::StringInterp { .. }) => html_escape_call(value),
        None => return None,
    };
    text.ty = Some(Ty::Str);
    Some(text)
}

/// `value` as text the enclosing `render html:` does not escape.
fn marked(value: Expr) -> Expr {
    let span = value.span;
    // Interpolated, not the value itself: a local a branch left unset renders as "".
    let mut text = Expr::new(span, ExprNode::StringInterp { parts: vec![InterpPart::Expr { expr: value }] });
    text.ty = Some(Ty::Str);
    let mut safe = Expr::new(
        span,
        ExprNode::Send { recv: Some(text), method: Symbol::from("html_safe"), args: vec![], block: None, parenthesized: false },
    );
    safe.ty = Some(Ty::Str);
    safe
}

fn walk(e: &mut Expr, used: Use, locals: &mut Locals, ctx: FormatCtx<'_>, rewrite: bool) {
    if let Some(text) = rendered(e) {
        assigned_in(e, &mut locals.mixed);
        if rewrite && used != Use::Unknown {
            *e = if used == Use::Markup { marked(text) } else { text };
        }
        return;
    }
    if rewrite && used == Use::Markup && renders_template(e, ctx) {
        *e = marked(e.clone());
        return;
    }
    match &mut *e.node {
        ExprNode::Var { name, .. } => {
            if used == Use::Unknown {
                locals.seen.insert(name.clone());
            }
            // Not one something else has read: `held.gsub!(…)` leaves a buffer Rails escapes.
            if rewrite && used == Use::Markup && locals.holds_markup(name) && !locals.seen.contains(name) {
                let read = e.clone();
                *e = marked(read);
            }
        }
        ExprNode::Assign { target: LValue::Var { name, .. }, value } => {
            let name = name.clone();
            match rendered(value) {
                Some(text) => {
                    assigned_in(value, &mut locals.mixed);
                    locals.held.insert(name.clone());
                    if used != Use::Dropped {
                        locals.seen.insert(name.clone());
                    }
                    if rewrite && locals.holds_markup(&name) && !locals.seen.contains(&name) {
                        *value = text;
                    }
                }
                // Renders as "", whichever way it is marked.
                None if matches!(&*value.node, ExprNode::Lit { value: Literal::Nil }) => {}
                None => {
                    if renders_template(value, ctx) { locals.held.insert(name) } else { locals.mixed.insert(name) };
                    walk(value, Use::Unknown, locals, ctx, rewrite);
                }
            }
        }
        ExprNode::Seq { exprs } => {
            let last = exprs.len().saturating_sub(1);
            for (i, statement) in exprs.iter_mut().enumerate() {
                walk(statement, if i == last { used } else { Use::Dropped }, locals, ctx, rewrite);
            }
        }
        ExprNode::If { cond, then_branch, else_branch } => {
            // Not a read that could change it: `render html: held if held`.
            let test = if matches!(&*cond.node, ExprNode::Var { .. }) { Use::Text } else { Use::Unknown };
            walk(cond, test, locals, ctx, rewrite);
            walk(then_branch, used, locals, ctx, rewrite);
            walk(else_branch, used, locals, ctx, rewrite);
        }
        ExprNode::StringInterp { parts } => {
            for part in parts {
                if let InterpPart::Expr { expr } = part {
                    walk(expr, Use::Text, locals, ctx, rewrite);
                }
            }
        }
        // Their text as `to_json` writes it, which the mark does not change.
        ExprNode::Hash { entries, .. } if used == Use::Text => {
            for (key, value) in entries {
                walk(key, Use::Unknown, locals, ctx, rewrite);
                walk(value, Use::Text, locals, ctx, rewrite);
            }
        }
        ExprNode::Array { elements, .. } if used == Use::Text => {
            elements.iter_mut().for_each(|element| walk(element, Use::Text, locals, ctx, rewrite));
        }
        ExprNode::Send { recv: None, method, args, block, .. } if matches!(method.as_str(), "render" | "render_to_string") => {
            for arg in args {
                let ExprNode::Hash { entries, .. } = &mut *arg.node else {
                    walk(arg, Use::Unknown, locals, ctx, rewrite);
                    continue;
                };
                for (key, value) in entries {
                    let used = match option_name(key) {
                        "plain" | "body" | "json" | "xml" => Use::Text,
                        "html" => Use::Markup,
                        _ => Use::Unknown,
                    };
                    walk(value, used, locals, ctx, rewrite);
                }
            }
            if let Some(block) = block {
                walk(block, Use::Unknown, locals, ctx, rewrite);
            }
        }
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. } if args.is_empty() && ASKS.contains(&method.as_str()) => {
            walk(recv, Use::Text, locals, ctx, rewrite);
        }
        // `held.present?`, as an earlier pass spells it.
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
            if matches!(method.as_str(), "present?" | "blank?") && matches!(&*recv.node, ExprNode::Const { path } if path.last().is_some_and(|n| n.as_str() == "ActiveSupport")) =>
        {
            args.iter_mut().for_each(|arg| walk(arg, Use::Text, locals, ctx, rewrite));
        }
        node => {
            written(node, &mut locals.mixed);
            node.for_each_child_mut(&mut |child| walk(child, Use::Unknown, locals, ctx, rewrite));
        }
    }
}

/// Every local written inside `e`, whose own value is not read as a rendered string's.
fn assigned_in(e: &Expr, out: &mut HashSet<Symbol>) {
    if let ExprNode::Assign { target: LValue::Var { name, .. }, .. } = &*e.node {
        out.insert(name.clone());
    }
    written(&e.node, out);
    e.node.for_each_child(&mut |c| assigned_in(c, out));
}

/// The locals `node` itself binds some other way than `name = …`.
fn written(node: &ExprNode, out: &mut HashSet<Symbol>) {
    let mut matched = Vec::new();
    match node {
        ExprNode::CaseMatch { arms, .. } => arms.iter().for_each(|arm| arm.pattern.bound_names(&mut matched)),
        ExprNode::MatchPredicate { pattern, .. } | ExprNode::MatchRequired { pattern, .. } => pattern.bound_names(&mut matched),
        _ => {}
    }
    out.extend(matched);
    let mut target = |t: &LValue| {
        if let LValue::Var { name, .. } = t {
            out.insert(name.clone());
        }
    };
    match node {
        ExprNode::OpAssign { target: t, .. } => target(t),
        ExprNode::MultiAssign { targets, .. } => targets.iter().for_each(target),
        ExprNode::Lambda { params, rest_param, extra_params, block_param, .. } => {
            out.extend(params.iter().chain(rest_param).chain(block_param).cloned());
            out.extend(extra_params.iter().map(|p| p.name.clone()));
        }
        ExprNode::BeginRescue { rescues, .. } => out.extend(rescues.iter().filter_map(|r| r.binding.clone())),
        _ => {}
    }
}
