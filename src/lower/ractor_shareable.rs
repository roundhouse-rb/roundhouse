//! `Ractor.make_shareable(value)` and `define_method(name,
//! &Ractor.shareable_proc { … })` on a target other than CRuby.
//!
//! CRuby keeps both calls as written, so the program stays as shareable
//! across Ractors as its source. No other target has `Ractor` (JRuby
//! never shipped it; Spinel's is unchecked): there the first is
//! `value.freeze` and the second `define_method(name) { … }`, which
//! define the same method. This runs before the analysis, on the app that
//! target lowers, and sets `App::ractor_lowered`, so a call it misses is
//! reported (docs/data/ruby-and-erb.md).

use crate::app::App;
use crate::expr::{Expr, ExprNode};
use crate::ident::Symbol;

pub fn lower(app: &mut App) {
    super::for_each_emit_body(app, &mut rewrite);
    app.ractor_lowered = true;
}

fn rewrite(e: &mut Expr) {
    e.node.for_each_child_mut(&mut rewrite);
    if crate::expr::ractor_make_shareable_value(e).is_some() {
        let ExprNode::Send { args, .. } = &mut *e.node else { unreachable!() };
        let value = args.pop().expect("one argument");
        *e.node = ExprNode::Send { recv: Some(value), method: Symbol::from("freeze"), args: Vec::new(), block: None, parenthesized: false };
    } else if let ExprNode::Send { method, block: Some(block), .. } = &mut *e.node
        && method.as_str() == "define_method"
        && crate::expr::ractor_shareable_proc_block(block).is_some()
        && let ExprNode::Send { block: inner, .. } = &mut *block.node
    {
        *block = inner.take().expect("a literal block");
    }
}
