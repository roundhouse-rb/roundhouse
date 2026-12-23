//! ActiveSupport's `Array#second` … `#fifth` → an index read.
//!
//! Rails ships these by reopening `Array`, which is a shape only the
//! CRuby overlay can host: the transpiled runtimes cannot reopen a
//! builtin, and spinel AOT cannot dispatch a user-defined method on
//! one. Each is defined as exactly one index read — activesupport's
//! `array/access.rb` is `def second; self[1]; end` — so the rewrite is
//! the definition, not an approximation, and the receiver is evaluated
//! once either way.
//!
//! campfire's `RoomMessagesChannel.guarded_stream?` is
//! `stream_name.to_s.split(":", 2).second == STREAM_SUFFIX`, and it is
//! the FIRST thing `RoomStreamsAreAuthorized` calls on a cable
//! subscribe. Un-lowered it reached the spinel binary as a dynamic
//! dispatch and answered `undefined method 'second' for an instance of
//! Array` — which, on a target where an unhandled error in a request
//! ends the process, took the server down on the first subscribe
//! rather than failing one subscription.
//!
//! ONLY A TYPED ARRAY (OR TUPLE) RECEIVER. A tuple is an Array at run
//! time, e.g. the `[key, value]` pair a one-parameter Hash block binds,
//! and only an index inside it is read (`pair.third` is left alone). `second` also exists on
//! `ActiveRecord::Relation`, where it is `offset(1).first` — a query,
//! not an index read — and the runtime answers that one with a real
//! method and a real signature. An untyped receiver is left alone for
//! the same reason: a rewrite is only sound if the receiver is known
//! to be the Array whose definition is being inlined.

use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;
use crate::ty::Ty;

/// `(name, index)` — activesupport's `array/access.rb`, verbatim.
/// `first` and `last` are Ruby's own and need no rewrite.
const ORDINALS: [(&str, i64); 7] = [
    ("second", 1), ("third", 2), ("fourth", 3), ("fifth", 4), ("forty_two", 41), ("second_to_last", -2), ("third_to_last", -3),
];

/// The same rewrite over one TEST body, for `test_module_to_library`
/// to run once that body is typed — a test's `@messages` is bound in
/// its inlined setup and typed there, nowhere earlier. campfire's
/// messages_controller_test pages through `@messages.third` /
/// `.fourth` / `.fifth` over a `to_a`. Returns whether any ordinal
/// was rewritten so the caller can skip a follow-up type.
pub(crate) fn rewrite_body(expr: &mut Expr) -> bool {
    let mut changed = false;
    expr.node.for_each_child_mut(&mut |c| {
        if rewrite_body(c) {
            changed = true;
        }
    });
    rewrite_node(expr) || changed
}

pub(crate) fn rewrite_node(expr: &mut Expr) -> bool {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &mut *expr.node else {
        return false;
    };
    if !args.is_empty() {
        return false;
    }
    let Some((_, index)) = ORDINALS.iter().find(|(name, _)| *name == method.as_str()) else {
        return false;
    };
    // Relation answers these itself, in the query's order, where it answers `second` as an index read of its rows.
    if matches!(method.as_str(), "second_to_last" | "third_to_last" | "forty_two")
        && matches!(&recv.ty, Some(Ty::Array { .. }))
        && super::core_ext_calls::array_answer(recv, method, &[], false).is_none()
    {
        return false;
    }
    let mut index = *index;
    if let Some(Ty::Tuple { elems }) = &recv.ty
        && index < 0
    {
        index += elems.len() as i64;
    }
    // A tuple's index past its end is nil in Ruby and doesn't exist on a
    // strict target, so only an index inside it is read.
    match &recv.ty {
        Some(Ty::Array { .. }) => {}
        Some(Ty::Tuple { elems }) if usize::try_from(index).is_ok_and(|i| i < elems.len()) => {}
        _ => return false,
    }
    let span = expr.span;
    let mut idx = Expr::new(span, ExprNode::Lit { value: Literal::Int { value: index } });
    idx.ty = Some(Ty::Int);
    *method = Symbol::from("[]");
    let ExprNode::Send { args, .. } = &mut *expr.node else { return false };
    args.push(idx);
    true
}
