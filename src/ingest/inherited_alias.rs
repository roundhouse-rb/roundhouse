//! `alias to from` naming a method an app ancestor defines rather than
//! the class body itself.
//!
//! graphql-client 0.25.0's `OperationDefinition < Definition` does
//! `alias operation_name definition_name`, with `definition_name`
//! defined in definition.rb. A class body only knows its own methods as
//! it is walked, so the support walk has the ingest capture such an
//! alias as the `alias_method` call it is ([`capturing`]) and notes it.
//! Once the walk is done, [`settle`] looks each original up the way
//! Ruby does when the alias runs, along the superclass chain, each
//! class's methods before its includes (when the class's own includes
//! are app modules above the alias that do not define it): a file whose
//! every such alias resolves is carried, one with an original no app
//! superclass defines (a gem's or a core class's method) is refused at
//! the alias, as the ingest refuses it elsewhere.
//!
//! After the passes that make methods, [`resolve`] gives each class the
//! copy an alias of its own method is, under the alias's name, so
//! analysis and the other targets see an ordinary method. The Ruby
//! family writes the captured call back instead
//! (`crate::expr::BODY_STATEMENT`), which Ruby resolves through the
//! ancestors as the source's alias did: [`drop_replayed_copies`].

use std::cell::{Cell, RefCell};
use std::ops::Range;

use crate::app::App;
use crate::dialect::{LibraryClass, MethodDef, MethodReceiver};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};
use crate::span::Span;

thread_local! {
    static CAPTURING: Cell<bool> = const { Cell::new(false) };
    static DEFERRED: RefCell<Vec<Span>> = const { RefCell::new(Vec::new()) };
}

/// The message an alias naming a method nothing defines refuses its
/// file with.
pub(super) const REFUSAL: &str = "alias names a method this body has not defined";

/// Runs `ingest` with keyword `alias`es of methods the body does not
/// define captured rather than refused. Returns its result with the
/// captured aliases' spans.
pub(super) fn capturing<T>(ingest: impl FnOnce() -> T) -> (T, Vec<Span>) {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            CAPTURING.with(|c| c.set(self.0));
        }
    }
    let before = DEFERRED.with(|d| d.borrow().len());
    let reset = Reset(CAPTURING.with(|c| c.replace(true)));
    let out = ingest();
    drop(reset);
    let deferred = DEFERRED.with(|d| d.borrow_mut().split_off(before));
    (out, deferred)
}

pub(super) fn is_capturing() -> bool {
    CAPTURING.with(Cell::get)
}

/// How many aliases have been captured so far, for a body that must
/// not capture any ([`captured_since`]).
pub(super) fn captured() -> usize {
    DEFERRED.with(|d| d.borrow().len())
}

/// The first alias captured after `count` ([`captured`]).
pub(super) fn captured_since(count: usize) -> Option<Span> {
    DEFERRED.with(|d| d.borrow().get(count).copied())
}

/// `alias to from` at `span`, captured as `alias_method :to, :from`.
pub(super) fn capture(to: &str, from: &str, span: Span) -> Expr {
    DEFERRED.with(|d| d.borrow_mut().push(span));
    alias_method_call(to, from, span)
}

/// A captured alias the walk resolved where it stood (a `class << self` alias of the class's `def self.m`): no longer
/// one [`settle`] looks up, which would find no call left at its span.
pub(super) fn resolved(span: Span) {
    DEFERRED.with(|d| d.borrow_mut().retain(|s| *s != span));
}

/// `alias to from` at `span` as the `alias_method :to, :from` it is.
fn alias_method_call(to: &str, from: &str, span: Span) -> Expr {
    let sym = |name: &str| Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from(name) } });
    Expr::new(
        span,
        ExprNode::Send {
            recv: None,
            method: Symbol::from("alias_method"),
            args: vec![sym(to), sym(from)],
            block: None,
            parenthesized: false,
        },
    )
}

/// A support file whose classes hold captured aliases: its path, the
/// range of `App::library_classes` its classes went to, and the
/// aliases' spans.
pub(super) struct Held {
    pub(super) path: String,
    pub(super) classes: Range<usize>,
    pub(super) spans: Vec<Span>,
}

/// Keeps the held files whose every captured alias names a method an
/// app ancestor defines, among the classes of the files not held and
/// those of the held files found carried. The rest are taken back out
/// of `app` and refused at the first alias that does not resolve.
pub(super) fn settle(app: &mut App, held: Vec<Held>) {
    if held.is_empty() {
        return;
    }
    let unresolved = |app: &App, carried: &[bool], i: usize| -> Option<Span> {
        let excluded: Vec<&Range<usize>> =
            held.iter().enumerate().filter(|(j, _)| *j != i && !carried[*j]).map(|(_, h)| &h.classes).collect();
        let candidates: Vec<&LibraryClass> = app
            .library_classes
            .iter()
            .enumerate()
            .filter(|(k, _)| !excluded.iter().any(|range| range.contains(k)))
            .map(|(_, lc)| lc)
            .collect();
        held[i].spans.iter().copied().find(|span| {
            !app.library_classes[held[i].classes.clone()].iter().any(|lc| {
                lc.unknown_calls.iter().any(|call| {
                    call.span == *span
                        && alias_call(call).is_some_and(|(receiver, _, from)| {
                            ancestor_method(&candidates, lc, from, receiver, call.span).is_some()
                                || answered_outside_the_app(&candidates, lc, from, receiver)
                        })
                })
            })
        })
    };
    let mut carried = vec![false; held.len()];
    loop {
        let mut changed = false;
        for i in 0..held.len() {
            if !carried[i] && unresolved(app, &carried, i).is_none() {
                carried[i] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // An alias Ruby resolves outside the app's classes (`answered_outside_the_app`) gets no copy, so every Ruby tree
    // writes it where the source has it, Spinel's too (an `alias_method` of a Hash subclass's `[]`).
    let mut outside: Vec<(usize, usize, String)> = Vec::new();
    {
        let candidates: Vec<&LibraryClass> = app.library_classes.iter().collect();
        for (_, h) in held.iter().enumerate().filter(|(i, _)| carried[*i]) {
            for k in h.classes.clone() {
                let lc = &app.library_classes[k];
                for (j, call) in lc.unknown_calls.iter().enumerate() {
                    let Some((receiver, _, from)) = alias_call(call) else { continue };
                    // Not a class-side one (`class << self; alias [] new; end`): the in-place replay writes the class body.
                    if receiver == MethodReceiver::Instance
                        && h.spans.contains(&call.span)
                        && ancestor_method(&candidates, lc, from, receiver, call.span).is_none()
                        && answered_outside_the_app(&candidates, lc, from, receiver)
                    {
                        outside.push((k, j, h.path.clone()));
                    }
                }
            }
        }
    }
    for (k, j, path) in outside {
        app.library_classes[k].unknown_calls[j].decisions |= crate::expr::REPLAYED_CLASS_BODY;
        // Still the gap's on the other targets, which get no copy of what the alias names.
        if super::survey::is_active() {
            super::survey::record(&super::IngestError::Unsupported { file: path, message: REFUSAL.into() });
        }
    }
    let mut refused: Vec<(usize, Span)> =
        (0..held.len()).filter(|i| !carried[*i]).filter_map(|i| Some((i, unresolved(app, &carried, i)?))).collect();
    refused.sort_by_key(|(i, _)| std::cmp::Reverse(held[*i].classes.start));
    for (i, span) in refused {
        let Held { path, classes, .. } = &held[i];
        app.library_classes.drain(classes.clone());
        app.library_class_files.retain(|(file, _)| file != path);
        app.file_programs.retain(|program| program.source != *path);
        if super::survey::is_active() {
            super::survey::record(&super::IngestError::Unsupported { file: path.clone(), message: REFUSAL.into() });
        }
        app.ingest_drops.push(crate::app::IngestDrop { span, message: REFUSAL.into() });
    }
}

/// Gives each class an alias of an ancestor's method resolves to the
/// copy of that method under the alias's name: what analysis and the
/// targets other than the Ruby family see.
pub(super) fn resolve(app: &mut App) {
    let mut copies: Vec<(usize, MethodDef)> = Vec::new();
    {
        let candidates: Vec<&LibraryClass> = app.library_classes.iter().collect();
        for (i, lc) in app.library_classes.iter().enumerate() {
            for call in &lc.unknown_calls {
                let Some((receiver, to, from)) = alias_call(call) else { continue };
                // A def of the alias's own name is the class's, later in
                // the body or another file of it, and one of the
                // original's is written below the alias, which aliases
                // the ancestor's: neither is the alias the copy
                // stands for.
                let defines = |name: &str| {
                    candidates
                        .iter()
                        .filter(|c| c.name == lc.name)
                        .flat_map(|c| c.methods.iter())
                        .any(|m| m.name.as_str() == name && m.receiver == receiver)
                };
                // `alias_method :state_without_scope, :state` in a reopening (aasm's persistence/base.rb), the original
                // in another file of the class: the gem loads, so that one ran first, and this body's own `state` is
                // written below the alias.
                if !defines(to) && !lc.methods.iter().any(|m| m.name.as_str() == from && m.receiver == receiver && (m.name_span.file != call.span.file || m.name_span.start < call.span.start)) {
                    let elsewhere: Vec<&MethodDef> = candidates
                        .iter()
                        .filter(|c| c.name == lc.name && !std::ptr::eq(**c, lc))
                        .flat_map(|c| c.methods.iter())
                        .filter(|m| m.name.as_str() == from && m.receiver == receiver)
                        .collect();
                    // Not where anything above the class could define it: then another file's def may come after the alias,
                    // which copied that one. `ancestor_method` finding none is no proof, so no declaration may name one.
                    let alone = candidates.iter().filter(|c| c.name == lc.name).all(|c| {
                        c.parent.is_none()
                            && c.includes.is_empty()
                            && !c.unknown_calls.iter().any(|call| matches!(&*call.node, ExprNode::Send { recv: None, method, .. } if matches!(method.as_str(), "include" | "prepend" | "extend")))
                    });
                    // Nor a name every object answers (`to_s`): then Object's is what an alias read ahead of the other file copies.
                    let everyones = super::library_class::OBJECT_BUILTINS.iter().any(|(name, _, _)| *name == from);
                    if let [original] = elsewhere[..]
                        && !calls_super(&original.body)
                        && alone
                        && !everyones
                    {
                        let mut copy = original.clone();
                        copy.name = Symbol::from(to);
                        copy.name_span = call.span;
                        copy.body.decisions |= crate::expr::INHERITED_ALIAS_COPY;
                        copies.push((i, copy));
                        continue;
                    }
                }
                if defines(to) || defines(from) {
                    continue;
                }
                let Some(original) = ancestor_method(&candidates, lc, from, receiver, call.span) else { continue };
                // A renamed copy's `super` would reach the ancestor's
                // method of the alias's name, not the original's.
                if calls_super(&original.body) {
                    continue;
                }
                let mut copy = original.clone();
                copy.name = Symbol::from(to);
                copy.name_span = call.span;
                copy.body.decisions |= crate::expr::INHERITED_ALIAS_COPY;
                copies.push((i, copy));
            }
        }
    }
    for (i, copy) in copies {
        app.library_classes[i].methods.push(copy);
    }
}

/// The Ruby family's classes without the copies [`resolve`] made for
/// an alias the tree writes back as the captured call.
pub(crate) fn drop_replayed_copies(classes: &mut [LibraryClass]) {
    for lc in classes {
        let replayed: Vec<(MethodReceiver, String)> = lc
            .unknown_calls
            .iter()
            .filter(|call| call.decisions & crate::expr::BODY_STATEMENT != 0)
            .filter_map(|call| alias_call(call).map(|(receiver, to, _)| (receiver, to.to_string())))
            .collect();
        lc.methods.retain(|m| {
            m.body.decisions & crate::expr::INHERITED_ALIAS_COPY == 0
                || !replayed.iter().any(|(receiver, to)| *receiver == m.receiver && to == m.name.as_str())
        });
    }
}

/// Whether `call` is an alias [`resolve`] made `lc`'s copy for, which
/// carries it where the call is not written back.
pub(crate) fn carried_by_copy(lc: &LibraryClass, call: &Expr) -> bool {
    alias_call(call).is_some_and(|(receiver, to, _)| {
        lc.methods.iter().any(|m| {
            m.body.decisions & crate::expr::INHERITED_ALIAS_COPY != 0 && m.receiver == receiver && m.name.as_str() == to
        })
    })
}

/// `alias_method :to, :from` in a class body: on the class side when it
/// is written in the class's own `class << self`.
fn alias_call(call: &Expr) -> Option<(MethodReceiver, &str, &str)> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*call.node else { return None };
    if method.as_str() != "alias_method" {
        return None;
    }
    let receiver = if call.decisions & crate::expr::SINGLETON_BODY != 0 {
        MethodReceiver::Class
    } else {
        MethodReceiver::Instance
    };
    let [to, from] = args.as_slice() else { return None };
    Some((receiver, symbol(to)?, symbol(from)?))
}

fn symbol(arg: &Expr) -> Option<&str> {
    match &*arg.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str()),
        _ => None,
    }
}

fn calls_super(expr: &Expr) -> bool {
    if matches!(&*expr.node, ExprNode::Super { .. }) {
        return true;
    }
    // Not left to the child walk: it does not enter `defined?`, and `defined?(super)` asks the alias name's super too.
    if let ExprNode::Defined { operand } = &*expr.node {
        return calls_super(operand);
    }
    let mut found = false;
    expr.node.for_each_child(&mut |c| found = found || calls_super(c));
    found
}

fn named<'a>(classes: &[&'a LibraryClass], id: &str) -> Vec<&'a LibraryClass> {
    classes.iter().copied().filter(|c| c.name.0.as_str() == id).collect()
}

/// The first definition of `name` on `receiver`'s side along `lc`'s app
/// superclasses, each one's methods before its includes, for the alias
/// at `at`. `lc`'s own includes must all be app modules written above
/// the alias that do not define `name`: Ruby aliases a method of an
/// include above it, and not of one below, which the Ruby tree writes
/// above it. A `prepend`, or an include in another file of `lc`, leaves
/// the alias unresolved.
fn ancestor_method<'a>(
    app: &[&'a LibraryClass],
    lc: &LibraryClass,
    name: &str,
    receiver: MethodReceiver,
    at: Span,
) -> Option<&'a MethodDef> {
    if named(app, lc.name.0.as_str()).into_iter().any(|c| !std::ptr::eq(c, lc) && !c.includes.is_empty()) {
        return None;
    }
    let prepends = lc.unknown_calls.iter().any(|call| {
        matches!(&*call.node, ExprNode::Send { recv: None, method, .. } if method.as_str() == "prepend")
    });
    if prepends || lc.includes.len() != lc.include_spans.len() {
        return None;
    }
    for (module, span) in lc.includes.iter().zip(&lc.include_spans) {
        if span.is_synthetic() || span.file != at.file || span.start > at.start {
            return None;
        }
        let modules: Vec<&LibraryClass> = app.iter().copied().filter(|c| c.is_module && c.name == *module).collect();
        if modules.is_empty() || modules.iter().flat_map(|c| c.methods.iter()).any(|m| m.name.as_str() == name) {
            return None;
        }
    }
    let own = |id: &str| -> Option<&'a MethodDef> {
        named(app, id).into_iter().flat_map(|c| c.methods.iter()).filter(|m| m.name.as_str() == name && m.receiver == receiver).last()
    };
    let included = |id: &str| -> Option<&'a MethodDef> {
        if receiver != MethodReceiver::Instance {
            return None;
        }
        let includes: Vec<&ClassId> = named(app, id).into_iter().flat_map(|c| c.includes.iter()).collect();
        includes.into_iter().rev().find_map(|module| {
            app.iter()
                .filter(|c| c.is_module && c.name == *module)
                .flat_map(|c| c.methods.iter())
                .filter(|m| m.name.as_str() == name && m.receiver == MethodReceiver::Instance)
                .last()
        })
    };
    // A class-side alias in `class << self` names a class method of the class itself, defined above it by
    // `def self.m` (regexp_parser's `alias :scan :lex`) or `def Const.m` (net-smtp's): "this body" was the singleton's.
    if receiver == MethodReceiver::Class
        && let Some(found) = named(app, lc.name.0.as_str())
            .into_iter()
            .flat_map(|c| c.methods.iter())
            .filter(|m| m.name.as_str() == name && m.receiver == MethodReceiver::Class)
            .filter(|m| m.name_span.file == at.file && m.name_span.start < at.start)
            .last()
    {
        return Some(found);
    }
    let mut seen: Vec<String> = vec![lc.name.0.as_str().to_string()];
    let mut class = lc.name.0.as_str().to_string();
    let mut parent = named(app, &class).into_iter().filter(|c| !c.is_module).find_map(|c| c.parent.clone());
    while let Some(written) = parent {
        let resolved = superclass(app, &class, written.0.as_str())?;
        if seen.contains(&resolved) || seen.len() > 32 {
            return None;
        }
        if let Some(found) = own(&resolved).or_else(|| included(&resolved)) {
            return Some(found);
        }
        seen.push(resolved.clone());
        parent = named(app, &resolved).into_iter().filter(|c| !c.is_module).find_map(|c| c.parent.clone());
        class = resolved;
    }
    None
}

/// Whether Ruby resolves the alias's original outside the app's classes: a module the class includes defines it, or
/// the superclass chain ends at a core container class (Hashie's `Dash < Hash` aliasing `[]`). The Ruby family writes
/// the alias back (`BODY_STATEMENT`), which Ruby resolves as the source's did, and gives no copy to the other targets.
// Not checked against the core class's methods: an original it lacks fails as the source's alias does, at load.
fn answered_outside_the_app(app: &[&LibraryClass], lc: &LibraryClass, name: &str, receiver: MethodReceiver) -> bool {
    // On the class side: a method of Ruby's `Class` (Hashie's `class << self; alias [] new; end`), or of a module the
    // class extends that is not the app's (rack-protection's `extend Rack::Utils` then `alias escape_url escape`).
    const CLASS_METHODS: &[&str] = &["new", "allocate", "name", "to_s", "inspect", "superclass"];
    if receiver == MethodReceiver::Class {
        let extends_outside = lc.unknown_calls.iter().any(|call| {
            matches!(&*call.node, ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "extend"
                && args.iter().any(|a| matches!(&*a.node, ExprNode::Const { path } if {
                    let written = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
                    !app.iter().any(|c| c.is_module && (c.name.0.as_str() == written || c.name.0.as_str().ends_with(&format!("::{written}"))))
                })))
        });
        // ...or one the app does not define on the class, which Ruby found where the source loads (simplecov's
        // `class << Process; alias fork_without_simplecov fork`).
        return CLASS_METHODS.contains(&name) || extends_outside
            || !named(app, lc.name.0.as_str()).into_iter().flat_map(|c| c.methods.iter()).any(|m| m.name.as_str() == name && m.receiver == MethodReceiver::Class);
    }
    if receiver != MethodReceiver::Instance {
        return false;
    }
    // An include is the app's module it names from where the class is (rexml's `include Node` in `REXML::Child`), or
    // one the app does not carry (erb's `include ERB::Escape`, a C extension's), which Ruby resolves the alias in.
    let includes_it = |class: &str| {
        named(app, class).into_iter().flat_map(|c| c.includes.iter()).any(|module| {
            let Some(resolved) = module_named(app, class, module.0.as_str()) else { return true };
            app.iter().filter(|c| c.is_module && c.name.0.as_str() == resolved).flat_map(|c| c.methods.iter()).any(|m| m.name.as_str() == name)
                || core_module_answers(&resolved, name)
        })
    };
    let mut class = lc.name.0.as_str().to_string();
    for _ in 0..32 {
        if includes_it(&class) {
            return true;
        }
        // A class that names no superclass is Object's (ast's `alias :original_dup :dup`), or a core class the gem
        // reopens (debug's `class Binding`). Not one of another gem's it may reopen (brakeman's `class Sexp`): nothing
        // tells it from a class of the app's own, whose alias of a name nothing defines raises as the file loads.
        let Some(written) = named(app, &class).into_iter().filter(|c| !c.is_module).find_map(|c| c.parent.clone()) else {
            return crate::ruby_core::instance_methods::object_reaches(name) || CORE_CLASSES.binary_search(&class.as_str()).is_ok();
        };
        // Not the class itself: `class Hash < ::Hash` in `module Hashie` names the top-level one, whose `::` the
        // written parent may not keep.
        match superclass(app, &class, written.0.as_str()).filter(|resolved| *resolved != class) {
            Some(resolved) => class = resolved,
            // A superclass the app does not carry (another gem's: brakeman's `Sexp`, ruby_parser's) holds what Ruby
            // resolves the alias against: the tree leaves that class to whoever defines it, as it does a core one.
            None => return true,
        }
    }
    false
}

/// Does a core module a class includes (`include Enumerable`) define `name`?
fn core_module_answers(module: &str, name: &str) -> bool {
    match module.trim_start_matches("::") {
        "Enumerable" => crate::ruby_core::instance_methods::ENUMERABLE.binary_search(&name).is_ok(),
        "Comparable" => crate::ruby_core::instance_methods::COMPARABLE.binary_search(&name).is_ok(),
        "Kernel" => crate::ruby_core::instance_methods::object_reaches(name),
        _ => false,
    }
}

/// The library class `written` names as `class`'s superclass: looked up
/// from the namespace the `class` statement is in outwards, then at the
/// top level.
/// The module `written` names from `class`'s namespace outwards: the app's, a core one ([`core_module_answers`]'s), or
/// None for one the app does not carry.
fn module_named(app: &[&LibraryClass], class: &str, written: &str) -> Option<String> {
    let bare = written.trim_start_matches("::");
    let core = matches!(bare, "Enumerable" | "Comparable" | "Kernel");
    let is_module = |name: &str| app.iter().any(|c| c.is_module && c.name.0.as_str() == name);
    if written.starts_with("::") {
        return (is_module(bare) || core).then(|| bare.to_string());
    }
    // Not the core module first: an `A::Enumerable` of the app's is what `include Enumerable` names inside `A::C`.
    let scope: Vec<&str> = class.split("::").collect();
    (0..=scope.len())
        .rev()
        .map(|depth| if depth == 0 { bare.to_string() } else { format!("{}::{bare}", scope[..depth].join("::")) })
        .find(|candidate| is_module(candidate))
        .or_else(|| core.then(|| bare.to_string()))
}

fn superclass(app: &[&LibraryClass], class: &str, written: &str) -> Option<String> {
    if let Some(absolute) = written.strip_prefix("::") {
        return app.iter().any(|c| !c.is_module && c.name.0.as_str() == absolute).then(|| absolute.to_string());
    }
    let scope: Vec<&str> = class.split("::").collect();
    let is_class = |name: &str| app.iter().any(|c| !c.is_module && c.name.0.as_str() == name);
    (0..scope.len())
        .rev()
        .map(|depth| if depth == 0 { written.to_string() } else { format!("{}::{written}", scope[..depth].join("::")) })
        .find(|candidate| is_class(candidate))
}

/// Ruby 4.0's top-level classes (`ruby --disable-gems`): a gem that reopens one aliases what Ruby defines there.
const CORE_CLASSES: &[&str] = &[
    "ArgumentError", "Array", "BasicObject", "Binding", "Class", "ClosedQueueError", "Complex", "ConditionVariable",
    "Data", "Dir", "EOFError", "Encoding", "EncodingError", "Enumerator", "Exception", "FalseClass",
    "Fiber", "FiberError", "File", "Float", "FloatDomainError", "FrozenError", "Hash", "IO",
    "IOError", "IndexError", "Integer", "Interrupt", "KeyError", "LoadError", "LocalJumpError", "MatchData",
    "Method", "Module", "Mutex", "NameError", "NilClass", "NoMatchingPatternError", "NoMatchingPatternKeyError", "NoMemoryError",
    "NoMethodError", "NotImplementedError", "Numeric", "Object", "Pathname", "Proc", "Queue", "Ractor",
    "Random", "Range", "RangeError", "Rational", "Refinement", "Regexp", "RegexpError", "RubyVM",
    "RuntimeError", "ScriptError", "SecurityError", "Set", "SignalException", "SizedQueue", "StandardError", "StopIteration",
    "String", "Struct", "Symbol", "SyntaxError", "SystemCallError", "SystemExit", "SystemStackError", "Thread",
    "ThreadError", "ThreadGroup", "Time", "TracePoint", "TrueClass", "TypeError", "UnboundMethod", "UncaughtThrowError",
    "ZeroDivisionError",
];
