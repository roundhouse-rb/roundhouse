//! `relation.update(name: x)`: Rails loads the rows and updates each, its validations and callbacks run, and answers them all.
//! Rewritten to `relation.to_a.each { |row| row.update(name: x) }`, so each row's is the update its model already has.

use crate::expr::{BlockStyle, Expr, ExprNode, LValue, Literal};
use crate::ident::{Symbol, VarId};
use crate::ty::Ty;

/// The attributes of a call this rewrites. Not `update(id, …)`, which finds one row, nor a Hash not written out: the typer asks this too.
pub(crate) fn attributes<'a>(method: &Symbol, args: &'a [Expr]) -> Option<&'a [(Expr, Expr)]> {
    if !matches!(method.as_str(), "update" | "update!") {
        return None;
    }
    let [attributes] = args else { return None };
    let ExprNode::Hash { entries, .. } = &*attributes.node else { return None };
    // Not a String key: a generated writer reads Symbols, and would leave it out without a word.
    let named = |key: &Expr| matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { .. } });
    (!entries.is_empty() && entries.iter().all(|(key, _)| named(key))).then_some(entries.as_slice())
}

pub(crate) fn rewrite_node(expr: &mut Expr) {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*expr.node else { return };
    let Some(Ty::Relation { of }) = recv.ty.as_ref() else { return };
    let Some(entries) = attributes(method, args) else { return };
    // Not one the typer refused: the error would go with the call.
    if crate::expr::ExprCold::diagnostic(&expr.cold).is_some() {
        return;
    }
    let (span, record) = (expr.span, Ty::Class { id: of.clone(), args: vec![].into() });
    let rows = Ty::Array { elem: std::sync::Arc::new(record.clone()) };
    let typed = |node: ExprNode, ty: Option<Ty>| {
        let mut made = Expr::new(span, node);
        made.ty = ty;
        made
    };
    let var = |name: &Symbol, ty: Option<Ty>| typed(ExprNode::Var { id: VarId(0), name: name.clone() }, ty);

    let set = |name: &Symbol, value: &Expr| {
        typed(ExprNode::Assign { target: LValue::Var { id: VarId(0), name: name.clone() }, value: value.clone() }, value.ty.clone())
    };
    // Not in the block as written: Rails evaluates them once, after the relation and before any row.
    let mut before = Vec::new();
    let mut given = Vec::new();
    for (index, (key, value)) in entries.iter().enumerate() {
        if matches!(&*value.node, ExprNode::Lit { .. }) {
            given.push((key.clone(), value.clone()));
            continue;
        }
        let name = Symbol::from(format!("__update_{}_{index}", span.start));
        before.push(set(&name, value));
        given.push((key.clone(), var(&name, value.ty.clone())));
    }
    let mut attributes = args[0].clone();
    if let ExprNode::Hash { entries, .. } = &mut *attributes.node {
        *entries = given;
    }
    let row = Symbol::from(format!("__row_{}", span.start));
    let call = |recv: Expr, method: &str, args: Vec<Expr>, block: Option<Expr>, ty: Option<Ty>| {
        let parenthesized = !args.is_empty();
        typed(ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block, parenthesized }, ty)
    };
    let body = call(var(&row, Some(record.clone())), method.as_str(), vec![attributes], None, (method.as_str() == "update").then_some(Ty::Bool));
    let block = typed(
        ExprNode::Lambda {
            extra_params: Vec::new(),
            params: vec![row],
            rest_param: None,
            block_param: None,
            block_locals: Vec::new(),
            body,
            block_style: BlockStyle::Brace,
        },
        None,
    );
    let rows_of = if before.is_empty() {
        recv.clone()
    } else {
        let name = Symbol::from(format!("__updated_{}", span.start));
        before.insert(0, set(&name, recv));
        var(&name, recv.ty.clone())
    };
    let loaded = call(rows_of, "to_a", Vec::new(), None, Some(rows.clone()));
    let updated = call(loaded, "each", Vec::new(), Some(block), Some(rows.clone()));
    before.push(updated);
    *expr = match before.len() {
        1 => before.remove(0),
        _ => typed(ExprNode::Seq { exprs: before }, Some(rows)),
    };
}
