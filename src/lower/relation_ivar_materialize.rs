//! A controller ivar assigned a Relation in one branch and an Array in
//! another is materialised on the Relation branch: `@messages =
//! Message.none` → `@messages = Message.none.to_a`.
//!
//! Rails does not care: a Relation and an Array answer the same
//! `count`/`each`/`empty?` a view asks, and `Relation#to_ary` papers
//! over the rest. A strict target does. campfire's searches controller
//! writes
//!
//! ```ruby
//! if query.present?
//!   @messages = Current.user.reachable_messages.search(query).last(100)
//! else
//!   @messages = Message.none
//! end
//! ```
//!
//! and the view lowerer types the `messages` parameter `Array[Message]`
//! from the ivar's NAME (`view_to_library::ivar_ty`). The emitted
//! program then declared one type and passed another, and spinel —
//! whose `--rbs` contract is that a signature is trusted — unboxed the
//! `Message.none` branch's Relation into the Array slot's neighbour and
//! read a table name out of an Array header: `SELECT COUNT(*) AS n FROM
//! 4393318048`, the search 500 on the compiled binary.
//!
//! The declaration is the one to keep. A view consumes a collection,
//! the Array is what every target emits for one, and the alternative —
//! widening the parameter to the union — puts a poly dispatch under
//! every use in the view for the sake of one `none`. So the Relation
//! branch is loaded at the assignment instead, which is exactly what the
//! view's first `each` would have done. `Relation#to_a` is declared
//! `Array[untyped]` on the runtime; the rewritten site is stamped
//! `Array[<model>]` so the ivar's union collapses to one shape.
//!
//! Gate: an ivar whose assignments across the controller's own bodies
//! join to BOTH an `Array` and a `Relation` (a nil is fine, it rides
//! along either). An ivar that is only ever a Relation is left alone —
//! that is a different, working contract (spinel types the parameter
//! from the call site), and rewriting it would materialise every
//! `@bots = Current.account.bots` in the app for no reader that needs
//! it.

use crate::det::HashMap;

use crate::app::App;
use crate::dialect::ControllerBodyItem;
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::Symbol;
use crate::ty::Ty;

pub fn apply_relation_ivar_materialize(app: &mut App) {
    for controller in &mut app.controllers {
        let mut ivars: HashMap<Symbol, Ty> = HashMap::default();
        for item in &controller.body {
            if let ControllerBodyItem::Action { action, .. } = item {
                crate::analyze::extract_ivar_assignments(&action.body, &mut ivars);
            }
        }
        let mixed: Vec<Symbol> = ivars
            .iter()
            .filter(|(_, ty)| is_array_and_relation(ty))
            .map(|(name, _)| name.clone())
            .collect();
        if mixed.is_empty() {
            continue;
        }
        for item in &mut controller.body {
            if let ControllerBodyItem::Action { action, .. } = item {
                rewrite(&mut action.body, &mixed);
            }
        }
    }
}

/// Both shapes present among the variants, whatever else rides along.
fn is_array_and_relation(ty: &Ty) -> bool {
    let Ty::Union { variants } = ty else { return false };
    variants.iter().any(|v| matches!(v, Ty::Array { .. }))
        && variants.iter().any(|v| matches!(v, Ty::Relation { .. }))
}

/// Whether `expr` reads `@name` (e.g. `@comments = @comments.where(...)` or
/// `@comments = @comments.with_rich_text_content_and_embeds.to_a`).
fn reads_ivar(expr: &Expr, name: &Symbol) -> bool {
    if matches!(&*expr.node, ExprNode::Ivar { name: n } if n == name) {
        return true;
    }
    let mut found = false;
    expr.node.for_each_child(&mut |c| {
        if !found && reads_ivar(c, name) {
            found = true;
        }
    });
    found
}

/// Whether `expr` contains a subsequent assignment to `@name` whose RHS reads
/// `@name` (an incremental Relation chain built on an ivar before a final
/// `.to_a`, which must NOT be materialized early).
fn later_chains_ivar(expr: &Expr, name: &Symbol) -> bool {
    if let ExprNode::Assign { target: LValue::Ivar { name: n }, value } = &*expr.node {
        if n == name && reads_ivar(value, name) {
            return true;
        }
    }
    let mut found = false;
    expr.node.for_each_child(&mut |c| {
        if !found && later_chains_ivar(c, name) {
            found = true;
        }
    });
    found
}

fn rewrite(expr: &mut Expr, mixed: &[Symbol]) {
    if let ExprNode::Seq { exprs } = &mut *expr.node {
        for i in 0..exprs.len() {
            // If a later statement in this block chains off `@x` to reassign
            // `@x` (e.g. `@comments = @comments.where(...)` followed by
            // `@comments = @comments.to_a`), do not materialize this earlier
            // Relation assignment into an Array.
            let skip: Vec<Symbol> = mixed
                .iter()
                .filter(|name| exprs[i + 1..].iter().any(|later| later_chains_ivar(later, name)))
                .cloned()
                .collect();
            if skip.is_empty() {
                rewrite(&mut exprs[i], mixed);
            } else {
                let allowed: Vec<Symbol> =
                    mixed.iter().filter(|name| !skip.contains(name)).cloned().collect();
                if !allowed.is_empty() {
                    rewrite(&mut exprs[i], &allowed);
                }
            }
        }
        return;
    }
    expr.node.for_each_child_mut(&mut |child| rewrite(child, mixed));
    let span = expr.span;
    if let ExprNode::Assign { target: LValue::Ivar { name }, value } = &mut *expr.node {
        if !mixed.contains(name) {
            return;
        }
        let Some(Ty::Relation { of }) = value.ty.as_ref() else { return };
        let elem = Ty::Class { id: of.clone(), args: vec![].into() };
        let inner = std::mem::replace(value, Expr::new(span, ExprNode::Lit { value: Literal::Nil }));
        let mut materialised = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(inner),
                method: Symbol::from("to_a"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        );
        materialised.ty = Some(Ty::Array { elem: std::sync::Arc::new(elem) });
        *value = materialised;
        // The assignment's own type follows its value.
        expr.ty = value.ty.clone();
    }
}

/// `@report.collections - selected_collections` (mastodon): the relation operand of an Array `-` is loaded, so every
/// target computes the difference of two Arrays, as Ruby's `Array#-` does through `Relation#to_ary`.
pub fn apply_relation_difference_materialize(app: &mut App) {
    fn walk(e: &mut crate::expr::Expr) {
        e.node.for_each_child_mut(&mut |c| walk(c));
        let crate::expr::ExprNode::Send { recv: Some(lhs), method, args, block: None, .. } = &mut *e.node else { return };
        if method.as_str() != "-" || !matches!(lhs.ty, Some(Ty::Array { .. })) {
            return;
        }
        let [rhs] = args.as_mut_slice() else { return };
        let Some(Ty::Relation { of }) = rhs.ty.clone() else { return };
        let span = rhs.span;
        let inner = std::mem::replace(rhs, crate::expr::Expr::new(span, crate::expr::ExprNode::Lit { value: crate::expr::Literal::Nil }));
        let mut loaded = crate::expr::Expr::new(
            span,
            crate::expr::ExprNode::Send { recv: Some(inner), method: Symbol::from("to_a"), args: vec![], block: None, parenthesized: false },
        );
        loaded.ty = Some(Ty::Array { elem: std::sync::Arc::new(Ty::Class { id: of, args: vec![].into() }) });
        *rhs = loaded;
    }
    super::for_each_emit_body(app, &mut walk);
}
