//! `Missing = Object.new.tap do |missing| def missing.to_s … end end.freeze`
//! (#2528, dry-core's `Undefined`): one object with methods of its own.
//!
//! No target defines a method on one object from a block, so the object gets
//! a class: `MissingObject`, under the constant's owner, holds the `def`s as
//! instance methods, and the constant becomes `MissingObject.new.freeze`.
//! The `def`s keep their lexical scope, since the class sits in the body the
//! constant is written in.
//!
//! Taken only where the class answers as the object does. The site stays the
//! `nested def` refusal otherwise:
//! - the receiver is not a bare `Object.new`, or the block takes other than
//!   one parameter;
//! - a `def` is on something other than that parameter, or repeats a name;
//! - a statement that reads the object comes before a `def`: it would find
//!   the method where Ruby has not defined it yet;
//! - the program asks the object for its class, or copies it (`dup` leaves
//!   an object's own methods behind, and would keep a class's).

use crate::App;
use crate::det::HashSet;
use crate::dialect::{LibraryClass, MethodDef, MethodReceiver, MethodVisibility};
use crate::expr::{Expr, ExprNode, GENERATED_CONST_REF};
use crate::ident::{ClassId, Symbol};
use crate::span::{SourceFile, Span};

/// What tells an object of a class of its own from a plain Object.
const TELLS: &[&str] = &["class", "dup", "instance_of?", "singleton_class", "singleton_methods", "singleton_method"];

pub(super) fn lower(app: &mut App, sources: &[SourceFile]) {
    if !app.library_classes.iter().any(|lc| lc.constants().any(|(_, value)| holds_nested_def(value))) {
        return;
    }
    let mut taken: HashSet<String> = app
        .library_classes
        .iter()
        .flat_map(|c| {
            std::iter::once(c.name.0.to_string()).chain(c.constants_by_full_name().map(|(name, _)| name))
        })
        .chain(app.models.iter().map(|m| m.name.0.to_string()))
        .collect();
    let declared = taken.clone();
    let mut made = Vec::new();
    for lc in &mut app.library_classes {
        let owner = lc.name.0.to_string();
        for (name, value) in lc.constants_mut() {
            if !holds_nested_def(value) || sources.iter().any(|s| tells(&s.text, name.as_str())) {
                continue;
            }
            let class = std::iter::once(String::new())
                .chain((2..).map(|n| n.to_string()))
                .map(|n| format!("{owner}::{name}Object{n}"))
                .find(|full| !taken.contains(full));
            let Some(class) = class else { continue };
            let id = ClassId(Symbol::from(class.as_str()));
            if let Some(mut methods) = take(value, sources, &id) {
                for method in &mut methods {
                    let defaults = method.params.iter_mut().filter_map(|p| p.default.as_mut());
                    for expr in defaults.chain([&mut method.body]) {
                        super::app::qualify_carried_constants(expr, id.0.as_str(), &declared);
                        mark_declared(expr, &declared);
                    }
                }
                taken.insert(class);
                made.push(object_class(id, methods));
            }
        }
    }
    app.library_classes.extend(made);
}

/// Rubydex reads no body of a `def` on a local, so its constants, spelled in full by now, are not looked up at their
/// spans. One the program does not declare still is, and stays reported.
fn mark_declared(e: &mut Expr, declared: &HashSet<String>) {
    if let ExprNode::Const { path } = &*e.node {
        let name = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
        if declared.contains(&name) || crate::analyze::is_core_runtime_namespace(&name) || crate::analyze::is_core_value_constant(&name) {
            e.decisions |= GENERATED_CONST_REF;
        }
    }
    e.node.for_each_child_mut(&mut |c| mark_declared(c, declared));
}

fn holds_nested_def(e: &Expr) -> bool {
    let mut found = e.nested_def().is_some();
    e.node.for_each_child(&mut |c| found = found || holds_nested_def(c));
    found
}

/// Whether `text` calls one of [`TELLS`] on the constant.
fn tells(text: &str, constant: &str) -> bool {
    text.match_indices(constant).any(|(at, _)| {
        let rest = &text[at + constant.len()..];
        let Some(call) = rest.strip_prefix('.').or_else(|| rest.strip_prefix("&.")) else { return false };
        !text[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_') && TELLS.iter().any(|t| starts_with_name(call, t))
    })
}

fn starts_with_name(text: &str, name: &str) -> bool {
    text.strip_prefix(name).is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
}

/// The methods the value's `Object.new.tap` block defines, taken out of it, with `Object` renamed to `class`.
fn take(value: &mut Expr, sources: &[SourceFile], class: &ClassId) -> Option<Vec<MethodDef>> {
    let ExprNode::Send { recv: Some(recv), method, args, block, .. } = &mut *value.node else { return None };
    if method.as_str() == "freeze" && args.is_empty() && block.is_none() {
        return take(recv, sources, class);
    }
    if method.as_str() != "tap" || !args.is_empty() || !is_object_new(recv) {
        return None;
    }
    let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. } = &mut *block.as_mut()?.node else {
        return None;
    };
    let [param] = params.as_slice() else { return None };
    if !extra_params.is_empty() {
        return None;
    }
    let statements: Vec<Expr> = match &*body.node {
        ExprNode::Seq { exprs } => exprs.clone(),
        _ => vec![body.clone()],
    };
    let mut methods: Vec<MethodDef> = Vec::new();
    let mut rest: Vec<Expr> = Vec::new();
    for statement in statements {
        let Some(def) = statement.nested_def() else {
            if holds_nested_def(&statement) {
                return None;
            }
            rest.push(statement);
            continue;
        };
        if rest.iter().any(|ahead| reads(ahead, param)) {
            return None;
        }
        let mut def = def.clone();
        if !defined_on(statement.span, sources, param.as_str()) || methods.iter().any(|m| m.name == def.name) || asks_itself(&def.body) {
            return None;
        }
        def.receiver = MethodReceiver::Instance;
        def.visibility = MethodVisibility::Public;
        def.enclosing_class = Some(class.0.clone());
        methods.push(def);
    }
    if methods.is_empty() {
        return None;
    }
    rename_object(recv, class);
    if rest.is_empty() {
        *value = recv.clone();
    } else {
        body.node = Box::new(ExprNode::Seq { exprs: rest });
    }
    Some(methods)
}

fn is_object_new(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
        if method.as_str() == "new" && args.is_empty()
            && matches!(&*recv.node, ExprNode::Const { path } if matches!(path.iter().map(|s| s.as_str()).collect::<Vec<_>>().as_slice(), ["Object"] | ["", "Object"])))
}

fn rename_object(new: &mut Expr, class: &ClassId) {
    if let ExprNode::Send { recv: Some(recv), .. } = &mut *new.node {
        recv.node = Box::new(ExprNode::Const { path: class.0.as_str().split("::").map(Symbol::from).collect() });
        recv.decisions |= GENERATED_CONST_REF;
    }
}

/// Whether the `def` at `span` is written `def param.name`.
fn defined_on(span: Span, sources: &[SourceFile], param: &str) -> bool {
    let text = (span.file.0 as usize).checked_sub(1).and_then(|i| sources.get(i)).and_then(|f| f.text.get(span.start as usize..span.end as usize));
    text.and_then(|t| t.strip_prefix("def")).is_some_and(|t| {
        t.trim_start().strip_prefix(param).is_some_and(|rest| rest.trim_start().starts_with('.'))
    })
}

fn reads(e: &Expr, local: &Symbol) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Var { name, .. } if name == local);
    e.node.for_each_child(&mut |c| found = found || reads(c, local));
    found
}

fn asks_itself(e: &Expr) -> bool {
    if let ExprNode::Send { recv, method, .. } = &*e.node
        && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
        && TELLS.contains(&method.as_str())
    {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found = found || asks_itself(c));
    found
}

fn object_class(name: ClassId, methods: Vec<MethodDef>) -> LibraryClass {
    LibraryClass {
        ..LibraryClass::new(name)
    }.with_methods(methods)
}
