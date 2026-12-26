//! `Rack::Builder.new`, `use`, `run`, `call` in a straight line becomes the constructor chain rack builds: `A.new(B.new(app)).call(env)`.

use crate::App;
use crate::expr::{Expr, ExprNode, LValue};
use crate::ident::{Symbol, VarId};

pub(super) fn lower(app: &mut App) {
    // Not over a `Rack::Builder` the tree has a source for.
    if app.library_classes.iter().any(|lc| {
        let name = lc.name.0.as_str();
        name == "Rack::Builder" || name.ends_with("::Rack::Builder")
    }) {
        return;
    }
    for method in app.library_classes.iter_mut().flat_map(|lc| lc.methods.iter_mut()) {
        if names_builder(&method.body) {
            let whole = method.body.clone();
            rewrite(&mut method.body, &whole);
        }
    }
}

fn is_builder(expr: &Expr) -> bool {
    let ExprNode::Const { path } = &*expr.node else { return false };
    path.iter().map(Symbol::as_str).filter(|s| !s.is_empty()).eq(["Rack", "Builder"])
}

fn names_builder(expr: &Expr) -> bool {
    let mut found = is_builder(expr);
    expr.node.for_each_child(&mut |c| found = found || names_builder(c));
    found
}

fn rewrite(expr: &mut Expr, whole: &Expr) {
    expr.node.for_each_child_mut(&mut |c| rewrite(c, whole));
    if let ExprNode::Seq { exprs } = &mut *expr.node {
        let mut at = 0;
        while at < exprs.len() {
            if let Some((len, stmts)) = straight_line(&exprs[at..], whole) {
                let count = stmts.len();
                exprs.splice(at..at + len, stmts);
                at += count;
            } else {
                at += 1;
            }
        }
    }
}

struct Use {
    class: Expr,
    args: Vec<Expr>,
    block: Option<Expr>,
}

/// How many of `stmts` are one builder's, and what they become.
fn straight_line(stmts: &[Expr], whole: &Expr) -> Option<(usize, Vec<Expr>)> {
    let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &*stmts.first()?.node else { return None };
    let ExprNode::Send { recv: Some(class), method, args, block: None, .. } = &*value.node else { return None };
    if method.as_str() != "new" || !is_builder(class) || !args.is_empty() {
        return None;
    }
    let mut uses: Vec<Use> = Vec::new();
    // The app, and how many `use`s ran before it.
    let mut run: Option<(Expr, usize)> = None;
    let mut at = 1;
    while let Some((method, args, block)) = stmts.get(at).and_then(|stmt| call_on(stmt, name)) {
        match (method, args) {
            ("use", [class, rest @ ..]) if matches!(&*class.node, ExprNode::Const { .. }) => {
                // Not a splat or a computed `&block`: no local holds either as it is written.
                let splat = |a: &Expr| {
                    matches!(&*a.node, ExprNode::Splat { .. } | ExprNode::ForwardArgs | ExprNode::ForwardKeywords)
                        || matches!(&*a.node, ExprNode::Hash { kwargs: true, .. }) && !is_pure(a)
                };
                if rest.iter().any(splat) || block.is_some_and(|b| !is_pure(b) && !matches!(&*b.node, ExprNode::Lambda { .. })) {
                    return None;
                }
                uses.push(Use { class: class.clone(), args: rest.to_vec(), block: block.cloned() });
            }
            ("run", [app]) if run.is_none() && block.is_none() => run = Some((app.clone(), uses.len())),
            _ => break,
        }
        at += 1;
    }
    let (mut app, ran_at) = run?;
    let last = stmts.get(at)?;
    // Not past another mention: whatever else sees the builder can change it.
    if mentions(whole, name) != uses.len() + 2 || assignments(whole, name) != 1 {
        return None;
    }
    let mut last = last.clone();
    let span = stmts[0].span;
    let mut sites = Vec::new();
    find_call(&last, name, &mut sites);
    let [CallSite { args: call_args }] = sites.as_mut_slice() else { return None };

    // Not left in the chain: only the app is read there before a class is built, and Ruby reads every argument first.
    let mut hoisted = Vec::new();
    let mut args = uses.iter().flat_map(|u| &u.args).chain(call_args.iter());
    let effects = if is_pure(&app) { args.any(|a| !is_pure(a)) } else { args.any(|a| !is_settled(a)) };
    if effects {
        let mut hoist = |expr: &mut Expr| {
            if is_settled(expr) {
                return;
            }
            let local = Symbol::from(format!("__rh_{}_{}", name.as_str(), hoisted.len()));
            let read = Expr::new(expr.span, ExprNode::Var { id: VarId(0), name: local.clone() });
            let value = std::mem::replace(expr, read);
            hoisted.push(Expr::new(value.span, ExprNode::Assign { target: LValue::Var { id: VarId(0), name: local }, value }));
        };
        for (i, u) in uses.iter_mut().enumerate() {
            if i == ran_at {
                hoist(&mut app);
            }
            u.args.iter_mut().for_each(&mut hoist);
        }
        if ran_at == uses.len() {
            hoist(&mut app);
        }
        // Not hoisted out of a larger statement, whose earlier parts Ruby evaluates first.
        if call_args.iter().any(|a| !is_settled(a)) && call_on(&last, name).is_none() {
            return None;
        }
        call_args.iter_mut().for_each(&mut hoist);
    }

    let mut chain = app;
    for u in uses.into_iter().rev() {
        chain = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(u.class),
                method: Symbol::from("new"),
                args: std::iter::once(chain).chain(u.args).collect(),
                block: u.block,
                parenthesized: true,
            },
        );
    }
    replace_call(&mut last, name, &chain, call_args);
    hoisted.push(last);
    Some((at + 1, hoisted))
}

struct CallSite {
    args: Vec<Expr>,
}

/// `<name>.<method>(args)`.
fn call_on<'a>(expr: &'a Expr, name: &Symbol) -> Option<(&'a str, &'a [Expr], Option<&'a Expr>)> {
    let ExprNode::Send { recv: Some(recv), method, args, block, .. } = &*expr.node else { return None };
    matches!(&*recv.node, ExprNode::Var { name: n, .. } if n == name).then(|| (method.as_str(), args.as_slice(), block.as_ref()))
}

/// Not into a block or a loop, which can run the call more than once.
fn find_call(expr: &Expr, name: &Symbol, out: &mut Vec<CallSite>) {
    if matches!(&*expr.node, ExprNode::Lambda { .. } | ExprNode::While { .. }) {
        return;
    }
    match call_on(expr, name) {
        Some(("call", [env], None)) if !matches!(&*env.node, ExprNode::Splat { .. } | ExprNode::ForwardArgs) => {
            out.push(CallSite { args: vec![env.clone()] });
        }
        Some(("to_app", [], None)) => out.push(CallSite { args: Vec::new() }),
        _ => expr.node.for_each_child(&mut |c| find_call(c, name, out)),
    }
}

fn replace_call(expr: &mut Expr, name: &Symbol, chain: &Expr, call_args: &[Expr]) {
    match call_on(expr, name).map(|(method, ..)| method == "to_app") {
        Some(true) => *expr = chain.clone(),
        Some(false) => {
            if let ExprNode::Send { recv, args, .. } = &mut *expr.node {
                *recv = Some(chain.clone());
                *args = call_args.to_vec();
            }
        }
        None => expr.node.for_each_child_mut(&mut |c| replace_call(c, name, chain, call_args)),
    }
}

fn is_pure(expr: &Expr) -> bool {
    matches!(&*expr.node, ExprNode::Ivar { .. }) || is_literal_of(expr, is_pure)
}

/// Not an instance variable: a method another argument calls can write it.
fn is_settled(expr: &Expr) -> bool {
    is_literal_of(expr, is_settled)
}

fn is_literal_of(expr: &Expr, part: fn(&Expr) -> bool) -> bool {
    match &*expr.node {
        ExprNode::Var { .. } | ExprNode::Lit { .. } | ExprNode::SelfRef | ExprNode::Const { .. } => true,
        ExprNode::Array { elements, .. } => elements.iter().all(part),
        ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| part(k) && part(v)),
        _ => false,
    }
}

fn mentions(expr: &Expr, name: &Symbol) -> usize {
    let mut count = usize::from(matches!(&*expr.node, ExprNode::Var { name: n, .. } if n == name));
    expr.node.for_each_child(&mut |c| count += mentions(c, name));
    count
}

fn assignments(expr: &Expr, name: &Symbol) -> usize {
    let own = match &*expr.node {
        ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => names(target, name),
        ExprNode::MultiAssign { targets, .. } => targets.iter().any(|t| names(t, name)),
        ExprNode::Lambda { params, .. } => params.iter().any(|p| p == name),
        _ => false,
    };
    let mut count = usize::from(own);
    expr.node.for_each_child(&mut |c| count += assignments(c, name));
    count
}

fn names(target: &LValue, name: &Symbol) -> bool {
    matches!(target, LValue::Var { name: n, .. } if n == name)
}
