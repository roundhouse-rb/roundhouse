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

use crate::analyze::relation_params::RelationParams;
use crate::app::App;
use crate::dialect::ControllerBodyItem;
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::{ClassId, Symbol};
use crate::ty::Ty;

pub fn apply_relation_ivar_materialize(app: &mut App) {
    let params = app.relation_params.clone();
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
        let nilable: Vec<Symbol> = ivars
            .iter()
            .filter(|(_, ty)| matches!(ty, Ty::Union { variants } if variants.iter().any(|v| matches!(v, Ty::Nil))))
            .map(|(name, _)| name.clone())
            .collect();
        if mixed.is_empty() {
            continue;
        }
        for item in &mut controller.body {
            if let ControllerBodyItem::Action { action, .. } = item {
                rewrite(&mut action.body, &mixed, &nilable, &params);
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

/// The model of a relation `expr` assigns to `@name`.
fn assigned_relation(expr: &Expr, name: &Symbol) -> Option<ClassId> {
    if let ExprNode::Assign { target: LValue::Ivar { name: n }, value } = &*expr.node
        && n == name
        && let Some(Ty::Relation { of }) = &value.ty
    {
        return Some(of.clone());
    }
    let mut found = None;
    expr.node.for_each_child(&mut |c| found = found.take().or_else(|| assigned_relation(c, name)));
    found
}

/// Whether `expr` calls a method on `@name`, whichever: a relation answers what an Array does, and not the other way
/// round (`@comments.exists?`, an app's scope).
fn calls_on(expr: &Expr, name: &Symbol) -> bool {
    if let ExprNode::Send { recv: Some(recv), .. } = &*expr.node
        && matches!(&*recv.node, ExprNode::Ivar { name: n } if n == name)
    {
        return true;
    }
    let mut found = false;
    expr.node.for_each_child(&mut |c| found = found || calls_on(c, name));
    found
}

/// Whether `expr` queries `@name` as a relation: a query method on it, or a method that queries the parameter it is
/// handed to (`ids(@deals)`).
fn queries(expr: &Expr, name: &Symbol, params: &RelationParams) -> bool {
    let is_ivar = |e: &Expr| matches!(&*e.node, ExprNode::Ivar { name: n } if n == name);
    if let ExprNode::Send { recv: Some(recv), method, block: None, .. } = &*expr.node
        && is_ivar(recv)
        && crate::catalog::is_relation_builder_name(method.as_str())
    {
        return true;
    }
    if let ExprNode::Send { method, args, .. } = &*expr.node
        && args.iter().enumerate().any(|(i, a)| is_ivar(a) && params.chains(method, i))
    {
        return true;
    }
    let mut found = false;
    expr.node.for_each_child(&mut |c| found = found || queries(c, name, params));
    found
}

/// The value of the last statement, read again after what is put behind it: the statement is bound to a local where it
/// is not an assignment already. A `return` gives up its value the same way, and the read returns it.
fn kept_value(exprs: &mut [Expr]) -> Option<Expr> {
    let last = exprs.last_mut()?;
    let span = last.span;
    match &*last.node {
        ExprNode::Assign { target: LValue::Ivar { name }, .. } => {
            let mut read = Expr::new(span, ExprNode::Ivar { name: name.clone() });
            read.ty = last.ty.clone();
            return Some(read);
        }
        ExprNode::Assign { target: LValue::Var { id, name }, .. } => {
            let mut read = Expr::new(span, ExprNode::Var { id: *id, name: name.clone() });
            read.ty = last.ty.clone();
            return Some(read);
        }
        ExprNode::OpAssign { target, .. } => {
            let node = match target {
                LValue::Ivar { name } => ExprNode::Ivar { name: name.clone() },
                LValue::Var { id, name } => ExprNode::Var { id: *id, name: name.clone() },
                _ => return None,
            };
            let mut read = Expr::new(span, node);
            read.ty = last.ty.clone();
            return Some(read);
        }
        ExprNode::While { .. } => return Some(Expr::new(span, ExprNode::Lit { value: Literal::Nil })),
        ExprNode::MultiAssign { .. } => return None,
        _ => {}
    }
    // Not a fixed name: a callback may hold an app's local of it.
    let name = Symbol::from(format!("__rh_value_{}_{}", span.file.0, span.start));
    let statement = std::mem::replace(last, Expr::new(span, ExprNode::Lit { value: Literal::Nil }));
    let (value, returns) = match *statement.node {
        ExprNode::Return { value } => (value, true),
        node => {
            let mut value = Expr::new(span, node);
            value.ty = statement.ty;
            value.decisions = statement.decisions;
            (value, false)
        }
    };
    let ty = value.ty.clone();
    let mut read = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: name.clone() });
    read.ty = ty.clone();
    *last = Expr::new(span, ExprNode::Assign { target: LValue::Var { id: crate::ident::VarId(0), name }, value });
    last.ty = ty.clone();
    if returns {
        read = Expr::new(span, ExprNode::Return { value: read });
        read.ty = ty;
    }
    Some(read)
}

/// The load put between a `return`'s value and its leaving the method. Not a block's, which may leave another one.
fn load_before_returns(expr: &mut Expr, load: &Expr) {
    match &mut *expr.node {
        ExprNode::Lambda { .. } => {}
        ExprNode::Return { .. } => {
            let mut statements = vec![std::mem::replace(expr, Expr::new(load.span, ExprNode::Lit { value: Literal::Nil }))];
            if let Some(leave) = kept_value(&mut statements) {
                statements.push(load.clone());
                statements.push(leave);
            }
            let span = statements[0].span;
            *expr = Expr::new(span, ExprNode::Seq { exprs: statements });
        }
        _ => expr.node.for_each_child_mut(&mut |c| load_before_returns(c, load)),
    }
}

/// `@name = @name.to_a`, for a variable that holds a relation or records already loaded.
fn load_ivar(name: &Symbol, of: ClassId, nilable: bool, span: crate::span::Span) -> Expr {
    let send = |method: &str| {
        let mut recv = Expr::new(span, ExprNode::Ivar { name: name.clone() });
        recv.ty = Some(Ty::Relation { of: of.clone() });
        Expr::new(span, ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args: vec![], block: None, parenthesized: false })
    };
    let array = Ty::Array { elem: std::sync::Arc::new(Ty::Class { id: of.clone(), args: vec![].into() }) };
    let mut value = send("to_a");
    value.ty = Some(array.clone());
    let mut load = Expr::new(span, ExprNode::Assign { target: LValue::Ivar { name: name.clone() }, value });
    load.ty = Some(array);
    if !nilable {
        return load;
    }
    let mut cond = send("nil?");
    cond.ty = Some(Ty::Bool);
    let nil = Expr::new(span, ExprNode::Lit { value: Literal::Nil });
    Expr::new(span, ExprNode::If { cond, then_branch: nil, else_branch: load })
}

fn rewrite(expr: &mut Expr, mixed: &[Symbol], nilable: &[Symbol], params: &RelationParams) {
    if let ExprNode::Seq { exprs } = &mut *expr.node {
        // Loaded after its last query instead of at the assignment.
        let mut loads: Vec<(usize, Expr)> = Vec::new();
        let mut deferred: Vec<(&Symbol, usize)> = Vec::new();
        for name in mixed {
            if !exprs.iter().any(|e| queries(e, name, params)) {
                continue;
            }
            let Some(j) = exprs.iter().rposition(|e| queries(e, name, params) || calls_on(e, name)) else { continue };
            let Some((first, of)) = exprs[..j].iter().enumerate().find_map(|(i, e)| assigned_relation(e, name).map(|of| (i, of))) else { continue };
            if !exprs[j..].iter().any(|e| assigned_relation(e, name).is_some()) {
                let load = load_ivar(name, of, nilable.contains(name), exprs[j].span);
                let last = exprs.len() - 1;
                for (i, e) in exprs.iter_mut().enumerate().take(j + 1).skip(first + 1) {
                    // The body's own last `return` is `kept_value`'s.
                    if i != last || !matches!(&*e.node, ExprNode::Return { .. }) {
                        load_before_returns(e, &load);
                    }
                }
                loads.push((j + 1, load));
                deferred.push((name, j));
            }
        }
        for i in 0..exprs.len() {
            // If a later statement in this block chains off `@x` to reassign
            // `@x` (e.g. `@comments = @comments.where(...)` followed by
            // `@comments = @comments.to_a`), do not materialize this earlier
            // Relation assignment into an Array.
            let skip: Vec<Symbol> = mixed
                .iter()
                .filter(|name| exprs[i + 1..].iter().any(|later| later_chains_ivar(later, name) || queries(later, name, params))
                    || deferred.iter().any(|(n, last)| n == name && i < *last))
                .cloned()
                .collect();
            if skip.is_empty() {
                rewrite(&mut exprs[i], mixed, nilable, params);
            } else {
                let allowed: Vec<Symbol> =
                    mixed.iter().filter(|name| !skip.contains(name)).cloned().collect();
                if !allowed.is_empty() {
                    rewrite(&mut exprs[i], &allowed, nilable, params);
                }
            }
        }
        loads.sort_by_key(|(at, _)| *at);
        // Not simply after the last statement, whose value a helper answers.
        if loads.last().is_some_and(|(at, _)| *at == exprs.len()) {
            match kept_value(exprs) {
                Some(value) => exprs.push(value),
                None => loads.retain(|(at, _)| *at < exprs.len()),
            }
        }
        for (at, load) in loads.into_iter().rev() {
            exprs.insert(at, load);
        }
        return;
    }
    expr.node.for_each_child_mut(&mut |child| rewrite(child, mixed, nilable, params));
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
