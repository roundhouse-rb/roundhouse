//! `collection_select :search, :shelf_id, …` outside a form reads `@search` where the page has one. The read is written
//! into the call, for the passes that follow a view's instance variables to see.

use crate::app::App;
use crate::det::HashSet;
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::Symbol;

/// The option that carries the record, which the lowering takes out again.
pub(crate) const RECORD: &str = "rh_record";

pub(super) fn stamp(app: &mut App) {
    let mut assigned = HashSet::default();
    crate::lower::for_each_hook_body_ref(app, &mut |body| assigned_ivars(body, &mut assigned));
    app.views.iter().for_each(|view| assigned_ivars(&view.body, &mut assigned));
    let own = app.library_classes.iter().any(|lc| lc.name.0.as_str().ends_with("Helper") && lc.methods().any(|m| m.name.as_str() == "collection_select"));
    if own {
        return;
    }
    for view in &mut app.views {
        write(&mut view.body, &assigned);
    }
}

fn assigned_ivars(e: &Expr, out: &mut HashSet<Symbol>) {
    match &*e.node {
        ExprNode::Assign { target: LValue::Ivar { name }, .. } | ExprNode::OpAssign { target: LValue::Ivar { name }, .. } => {
            out.insert(name.clone());
        }
        ExprNode::MultiAssign { targets, .. } => out.extend(targets.iter().filter_map(|t| match t {
            LValue::Ivar { name } => Some(name.clone()),
            _ => None,
        })),
        _ => {}
    }
    e.node.for_each_child(&mut |c| assigned_ivars(c, out));
}

fn write(e: &mut Expr, assigned: &HashSet<Symbol>) {
    e.node.for_each_child_mut(&mut |c| write(c, assigned));
    let span = e.span;
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &mut *e.node else { return };
    if method.as_str() != "collection_select" || args.len() < 5 {
        return;
    }
    let name = match &*args[0].node {
        ExprNode::Lit { value: Literal::Sym { value } } => value.clone(),
        ExprNode::Lit { value: Literal::Str { value } } => Symbol::from(value.as_str()),
        _ => return,
    };
    if !assigned.contains(&name) {
        return;
    }
    let key = Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from(RECORD) } });
    let entry = (key, Expr::new(span, ExprNode::Ivar { name }));
    match args.get_mut(5).map(|options| &mut *options.node) {
        Some(ExprNode::Hash { entries, .. }) => entries.push(entry),
        Some(_) => {}
        None => args.push(Expr::new(span, ExprNode::Hash { entries: vec![entry], kwargs: false })),
    }
}
