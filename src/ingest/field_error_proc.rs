//! The app's own `ActionView::Base.field_error_proc` as a method the form lowering calls: `FieldErrorProc.markup(tag)`.
//!
//! Rails runs the proc on a view with the field's tag, an html-safe buffer, and writes the answer, escaped unless it is
//! html-safe too. The tag is a plain String here, so a proc is compiled only where that cannot show: it reads nothing
//! but the tag, calls on it only what a buffer answers as a String does, and answers html-safe markup on every path.
//! Any other proc keeps its form fields as errors.

use std::path::Path;

use super::prism_api::*;
use ruby_prism::Node;

use crate::App;
use crate::det::HashSet;
use crate::dialect::MethodReceiver;
use crate::expr::{Expr, ExprNode, InterpPart, LValue, Literal, Pattern};
use crate::ident::Symbol;
use crate::ty::Ty;
use crate::vfs::Vfs;

pub(crate) const MODULE: &str = "FieldErrorProc";
pub(crate) const METHOD: &str = "markup";

/// Compile the proc `file` (relative to `dir`) sets into `app`, if it is one that can be. `false` leaves it refused.
pub(super) fn install<V: Vfs + ?Sized>(vfs: &V, dir: &Path, file: &str, app: &mut App) -> bool {
    let defined = app.library_classes.iter().any(|lc| lc.name.0.as_str() == MODULE) || app.models.iter().any(|m| m.name.0.as_str() == MODULE);
    // An environment's file runs in that environment alone.
    if defined || file.starts_with("config/environments/") {
        return false;
    }
    let path = dir.join(file);
    let Ok(source) = vfs.read_to_string(&path) else { return false };
    let Some(value) = assigned_proc(&source) else { return false };
    let path_str = path.to_string_lossy();
    // Register the real file text first (first-text-wins) so the blanked slice
    // parsed below keeps original offsets without replacing the file's text.
    super::sources::register(&path_str, &source);
    let Ok(value) = super::expr::ingest_ruby_program(&value, &path_str) else { return false };
    let Some((tag, body)) = proc_body(&value) else { return false };
    if !answers_markup(&tag, &body) {
        return false;
    }
    let text = format!("module {MODULE}\n  def self.{METHOD}({tag})\n    nil\n  end\nend\n");
    let (classes, diagnostics) =
        super::prism::scope(|| super::library_class::ingest_library_classes(text.as_bytes(), "<field_error_proc>"));
    let Ok(mut classes) = classes else { return false };
    if !diagnostics.is_empty() {
        return false;
    }
    let method = classes.iter_mut().flat_map(|c| c.methods_mut()).find(|m| m.receiver == MethodReceiver::Class);
    let Some(method) = method else { return false };
    method.signature = Some(crate::lower::typing::fn_sig(vec![(tag, Ty::Str)], Ty::Str));
    method.body = as_method_body(body);
    app.library_classes.extend(classes);
    true
}

/// `source` with everything but the value of its one unconditional `….field_error_proc = …` blanked, so its offsets stay.
fn assigned_proc(source: &str) -> Option<String> {
    fn find<'a>(node: &Node<'a>, out: &mut Vec<Node<'a>>) {
        if let Some(program) = node.as_program_node() {
            find(&program.statements().as_node(), out);
        } else if let Some(statements) = node.as_statements_node() {
            statements.body().iter().for_each(|n| find(&n, out));
        } else if let Some(body) = node.as_class_node().and_then(|n| n.body()).or_else(|| node.as_module_node().and_then(|n| n.body())) {
            find(&body, out);
        } else if let Some(call) = node.as_call_node() {
            match call.name().as_slice() {
                b"field_error_proc=" => out.extend(call.arguments().and_then(|a| a.arguments().iter().next())),
                b"configure" | b"after_initialize" | b"to_prepare" => {
                    if let Some(body) = call.block().and_then(|b| b.as_block_node()).and_then(|b| b.body()) {
                        find(&body, out);
                    }
                }
                b"on_load" => {
                    let on_active_support = call
                        .receiver()
                        .and_then(|r| super::util::constant_path_of(&r))
                        .is_some_and(|p| p == ["ActiveSupport"]);
                    let action_view = call
                        .arguments()
                        .and_then(|a| {
                            let mut it = a.arguments().iter();
                            let first = it.next()?;
                            (it.next().is_none()
                                && first
                                    .as_symbol_node()
                                    .is_some_and(|s| s.unescaped() == b"action_view"))
                                .then_some(())
                        })
                        .is_some();
                    if on_active_support
                        && action_view
                        && let Some(body) = call.block().and_then(|b| b.as_block_node()).and_then(|b| b.body())
                    {
                        find(&body, out);
                    }
                }
                _ => {}
            }
        }
    }
    let parsed = super::prism::parse_silent(source.as_bytes());
    let mut found = Vec::new();
    find(&parsed.node(), &mut found);
    let [value] = found.as_slice() else { return None };
    // Not a second write the walk above passed over: under a condition, it may be the one Rails is left with.
    let mut writes = Writes(0);
    ruby_prism::Visit::visit(&mut writes, &parsed.node());
    if writes.0 != 1 || source.lines().filter(|line| super::app::assigns_field_error_proc(line)).count() != 1 {
        return None;
    }
    let range = value.location().start_offset()..value.location().end_offset();
    let blank = |text: &str| text.bytes().map(|b| if b == b'\n' { '\n' } else { ' ' }).collect::<String>();
    Some(format!("{}{}", blank(&source[..range.start]), &source[range]))
}

struct Writes(usize);

impl<'pr> ruby_prism::Visit<'pr> for Writes {
    fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
        self.0 += usize::from(node.name().as_slice() == b"field_error_proc=");
        ruby_prism::visit_call_node(self, node);
    }
}

/// The proc's first parameter and its body, when it reads no other.
fn proc_body(value: &Expr) -> Option<(Symbol, Expr)> {
    let (lambda, strict) = match &*value.node {
        ExprNode::Lambda { .. } => (value, true),
        ExprNode::Send { recv: None, method, args, block: Some(block), .. }
            if args.is_empty() && matches!(method.as_str(), "proc" | "lambda") =>
        {
            (block, method.as_str() == "lambda")
        }
        ExprNode::Seq { exprs } if exprs.len() == 1 => return proc_body(&exprs[0]),
        _ => return None,
    };
    let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. } = &*lambda.node else { return None };
    let (tag, rest) = params.split_first()?;
    // A lambda given one argument too many raises.
    if !extra_params.is_empty() || rest.len() > 1 || (strict && rest.is_empty()) {
        return None;
    }
    (!rest.iter().any(|name| reads(body, name))).then(|| (tag.clone(), body.clone()))
}

fn reads(e: &Expr, name: &Symbol) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Var { name: n, .. } if n == name);
    e.node.for_each_child(&mut |c| found = found || reads(c, name));
    found
}

/// What an html-safe buffer answers as the String it holds does. Not `+`, `<<` or `insert`, which escape what they add,
/// nor `[]`, whose answer stays html-safe.
const AS_A_STRING: &[&str] = &[
    "=~", "!~", "match", "match?", "sub", "gsub", "include?", "start_with?", "end_with?", "index", "length", "size", "==", "!=", "!", "nil?",
    "empty?", "html_safe", "to_s", "to_str", "dup",
];

struct Buffers {
    /// Locals some assignment leaves html-safe.
    maybe: HashSet<Symbol>,
    /// Locals every assignment leaves html-safe.
    always: HashSet<Symbol>,
}

fn is_markup(e: &Expr, names: &HashSet<Symbol>, every: bool) -> bool {
    let is = |e: &Expr| is_markup(e, names, every);
    match &*e.node {
        ExprNode::Var { name, .. } => names.contains(name),
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. } if args.is_empty() => match method.as_str() {
            "html_safe" => true,
            "to_s" | "dup" => is(recv),
            _ => false,
        },
        ExprNode::If { then_branch, else_branch, .. } if every => is(then_branch) && is(else_branch),
        ExprNode::If { then_branch, else_branch, .. } => is(then_branch) || is(else_branch),
        ExprNode::BoolOp { left, right, .. } if !every => is(left) || is(right),
        ExprNode::Seq { exprs } => exprs.last().is_some_and(is),
        ExprNode::Assign { value, .. } => is(value),
        ExprNode::Case { arms, .. } if every => arms.iter().any(|arm| matches!(arm.pattern, Pattern::Wildcard)) && arms.iter().all(|arm| is(&arm.body)),
        ExprNode::Case { arms, .. } => arms.iter().any(|arm| is(&arm.body)),
        _ => false,
    }
}

fn answers_markup(tag: &Symbol, body: &Expr) -> bool {
    fn writes(e: &Expr, out: &mut Vec<(Symbol, Expr)>) {
        if let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &*e.node {
            out.push((name.clone(), value.clone()));
        }
        e.node.for_each_child(&mut |c| writes(c, out));
    }
    let mut assigned = Vec::new();
    writes(body, &mut assigned);
    let mut names = Buffers { maybe: HashSet::default(), always: HashSet::default() };
    names.maybe.insert(tag.clone());
    names.always.insert(tag.clone());
    names.always.extend(assigned.iter().filter(|(name, _)| assigned_first(body, name)).map(|(name, _)| name.clone()));
    // One name can settle at each round.
    for _ in 0..=assigned.len() {
        for (name, value) in &assigned {
            if is_markup(value, &names.maybe, false) {
                names.maybe.insert(name.clone());
            }
            if !is_markup(value, &names.always, true) {
                names.always.remove(name);
            }
        }
    }
    compiles(body, &names, false) && answers(body, &names)
}

/// Whether `e` gives `name` a value whichever way it runs.
fn always_assigns(e: &Expr, name: &Symbol) -> bool {
    match &*e.node {
        ExprNode::Assign { target: LValue::Var { name: n, .. }, value } => n == name || always_assigns(value, name),
        ExprNode::Seq { exprs } => exprs.iter().any(|e| always_assigns(e, name)),
        ExprNode::If { cond, then_branch, else_branch } => {
            always_assigns(cond, name) || always_assigns(then_branch, name) && always_assigns(else_branch, name)
        }
        ExprNode::Case { arms, .. } => {
            arms.iter().any(|arm| matches!(arm.pattern, Pattern::Wildcard)) && arms.iter().all(|arm| always_assigns(&arm.body, name))
        }
        _ => false,
    }
}

/// Whether the body gives `name` a value before it reads it: one only a branch assigns is nil in the other.
fn assigned_first(body: &Expr, name: &Symbol) -> bool {
    let ExprNode::Seq { exprs } = &*body.node else { return false };
    let Some(at) = exprs.iter().position(|e| always_assigns(e, name)) else { return false };
    !exprs[..at].iter().any(|e| reads(e, name))
}

/// Whether every value `e` leaves the proc with is html-safe.
fn answers(e: &Expr, names: &Buffers) -> bool {
    match &*e.node {
        ExprNode::Seq { exprs } => exprs.last().is_some_and(|last| answers(last, names)),
        ExprNode::If { then_branch, else_branch, .. } => answers(then_branch, names) && answers(else_branch, names),
        ExprNode::Case { arms, .. } => arms.iter().any(|arm| matches!(arm.pattern, Pattern::Wildcard)) && arms.iter().all(|arm| answers(&arm.body, names)),
        ExprNode::Next { value } => value.as_ref().is_some_and(|value| answers(value, names)),
        _ => is_markup(e, &names.always, true),
    }
}

/// Whether `e` reads only the tag and the proc's own locals, in ways a String answers alike.
fn compiles(e: &Expr, names: &Buffers, in_block: bool) -> bool {
    let known = match &*e.node {
        ExprNode::Lit { .. } | ExprNode::Var { .. } | ExprNode::BoolOp { .. } | ExprNode::If { .. } | ExprNode::Seq { .. } => true,
        ExprNode::StringInterp { parts } => parts.iter().all(|p| match p {
            InterpPart::Text { .. } => true,
            InterpPart::Expr { expr } => compiles(expr, names, in_block),
        }),
        ExprNode::Case { arms, .. } => arms.iter().all(|arm| matches!(arm.pattern, Pattern::Lit { .. } | Pattern::Wildcard)),
        ExprNode::Assign { target: LValue::Var { .. }, .. } => true,
        // The proc's answer, and not the answer of a block in it.
        ExprNode::Next { value } => !in_block && value.as_ref().is_some_and(|value| answers(value, names)),
        ExprNode::Lambda { params, .. } => !params.iter().any(|p| names.maybe.contains(p)),
        // A block's answer could be the buffer itself, except where it is text put into a String.
        ExprNode::Send { recv: Some(recv), method, block, .. } => {
            // Not `match(…).string`: the buffer again.
            method.as_str() != "string"
                && (!is_markup(recv, &names.maybe, false) || AS_A_STRING.contains(&method.as_str()))
                && (block.is_none() || matches!(method.as_str(), "sub" | "gsub"))
        }
        _ => false,
    };
    let in_block = in_block || matches!(&*e.node, ExprNode::Lambda { .. });
    let mut all = known;
    e.node.for_each_child(&mut |c| all = all && compiles(c, names, in_block));
    all
}

/// The proc's body as the method's: `next` returns, and the mark `answers` has read is gone.
fn as_method_body(mut e: Expr) -> Expr {
    loop {
        let marked = match &*e.node {
            ExprNode::Send { recv: Some(recv), method, args, .. } if method.as_str() == "html_safe" && args.is_empty() => recv.clone(),
            _ => break,
        };
        e = marked;
    }
    e.node.for_each_child_mut(&mut |c| *c = as_method_body(c.clone()));
    if let ExprNode::Next { value: Some(value) } = &*e.node {
        let value = value.clone();
        *e.node = ExprNode::Return { value };
    }
    e
}

/// Whether the proc is run on what `method` renders, and in a form the lowering hands to it. A field named at run time
/// and a label's block are written in pieces that the lowering does not gather.
pub(crate) fn handles(method: &str, args: &[Expr], block: bool) -> bool {
    let named = args.first().is_some_and(|a| matches!(&*a.node, ExprNode::Lit { value: Literal::Sym { .. } | Literal::Str { .. } }));
    named && (!block || method == "collection_check_boxes")
}
