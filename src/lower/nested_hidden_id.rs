//! `form.fields_for :books do |b|` whose body writes `b.hidden_field :id` where only the run knows. Rails adds the persisted
//! record's id after a body that did not write it and answered something: a body that shows nothing gets none
//! (`capture` answers nil). The body is given two locals that say so as it runs.

use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::{Symbol, VarId};
use crate::span::Span;
use crate::ty::Ty;

pub(crate) struct Marked {
    pub body: Expr,
    /// `None` where the body shows something whatever it runs.
    pub shown: Option<Symbol>,
    pub wrote: Symbol,
}

/// Whether `body` calls `param.hidden_field :id` under a condition or in a block.
pub(crate) fn conditional(body: &Expr, param: &Symbol) -> bool {
    fn walk(e: &Expr, param: &Symbol, under: bool) -> bool {
        if under && writes_id(e, param) {
            return true;
        }
        if binds(e, param) {
            return false;
        }
        let under = under || branches(e);
        let mut found = false;
        e.node.for_each_child(&mut |c| found |= walk(c, param, under));
        found
    }
    walk(body, param, false)
}

/// The body with its marks, or `None` where one of the calls is no statement of its own (`x if y` inside `<%= %>`).
pub(crate) fn mark(body: &Expr, param: &Symbol) -> Option<Marked> {
    // The body's place in the name: a builder inside this one may have the same name.
    let (name, at) = (param.as_str(), body.span.start);
    let (wrote, shown) = (Symbol::from(format!("rh_{name}_{at}_wrote_id")), Symbol::from(format!("rh_{name}_{at}_shown")));
    let top = statements(body);
    // The last text is what the block answers, blank or not.
    let always = top.iter().any(|s| shows(s) && as_statement(s, param).is_none()) || top.iter().rev().find(|s| !reads_buffer(s)).is_some_and(|s| appended(s).is_some() && as_statement(s, param).is_none());
    let body = place(body, param, &wrote, if always { None } else { Some(&shown) }, true, true)?;
    Some(Marked { body, shown: (!always).then_some(shown), wrote })
}

pub(crate) fn refusal(span: Span, assoc: &str) -> crate::diagnostic::Diagnostic {
    crate::diagnostic::Diagnostic::unsupported(
        span,
        None,
        "fields_for nested attributes",
        format!("`fields_for :{assoc}` writes the record's hidden id only under a condition: Rails adds it unless the body wrote it at render, and here nothing can say whether it did"),
    )
}

pub(crate) fn set(name: &Symbol, value: bool) -> Expr {
    let mut lit = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value } });
    lit.ty = Some(Ty::Bool);
    Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Var { id: VarId(0), name: name.clone() }, value: lit })
}

fn writes_id(e: &Expr, param: &Symbol) -> bool {
    matches!(&*e.node, ExprNode::Send { recv: Some(r), method, args, .. }
        if method.as_str() == "hidden_field"
            && matches!(&*r.node, ExprNode::Var { name, .. } if name == param)
            && matches!(args.first().map(|a| &*a.node), Some(ExprNode::Lit { value: Literal::Sym { value } }) if value.as_str() == "id"))
}

fn branches(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::If { .. } | ExprNode::Case { .. } | ExprNode::While { .. } | ExprNode::BoolOp { .. } | ExprNode::Lambda { .. }
        | ExprNode::RescueModifier { .. } | ExprNode::BeginRescue { .. })
}

/// Whether `e` is a block that names `param` again: what it calls on the name is another builder's.
pub(crate) fn binds(e: &Expr, param: &Symbol) -> bool {
    let ExprNode::Lambda { params, extra_params, rest_param, block_param, block_locals, .. } = &*e.node else { return false };
    params.contains(param)
        || extra_params.iter().any(|extra| extra.name == *param)
        || rest_param.as_ref() == Some(param)
        || block_param.as_ref() == Some(param)
        || block_locals.contains(param)
}

fn contains(e: &Expr, param: &Symbol) -> bool {
    if binds(e, param) {
        return false;
    }
    let mut found = writes_id(e, param);
    e.node.for_each_child(&mut |c| found |= contains(c, param));
    found
}

/// `<%= b.hidden_field :id if x %>` as the statement `if x` with the append in it, where a mark can stand.
fn as_statement(stmt: &Expr, param: &Symbol) -> Option<Expr> {
    let shown = appended(stmt)?;
    let (inner, text) = match &*shown.node {
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. } if method.as_str() == "to_s" && args.is_empty() => (recv, true),
        _ => (shown, false),
    };
    let ExprNode::If { cond, then_branch, else_branch } = &*inner.node else { return None };
    if !contains(inner, param) || !matches!(&*then_branch.node, ExprNode::Send { .. }) || !matches!(&*else_branch.node, ExprNode::Lit { value: Literal::Nil }) {
        return None;
    }
    let mut append = stmt.clone();
    let ExprNode::Assign { value, .. } = &mut *append.node else { return None };
    let ExprNode::Send { args, .. } = &mut *value.node else { return None };
    let mut said = then_branch.clone();
    if text {
        said = Expr::new(stmt.span, ExprNode::Send { recv: Some(said), method: Symbol::from("to_s"), args: Vec::new(), block: None, parenthesized: false });
    }
    args[0] = said;
    Some(Expr::new(stmt.span, ExprNode::If { cond: cond.clone(), then_branch: append, else_branch: else_branch.clone() }))
}

fn statements(e: &Expr) -> Vec<&Expr> {
    match &*e.node {
        ExprNode::Seq { exprs } => exprs.iter().collect(),
        _ => vec![e],
    }
}

fn is_buffer(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Var { name, .. } if name.as_str() == "_buf")
}

fn reads_buffer(e: &Expr) -> bool {
    is_buffer(e) || matches!(&*e.node, ExprNode::Lit { value: Literal::Nil })
}

/// What `_buf = _buf + x` appends.
fn appended(e: &Expr) -> Option<&Expr> {
    let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &*e.node else { return None };
    let ExprNode::Send { recv: Some(recv), method, args, .. } = &*value.node else { return None };
    (name.as_str() == "_buf" && method.as_str() == "+" && is_buffer(recv)).then(|| args.first()).flatten()
}

fn shows(e: &Expr) -> bool {
    appended(e).is_some_and(|x| !matches!(&*x.node, ExprNode::Lit { value: Literal::Str { value } } if value.trim().is_empty()))
}

/// Whether `e` calls it outside any branch of its own.
fn writes_directly(e: &Expr, param: &Symbol) -> bool {
    if writes_id(e, param) {
        return true;
    }
    if branches(e) {
        return false;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found |= writes_directly(c, param));
    found
}

/// `last`: what `e` ends in is what the block answers, so a blank text there counts.
fn place(e: &Expr, param: &Symbol, wrote: &Symbol, shown: Option<&Symbol>, top: bool, last: bool) -> Option<Expr> {
    let list = statements(e);
    let end = list.iter().rposition(|s| !reads_buffer(s));
    let mut out = Vec::new();
    let mut said = top;
    for (at, stmt) in list.into_iter().enumerate() {
        let ends = last && Some(at) == end;
        let split = as_statement(stmt, param);
        // Not at the head of the branch: a `next` may leave it before anything is shown.
        if let Some(shown) = shown
            && !said
            // Nor for `<%= x if y %>`, which answers nil where `y` is false.
            && split.is_none()
            && (shows(stmt) || (ends && appended(stmt).is_some()))
        {
            out.push(set(shown, true));
            said = true;
        }
        if writes_directly(stmt, param) {
            appended(stmt)?;
            out.push(set(wrote, true));
        }
        out.push(inside(split.as_ref().unwrap_or(stmt), param, wrote, shown, ends)?);
    }
    Some(match out.len() {
        1 => out.remove(0),
        _ => Expr::new(e.span, ExprNode::Seq { exprs: out }),
    })
}

/// `stmt` with the marks placed in its branches and blocks.
fn inside(stmt: &Expr, param: &Symbol, wrote: &Symbol, shown: Option<&Symbol>, ends: bool) -> Option<Expr> {
    fn walk(e: &mut Expr, go: &dyn Fn(&Expr, Option<bool>) -> Option<Expr>, param: &Symbol, ends: bool, ok: &mut bool) {
        // Another value of the name: what is called on it is not this builder's, though what the block shows is shown here.
        if binds(e, param)
            && let ExprNode::Lambda { body, .. } = &mut *e.node
        {
            match go(body, None) {
                Some(placed) => *body = placed,
                None => *ok = false,
            }
            return;
        }
        // No mark can stand before a call in what decides the branch.
        *ok &= !match &*e.node {
            ExprNode::If { cond, .. } | ExprNode::While { cond, .. } => contains(cond, param),
            ExprNode::Case { scrutinee, arms } => {
                let named = |arm: &crate::expr::Arm| matches!(&arm.pattern, crate::expr::Pattern::Expr { expr } if contains(expr, param));
                contains(scrutinee, param) || arms.iter().any(|arm| named(arm) || arm.guard.as_ref().is_some_and(|g| contains(g, param)))
            },
            _ => false,
        };
        let mut body = |b: &mut Expr, ends: bool| match go(b, Some(ends)) {
            Some(placed) => *b = placed,
            None => *ok = false,
        };
        match &mut *e.node {
            ExprNode::If { then_branch, else_branch, .. } => {
                body(then_branch, ends);
                if !reads_buffer(else_branch) {
                    body(else_branch, ends);
                }
            }
            ExprNode::Case { arms, .. } => arms.iter_mut().for_each(|arm| body(&mut arm.body, ends)),
            ExprNode::Lambda { body: b, extra_params, .. } => {
                body(b, false);
                *ok &= !extra_params.iter().filter_map(|extra| extra.default.as_ref()).any(|default| contains(default, param));
            }
            ExprNode::While { body: b, .. } => body(b, false),
            // What it raises may leave a mark for a statement that never finished.
            ExprNode::BeginRescue { .. } => *ok = false,
            // Its right side is no statement a mark can stand before.
            ExprNode::BoolOp { .. } | ExprNode::RescueModifier { .. } => *ok &= !contains(e, param),
            // The two builders' records share a local, so this one's id would be read off the other's record.
            ExprNode::Send { method, block: Some(block), .. } if method.as_str() == "fields_for" && binds(block, param) => *ok = false,
            // Its block does not run where the text is stored, so no mark in it would say what was shown.
            ExprNode::Send { recv: None, method, block: Some(_), .. } if matches!(method.as_str(), "cache" | "cache_if" | "cache_unless") => *ok = false,
            ExprNode::Send { recv: None, method, block: Some(block), .. } if matches!(method.as_str(), "capture" | "content_for" | "provide") => *ok &= !contains(block, param),
            _ => e.node.for_each_child_mut(&mut |c| walk(c, go, param, false, ok)),
        }
    }
    let mut out = stmt.clone();
    let mut ok = true;
    // No builder is called this, so nothing in such a block is taken for a call on it.
    let none = Symbol::from("");
    let go = |b: &Expr, ends: Option<bool>| place(b, if ends.is_some() { param } else { &none }, wrote, shown, false, ends.unwrap_or(false));
    walk(&mut out, &go, param, ends, &mut ok);
    ok.then_some(out)
}
