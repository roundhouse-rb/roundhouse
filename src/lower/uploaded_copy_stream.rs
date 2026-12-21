//! `IO.copy_stream(src, dst)` → `ActionDispatch::Http::UploadedFile.copy_stream(src, dst)`
//! on Ruby-family targets (Ruby, Spinel, JRuby).
//!
//! Spinel's built-in `IO.copy_stream` accepts only String paths, `IO`, and
//! `StringIO`, raising `NoMethodError` on `ActionDispatch::Http::UploadedFile`.
//! Routing two-argument, splat-free `IO.copy_stream` calls through the runtime
//! helper lets uploaded files stream cleanly while plain `IO`/`StringIO`/paths
//! delegate to native `IO.copy_stream`.
//!
//! Kept in post-analyze lowering rather than the Ruby expression emitter so
//! snippet round-tripping (`roundhouse-ast --round-trip`) preserves the
//! original `IO` receiver IR unchanged.

use crate::expr::{Expr, ExprNode};
use crate::ident::Symbol;

pub(crate) fn rewrite_node(expr: &mut Expr) {
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &mut *expr.node else {
        return;
    };
    if method.as_str() != "copy_stream" || args.len() != 2 {
        return;
    }
    if args.iter().any(|a| matches!(&*a.node, ExprNode::Splat { .. })) {
        return;
    }
    let is_io = matches!(
        &*r.node,
        ExprNode::Const { path }
            if path.last().is_some_and(|s| s.as_str() == "IO")
                && path.iter().rev().skip(1).all(|s| s.as_str().is_empty())
    );
    if !is_io {
        return;
    }
    if let ExprNode::Const { path } = &mut *r.node {
        *path = vec![
            Symbol::from(""),
            Symbol::from("ActionDispatch"),
            Symbol::from("Http"),
            Symbol::from("UploadedFile"),
        ];
    }
}
