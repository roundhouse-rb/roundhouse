//! `capture { concat(a); concat(b) if c; … }` → an inline accumulator
//! (lobsters' users_helper builds its stories/comments summary lines
//! this way). Rails' CaptureHelper pushes a buffer, runs the block,
//! and returns what `concat` appended; the block runs exactly once and
//! sequentially, so the whole dance lowers to
//!
//!   _cap = ""
//!   _cap = _cap + (a).to_s
//!   _cap = _cap + (b).to_s if c
//!   _cap
//!
//! as a Seq-in-value-position — no buffer stack, no Thread.current
//! (the CRuby overlay's capture becomes a dead fallback for shapes
//! this pass doesn't claim). Plain `+` concat, not `<<`: the
//! strict-lane lesson — `str <<` is outside the proven emitter
//! surface. Only bare `concat(x)` sends inside the block rewrite;
//! nested captures rewrite innermost-first via the recursion (no
//! corpus nesting; the shared `_cap` name would shadow if one
//! appears).

use crate::expr::{Expr, ExprNode, LValue};
use crate::ident::{Symbol, VarId};

/// `escapes`: the target's Strings carry Rails' mark at run time (`App::native_object_extend`), so what the block
/// hands over is escaped unless marked, and what it built is marked. Elsewhere the text is taken as it is.
pub(crate) fn rewrite_node(expr: &mut Expr, escapes: bool) {
    let is_capture = matches!(
        &*expr.node,
        ExprNode::Send { recv: None, method, args, block: Some(block), .. }
            if method.as_str() == "capture"
                && args.is_empty()
                && matches!(&*block.node, ExprNode::Lambda { .. })
    );
    if !is_capture {
        return;
    }
    let span = expr.span;
    let node = std::mem::replace(&mut *expr.node, ExprNode::Seq { exprs: vec![] });
    let ExprNode::Send { block: Some(block), .. } = node else { unreachable!() };
    let ExprNode::Lambda { body, .. } = &*block.node else { unreachable!() };
    let cap = Symbol::from("_cap");
    let mut body = body.clone();
    let appended = rewrite_concats(&mut body, &cap, escapes);
    let mut read = Expr::new(span, ExprNode::Var { id: VarId(0), name: cap.clone() });
    if escapes {
        read = send(Some(read), "html_safe", vec![], span);
    }
    let assign_cap = |value: Expr| {
        Expr::new(
            span,
            ExprNode::Assign {
                target: LValue::Var { id: VarId(0), name: cap.clone() },
                value,
            },
        )
    };
    // NOTHING APPENDED — so the block's RETURN VALUE is the capture.
    // Rails' `capture` yields into a fresh buffer and answers the
    // buffer only when the block put something there; an empty buffer
    // falls back to what the block returned. Every block written in a
    // HELPER module is that second shape — campfire's
    // `link_to … do image_tag(…) + tag.span(…) end` builds its markup
    // with `+` and returns it — and initializing a buffer nothing
    // writes to made the whole anchor render EMPTY: `<a class="btn"
    // href="/"></a>`, well-formed and missing its icon and its label.
    if !appended {
        let mut stmts = match &*body.node {
            ExprNode::Seq { exprs } if !exprs.is_empty() => exprs.clone(),
            _ => vec![body.clone()],
        };
        let value = stmts.pop().expect("non-empty");
        stmts.push(assign_cap(captured_text(value, span, escapes)));
        stmts.push(read);
        *expr.node = ExprNode::Seq { exprs: stmts };
        return;
    }
    let init = assign_cap(Expr::new(
        span,
        ExprNode::Lit { value: crate::expr::Literal::Str { value: String::new() } },
    ));
    *expr.node = ExprNode::Seq { exprs: vec![init, body, read] };
}

fn send(recv: Option<Expr>, method: &str, args: Vec<Expr>, span: crate::span::Span) -> Expr {
    Expr::new(span, ExprNode::Send { recv, method: Symbol::from(method), args, block: None, parenthesized: true })
}

fn captured_text(e: Expr, span: crate::span::Span, escapes: bool) -> Expr {
    // Marked as it is written: `html_escape` would hand it straight back.
    let marked = matches!(&*e.node, ExprNode::Send { recv: Some(_), method, args, .. } if method.as_str() == "html_safe" && args.is_empty());
    if !escapes || marked {
        return send(Some(e), "to_s", vec![], span);
    }
    let helpers = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("ActionView"), Symbol::from("ViewHelpers")] });
    send(Some(helpers), "html_escape", vec![e], span)
}

/// Rewrite `concat(...)` / `ActionView::ViewHelpers.concat(...)` inside a
/// capture block's `Lambda` body in place using `cap` as the accumulator
/// variable, returning `true` when at least one `concat` was rewritten.
/// Leaves the surrounding `ActionView::ViewHelpers.capture { ... }` intact so
/// the accumulator stays block-scoped and works in expression position.
pub(crate) fn inline_concats_in_lambda(block: &mut Expr, cap: Symbol, escapes: bool) -> bool {
    let ExprNode::Lambda { body, .. } = &mut *block.node else {
        return false;
    };
    let span = block.span;
    let mut inner = body.clone();
    if !rewrite_concats(&mut inner, &cap, escapes) {
        return false;
    }
    let init = Expr::new(
        span,
        ExprNode::Assign {
            target: LValue::Var { id: VarId(0), name: cap.clone() },
            value: Expr::new(span, ExprNode::Lit { value: crate::expr::Literal::Str { value: String::new() } }),
        },
    );
    let read = Expr::new(span, ExprNode::Var { id: VarId(0), name: cap });
    *body = Expr::new(span, ExprNode::Seq { exprs: vec![init, inner, read] });
    true
}

/// Answers whether any `concat` was rewritten — the caller needs that
/// to decide between the buffer and the block's return value.
fn rewrite_concats(e: &mut Expr, cap: &Symbol, escapes: bool) -> bool {
    // Do not reach into an inner `capture` block: its `concat` belongs to the
    // inner capture, which rewrites itself bottom-up.
    if matches!(
        &*e.node,
        ExprNode::Send { method, block: Some(_), .. } if method.as_str() == "capture"
    ) {
        return false;
    }
    let mut found = false;
    e.node.for_each_child_mut(&mut |c| {
        if rewrite_concats(c, cap, escapes) {
            found = true;
        }
    });
    let is_concat = match &*e.node {
        ExprNode::Send { recv: None, method, args, block: None, .. } => {
            method.as_str() == "concat" && args.len() == 1
        }
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "concat" && args.len() == 1 =>
        {
            matches!(
                &*r.node,
                ExprNode::Const { path }
                    if matches!(
                        path.iter().map(|s| s.as_str()).collect::<Vec<_>>().as_slice(),
                        ["ActionView", "ViewHelpers"] | ["ViewHelpers"]
                    )
            )
        }
        _ => false,
    };
    if !is_concat {
        return found;
    }
    let span = e.span;
    let node = std::mem::replace(&mut *e.node, ExprNode::Seq { exprs: vec![] });
    let ExprNode::Send { args, .. } = node else { unreachable!() };
    let arg = args.into_iter().next().unwrap();
    let text = captured_text(arg, span, escapes);
    let cap_ref = Expr::new(span, ExprNode::Var { id: VarId(0), name: cap.clone() });
    let concat = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(cap_ref),
            method: Symbol::from("+"),
            args: vec![text],
            block: None,
            parenthesized: false,
        },
    );
    *e.node = ExprNode::Assign {
        target: LValue::Var { id: VarId(0), name: cap.clone() },
        value: concat,
    };
    true
}
