//! Control-flow emit — If/Else, While/Until, Case/match, Seq, Return,
//! BoolOp (`&&`/`||`). Each function consumes the relevant IR
//! sub-fields and produces a self-contained Rust expression string.
//! The `Seq` emitter is also where the two Option-narrowing fusions
//! (`let-else` and standalone-guard-unwrap) fire, since they look at
//! adjacent statements.

use crate::expr::{Expr, ExprNode, LValue, Literal};

use super::util::{arm_body_already_value, indent, peel_nil, try_emit_case_pattern};
use super::{
    current_return_is_option, current_return_is_unit, current_return_ty,
    emit_expr, emit_expr_tail, in_constructor, in_return_tail, mark_rebound_var,
    render_self_literal, with_declared_vars_scope, with_rebound_vars_scope,
};

/// Wrap a branch's emitted body in `{ … }` only when the IR shape is
/// a multi-statement `Seq` — i.e. when Rust's parser actually needs
/// the block delimiter to absorb the statement list. Single-expr
/// branches drop the braces (rustc would otherwise flag
/// `unused_braces`). Stage 1 of #22.
fn wrap_as_block_if_multi(branch: &Expr, emitted: String) -> String {
    let multi = matches!(&*branch.node, ExprNode::Seq { exprs } if exprs.len() > 1);
    if multi {
        format!("{{ {emitted} }}")
    } else {
        emitted
    }
}

/// An `if` condition. Ruby's truthiness for every value but a Bool is
/// "not nil", and Rust wants a bool: one held as `Option<T>` is
/// `.is_some()`, and one held as the value itself is always present, so
/// `true` (keeping a receiver that isn't a plain read for its effects).
///
/// An assignment left in the condition (`a && (rec = @article)`) emits as
/// `let rec = …`, which a value held as itself always matches; a nilable
/// one is tested by the next link of the same let chain.
pub(super) fn emit_cond(cond: &Expr) -> String {
    // JSON unions preserve both boolean false and null. Empty strings
    // and numeric zero are both truthy in Ruby.
    if super::current_emit_ctx().is_some_and(|c| c.bound_inputs.contains(&cond.span))
        && let ExprNode::Var { name, .. } = &*cond.node
        && (cond.ty == Some(crate::ty::Ty::Untyped)
            || super::param_ty(name.as_str())
                .is_some_and(|ty| super::super::ty::rust_value_shaped(&ty)))
        && !matches!(cond.ty, Some(crate::ty::Ty::Bool))
    {
        let name = super::util::escape_rust_keyword(name.as_str());
        return format!(
            "!matches!(&{name}, serde_json::Value::Null | serde_json::Value::Bool(false))"
        );
    }
    if holds_object(cond) {
        match &*cond.node {
            ExprNode::BoolOp { op, left, right, .. } => {
                let and = matches!(op, crate::expr::BoolOpKind::And);
                let operand = |e: &Expr| {
                    let s = emit_cond(e);
                    let or = matches!(&*e.node, ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, .. });
                    if and && or { format!("({s})") } else { s }
                };
                return format!("{} {} {}", operand(left), if and { "&&" } else { "||" }, operand(right));
            }
            ExprNode::Send { recv: Some(inner), method, .. } if method.as_str() == "!" => {
                return format!("!({})", emit_cond(inner));
            }
            _ => {}
        }
    }
    let cond_s = emit_expr(cond);
    let assigned = match &*cond.node {
        ExprNode::Assign { target: LValue::Var { name, .. }, value } => Some((name, value)),
        _ => None,
    };
    let Some(ty) = cond.ty.as_ref().or(assigned.and_then(|(_, v)| v.ty.as_ref())) else { return cond_s };
    if !is_object(ty) {
        return cond_s;
    }
    let nilable = !std::ptr::eq(ty.peel_nilable(), ty);
    if let Some((name, _)) = assigned {
        let name = super::util::escape_rust_keyword(name.as_str());
        return if nilable && cond_s.starts_with("let ") { format!("{cond_s} && {name}.is_some()") } else { cond_s };
    }
    if nilable {
        return format!("{cond_s}.is_some()");
    }
    if matches!(&*cond.node, ExprNode::Ivar { .. } | ExprNode::Var { .. } | ExprNode::SelfRef) {
        "true".to_string()
    } else {
        format!("{{ let _ = &{cond_s}; true }}")
    }
}

/// A type with no `false` in it, `nil` aside.
fn is_object(ty: &crate::ty::Ty) -> bool {
    use crate::ty::Ty;
    matches!(ty.peel_nilable(), Ty::Class { .. } | Ty::Str | Ty::Sym | Ty::Int | Ty::Float | Ty::Array { .. } | Ty::Hash { .. })
}

/// Whether an operand of `&&`, `||` or `!` is a local Rust would not take as a bool.
fn holds_object(cond: &Expr) -> bool {
    match &*cond.node {
        ExprNode::BoolOp { left, right, .. } => holds_object(left) || holds_object(right),
        ExprNode::Send { recv: Some(inner), method, args, .. } if method.as_str() == "!" && args.is_empty() => holds_object(inner),
        ExprNode::Var { .. } | ExprNode::Assign { .. } => cond.ty.as_ref().is_some_and(is_object),
        _ => false,
    }
}

// Not the branch's value as the statement-form `if`'s: an `if` with no `else` is `()`, so a value there (a method's
// answer, `reset_session`'s session) does not type; its `;` discards it. Not after a `;` or a block's `}`, where the
// extra one is rustc's `redundant_semicolons` warning.
fn discard_value(branch: &Expr, text: String) -> String {
    // (nor a branch that leaves, a raise's `panic!` or a return, whose `!` any type takes)
    let diverges = matches!(&*branch.node, ExprNode::Raise { .. } | ExprNode::Return { .. })
        || text.trim_start().starts_with("panic!(");
    let valued = !diverges
        && branch.ty.as_ref().is_some_and(|t| !matches!(t, crate::ty::Ty::Nil | crate::ty::Ty::Var { .. }));
    let trimmed = text.trim_end();
    if valued && !trimmed.ends_with(';') && !trimmed.ends_with('}') { format!("{trimmed};") } else { text }
}

// initialize discards the result before Rust unifies the arms. An if
// used as an argument or assignment still needs its original value.
fn emit_branch_tail(branch: &Expr) -> String {
    let mut text = emit_expr_tail(branch);
    if super::discarded_initializer_tail() && !text.ends_with(';') {
        text.push(';');
    }
    text
}

pub(super) fn emit_if(cond: &Expr, then_branch: &Expr, else_branch: &Expr) -> String {
    // Ruby `cond ? a : b` and `if cond; a; else b; end` both lower to
    // `ExprNode::If`. The lowerer also produces this shape for the
    // modifier forms `STMT if COND` / `STMT unless COND`, with the
    // absent else branch synthesized as `Nil`. Two cases trigger
    // statement-form `if cond { ... }` (no else clause):
    //   1. then diverges (Return/Raise) AND else is Nil — the else is
    //      dead code after the diverging then.
    //   2. else is Nil — `errors << "msg" if cond` style. Implicit
    //      else=nil in Ruby returns nil; in Rust the statement form
    //      returns `()`, which matches the void-context default.
    // Both-branches-present cases (ternary, `if/else/end` with non-Nil
    // else) keep the expression form.
    let else_is_nil = matches!(
        &*else_branch.node,
        ExprNode::Lit { value: Literal::Nil }
    );
    let then_is_nil = matches!(
        &*then_branch.node,
        ExprNode::Lit { value: Literal::Nil }
    );
    if else_is_nil {
        // In the tail position of an `Option<T>`-returning function,
        // emit `if X { Some(Y) } else { None }` so the if-expression's
        // type matches the function return. Otherwise emit the
        // statement-form `if X { Y }` (returns `()`, OK for void
        // statement context).
        //
        // `Some({ then_s })` instead of `Some(then_s)` so a
        // multi-statement Seq branch parses: `Some` takes an
        // expression and a bare statement list isn't one, but a `{ … }`
        // block evaluating to its tail expression is. Single-expr
        // branches don't need the braces — skip them so rustc's
        // `unused_braces` lint stays clean (Stage 1 of #22).
        let cond_s = emit_cond(cond);
        let then_s = with_declared_vars_scope(|| emit_branch_tail(then_branch));
        let then_wrapped = wrap_as_block_if_multi(then_branch, then_s);
        if in_return_tail() && current_return_is_option() {
            // Skip the Some wrap when the inner branch already
            // produces an `Option<T>` — the `none_init_option_return_ty`
            // back-prop typed `let mut result: Option<T> = None` so the
            // Seq's tail Var read already produces `Option<T>`.
            if tail_produces_option(then_branch) {
                return format!("if {cond_s} {{ {then_wrapped} }} else {{ None }}");
            }
            let then_wrapped = owned_literal(then_branch, then_wrapped);
            return format!("if {cond_s} {{ Some({then_wrapped}) }} else {{ None }}");
        }
        // Not the statement form when the branch answers an Option: the `if` is a value, and its absent arm is nil
        if !super::discarded_initializer_tail() && answers_option_value(then_branch) {
            return format!("if {cond_s} {{ {then_wrapped} }} else {{ None }}");
        }
        return format!("if {cond_s} {{ {} }}", discard_value(then_branch, then_wrapped));
    }
    // `STMT unless COND` lowers to `If { cond, then: Nil, else: STMT }`
    // — emit as the negated single-branch form so the Nil-vs-Assign
    // branch mismatch (E0308 "if and else have incompatible types")
    // doesn't surface.
    if then_is_nil {
        let cond_s = emit_cond(cond);
        let else_s = with_declared_vars_scope(|| emit_branch_tail(else_branch));
        let else_wrapped = wrap_as_block_if_multi(else_branch, else_s);
        if in_return_tail() && current_return_is_option() {
            if tail_produces_option(else_branch) {
                return format!("if !({cond_s}) {{ {else_wrapped} }} else {{ None }}");
            }
            let else_wrapped = owned_literal(else_branch, else_wrapped);
            return format!("if !({cond_s}) {{ Some({else_wrapped}) }} else {{ None }}");
        }
        if !super::discarded_initializer_tail() && answers_option_value(else_branch) {
            return format!("if !({cond_s}) {{ {else_wrapped} }} else {{ None }}");
        }
        return format!("if !({cond_s}) {{ {} }}", discard_value(else_branch, else_wrapped));
    }
    // A literal fallback in an interpolation still needs the non-nil
    // field value, even when the enclosing method returns a string.
    if super::current_emit_ctx().is_some_and(|c| c.bound_library)
        && let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*cond.node
        && method.as_str() == "nil?" && args.is_empty()
        && let ExprNode::Ivar { name } = &*recv.node
        && matches!(&*else_branch.node, ExprNode::Ivar { name: read } if read == name)
        && let Some(storage) = super::ivar_field_ty(name.as_str())
    {
        if matches!(&*then_branch.node, ExprNode::Lit { value: Literal::Int { .. } })
            && super::util::is_option_of(&storage, &crate::Ty::Int)
        {
            return format!("{}.unwrap_or({})", emit_expr(recv), emit_expr(then_branch));
        }
        // Borrowed string arguments must produce owned text on both paths.
        if matches!(&*then_branch.node, ExprNode::Var { .. })
            && then_branch.ty == Some(crate::Ty::Str)
            && super::util::is_option_of(&storage, &crate::Ty::Str)
        {
            return format!("({}).clone().unwrap_or_else(|| ({}).to_string())", emit_expr(recv), emit_expr(then_branch));
        }
    }
    // The non-nil arm of @x.nil? ? fallback : @x reads T, even though
    // the field stores Option<T>. Match once and keep the fallback lazy.
    if in_return_tail() && !in_constructor()
        && let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*cond.node
        && super::is_nil_test(method.as_str(), args)
        && let ExprNode::Ivar { name } = &*recv.node
        && let Some(ret) = current_return_ty()
        && ret.contains_class_param()
        && super::ivar_field_ty(name.as_str()).is_some_and(|ty| super::util::is_option_of(&ty, &ret))
    {
        let (present, absent) = if method.as_str() == "!=" {
            (then_branch, else_branch)
        } else {
            (else_branch, then_branch)
        };
        if matches!(&*present.node, ExprNode::Ivar { name: read } if read == name) {
            let field = super::util::escape_rust_keyword(name.as_str());
            let fallback = with_declared_vars_scope(|| emit_expr_tail(absent));
            return format!("match self.{field}.clone() {{ Some(value) => value, None => {{ {fallback} }} }}");
        }
    }
    // Per-branch DECLARED_VARS scope: each branch's body is a separate
    // Rust scope, so a `let json = X` in one branch doesn't carry the
    // binding into the other branch or the statements after the if.
    let cond_s = emit_cond(cond);
    let arm = |branch: &Expr| {
        let text = with_declared_vars_scope(|| emit_branch_tail(branch));
        // A branch-local binding is a statement even at the end of a block.
        if matches!(&*branch.node, ExprNode::Assign { target: LValue::Var { .. }, .. })
            && text.starts_with("let ") && !text.ends_with(';')
        {
            format!("{text};")
        } else {
            text
        }
    };
    let then_s = arm(then_branch);
    let else_s = arm(else_branch);
    // Not a bare literal beside an owned String: the two arms of a Rust `if` are one type, and a literal is a `&str`
    let is_str_lit = |e: &Expr| matches!(&*e.node, ExprNode::Lit { value: Literal::Str { .. } });
    let owned = |e: &Expr, s: &str| {
        !is_str_lit(e)
            && (s.starts_with("format!(") || s.ends_with(".to_string()") || s.starts_with("String::")
                || (matches!(&*e.node, ExprNode::If { .. }) && (s.contains("format!(") || s.contains(".to_string() }"))))
    };
    // Not read off the IR, where an escape folded to a literal is still a call.
    let is_folded = |s: &str| {
        s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).is_some_and(|s| !s.replace("\\\\", "").replace("\\\"", "").contains('"'))
    };
    let is_owned = |s: &str| s.ends_with(".to_string()") || s.starts_with("format!(") || s.starts_with("ViewHelpers::raw(");
    let (then_s, else_s) = if super::discarded_initializer_tail() {
        // Both arms are complete statements. No string value escapes.
        (then_s, else_s)
    } else if is_str_lit(then_branch) && owned(else_branch, &else_s) {
        (format!("{then_s}.to_string()"), else_s)
    } else if is_str_lit(else_branch) && owned(then_branch, &then_s) {
        (then_s, format!("{else_s}.to_string()"))
    } else if is_folded(&then_s) && is_owned(&else_s) {
        (format!("{then_s}.to_string()"), else_s)
    } else if is_folded(&else_s) && is_owned(&then_s) {
        (then_s, format!("{else_s}.to_string()"))
    } else {
        (then_s, else_s)
    };
    format!("if {cond_s} {{ {then_s} }} else {{ {else_s} }}")
}

pub(super) fn emit_while(cond: &Expr, body: &Expr, until_form: bool) -> String {
    // Rust has no `until`; rewrite to `while !cond` for parity.
    let cond_s = emit_expr(cond);
    // Snapshot declared-vars like If branches: a `let mut c` inside
    // the first while must not suppress `let mut c` in a sibling
    // while (`sanitize_location` walks leading then trailing chars).
    // Locals assigned *before* the loop stay visible (the snapshot
    // includes them).
    let body_s = super::emit_loop_body(body, None);
    let cond_clause = if until_form {
        format!("!({cond_s})")
    } else {
        cond_s
    };
    format!("while {cond_clause} {{\n{}\n}}", indent(&body_s, 1))
}

// Follow only expressions evaluated first and unconditionally. In
// particular never lift a statement out of a branch or a loop body.
pub(super) fn split_nil_test(e: &Expr) -> Option<(&[Expr], Expr)> {
    let (prefix, value) = match &*e.node {
        ExprNode::If { cond, .. } => split_nil_test(cond)?,
        ExprNode::Assign { target: LValue::Var { .. }, value } => split_nil_test(value)?,
        ExprNode::Send { recv: Some(r), method, args, .. } if method.as_str() == "!" && args.is_empty() =>
            split_nil_test(r)?,
        ExprNode::Send { recv: Some(r), method, args, .. } if super::is_nil_test(method.as_str(), args)
            && r.ty.as_ref().is_some_and(|ty| super::util::is_option_ty(ty) && ty.contains_class_param()) =>
        {
            let exprs = match &*r.node {
                ExprNode::Seq { exprs } => exprs.as_slice(),
                ExprNode::Assign { .. } => std::slice::from_ref(r),
                _ => return None,
            };
            let (last, prefix) = exprs.split_last()?;
            if let ExprNode::Assign { target: LValue::Var { id, name }, .. } = &*last.node {
                let mut read = Expr::new(last.span, ExprNode::Var { id: *id, name: name.clone() });
                read.ty = last.ty.clone();
                (exprs, read)
            } else if !prefix.is_empty() {
                (prefix, last.clone())
            } else {
                return None;
            }
        }
        _ => return None,
    };
    let mut test = e.clone();
    match &mut *test.node {
        ExprNode::If { cond: child, .. } | ExprNode::Assign { value: child, .. }
        | ExprNode::Send { recv: Some(child), .. } => *child = value,
        _ => unreachable!(),
    }
    Some((prefix, test))
}

pub(super) fn emit_seq(exprs: &[Expr]) -> String {
    with_rebound_vars_scope(|| {
        // Rust statements are `;`-terminated; the last expression is
        // the block's value (no trailing `;`). The tail expression
        // inherits the enclosing function's return-tail flag.
        let mut lines = Vec::with_capacity(exprs.len());
        let last = exprs.len().saturating_sub(1);
        let mut i = 0;
        while i < exprs.len() {
            // Guard-clause let-else fusion: detect
            //   let x = OPT;
            //   if x.nil? { return nil };  (or raise, etc.)
            //   ... uses of x narrowed to non-nil ...
            // and emit as
            //   let Some(x) = OPT else { return None };
            // The body-typer narrows `x` for the subsequent statements,
            // but `let mut x = OPT` in Rust still types as `Option<T>`
            // — the let-else form hands Rust the same narrowing.
            if i + 1 <= last {
                if let Some((name, rendered)) = try_fuse_let_else(&exprs[i], &exprs[i + 1], &exprs[i + 2..]) {
                    mark_rebound_var(&name);
                    lines.push(format!("{rendered};"));
                    i += 2;
                    continue;
                }
            }
            // Standalone guard-clause unwrap: a Seq stmt of the form
            // `if x.nil? { return Y }` where `x` is a Var. Rewrite to
            // `let Some(x) = x else { return Y; };` — rebinds `x` to
            // the unwrapped value.
            if let Some((name, rendered)) = try_emit_param_guard_unwrap(&exprs[i], &exprs[i + 1..]) {
                mark_rebound_var(&name);
                lines.push(format!("{rendered};"));
                i += 1;
                continue;
            }
            let e = &exprs[i];
            // A nil test evaluates its receiver unconditionally. Keep the
            // receiver's leading assignments in the surrounding Ruby scope
            // so later statements can still read the locals they introduce.
            let expanded;
            let e = if let Some((prefix, test)) = split_nil_test(e) {
                for stmt in prefix { lines.push(format!("{};", emit_expr(stmt))); }
                expanded = test;
                &expanded
            } else { e };
            // Trailing `nil` in a void-return Ruby method: drop. Lit::Nil
            // emits as `None` (Option::None constructor), which fails
            // E0308 in a function declared `-> ()`. Rust functions
            // implicitly return `()` at the end of a block.
            if i == last
                && current_return_is_unit()
                && matches!(&*e.node, ExprNode::Lit { value: Literal::Nil })
            {
                if !lines.is_empty() {
                    let last_line = lines.last_mut().unwrap();
                    if !last_line.ends_with(';') {
                        last_line.push(';');
                    }
                }
                i += 1;
                continue;
            }
            let s = if i == last || super::discarded_initializer_tail() {
                emit_expr_tail(e)
            } else {
                emit_expr(e)
            };
            // Unit-return tail: append `;` to discard the tail value.
            // Without this, a `bool`-returning tail like
            // `instance.save()` at the end of a `fn () -> ()` trips
            // E0308. Lit::Nil tail was already handled above; this
            // covers the non-Nil expression case (Send returning T,
            // Var/Ivar reads, etc.). The `()` block-value falls
            // through implicitly after the `;`.
            // A tail `_ = x` is `let _ = x`, a statement with no value,
            // so it keeps its `;` and the block is `()`.
            let is_discard = matches!(
                &*e.node,
                ExprNode::Assign { target: LValue::Var { name, .. }, .. }
                    if name.as_str() == "_"
            );
            if i == last && !current_return_is_unit() && !is_discard {
                lines.push(s);
            } else {
                lines.push(format!("{s};"));
            }
            i += 1;
        }
        lines.join("\n")
    })
}

pub(super) fn emit_return(value: &Expr) -> String {
    let is_nil = matches!(&*value.node, ExprNode::Lit { value: Literal::Nil });
    // Constructor early returns produce `Self { fields }` — Ruby's
    // `return if cond` lowers to `Return { Nil }`, but a `pub fn new
    // (...) -> Self` body returning bare `()` wouldn't typecheck.
    if in_constructor() && is_nil {
        return format!("return {}", render_self_literal());
    }
    if is_nil {
        // `return nil` in a method declared `-> T?` (lowered as
        // `Option<T>`) must emit `return None`; bare `return` is E0069
        // outside `()` / Unit returns.
        if current_return_is_option() {
            "return None".to_string()
        } else if current_return_ty()
            .as_ref()
            .is_some_and(|t| super::super::ty::rust_value_shaped(t))
        {
            "return serde_json::Value::Null".to_string()
        } else {
            "return".to_string()
        }
    } else {
        // String-literal return in a String-returning function:
        // append `.to_string()`. Skip when str_color has already
        // stamped a STR_TO_OWNED / STR_BORROW bit on the value.
        let str_color_handled = super::has_str_coercion(value);
        let needs_to_string = !str_color_handled
            && matches!(
                &*value.node,
                ExprNode::Lit { value: Literal::Str { .. } | Literal::Sym { .. } }
            )
            && matches!(
                current_return_ty().as_ref(),
                Some(crate::ty::Ty::Str) | Some(crate::ty::Ty::Sym)
            );
        // `return self` in a method declared `-> Base` — clone to
        // satisfy the owned return type.
        let needs_self_clone = matches!(&*value.node, ExprNode::SelfRef)
            && matches!(
                current_return_ty().as_ref(),
                Some(crate::ty::Ty::Class { .. })
            );
        // `return X` in an Option<T>-returning fn where X is typed T
        // (non-Option). Emit's job to insert the Some-wrap.
        // A variable or missing tuple read already uses the return
        // slot for its nil case, including an optional mixed union.
        let tuple_read = matches!(&*value.node, ExprNode::Send { recv: Some(r), method, args, .. }
            if method.as_str() == "[]" && args.len() == 1
            && r.ty.as_ref().and_then(|ty| ty.tuple_index(&args[0]))
                .is_some_and(|(index, _)| !matches!(index, crate::ty::TupleIndex::Field(_))));
        let needs_some_wrap = current_return_is_option() && !tuple_read
            && match value.ty.as_ref() {
                Some(t) if !super::util::is_option_ty(t) => true,
                _ => false,
            };
        // A `return X` always places X in return position, even when the
        // `return` statement is physically nested in a non-tail spot
        // (e.g. the guard `return @cache if @loaded` that sits as the
        // first stmt of a Seq). Set the return-tail flag so value-emit's
        // tail-aware coercions fire — notably the Ivar arm's `.clone()`
        // for a non-Copy field read, which otherwise moves out of `&self`
        // (E0507). Without this the eager-load guard `return
        // self.comments_cache` failed to compile (issue #27).
        if needs_to_string {
            format!("return {}", owned_literal(value, super::with_return_tail(true, || emit_expr_tail(value))))
        } else if needs_self_clone {
            "return self.clone()".to_string()
        } else if needs_some_wrap {
            format!("return Some({})", owned_literal(value, super::with_return_tail(true, || emit_expr_tail(value))))
        } else {
            format!("return {}", super::with_return_tail(true, || emit_expr_tail(value)))
        }
    }
}

pub(super) fn emit_bool_op(
    whole: &Expr,
    op: &crate::expr::BoolOpKind,
    left: &Expr,
    right: &Expr,
) -> String {
    // Ruby `a && b` / `a || b` are truthy-on-non-nil-non-false, not
    // bool-typed. Rust's `||` / `&&` are bool-only — direct emit only
    // works when both operands are already Ty::Bool.
    //
    // Not Rust's `&&`/`||` where the method answers a Value: either side may be the answer
    if in_return_tail()
        && current_return_ty().as_ref().is_some_and(super::super::ty::rust_value_shaped)
        && whole.ty.as_ref().is_some_and(|t| matches!(t, crate::ty::Ty::Union { .. }))
    {
        return super::send::into_value(whole, &emit_expr);
    }
    // For `Or` with a non-bool LHS, the idiomatic Ruby use is "default
    // value if LHS is nil/missing": `a || b` →
    //   - LHS Option<T>: `a.unwrap_or(b)`
    //   - LHS non-Option: `a` alone (Ruby's non-nil values are all
    //     truthy, so the RHS branch is unreachable)
    if matches!(op, crate::expr::BoolOpKind::Or) {
        let lhs_is_option = matches!(
            left.ty.as_ref(),
            Some(crate::ty::Ty::Union { variants })
                if variants.iter().any(|v| matches!(v, crate::ty::Ty::Nil))
        );
        let lhs_is_bool = matches!(left.ty.as_ref(), Some(crate::ty::Ty::Bool));
        // Not a second default: a module slot read already answers its type's default for nil, which `|| {}` / `|| []` names again
        let empty_literal = matches!(&*right.node, ExprNode::Hash { entries, .. } if entries.is_empty())
            || matches!(&*right.node, ExprNode::Array { elements, .. } if elements.is_empty());
        if lhs_is_option && empty_literal && matches!(&*left.node, ExprNode::Ivar { .. }) {
            let lhs_s = emit_expr(left);
            if lhs_s.ends_with(".unwrap_or_default()") {
                return lhs_s;
            }
        }
        if lhs_is_option {
            // `hash[k] || default` — the body-typer types `hash[k]` as
            // `Option<V>`, but rust emits Send `[]` as `hash[k]`
            // (panic-on-miss, returns &V). Detect and emit
            //   `recv.get(k).cloned().unwrap_or(default)`
            // directly — actually produces Option<V>.
            if let ExprNode::Send { recv: Some(r), method, args, .. } = &*left.node {
                if method.as_str() == "[]"
                    && args.len() == 1
                    && let Some(crate::ty::Ty::Hash { key, value }) = r.ty.as_ref().map(peel_nil)
                {
                    let key_s = if key.contains_class_param() || value.contains_class_param() {
                        super::send::generic_hash_key(key, &args[0])
                    } else {
                        emit_expr(&args[0])
                    };
                    let value_ty_untyped = matches!(value.as_ref(), crate::ty::Ty::Untyped);
                    // String default literal -> `.to_string()` (defer
                    // to str_color if already annotated).
                    let default_s = if value_ty_untyped {
                        coerce_to_value_default(right, emit_expr(right))
                    } else {
                        match &*right.node {
                            ExprNode::Lit { value: Literal::Str { .. } }
                                if !super::has_str_coercion(right) =>
                            {
                                format!("{}.to_string()", emit_expr(right))
                            }
                            _ => emit_expr(right),
                        }
                    };
                    // Thread-local module-singleton slot (ViewHelpers
                    // @slots) — borrow in place instead of cloning the
                    // map snapshot out of the slot first.
                    let get = super::module_singleton_hash_get(r, &key_s)
                        .unwrap_or_else(|| format!("{}.get({key_s}).cloned()", emit_expr(r)));
                    // Hash[K, T?] has two ways to miss: no entry or a stored nil.
                    // Only the lookup adds an extra Option around the stored value.
                    let generic = value.contains_class_param();
                    let flatten = if generic && super::util::is_option_ty(value) { ".flatten()" } else { "" };
                    let optional_default = right.ty.as_ref().is_some_and(super::util::is_option_ty)
                        || matches!(&*right.node, ExprNode::Lit { value: Literal::Nil });
                    let fallback = if generic && optional_default { "or" } else { "unwrap_or" };
                    return format!("{get}{flatten}.{fallback}({default_s})");
                }
            }
            // `Option<Untyped>` (Value) `||` literal — the default
            // needs to be `Value`-shaped.
            let lhs_inner_untyped = matches!(
                left.ty.as_ref().map(peel_nil),
                Some(crate::ty::Ty::Untyped)
            );
            // `Option<Str>` (rust emits as `Option<String>`) `||`
            // literal-str — `unwrap_or` expects `String`, but Str
            // literal emits as `&'static str`. Force `.to_string()` on
            // the literal default so the type unifies.
            let lhs_inner_str = matches!(
                left.ty.as_ref().map(peel_nil),
                Some(crate::ty::Ty::Str | crate::ty::Ty::Sym)
            );
            let rhs_s = emit_expr(right);
            let default_s = if lhs_inner_untyped {
                coerce_to_value_default(right, rhs_s)
            } else if lhs_inner_str
                && matches!(
                    &*right.node,
                    ExprNode::Lit { value: Literal::Str { .. } | Literal::Sym { .. } }
                )
                && !super::has_str_coercion(right)
            {
                format!("{rhs_s}.to_string()")
            } else {
                rhs_s
            };
            // `unwrap_or` consumes its receiver. A bare name (a local, or
            // a view parameter read as a receiverless call) is read again
            // after a guard like `(notice || "").empty?`, so it is cloned
            // rather than moved.
            let bare_name = match &*left.node {
                ExprNode::Var { .. } => true,
                ExprNode::Send { recv: None, args, block: None, .. } => args.is_empty(),
                _ => false,
            };
            let lhs_s = emit_expr(left);
            let lhs_s = if bare_name { format!("{lhs_s}.clone()") } else { lhs_s };
            return format!("{lhs_s}.unwrap_or({default_s})");
        }
        if !lhs_is_bool && left.ty.is_some() {
            // Statically non-nil — RHS unreachable in Ruby semantics. Drop.
            return emit_expr(left);
        }
    }
    match op {
        // `&&` binds tighter than `||`: an `Or` operand inside an `And`
        // must be parenthesized or precedence flips (`a && b || c`
        // parses as `(a && b) || c`, not `a && (b || c)`). This is the
        // ONLY boolean-operand case that needs parens — And-in-And,
        // And-in-Or, Or-in-Or, comparisons, and casts all bind at least
        // as tightly, so wrapping them would only draw Rust's
        // `unused_parens` lint.
        crate::expr::BoolOpKind::And => {
            format!("{} && {}", emit_and_operand(left), emit_and_operand(right))
        }
        crate::expr::BoolOpKind::Or => {
            format!("{} || {}", emit_expr(left), emit_expr(right))
        }
    }
}

/// Emit an `&&` operand, parenthesizing it when it would otherwise emit
/// as a bare `||` (which binds looser than `&&`). See `emit_bool_op`.
fn emit_and_operand(e: &Expr) -> String {
    let s = emit_expr(e);
    if emits_as_or_infix(e) { format!("({s})") } else { s }
}

/// True iff `e` is an `Or` that `emit_bool_op` renders as the infix
/// `l || r` form — NOT the `Option` `unwrap_or` rewrite or the
/// statically-non-nil RHS-drop (both emit as a primary and need no
/// wrap). MUST stay in sync with `emit_bool_op`'s `Or` branch above:
/// option LHS → unwrap_or (non-infix); non-bool *typed* LHS → RHS
/// dropped (non-infix); bool or untyped LHS → falls through to infix.
fn emits_as_or_infix(e: &Expr) -> bool {
    let ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, left, .. } = &*e.node else {
        return false;
    };
    let lhs_is_option = matches!(
        left.ty.as_ref(),
        Some(crate::ty::Ty::Union { variants })
            if variants.iter().any(|v| matches!(v, crate::ty::Ty::Nil))
    );
    let lhs_is_bool = matches!(left.ty.as_ref(), Some(crate::ty::Ty::Bool));
    !lhs_is_option && (lhs_is_bool || left.ty.is_none())
}

pub(super) fn emit_case(scrutinee: &Expr, arms: &[crate::expr::Arm], storage: Option<&crate::ty::Ty>) -> String {
    // `case scrutinee; when Pat; body; …; end` → Rust `match`. Used by
    // the model lowerer's `synth_index_read` / `synth_index_write`
    // (get_index / set_index), which dispatch on a Symbol-typed `name`
    // param against per-column literal patterns.
    //
    // Wildcard arm: synthesized based on the enclosing return type —
    // `Value::Null` for `Value`-returning fns, `()` for unit-returning
    // fns. Without an `_` arm, the match isn't exhaustive over `&str`.
    // An IR-carried guard-free Wildcard (a source `else`, or the shared
    // send grounding's raise arm) already IS the default — appending a
    // second `_` would be unreachable.
    //
    // Only literal, binding and wildcard patterns have a Rust `match`
    // form (`try_emit_case_pattern`). A range, class or other `===`
    // pattern, a nil/float literal, or a guarded arm has none — report
    // instead of inventing `_` (which would let the first such arm
    // swallow every input). Fail-closed matches Python/TS intent; the
    // supported set keeps Bind for indexer symbol dispatch, which those
    // emitters do not.
    // The diagnostic points at the first such arm's guard or pattern
    // expression; a literal pattern carries no span, so it falls back to
    // the scrutinee.
    if let Some(arm) = arms
        .iter()
        .find(|arm| arm.guard.is_some() || try_emit_case_pattern(&arm.pattern).is_none())
    {
        let span = match (&arm.guard, &arm.pattern) {
            (Some(guard), _) => guard.span,
            (None, crate::expr::Pattern::Expr { expr }) => expr.span,
            _ => scrutinee.span,
        };
        return crate::emit::diagnostics::report_unsupported(span, "rust", "Case", "");
    }
    let scrutinee_s = emit_expr(scrutinee);
    let return_ty = storage.cloned().or_else(current_return_ty);
    let return_is_value = return_ty.as_ref().is_some_and(super::super::ty::rust_value_shaped);
    // Not the literal as the pattern: no literal has the type of a Value
    let held = match &*scrutinee.node {
        ExprNode::Var { name, .. } => super::var_decl_ty(name.as_str()).or_else(|| scrutinee.ty.clone()),
        _ => scrutinee.ty.clone(),
    };
    let on_value = held.as_ref().is_some_and(super::super::ty::rust_value_shaped)
        && scrutinee.ty.as_ref().is_some_and(super::super::ty::rust_value_shaped);
    let answers_option = storage.is_none() && in_return_tail() && super::current_emit_ctx().is_some_and(|ctx| ctx.case_tail_option.get());
    let arm_strs: Vec<String> = arms
        .iter()
        .map(|arm| {
            let pat_s = on_value
                .then(|| value_case_pattern(&arm.pattern))
                .flatten()
                .or_else(|| try_emit_case_pattern(&arm.pattern))
                .expect("emit_case gated unsupported patterns above");
            if matches!(storage, Some(crate::ty::Ty::Untyped)) {
                let body = super::send::value_arm(&arm.body, &emit_expr);
                return format!("        {pat_s} => {{ {body} }}");
            }
            if let Some(ty) = storage {
                let body = with_declared_vars_scope(|| super::send::generic_value(&arm.body, ty));
                return format!("        {pat_s} => {{ {body} }}");
            }
            // Emit via `emit_expr_tail` so Ivar reads see
            // `IN_RETURN_TAIL=true` and add `.clone()` for non-Copy
            // fields. Without that, `Value::from(self.body)` below
            // would move out of `&self.body` (E0507).
            let inner_case = matches!(&*tail_of(&arm.body).node, ExprNode::Case { .. });
            let body_s = with_case_tail_option(answers_option && inner_case, || emit_branch_tail(&arm.body));
            if answers_option {
                let body_s = if inner_case { body_s } else { some_of_arm(&arm.body, body_s) };
                return format!("        {pat_s} => {{ {body_s} }}");
            }
            let body_wrapped = if return_is_value && !arm_body_already_value(&arm.body) {
                super::util::boxed(&body_s)
            } else {
                body_s
            };
            format!("        {pat_s} => {{ {body_wrapped} }}")
        })
        .collect();
    let has_default = arms
        .iter()
        .any(|a| matches!(a.pattern, crate::expr::Pattern::Wildcard) && a.guard.is_none());
    let scrutinee_s = if on_value { format!("&{scrutinee_s}") } else { scrutinee_s };
    if has_default {
        return format!("match {scrutinee_s} {{\n{}\n    }}", arm_strs.join(",\n"));
    }
    let default_arm = if return_is_value {
        "serde_json::Value::Null".to_string()
    } else if answers_option || storage.is_some_and(super::util::is_option_ty) {
        "None".to_string()
    } else {
        "()".to_string()
    };
    format!(
        "match {scrutinee_s} {{\n{}\n        _ => {default_arm},\n    }}",
        arm_strs.join(",\n"),
    )
}

pub(in crate::emit::rust) fn with_case_tail_option<R>(value: bool, f: impl FnOnce() -> R) -> R {
    let Some(ctx) = super::current_emit_ctx() else { return f() };
    let prev = ctx.case_tail_option.replace(value);
    let r = f();
    ctx.case_tail_option.set(prev);
    r
}

fn tail_of(e: &Expr) -> &Expr {
    match &*e.node {
        ExprNode::Seq { exprs } if !exprs.is_empty() => tail_of(&exprs[exprs.len() - 1]),
        _ => e,
    }
}

fn some_of_arm(body: &Expr, text: String) -> String {
    let tail = tail_of(body);
    let is_nil = |e: &Expr| matches!(&*e.node, ExprNode::Lit { value: Literal::Nil });
    let answers_already = match &*tail.node {
        ExprNode::Lit { value: Literal::Nil } | ExprNode::Return { .. } | ExprNode::Raise { .. } => true,
        // Not wrapped twice: `emit_if` wraps the present branch itself when the other is nil
        ExprNode::If { then_branch, else_branch, .. } if is_nil(then_branch) || is_nil(else_branch) => true,
        _ => tail.ty.as_ref().is_some_and(|t| super::util::is_option_ty(t) || matches!(t, crate::ty::Ty::Nil | crate::ty::Ty::Bottom)),
    };
    if answers_already || text.starts_with("panic!(") {
        return text;
    }
    let text = wrap_as_block_if_multi(body, text);
    format!("Some({})", owned_literal(body, text))
}

// Not `as_i64` alone for an Integer: Ruby's `1 === 1.0` holds.
fn value_case_pattern(pattern: &crate::expr::Pattern) -> Option<String> {
    let crate::expr::Pattern::Lit { value } = pattern else { return None };
    match value {
        Literal::Str { value } => Some(format!("serde_json::Value::String(__s) if __s == {value:?}")),
        Literal::Sym { value } => Some(format!("serde_json::Value::String(__s) if __s == {:?}", value.as_str())),
        Literal::Int { value } => Some(format!(
            "serde_json::Value::Number(__n) if __n.as_i64() == Some({value}_i64) || (__n.is_f64() && __n.as_f64() == Some({value}_f64))"
        )),
        Literal::Bool { value } => Some(format!("serde_json::Value::Bool({value})")),
        _ => None,
    }
}

/// Detect a standalone Ruby guard-clause on a Var/param:
///   return X if name.nil?
/// (or `raise X if name.nil?`). The body-typer narrows `name` to
/// non-nil for subsequent statements, but in Rust source `name` is
/// still `Option<T>` from its parameter declaration / earlier let.
/// Emit
///   let Some(name) = name else { <then-branch> };
/// which rebinds `name` to the unwrapped value.
/// A branch that is one Option-typed value (a call or a local read), not a statement whose type happens to be nil-able.
fn answers_option_value(branch: &Expr) -> bool {
    let value = match &*branch.node {
        ExprNode::Send { method, .. } => !method.as_str().ends_with('=') || matches!(method.as_str(), "==" | "!=" | "<=" | ">="),
        ExprNode::Var { .. } => true,
        _ => false,
    };
    value && branch.ty.as_ref().is_some_and(super::util::is_option_ty)
}

// Not `emit_if`, whose nil branch is a statement's unless the method returns it.
pub(super) fn emit_nil_guard(name: &crate::ident::Symbol, body: &Expr) -> Option<String> {
    let ExprNode::If { cond, then_branch, else_branch } = &*body.node else { return None };
    let ExprNode::Send { recv: Some(recv), method, args, .. } = &*cond.node else { return None };
    let asks = method.as_str() == "nil?" && args.is_empty() && matches!(&*recv.node, ExprNode::Var { name: read, .. } if read == name);
    if !asks || !matches!(&*then_branch.node, ExprNode::Lit { value: Literal::Nil }) || !body.ty.as_ref().is_some_and(super::util::is_option_ty) {
        return None;
    }
    let cond_s = emit_cond(cond);
    let value_s = with_declared_vars_scope(|| emit_expr(else_branch));
    let value_s = wrap_as_block_if_multi(else_branch, value_s);
    if else_branch.ty.as_ref().is_some_and(super::util::is_option_ty) {
        return Some(format!("if {cond_s} {{ None }} else {{ {value_s} }}"));
    }
    Some(format!("if {cond_s} {{ None }} else {{ Some({}) }}", owned_literal(else_branch, value_s)))
}

// Not left to the return coercion, which does not reach a literal under a `Some`.
pub(in crate::emit::rust) fn owned_literal(branch: &Expr, text: String) -> String {
    match &*branch.node {
        ExprNode::Lit { value: Literal::Str { .. } | Literal::Sym { .. } } if !text.ends_with(".to_string()") => format!("{text}.to_string()"),
        ExprNode::Seq { exprs }
            if text.starts_with('{') && text.trim_end_matches([' ', '\n', '}']).ends_with('"')
                && exprs.last().is_some_and(|last| matches!(&*last.node, ExprNode::Lit { value: Literal::Str { .. } })) =>
        {
            format!("{text}.to_string()")
        }
        // Not per arm: both are still `&str` here
        ExprNode::If { then_branch, else_branch, .. }
            if [then_branch, else_branch].iter().all(|b| matches!(&*b.node, ExprNode::Lit { value: Literal::Str { .. } | Literal::Sym { .. } }))
                && !text.contains(".to_string() }") =>
        {
            format!("({text}).to_string()")
        }
        _ => text,
    }
}

// The let-else optimization would shadow mutable Option storage with an
// immutable binding. Keep the guard and narrow reads at their use sites
// when a later write still needs the original slot, including in loops.
fn written_after_guard(name: &crate::ident::Symbol, slot: &Expr, rest: &[Expr]) -> bool {
    if super::param_ty(name.as_str()).is_none() { return false; }
    let mut counts = crate::det::HashMap::default();
    for expr in rest {
        // Only a replacement of a different type needs a fresh binding.
        // A concrete write to Option<T> may be followed by a nullable one.
        if let ExprNode::Assign { target: LValue::Var { name: dest, .. }, value } = &*expr.node
            && dest == name && !super::is_declared_var(name.as_str())
            && let (Some(storage), Some(rhs)) = (&slot.ty, &value.ty)
            && storage != rhs && !super::util::is_option_of(storage, rhs) && !matches!(rhs, crate::ty::Ty::Nil)
        {
            return false;
        }
        super::collect_var_assign_counts(expr, &mut counts);
        if counts.contains_key(name.as_str()) { return true; }
    }
    false
}

fn try_emit_param_guard_unwrap(guard: &Expr, rest: &[Expr]) -> Option<(String, String)> {
    use crate::ty::Ty;
    let ExprNode::If { cond, then_branch, else_branch } = &*guard.node else {
        return None;
    };
    let ExprNode::Send { recv: Some(cond_recv), method, args, .. } = &*cond.node else {
        return None;
    };
    if method.as_str() != "nil?" || !args.is_empty() {
        return None;
    }
    let ExprNode::Var { name: var_name, .. } = &*cond_recv.node else {
        return None;
    };
    // Not any union with nil: one of several types besides nil is a `serde_json::Value`, which no `let Some` binds
    let recv_is_option = cond_recv.ty.as_ref().is_some_and(super::util::is_option_ty);
    if !recv_is_option {
        return None;
    }
    let then_diverges = matches!(then_branch.ty.as_ref(), Some(Ty::Bottom));
    let else_is_nil = matches!(
        &*else_branch.node,
        ExprNode::Lit { value: Literal::Nil }
    );
    if !then_diverges || !else_is_nil || written_after_guard(var_name, cond_recv, rest) {
        return None;
    }
    let diverge_s = emit_expr_tail(then_branch);
    let n = var_name.as_str().to_string();
    Some((
        n.clone(),
        format!("let Some({n}) = {n} else {{ {diverge_s} }}"),
    ))
}

/// Detect the Ruby idiom
///   x = OPT
///   return ... if x.nil?
/// (or `raise ... if x.nil?`). Emit as
///   let Some(x) = <opt> else { <then-branch> };
fn try_fuse_let_else(assign: &Expr, guard: &Expr, rest: &[Expr]) -> Option<(String, String)> {
    use crate::ty::Ty;
    let ExprNode::Assign { target, value } = &*assign.node else {
        return None;
    };
    let LValue::Var { name: assign_name, .. } = target else {
        return None;
    };
    let value_is_option = matches!(
        value.ty.as_ref(),
        Some(Ty::Union { variants }) if variants.iter().any(|v| matches!(v, Ty::Nil))
    );
    if !value_is_option {
        return None;
    }
    let ExprNode::If { cond, then_branch, else_branch } = &*guard.node else {
        return None;
    };
    let ExprNode::Send { recv: Some(cond_recv), method, args, .. } = &*cond.node else {
        return None;
    };
    if method.as_str() != "nil?" || !args.is_empty() {
        return None;
    }
    let ExprNode::Var { name: cond_name, .. } = &*cond_recv.node else {
        return None;
    };
    if cond_name != assign_name {
        return None;
    }
    let then_diverges = matches!(then_branch.ty.as_ref(), Some(Ty::Bottom));
    let else_is_nil = matches!(
        &*else_branch.node,
        ExprNode::Lit { value: Literal::Nil }
    );
    if !then_diverges || !else_is_nil || written_after_guard(assign_name, value, rest) {
        return None;
    }
    let value_s = emit_expr(value);
    let diverge_s = emit_expr_tail(then_branch);
    let n = assign_name.as_str().to_string();
    Some((
        n.clone(),
        format!("let Some({n}) = {value_s} else {{ {diverge_s} }}"),
    ))
}

/// Wrap a literal/Var default with `serde_json::Value::from(...)` when
/// it's going to be passed to an `unwrap_or` on an
/// `Option<serde_json::Value>`. Skip the wrap when the expression
/// already produces a `Value`. Used by the BoolOp::Or peepholes.
fn coerce_to_value_default(default_expr: &Expr, raw: String) -> String {
    use crate::ty::Ty;
    let primitive = matches!(
        default_expr.ty.as_ref(),
        Some(Ty::Str | Ty::Sym | Ty::Int | Ty::Float | Ty::Bool)
    ) || matches!(
        &*default_expr.node,
        ExprNode::Lit {
            value: Literal::Str { .. }
                | Literal::Sym { .. }
                | Literal::Int { .. }
                | Literal::Float { .. }
                | Literal::Bool { .. }
        }
    );
    if primitive {
        super::util::boxed(&raw)
    } else {
        raw
    }
}

/// Avoid wrapping a branch that already emits an `Option<T>` in another
/// `Some`. A nullable IR type alone is insufficient for e.g. array indexing.
fn tail_produces_option(branch: &Expr) -> bool {
    // With query optimization off the finder stays a direct class call.
    if let ExprNode::Send { recv: Some(recv), method, block: None, .. } = &*branch.node
        && matches!(&*recv.node, ExprNode::Const { .. })
        && method.as_str() == "find_by"
        && answers_option_value(branch)
    {
        return true;
    }
    let (tail_name, exprs) = match &*branch.node {
        ExprNode::Seq { exprs } => match exprs.last() {
            Some(last) => match &*last.node {
                ExprNode::Var { name, .. } => (Some(name.as_str().to_string()), exprs.as_slice()),
                _ => return false,
            },
            None => return false,
        },
        ExprNode::Var { name, .. } => (Some(name.as_str().to_string()), &[] as &[Expr]),
        _ => return false,
    };
    let Some(name) = tail_name else { return false };
    if !current_return_is_option() {
        return false;
    }
    if exprs.is_empty() {
        return true;
    }
    exprs.iter().any(|e| matches!(
        &*e.node,
        ExprNode::Assign {
            target: crate::expr::LValue::Var { name: assign_name, .. },
            value,
        } if assign_name.as_str() == name
            && matches!(&*value.node, ExprNode::Lit { value: Literal::Nil })
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::rust::EmitCtx;
    use crate::emit::rust::expr::with_emit_ctx;
    use crate::expr::{BoolOpKind, BoolOpSurface};
    use crate::ident::{Symbol, VarId};
    use crate::span::Span;
    use crate::ty::Ty;

    fn bool_var(name: &str) -> Expr {
        let mut e = Expr::new(
            Span::synthetic(),
            ExprNode::Var { id: VarId(0), name: Symbol::from(name) },
        );
        e.ty = Some(Ty::Bool);
        e
    }

    fn bool_op(op: BoolOpKind, left: Expr, right: Expr) -> Expr {
        let mut e = Expr::new(
            Span::synthetic(),
            ExprNode::BoolOp { op, surface: BoolOpSurface::Symbol, left, right },
        );
        e.ty = Some(Ty::Bool);
        e
    }

    fn emit(e: &Expr) -> String {
        with_emit_ctx(EmitCtx::default(), || emit_expr(e))
    }

    #[test]
    fn or_operand_inside_and_is_parenthesized() {
        // `a && b && (c || d)` — the bug dropped the parens, flipping
        // precedence to `(a && b && c) || d`. `||` binds looser than
        // `&&`, so the `Or` operand must be wrapped.
        let inner_and = bool_op(BoolOpKind::And, bool_var("a"), bool_var("b"));
        let inner_or = bool_op(BoolOpKind::Or, bool_var("c"), bool_var("d"));
        let root = bool_op(BoolOpKind::And, inner_and, inner_or);
        assert_eq!(emit(&root), "a && b && (c || d)");
    }

    #[test]
    fn equal_or_tighter_precedence_operands_get_no_parens() {
        // These must stay paren-free or rustc's `unused_parens` lint
        // fires. `||` is the only operator looser than `&&`.
        let or_in_or = bool_op(
            BoolOpKind::Or,
            bool_op(BoolOpKind::Or, bool_var("a"), bool_var("b")),
            bool_var("c"),
        );
        assert_eq!(emit(&or_in_or), "a || b || c");

        let and_in_or = bool_op(
            BoolOpKind::Or,
            bool_op(BoolOpKind::And, bool_var("a"), bool_var("b")),
            bool_var("c"),
        );
        assert_eq!(emit(&and_in_or), "a && b || c");

        let and_in_and = bool_op(
            BoolOpKind::And,
            bool_op(BoolOpKind::And, bool_var("a"), bool_var("b")),
            bool_var("c"),
        );
        assert_eq!(emit(&and_in_and), "a && b && c");
    }
}
