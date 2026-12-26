//! `def params.format_date!(key)`: a method of one object, held in a local, for the rest of the method that defines it.
//!
//! No target defines a method on one object as it runs, so it is a lambda beside the object: `rh_params_format_date_bang =
//! ->(key) { … }`, where `self` is the local, and `params.format_date!(k)` calls it.
//!
//! Taken only where the lambda answers as the method does. The site stays the `nested def` refusal otherwise:
//! - the `def` is in a branch or a block, or its object is not a local assigned before it, or the local is assigned again;
//! - the name is called on anything but that local, anywhere in the program: the object may have been passed there;
//! - the name is one Ruby calls by itself (`to_s`, `each`), or is written as a symbol or a text, or the object is sent a
//!   name worked out as it runs;
//! - the body reads instance variables, which are the object's, runs a block on another object (`instance_eval`), or calls a
//!   method some class of the app keeps private, or one it defines under a name of Kernel's;
//! - the object is frozen, or a text or a number, which takes no method of its own;
//! - `defined?` is asked of anything beside it;
//! - a call comes before the `def`, is in the body of an earlier one, or takes a block, or the `def` is the last statement, whose answer is the method's name.

use super::view_defs::{assigned, holds_def, lambda, lambda_name, stands_alone};
use crate::App;
use crate::det::HashSet;
use crate::dialect::{MethodReceiver, MethodVisibility};
use crate::expr::{Expr, ExprNode, LValue, Literal, UNINDEXED_SCOPE_CONST_REF};
use crate::ident::{Symbol, VarId};
use crate::span::{SourceFile, Span};

const CALLED_BY_RUBY: &[&str] = &[
    "to_s", "to_str", "inspect", "to_a", "to_ary", "to_h", "to_hash", "to_proc", "to_json", "as_json", "each", "hash", "eql?", "coerce", "call",
    "initialize", "method_missing", "respond_to?", "respond_to_missing?", "nil?", "blank?", "present?", "empty?",
    "to_i", "to_int", "to_f", "to_r", "to_c", "to_sym", "to_path", "to_io", "to_regexp", "to_open", "succ", "exception", "begin", "end", "size", "length",
    "first", "last", "min", "max", "read", "write", "close", "marshal_dump", "encode_with", "deconstruct", "deconstruct_keys",
];

const REFLECTION: &[&str] = &["send", "public_send", "__send__", "method", "respond_to?", "try", "try!", "singleton_methods", "define_singleton_method"];

/// These run their block with another `self`.
const REBINDING: &[&str] = &["instance_eval", "instance_exec", "class_eval", "class_exec", "module_eval", "module_exec", "define_method"];

/// Kernel's own, which a bare call in the body still means.
const KERNEL: &[&str] =
    &["raise", "format", "sprintf", "puts", "print", "p", "pp", "warn", "rand", "sleep", "loop", "lambda", "proc", "catch", "throw", "Integer", "Float", "String", "Array", "Hash", "Rational", "BigDecimal"];

pub(super) fn lower(app: &mut App, sources: &[SourceFile]) {
    if !sources.iter().any(|source| defines_on_local(&source.text)) {
        return;
    }
    let classes = app.library_classes.iter().map(|c| c.name.0.to_string()).chain(app.models.iter().map(|m| m.name.0.to_string()));
    let values = app.library_classes.iter().flat_map(|c| c.constants.iter().map(move |(name, _)| format!("{}::{name}", c.name.0)));
    let declared: HashSet<String> = classes.chain(values).collect();
    let methods = || app.library_classes.iter().flat_map(|c| &c.methods).chain(app.models.iter().flat_map(|m| m.methods()));
    let not_bare = NotBare {
        private: methods().filter(|m| m.visibility != MethodVisibility::Public).map(|m| m.name.clone()).collect(),
        kernel: methods().map(|m| m.name.clone()).filter(|name| KERNEL.contains(&name.as_str())).collect(),
    };
    crate::lower::for_each_owned_hook_body(app, &mut |owner, body| {
        if holds_def(body)
            && let Some(lowered) = with_lambdas(body, sources, owner.map_or("", |o| o.0.as_str()), &declared, &not_bare)
        {
            *body = lowered;
        }
    });
}

/// Names a call with no receiver may not be given the local for: it would not reach a private method, or would be the
/// object's own where Kernel's is meant.
struct NotBare {
    private: HashSet<Symbol>,
    kernel: HashSet<Symbol>,
}

/// Whether some `def local.name` is written, `def self.name` aside.
fn defines_on_local(text: &str) -> bool {
    text.match_indices("def ").any(|(at, def)| {
        let rest = text[at + def.len()..].trim_start();
        let word = &rest[..rest.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(rest.len())];
        word != "self" && word.starts_with(|c: char| c.is_ascii_lowercase() || c == '_') && rest[word.len()..].starts_with('.')
    })
}

fn with_lambdas(body: &Expr, sources: &[SourceFile], owner: &str, declared: &HashSet<String>, not_bare: &NotBare) -> Option<Expr> {
    let ExprNode::Seq { exprs } = &*body.node else { return None };
    let mut lowered = body.clone();
    let mut made = Vec::new();
    if exprs.iter().any(asks_defined) || exprs.iter().filter_map(|e| e.nested_def()).any(|m| asks_defined(&m.body)) {
        return None;
    }
    // Every name bound, read or called here, in each `def` too, and each lambda's as it is made.
    let mut taken = HashSet::default();
    assigned(body, &mut taken);
    named(body, &mut taken);
    let mut kernel = not_bare.kernel.clone();
    for method in exprs.iter().filter_map(|e| e.nested_def()) {
        assigned(&method.body, &mut taken);
        named(&method.body, &mut taken);
        taken.extend(method.params.iter().map(|p| p.name.clone()));
        kernel.extend(Some(method.name.clone()).filter(|name| KERNEL.contains(&name.as_str())));
    }
    let span = (exprs.first()?.span, exprs.last()?.span);
    for at in 0..exprs.len() - 1 {
        let Some(method) = exprs[at].nested_def() else { continue };
        let Some(object) = object_of(exprs[at].span, sources) else { continue };
        let name = Symbol::from(format!("rh_{object}_{}", lambda_name(&method.name).as_str().trim_start_matches("rh_")));
        let mut own = HashSet::default();
        assigned(&method.body, &mut own);
        own.extend(method.params.iter().map(|p| p.name.clone()));
        let settled = exprs[..at].iter().any(|e| assigns(e, &object)) && !exprs[at..].iter().any(|e| assigns(e, &object));
        let mut method = method.clone();
        method.receiver = MethodReceiver::Instance;
        let parts = || method.params.iter().filter_map(|p| p.default.as_ref()).chain([&method.body]);
        if !settled
            || own.contains(&object)
            || taken.contains(&name)
            || exprs[..at].iter().any(|e| takes_no_method(e, &object))
            || exprs[at + 1..].iter().filter_map(|e| e.nested_def()).any(|later| parts().any(|e| asks_itself(e, &later.name)))
            || CALLED_BY_RUBY.contains(&method.name.as_str())
            || !stands_alone(&method, &HashSet::default())
            || parts().any(|e| reads_ivar(e) || misreads_bare(e, &not_bare.private, &kernel))
            || !called_only_here(sources, object.as_str(), method.name.as_str(), span)
            || exprs[..at].iter().any(|e| mentions(e, &method.name))
            || exprs[at + 1..].iter().chain(parts()).any(|e| called_otherwise(e, &object, &method.name))
        {
            continue;
        }
        let called = method.name.clone();
        method.params.iter_mut().filter_map(|p| p.default.as_mut()).chain([&mut method.body]).for_each(|e| {
            on_object(e, &object);
            super::app::qualify_carried_constants(e, &format!("{owner}::_"), declared);
            unindexed(e);
        });
        let ExprNode::Seq { exprs: out } = &mut *lowered.node else { return None };
        let span = out[at].span;
        out[at] = Expr::new(span, ExprNode::Assign { target: LValue::Var { id: VarId(0), name: name.clone() }, value: lambda(method, span) });
        taken.insert(name.clone());
        made.push((object, called, name));
    }
    // Once each is a lambda: one of them may call another.
    for (object, called, name) in &made {
        through_lambda(&mut lowered, object, called, name);
    }
    let answered = made.iter().all(|(object, called, _)| !calls_on(&lowered, object, called));
    (!made.is_empty() && answered).then_some(lowered)
}

/// `params` of the `def params.name` at `span`; `None` for `self` and a constant.
fn object_of(span: Span, sources: &[SourceFile]) -> Option<Symbol> {
    let text = (span.file.0 as usize).checked_sub(1).and_then(|i| sources.get(i))?.text.get(span.start as usize..span.end as usize)?;
    let (object, _) = text.strip_prefix("def")?.trim_start().split_once('.')?;
    let local = object.starts_with(|c: char| c.is_ascii_lowercase() || c == '_') && object.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    (local && object != "self").then(|| Symbol::from(object))
}

fn assigns(e: &Expr, local: &Symbol) -> bool {
    let mut out = HashSet::default();
    assigned(e, &mut out);
    out.contains(local)
}

fn reads_ivar(e: &Expr) -> bool {
    let mut found = match &*e.node {
        ExprNode::Ivar { .. } => true,
        ExprNode::Assign { target: LValue::Ivar { .. }, .. } | ExprNode::OpAssign { target: LValue::Ivar { .. }, .. } => true,
        ExprNode::MultiAssign { targets, .. } => targets.iter().any(|t| matches!(t, LValue::Ivar { .. })),
        _ => false,
    };
    e.node.for_each_child(&mut |c| found = found || reads_ivar(c));
    found
}

/// `left = 1`, `left = {}.freeze`, `left.freeze`: Ruby raises at the `def`.
fn takes_no_method(e: &Expr, local: &Symbol) -> bool {
    fn freezes(e: &Expr) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Send { method, .. } if method.as_str() == "freeze");
        e.node.for_each_child(&mut |c| found = found || freezes(c));
        found
    }
    freezes(e)
        || matches!(&*e.node, ExprNode::Assign { target: LValue::Var { name, .. }, value }
            if name == local
                && matches!(&*value.node, ExprNode::Range { .. } | ExprNode::Lit { value: Literal::Int { .. } | Literal::Float { .. } | Literal::Sym { .. } | Literal::Str { .. } }))
}

/// Every name read or called with no receiver.
fn named(e: &Expr, out: &mut HashSet<Symbol>) {
    match &*e.node {
        ExprNode::Var { name, .. } => {
            out.insert(name.clone());
        }
        ExprNode::Send { recv: None, method, .. } => {
            out.insert(method.clone());
        }
        _ => {}
    }
    e.node.for_each_child(&mut |c| named(c, out));
}

fn asks_defined(e: &Expr) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Defined { .. });
    e.node.for_each_child(&mut |c| found = found || asks_defined(c));
    found
}

/// Whether a `def`'s body calls `method` on its own object.
fn asks_itself(e: &Expr, method: &Symbol) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Send { recv, method: called, .. }
        if called == method && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)));
    e.node.for_each_child(&mut |c| found = found || asks_itself(c, method));
    found
}

/// Whether a call with no receiver would not be answered as the object answers it, once written `object.name`.
fn misreads_bare(e: &Expr, private: &HashSet<Symbol>, kernel: &HashSet<Symbol>) -> bool {
    let mut found = match &*e.node {
        ExprNode::Send { recv, method, .. } => {
            REBINDING.contains(&method.as_str()) || recv.is_none() && (private.contains(method) || kernel.contains(method))
        }
        _ => false,
    };
    e.node.for_each_child(&mut |c| found = found || misreads_bare(c, private, kernel));
    found
}

/// Whether every `.name` of the program follows the local, between the two statements, and none is written as a text.
fn called_only_here(sources: &[SourceFile], object: &str, name: &str, (from, to): (Span, Span)) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    sources.iter().enumerate().all(|(index, source)| {
        let text = source.text.as_str();
        let here = |at: usize| index + 1 == from.file.0 as usize && (from.start as usize..to.end as usize).contains(&at);
        text.match_indices(name).all(|(at, _)| {
            if text[at + name.len()..].starts_with(word) || text[..at].ends_with(word) {
                return true;
            }
            let Some(before) = text[..at].strip_suffix('.') else {
                let quoted = |quote: char| text[..at].ends_with(quote) && text[at + name.len()..].starts_with(quote);
                return !text[..at].ends_with(':') && !quoted('"') && !quoted('\'');
            };
            let on = &before[before.trim_end_matches(word).len()..];
            here(at) && (on == "self" || on == object)
        })
    })
}

fn mentions(e: &Expr, method: &Symbol) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Send { method: called, .. } if called == method);
    e.node.for_each_child(&mut |c| found = found || mentions(c, method));
    found
}

fn called_otherwise(e: &Expr, object: &Symbol, method: &Symbol) -> bool {
    let mut found = match &*e.node {
        ExprNode::Send { recv, method: called, block, .. } if called == method => {
            block.is_some()
                || !recv.as_ref().is_some_and(|r| match &*r.node {
                    ExprNode::Var { name, .. } => name == object,
                    // In the `def`'s own body.
                    ExprNode::SelfRef => true,
                    _ => false,
                })
        }
        ExprNode::Send { recv: Some(recv), method: called, .. } if REFLECTION.contains(&called.as_str()) => {
            matches!(&*recv.node, ExprNode::Var { name, .. } if name == object)
        }
        ExprNode::Lit { value: Literal::Sym { value } } => value == method,
        ExprNode::Lit { value: Literal::Str { value } } => value == method.as_str(),
        _ => false,
    };
    e.node.for_each_child(&mut |c| found = found || called_otherwise(c, object, method));
    found
}

/// The body as read from outside the object: `self`, and a call with no receiver, are the local's.
fn on_object(e: &mut Expr, object: &Symbol) {
    e.node.for_each_child_mut(&mut |c| on_object(c, object));
    let local = |span| Expr::new(span, ExprNode::Var { id: VarId(0), name: object.clone() });
    let span = e.span;
    match &mut *e.node {
        ExprNode::SelfRef => *e = local(span),
        ExprNode::Send { recv: recv @ None, method, .. } if !KERNEL.contains(&method.as_str()) => *recv = Some(local(span)),
        _ => {}
    }
}

/// Rubydex reads no body of a `def` on a local, so its constants are not looked up at their spans.
fn unindexed(e: &mut Expr) {
    if matches!(&*e.node, ExprNode::Const { .. }) {
        e.decisions |= UNINDEXED_SCOPE_CONST_REF;
    }
    e.node.for_each_child_mut(&mut unindexed);
}

fn calls_on(e: &Expr, object: &Symbol, method: &Symbol) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Send { recv: Some(recv), method: called, .. }
        if called == method && matches!(&*recv.node, ExprNode::Var { name, .. } if name == object));
    e.node.for_each_child(&mut |c| found = found || calls_on(c, object, method));
    found
}

fn through_lambda(e: &mut Expr, object: &Symbol, called: &Symbol, lambda: &Symbol) {
    e.node.for_each_child_mut(&mut |c| through_lambda(c, object, called, lambda));
    if let ExprNode::Send { recv: Some(recv), method, block: None, parenthesized, .. } = &mut *e.node
        && method == called
        && matches!(&*recv.node, ExprNode::Var { name, .. } if name == object)
    {
        *recv = Expr::new(recv.span, ExprNode::Var { id: VarId(0), name: lambda.clone() });
        *method = Symbol::from("call");
        *parenthesized = true;
    }
}
