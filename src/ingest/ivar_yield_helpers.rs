//! Not left to the view walk: Rails runs `<% as_user nil do %>…<% end %>`'s block in the context the helper's `@user` write went to.

use crate::App;
use crate::dialect::MethodDef;
use crate::expr::{Expr, ExprNode, LValue};
use crate::det::HashMap;
use crate::ident::Symbol;

struct IvarYieldHelper {
    params: Vec<Symbol>,
    before: Vec<Expr>,
    after: Vec<Expr>,
}

pub fn splice(app: &mut App) {
    let helpers = helpers(app);
    if helpers.is_empty() {
        return;
    }
    for view in &mut app.views {
        rewrite(&mut view.body, &helpers);
    }
}

fn helpers(app: &App) -> HashMap<Symbol, IvarYieldHelper> {
    let mut out = HashMap::default();
    for lc in &app.library_classes {
        for m in lc.methods() {
            if app.helper_method_index.get(&m.name) != Some(&lc.name) {
                continue;
            }
            if let Some(h) = helper_shape(m) {
                out.insert(m.name.clone(), h);
            }
        }
    }
    out
}

fn helper_shape(m: &MethodDef) -> Option<IvarYieldHelper> {
    if m.unsupported_formals.is_some()
        || m.block_param.is_some()
        || m.params.iter().any(|p| p.default.is_some() || p.keyword || p.rest || p.forwarding || p.name.as_str().is_empty())
    {
        return None;
    }
    let params: Vec<Symbol> = m.params.iter().map(|p| p.name.clone()).collect();
    let stmts: Vec<&Expr> = match &*m.body.node {
        ExprNode::Seq { exprs } => exprs.iter().collect(),
        _ => vec![&m.body],
    };
    let at = stmts.iter().position(|s| matches!(&*s.node, ExprNode::Yield { args } if args.is_empty()))?;
    let (before, rest) = stmts.split_at(at);
    let after = &rest[1..];
    let is_ivar_write = |s: &&Expr| match &*s.node {
        ExprNode::Assign { target: LValue::Ivar { .. }, value } => reads_only(value, &params),
        _ => false,
    };
    if !before.iter().all(is_ivar_write) || !after.iter().all(is_ivar_write) {
        return None;
    }
    Some(IvarYieldHelper {
        params,
        before: before.iter().map(|e| (*e).clone()).collect(),
        after: after.iter().map(|e| (*e).clone()).collect(),
    })
}

// Not any expression: spliced into the template, another name would read the template's local of that name.
fn reads_only(e: &Expr, params: &[Symbol]) -> bool {
    match &*e.node {
        ExprNode::Var { name, .. } => params.contains(name),
        ExprNode::Lit { .. } => true,
        _ => false,
    }
}

fn rewrite(e: &mut Expr, helpers: &HashMap<Symbol, IvarYieldHelper>) {
    e.node.for_each_child_mut(&mut |child| rewrite(child, helpers));
    let ExprNode::Send { recv: None, method, args, block: Some(block), .. } = &*e.node else {
        return;
    };
    let Some(h) = helpers.get(method) else { return };
    let ExprNode::Lambda { params, rest_param: None, block_param: None, body, .. } = &*block.node else {
        return;
    };
    if !params.is_empty() || args.len() != h.params.len() {
        return;
    }
    // Not any argument: Ruby evaluates it once at the call, where the splice reads it at each write, after the block too.
    if !args.iter().all(|a| match &*a.node {
        ExprNode::Lit { .. } => true,
        ExprNode::Var { name, .. } => !assigns(body, name),
        _ => false,
    }) {
        return;
    }
    // Not a block that leaves early: its `next` would leave the template once spliced, not just the block.
    if leaves_early(body) {
        return;
    }
    let bind = |s: &Expr| -> Expr {
        let mut s = s.clone();
        if let ExprNode::Assign { value, .. } = &mut *s.node {
            if let ExprNode::Var { name, .. } = &*value.node {
                if let Some(i) = h.params.iter().position(|p| p == name) {
                    *value = args[i].clone();
                }
            }
        }
        s.span = e.span;
        s
    };
    let mut exprs: Vec<Expr> = h.before.iter().map(&bind).collect();
    exprs.push(body.clone());
    exprs.extend(h.after.iter().map(&bind));
    *e = Expr::new(e.span, ExprNode::Seq { exprs });
}

fn assigns(e: &Expr, local: &Symbol) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Assign { target: LValue::Var { name, .. }, .. } | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } if name == local);
    e.node.for_each_child(&mut |c| found = found || assigns(c, local));
    found
}

fn leaves_early(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Next { .. } | ExprNode::Break { .. } | ExprNode::Return { .. } | ExprNode::Redo => true,
        ExprNode::Lambda { .. } => false,
        _ => {
            let mut found = false;
            e.node.for_each_child(&mut |c| found = found || leaves_early(c));
            found
        }
    }
}
