//! A plain module whose `self.included(base)` hook mixes another module
//! into every class that includes it:
//!
//! ```ruby
//! module Shippable
//!   def self.included(base)
//!     base.class_eval do
//!       include Weighed
//!     end
//!   end
//! end
//! ```
//!
//! The hook itself survives emission and runs at load time, so a class
//! that includes `Shippable` still gets `Weighed`'s instance methods. What
//! it cannot supply is the half `ActiveSupport::Concern` provides: the
//! emitted modules carry no Concern, so
//! `Weighed.included(Shippable)` never runs its `included do` block
//! (a `scope`, a callback, an accessor) and `Weighed::ClassMethods` is
//! never extended into the includer.
//!
//! So the include is written into each includer as if the source had
//! written it there, right after the `include` that reaches the hook: a
//! model's body takes an `include` statement, which the concern splice
//! carries the block's items through; a library class takes it among its
//! includes, which `library_concern_items` reads the same way.
//!
//! Only those two shapes are read, as the LEADING top-level statements of
//! the hook whose receiver is its own parameter: the scan stops at the
//! first statement of any other shape (a condition, a guard, another
//! receiver, `send(:include, …)`), which is left as written, and the
//! emitted program behaves as it did before. A `class_eval` block's own
//! statements follow the same rule, so a guard inside it stops the scan
//! too.
//!
//! A reopened module's later `self.included` REPLACES the earlier one, as
//! Ruby redefines the method: only the last definition is read.

use crate::det::{HashMap, HashSet};

use crate::App;
use crate::dialect::{MethodReceiver, ModelBodyItem};
use crate::expr::{Expr, ExprNode};
use crate::ident::{ClassId, Symbol};

/// For each index in `lc.includes`, the earliest index sharing its statement ID
/// (using `lc.include_statements` when aligned, falling back to `of_spans` when
/// spans are aligned, or the index itself otherwise). Separate statements with
/// equal spans (e.g. a `class_eval` loop) get distinct first-indices so they
/// sort forward while multi-argument `include A, B` shares one first-index and
/// reverses its arguments.
pub(super) fn include_stmt_first_indices(lc: &crate::dialect::LibraryClass) -> Vec<usize> {
    let n = lc.includes.len();
    let owned_ids;
    let ids: Option<&[u32]> = if lc.include_statements.len() == n {
        Some(&lc.include_statements)
    } else if lc.include_spans.len() == n {
        owned_ids = crate::dialect::include_statements::of_spans(&lc.include_spans);
        Some(&owned_ids)
    } else {
        None
    };
    let Some(ids) = ids else {
        return (0..n).collect();
    };
    let mut first_for_id: HashMap<u32, usize> = HashMap::default();
    let mut out = Vec::with_capacity(n);
    for (idx, &stmt_id) in ids.iter().enumerate() {
        let first = *first_for_id.entry(stmt_id).or_insert(idx);
        out.push(first);
    }
    out
}

/// Indices into `lc.includes` in Ruby's hook execution order: separate
/// statements forward (by span, then statement order for equal-span loops),
/// and arguments within one statement in reverse (`include A, B` runs B then A).
pub(super) fn include_exec_order(lc: &crate::dialect::LibraryClass) -> Vec<usize> {
    let mut ordered_indices: Vec<usize> = (0..lc.includes.len()).collect();
    if lc.include_spans.len() == lc.includes.len() {
        let stmt_first = include_stmt_first_indices(lc);
        ordered_indices.sort_by_key(|&idx| {
            let s = lc.include_spans[idx];
            if s.is_synthetic() {
                (1u8, u32::MAX, idx, std::cmp::Reverse(0usize))
            } else {
                (0u8, s.start, stmt_first[idx], std::cmp::Reverse(idx))
            }
        });
    }
    ordered_indices
}

/// Returns triggering include origins for synthetic includes added to library
/// classes: `(lc_index, inc_index) -> (trigger_span, trigger_direct_idx, seq)`
/// so `library_concern_items::splice` orders hook-added includes at the
/// triggering include's execution point without moving their synthetic spans
/// into the source-ordered emitted body.
pub(super) fn carry(app: &mut App) -> HashMap<(usize, usize), (crate::span::Span, usize, usize)> {
    let mut hops: HashMap<ClassId, Vec<ClassId>> = HashMap::default();
    for lc in app.library_classes.iter().filter(|lc| lc.is_module) {
        // The LAST definition of `self.included` is the live hook: a
        // reopened module's later opening REPLACES the earlier hook
        // rather than adding to it. A later hook that includes nothing
        // clears the earlier expansion, and one this scan cannot read
        // (no single `base` parameter) is still a replacement — expanding
        // the stale earlier hook would mix a module in where Rails does
        // not.
        let Some(method) = lc
            .methods
            .iter()
            .filter(|m| m.receiver == MethodReceiver::Class && m.name.as_str() == "included")
            .next_back()
        else {
            continue;
        };
        let mut included: Vec<ClassId> = Vec::new();
        if let [base] = method.params.as_slice() {
            let mut written = Vec::new();
            hook_includes(&method.body, &base.name, &mut written);
            for path in written {
                if let Some(module) = resolve(&lc.name, &path, app) {
                    included.push(module);
                }
            }
        }
        hops.insert(lc.name.clone(), included);
    }
    if hops.is_empty() {
        return HashMap::default();
    }
    for model in &mut app.models {
        let mut executed: HashSet<ClassId> = HashSet::default();
        let mut i = 0;
        while i < model.body.len() {
            let Some((mixins, span)) = include_statement(&model.body[i]) else {
                i += 1;
                continue;
            };
            let mut added: Vec<ModelBodyItem> = Vec::new();
            for direct in mixins {
                if !executed.insert(direct.clone()) {
                    continue;
                }
                let mut stack: Vec<ClassId> = hops.get(&direct).cloned().unwrap_or_default();
                stack.reverse();
                while let Some(id) = stack.pop() {
                    if !executed.insert(id.clone()) {
                        continue;
                    }
                    // `Shippable`'s own hook may include a module with a hook.
                    if let Some(next_hops) = hops.get(&id) {
                        for next in next_hops.iter().rev() {
                            stack.push(next.clone());
                        }
                    }
                    added.push(ModelBodyItem::Unknown {
                        expr: include_expr(&id, span),
                        leading_comments: Vec::new(),
                        leading_blank_line: false,
                    });
                }
            }
            let count = added.len();
            if count > 0 {
                model.body.splice(i + 1..i + 1, added);
                i += count;
            }
            i += 1;
        }
    }
    // A library class keeps its includes as ids, and the concern items a
    // module's block carries are spliced from them.
    let mut additions: Vec<(usize, ClassId, crate::span::Span, usize, usize)> = Vec::new();
    let mut existing_origins: Vec<(usize, usize, crate::span::Span, usize, usize)> = Vec::new();
    for (index, lc) in app.library_classes.iter().enumerate() {
        // Not a module's: a concern included by a concern runs the hook on
        // that one's includers. Not a synthesized class's either: it has no
        // source include to reach a hook.
        if lc.is_module || lc.origin.is_some() {
            continue;
        }
        let has_spans = lc.include_spans.len() == lc.includes.len();
        let ordered_indices = include_exec_order(lc);
        let mut present: HashSet<ClassId> = lc.includes.iter().cloned().collect();
        let mut executed: HashSet<ClassId> = HashSet::default();
        for direct_idx in ordered_indices {
            let direct_mod = &lc.includes[direct_idx];
            if !executed.insert(direct_mod.clone()) {
                continue;
            }
            let trigger_span = if has_spans { lc.include_spans[direct_idx] } else { crate::span::Span::synthetic() };
            let mut stack: Vec<ClassId> = hops.get(direct_mod).cloned().unwrap_or_default();
            stack.reverse();
            let mut seq = 0usize;
            while let Some(id) = stack.pop() {
                if !executed.insert(id.clone()) {
                    continue;
                }
                if present.contains(&id) {
                    if let Some(existing_idx) = lc.includes.iter().position(|m| m == &id) {
                        existing_origins.push((index, existing_idx, trigger_span, direct_idx, seq));
                    }
                } else {
                    present.insert(id.clone());
                    additions.push((index, id.clone(), trigger_span, direct_idx, seq));
                }
                seq += 1;
                if let Some(next_hops) = hops.get(&id) {
                    for next in next_hops.iter().rev() {
                        stack.push(next.clone());
                    }
                }
            }
        }
    }
    let mut origins: HashMap<(usize, usize), (crate::span::Span, usize, usize)> = HashMap::default();
    for (index, existing_idx, trigger_span, trigger_idx, seq) in existing_origins {
        origins.entry((index, existing_idx)).or_insert((trigger_span, trigger_idx, seq));
    }
    for (index, module, trigger_span, trigger_idx, seq) in additions {
        let lc = &mut app.library_classes[index];
        // The include's span is the statement that reached the hook; the
        // include is not written in this file, so a synthetic one keeps it
        // out of the source-ordered body.
        let new_inc_idx = lc.includes.len();
        crate::dialect::include_statements::appended(&mut lc.include_statements, &lc.include_spans, new_inc_idx, crate::span::Span::synthetic());
        lc.includes.push(module);
        lc.include_spans.push(crate::span::Span::synthetic());
        origins.insert((index, new_inc_idx), (trigger_span, trigger_idx, seq));
    }
    origins
}

/// The modules an `include X, Y` model body item names, in the order
/// Ruby runs their hooks (the last argument first), with its span.
fn include_statement(item: &ModelBodyItem) -> Option<(Vec<ClassId>, crate::span::Span)> {
    let ModelBodyItem::Unknown { expr, .. } = item else { return None };
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { return None };
    if method.as_str() != "include" {
        return None;
    }
    let mixins: Vec<ClassId> = args
        .iter()
        .rev()
        .filter_map(|arg| match &*arg.node {
            ExprNode::Const { path } => Some(crate::analyze::mixin_path_id(path)),
            _ => None,
        })
        .collect();
    (!mixins.is_empty()).then_some((mixins, expr.span))
}

fn include_expr(module: &ClassId, span: crate::span::Span) -> Expr {
    let path = module.0.as_str().split("::").map(Symbol::from).collect();
    Expr::new(
        span,
        ExprNode::Send {
            recv: None,
            method: Symbol::from("include"),
            args: vec![Expr::new(span, ExprNode::Const { path })],
            block: None,
            parenthesized: false,
        },
    )
}

/// The module paths a hook's body includes on its parameter `base`, as
/// top-level statements: `base.include X` and `base.class_eval { include
/// X }`. The scan stops at the first top-level statement that is not one
/// of those — a `return unless base < ActiveRecord::Base` guard, a
/// condition around the include — because what follows it may not run on
/// this includer, and a module expanded into every includer that the guard
/// excluded is a method where Rails has none.
///
/// A statement of any other shape INSIDE the `class_eval` block stops the
/// whole scan, not only the block's own walk: a `base.class_eval { return
/// unless base.name == "P1" }` exits the hook for every includer it turns
/// away, so a `base.include W` written after it runs on P1 alone and must
/// not be carried into P2.
fn hook_includes(body: &Expr, base: &Symbol, out: &mut Vec<String>) {
    for statement in statements(body) {
        let ExprNode::Send { recv: Some(recv), method, args, block, .. } = &*statement.node else { break };
        if !matches!(&*recv.node, ExprNode::Var { name, .. } if name == base) {
            break;
        }
        match (method.as_str(), block) {
            ("class_eval" | "module_eval" | "class_exec" | "module_exec", Some(block)) => {
                let body = match &*block.node {
                    ExprNode::Lambda { body, .. } => body,
                    _ => block,
                };
                for statement in statements(body) {
                    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*statement.node else {
                        return;
                    };
                    if method.as_str() != "include" {
                        return;
                    }
                    // `include A, B` runs B's hook first.
                    out.extend(args.iter().rev().filter_map(written));
                }
            }
            ("include", None) => out.extend(args.iter().rev().filter_map(written)),
            _ => break,
        }
    }
}

/// A body's statements: a sequence's, or the one expression.
fn statements(body: &Expr) -> &[Expr] {
    match &*body.node {
        ExprNode::Seq { exprs } => exprs,
        _ => std::slice::from_ref(body),
    }
}

fn written(expr: &Expr) -> Option<String> {
    let ExprNode::Const { path } = &*expr.node else { return None };
    Some(path.iter().map(Symbol::as_str).collect::<Vec<_>>().join("::"))
}

/// `written` as Ruby resolves it from `owner`'s namespace outwards, among
/// the app's own modules and classes.
fn resolve(owner: &ClassId, written: &str, app: &App) -> Option<ClassId> {
    let (written, scope): (&str, Vec<&str>) = match written.strip_prefix("::") {
        Some(top) => (top, Vec::new()),
        None => (written, owner.0.as_str().split("::").collect()),
    };
    (0..=scope.len()).rev().find_map(|n| {
        let name = if n == 0 { written.to_string() } else { format!("{}::{written}", scope[..n].join("::")) };
        app.library_classes
            .iter()
            .find(|c| c.origin.is_none() && c.name.0.as_str() == name)
            .map(|c| c.name.clone())
    })
}
