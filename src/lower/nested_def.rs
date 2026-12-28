//! A nested `def` — `Class.new(Parent) { def m = ... }`, a `private
//! def` in a `tap`, a `def` inside another method's body, any method
//! defined at run time from expression position — has no IR node. Ingest keeps the site as a nil
//! stamped with the refusal (`diagnostic::NESTED_DEF`), so it is no
//! longer the silent drop it was: campfire's
//! `Class.new(WebPush::Connections::HTTP) { private def begin_transport
//! ... }` emitted as `{ private nil }`, a class without the one method
//! it was made for, and nothing said so.
//!
//! App code needs nothing here. `analyze::diagnostics` reports the
//! stamp as an error, and the emitters render it as a raise.
//!
//! A TEST is stubbed whole, as `lower::object_extend` stubs one: what
//! follows the definition is written against the method it defined, so
//! a raise at the site would leave the rest to fail one line down for a
//! reason that is not the real one. Here the test fails with the
//! refusal on every lane, and the file still links. A WARNING, like the
//! extend stub: a test that reaches for a dynamic shape is a gap to
//! record, not a reason to withhold the whole tree. Setup and helper
//! bodies keep the site-level raise and report the same warning.

use crate::app::App;
use crate::diagnostic::{NESTED_DEF, Diagnostic, DiagnosticKind, Severity};
use crate::expr::{Expr, ExprNode, Literal};

pub fn apply_nested_def_test_stub(app: &mut App) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    let lower_native = app.native_object_extend;
    for tm in &mut app.test_modules {
        if let Some(setup) = &mut tm.setup {
            if lower_native {
                lower_native_nested_defs(setup);
            }
            if let Some(d) = first_stamp(setup) {
                diags.push(d);
            }
        }
        for t in &mut tm.tests {
            if lower_native {
                lower_native_nested_defs(&mut t.body);
            }
            if let Some(d) = first_stamp(&t.body) {
                t.body = stub_expr(t.body.span, &d);
                diags.push(d);
            }
        }
        for m in &mut tm.helpers {
            if lower_native {
                lower_native_nested_defs(&mut m.body);
            }
            if let Some(d) = first_stamp(&m.body) {
                diags.push(d);
            }
        }
        if lower_native {
            for (_, val) in &mut tm.constants {
                lower_native_nested_defs(val);
            }
            for cls in &mut tm.inner_classes {
                for m in cls.methods_mut() {
                    lower_native_nested_defs(&mut m.body);
                }
                for (_, val) in cls.constants_mut() {
                    lower_native_nested_defs(val);
                }
            }
        }
    }
    diags
}

/// On Ruby-family targets (`native_object_extend`), lower:
/// - `def obj.m(...)` to `obj.define_singleton_method(:m) { |...| ... }`
/// - `def m(...)` nested inside `Data.define(...) { ... }`, `Struct.new(...) { ... }`,
///   `Class.new { ... }`, or `Module.new { ... }` blocks to `define_method(:m) { |...| ... }`
/// so dynamic test doubles execute natively instead of stubbing the test.
fn lower_native_nested_defs(expr: &mut Expr) {
    if let Some(recv) = expr.nested_def_recv().cloned()
        && let Some(method) = expr.nested_def().cloned()
        && matches!(
            expr.diagnostic(),
            Some(DiagnosticKind::Unsupported { construct, .. }) if construct.as_str() == NESTED_DEF
        )
    {
        let mut rewritten = build_define_method_call(Some(recv), "define_singleton_method", expr.span, method);
        lower_native_nested_defs(&mut rewritten);
        *expr = rewritten;
        return;
    }
    if let ExprNode::Send { recv: Some(r), method, block: Some(blk), .. } = &mut *expr.node {
        let is_class_like_builder = matches!(
            (&*r.node, method.as_str()),
            (ExprNode::Const { path }, "define") if path.last().is_some_and(|s| s.as_str() == "Data")
        ) || matches!(
            (&*r.node, method.as_str()),
            (ExprNode::Const { path }, "new")
                if path.last().is_some_and(|s| matches!(s.as_str(), "Struct" | "Class" | "Module"))
        );
        if is_class_like_builder {
            if let ExprNode::Lambda { body, .. } = &mut *blk.node {
                rewrite_nested_defs_to_define_method(body);
            }
        }
    }
    expr.node.for_each_child_mut(&mut lower_native_nested_defs);
}

fn build_define_method_call(
    recv: Option<Expr>,
    define_name: &str,
    span: crate::span::Span,
    method: crate::dialect::MethodDef,
) -> Expr {
    let mut req_params = Vec::new();
    let mut rest_param = None;
    let mut extra_params = Vec::new();
    for p in method.params {
        if !p.keyword && !p.rest && p.default.is_none() && rest_param.is_none() && extra_params.is_empty() {
            req_params.push(p.name);
        } else if !p.keyword && p.rest && rest_param.is_none() && extra_params.is_empty() {
            rest_param = Some(p.name);
        } else {
            extra_params.push(p);
        }
    }
    let block = Expr::new(
        span,
        ExprNode::Lambda {
            params: req_params,
            rest_param,
            extra_params,
            block_param: method.block_param.map(|p| p.name),
            block_locals: vec![],
            body: method.body,
            block_style: crate::expr::BlockStyle::Do,
        },
    );
    Expr::new(
        span,
        ExprNode::Send {
            recv,
            method: crate::ident::Symbol::from(define_name),
            args: vec![Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: method.name } })],
            block: Some(block),
            parenthesized: true,
        },
    )
}

fn rewrite_nested_defs_to_define_method(expr: &mut Expr) {
    if let Some(method) = expr.nested_def().cloned()
        && matches!(
            expr.diagnostic(),
            Some(DiagnosticKind::Unsupported { construct, .. }) if construct.as_str() == NESTED_DEF
        )
    {
        let recv = expr.nested_def_recv().cloned();
        let define_name = if recv.is_some() { "define_singleton_method" } else { "define_method" };
        let mut rewritten = build_define_method_call(recv, define_name, expr.span, method);
        lower_native_nested_defs(&mut rewritten);
        *expr = rewritten;
        return;
    }
    expr.node.for_each_child_mut(&mut rewrite_nested_defs_to_define_method);
}

/// The first stamped site in `expr`, as the warning it reports.
fn first_stamp(expr: &Expr) -> Option<Diagnostic> {
    if let Some(DiagnosticKind::Unsupported { target, construct, detail }) = &expr.diagnostic()
        && construct.as_str() == NESTED_DEF
    {
        let mut d = Diagnostic::unsupported(expr.span, target.clone(), NESTED_DEF, detail.clone());
        d.severity = Severity::Warning;
        return Some(d);
    }
    let mut found = None;
    expr.node.for_each_child(&mut |c| {
        if found.is_none() {
            found = first_stamp(c);
        }
    });
    found
}

/// A nil carrying the report — the ruby emitter renders it as the raise.
fn stub_expr(span: crate::span::Span, d: &Diagnostic) -> Expr {
    let mut e = Expr::new(span, ExprNode::Lit { value: Literal::Nil });
    e.set_diagnostic(Some(d.kind.clone()));
    e
}
