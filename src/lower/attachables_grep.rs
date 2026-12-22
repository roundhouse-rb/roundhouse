//! `content.attachables.grep(User)` → the records those attachments
//! point at, as one query.
//!
//! Rails' `Content#attachables` dereferences every attachment node's
//! signed GlobalID; this runtime answered `[]` because there is no
//! GlobalID registry to turn a name back into a class, and building one
//! means reflection or per-model registration at load.
//!
//! NEITHER IS NEEDED, because the only shape that consumes the list
//! names its class AT THE CALL SITE. `grep(User)` is Ruby's
//! `select { |x| User === x }`, so the caller has already told the
//! compiler which model it wants — and that turns an unresolvable
//! name-to-class lookup into a literal:
//!
//! ```text
//! body.attachables.grep(User)
//!   → User.where(id: body.attachable_ids("User")).to_a
//! ```
//!
//! `attachable_ids` (runtime/ruby/action_text.rb) verifies each node's
//! sgid, keeps the ones minted for that model name, and answers their
//! ids in document order without repeats — so a trailing `.uniq` in the
//! source is a no-op rather than a wrong answer (it would be: `uniq` on
//! records compares by object identity here, and two reads of one row
//! are two objects).
//!
//! A stale sgid — a record deleted since the message was written —
//! drops out of the `where` rather than raising, which is the behaviour
//! `attachables` had when it answered `[]` and is what Rails' own
//! MissingAttachable stands in for.
//!
//! Only the `grep(<Const>)` shape rewrites. A bare `attachables` keeps
//! its documented `[]`, because without a named class there is nothing
//! to key the query on — that half still wants a registry.

use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;
use crate::span::Span;
use crate::ty::Ty;

pub(crate) fn rewrite_node(expr: &mut Expr) {
    // `<content>.attachables.grep(<Const>)` — zero-arg, block-free on
    // the inner hop, one Const argument on the outer.
    let parts = match &*expr.node {
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "grep" && args.len() == 1 =>
        {
            let ExprNode::Const { path } = &*args[0].node else { return };
            match &*r.node {
                ExprNode::Send { recv: Some(content), method: m, args: a, block: None, .. }
                    if m.as_str() == "attachables" && a.is_empty() =>
                {
                    Some((content.clone(), path.clone()))
                }
                _ => None,
            }
        }
        _ => None,
    };
    let Some((content, path)) = parts else { return };
    let span = expr.span;
    let class_name = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
    let mut name_lit = Expr::new(
        span,
        ExprNode::Lit { value: Literal::Str { value: class_name } },
    );
    name_lit.ty = Some(Ty::Str);
    let mut ids = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(content),
            method: Symbol::from("attachable_ids"),
            args: vec![name_lit],
            block: None,
            parenthesized: true,
        },
    );
    ids.ty = Some(Ty::Array { elem: std::sync::Arc::new(Ty::Int) });
    let ids_sym = Symbol::from("__rh_ag_ids");
    let rows_sym = Symbol::from("__rh_ag_rows");
    let id_param = Symbol::from("__rh_ag_id");
    let row_param = Symbol::from("__rh_ag_row");

    let mut ids_var = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: ids_sym.clone() });
    ids_var.ty = Some(Ty::Array { elem: std::sync::Arc::new(Ty::Int) });

    let cond = Expr::new(
        span,
        ExprNode::Hash {
            entries: vec![(
                Expr::new(
                    span,
                    ExprNode::Lit { value: Literal::Sym { value: Symbol::from("id") } },
                ),
                ids_var.clone(),
            )],
            kwargs: true,
        },
    );
    let where_call = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(Expr::new(span, ExprNode::Const { path })),
            method: Symbol::from("where"),
            args: vec![cond],
            block: None,
            parenthesized: true,
        },
    );
    let rows_call = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(where_call),
            method: Symbol::from("to_a"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let rows_var = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: rows_sym.clone() });
    let row_id = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: row_param.clone() })),
            method: Symbol::from("id"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let id_eq = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(row_id),
            method: Symbol::from("=="),
            args: vec![Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: id_param.clone() })],
            block: None,
            parenthesized: false,
        },
    );
    let find_block = Expr::new(
        span,
        ExprNode::Lambda {
            params: vec![row_param],
            rest_param: None,
            extra_params: vec![],
            block_param: None,
            block_locals: vec![],
            body: id_eq,
            block_style: crate::expr::BlockStyle::Brace,
        },
    );
    let find_call = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(rows_var),
            method: Symbol::from("find"),
            args: vec![],
            block: Some(find_block),
            parenthesized: false,
        },
    );
    let map_block = Expr::new(
        span,
        ExprNode::Lambda {
            params: vec![id_param],
            rest_param: None,
            extra_params: vec![],
            block_param: None,
            block_locals: vec![],
            body: find_call,
            block_style: crate::expr::BlockStyle::Brace,
        },
    );
    let ordered = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(ids_var.clone()),
                    method: Symbol::from("map"),
                    args: vec![],
                    block: Some(map_block),
                    parenthesized: false,
                },
            )),
            method: Symbol::from("compact"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let fetch_and_order = Expr::new(
        span,
        ExprNode::Let {
            id: crate::ident::VarId(0),
            name: rows_sym,
            value: rows_call,
            body: ordered,
        },
    );
    let empty_check = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(ids_var),
            method: Symbol::from("empty?"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let empty_arr = Expr::new(
        span,
        ExprNode::Array { elements: vec![], style: crate::expr::ArrayStyle::Brackets },
    );
    let branched = Expr::new(
        span,
        ExprNode::If {
            cond: empty_check,
            then_branch: empty_arr,
            else_branch: fetch_and_order,
        },
    );
    *expr.node = ExprNode::Let {
        id: crate::ident::VarId(0),
        name: ids_sym,
        value: ids,
        body: branched,
    };
    let _ = Span::synthetic();
}
