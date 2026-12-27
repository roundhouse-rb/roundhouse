//! A Concern's `included do … end` on a class that isn't a model or a
//! controller: ActiveSupport `class_eval`s the block on the includer, so
//! each block is read again, from its own source, as the class body it is
//! ([`super::library_class::walk_decl_body`]), and what it declares joins
//! the includer's. Every later pass (`delegate`, the class macros, the
//! `class_attribute` expansion, the body statements) then treats it as if
//! it were written in the class.
//!
//! The spans stay the Concern's, so a diagnostic points at the statement.
//! Where a block runs is recorded beside them ([`crate::App::included_blocks`]),
//! and the Ruby family orders the class body by it.
//!
//! A block's `def`s and `include`s are not taken here: the declaration walk
//! hoists the first onto the module, and `library_concern_items` carries both.

use std::cmp::Reverse;

use crate::App;
use crate::app::IncludedBlock;
use crate::class_body::{BodyItem, BodyStatement};
use crate::det::{HashMap, HashSet};
use crate::dialect::{LibraryClass, MethodDef, MethodReceiver, ModelBodyItem};
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::{ClassId, Symbol};
use crate::span::{SourceFile, Span};

use crate::ingest::prism_api::PrismLocation;

use super::library_class::{DeclBody, DeclBodyMode, walk_decl_body};

const THREAD_DECLS: &[&str] = &[
    "thread_mattr_accessor",
    "thread_mattr_reader",
    "thread_mattr_writer",
    "thread_cattr_accessor",
    "thread_cattr_reader",
    "thread_cattr_writer",
];

/// What a module answers besides `body_statements::MODULE_METHODS`.
const MODULE_DECLARATIONS: &[&str] = &[
    "include",
    "extend",
    "prepend",
    "attr",
    "private_class_method",
    "public_class_method",
    "private_constant",
    "public_constant",
    "deprecate_constant",
    "mattr_accessor",
    "mattr_reader",
    "mattr_writer",
    "cattr_accessor",
    "cattr_reader",
    "cattr_writer",
    "delegate_missing_to",
    "alias_attribute",
    "autoload",
    "thread_mattr_accessor",
    "thread_mattr_reader",
    "thread_mattr_writer",
    "thread_cattr_accessor",
    "thread_cattr_reader",
    "thread_cattr_writer",
    "concern",
    "concerning",
    "deprecate",
    "redefine_method",
    "redefine_singleton_method",
    "silence_redefinition_of_method",
    "remove_possible_method",
    "class_variable_set",
    "remove_class_variable",
];

/// What the pass did, for [`finish`].
#[derive(Default)]
pub(super) struct Carried {
    /// The Concerns whose blocks ran on each class.
    ran: HashSet<(ClassId, ClassId)>,
    /// The statements an includer did not take.
    left: Vec<Left>,
    /// The classes a part of Rails is behind, before a pass rewrites that away.
    rails: HashSet<ClassId>,
    /// The blocks an includer ran.
    blocks: HashSet<Span>,
}

/// A statement of a block that `class` did not take.
struct Left {
    span: Span,
    /// Its first line, for the error.
    line: String,
    class: ClassId,
    /// An `include` of something other than a named module
    /// (`Rails.application.routes.url_helpers`): the passes that ask what
    /// the class mixes in read it in the module.
    include: bool,
}

/// A stretch of a block, and the module and `included` call it is from.
struct Part {
    module: ClassId,
    call: Span,
    part: Span,
}

/// Whether an opening of `module` extends `ActiveSupport::Concern`, or has
/// an `included do`, which only a Concern takes. Its includes run their
/// blocks on what includes it; any other module's run them on the module.
fn is_concern(app: &App, module: &ClassId) -> bool {
    app.library_classes
        .iter()
        .filter(|c| c.is_module && c.name == *module)
        .any(|c| crate::app::extends_active_support_concern(c) || c.calls().any(|call| block_body(call).is_some()))
}

/// The spans of `module`'s `included do` (or `prepended do`) blocks, over
/// all its openings, in source order: what `App::included_blocks` records.
pub(super) fn block_spans(classes: &[LibraryClass], module: &ClassId, hook: &str) -> Vec<Span> {
    let calls = classes.iter().filter(|c| c.is_module && c.name == *module).flat_map(|c| c.calls());
    calls
        .filter(|call| matches!(&*call.node, ExprNode::Send { recv: None, method, args, block: Some(_), .. } if method.as_str() == hook && args.is_empty()))
        .filter(|call| !call.span.is_synthetic())
        .map(|call| call.span)
        .collect()
}

/// The `included do` calls of `module`, over all its openings.
fn included_calls<'a>(app: &'a App, module: &'a ClassId) -> impl Iterator<Item = &'a Expr> {
    app.library_classes.iter().filter(move |c| c.is_module && c.name == *module).flat_map(|c| c.calls()).filter(|call| block_body(call).is_some())
}

/// The body of an `included do … end`.
fn block_body(call: &Expr) -> Option<&Expr> {
    let ExprNode::Send { recv: None, method, args, block: Some(block), .. } = &*call.node else { return None };
    if method.as_str() != "included" || !args.is_empty() || call.span.is_synthetic() {
        return None;
    }
    let ExprNode::Lambda { params, body, .. } = &*block.node else { return None };
    params.is_empty().then_some(body)
}

fn statements(body: &Expr) -> Vec<&Expr> {
    match &*body.node {
        ExprNode::Seq { exprs } => exprs.iter().collect(),
        // What is left of a block whose statements were all hoisted.
        ExprNode::Lit { .. } if !refused(body) => Vec::new(),
        _ => vec![body],
    }
}

/// The includes of an opening as Ruby runs their hooks: statement order,
/// and within `include A, B` the last argument first.
fn hook_order(lc: &LibraryClass) -> Vec<usize> {
    let mut order: Vec<usize> = (0..lc.includes.len()).collect();
    if lc.include_spans.len() == lc.includes.len() {
        // Only neighbours of one span are one statement; a carried include has another file's offsets.
        let mut start = 0;
        while start < order.len() {
            let end = (start..order.len()).find(|&k| lc.include_spans[k] != lc.include_spans[start]).unwrap_or(order.len());
            order[start..end].sort_by_key(|k| Reverse(*k));
            start = end;
        }
    }
    order
}

/// `module`'s block on an includer, after the Concerns it includes itself,
/// and split where the block includes another. Nothing for a module that is
/// no Concern: those it includes ran on it.
fn run(app: &App, module: &ClassId, seen: &mut HashSet<ClassId>, out: &mut Vec<Part>) {
    if !seen.insert(module.clone()) || !is_concern(app, module) {
        return;
    }
    for opening in app.library_classes.iter().filter(|c| c.is_module && c.name == *module) {
        for k in hook_order(opening) {
            run(app, &opening.includes[k], seen, out);
        }
    }
    for call in included_calls(app, module) {
        let mut from = call.span.start;
        for item in app.concern_model_items.get(module).into_iter().flatten() {
            let ModelBodyItem::Unknown { expr, .. } = item else { continue };
            let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
            if method.as_str() != "include" || !call.span.contains(expr.span) {
                continue;
            }
            out.push(Part { module: module.clone(), call: call.span, part: Span { start: from, end: expr.span.start, ..call.span } });
            from = expr.span.start;
            for arg in args.iter().rev() {
                if let ExprNode::Const { path } = &*arg.node {
                    let name = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
                    run(app, &ClassId(Symbol::from(name)), seen, out);
                }
            }
        }
        out.push(Part { module: module.clone(), call: call.span, part: Span { start: from, ..call.span } });
    }
}

/// The block at `call`, read as `owner`'s class body, with the spans of its `def`s.
fn read(call: Span, owner: &ClassId, sources: &[SourceFile]) -> Option<(DeclBody, Vec<Span>)> {
    struct Find<'a> {
        call: Span,
        owner: &'a ClassId,
        path: &'a str,
        found: Option<(DeclBody, Vec<Span>)>,
    }
    impl<'pr> ruby_prism::Visit<'pr> for Find<'_> {
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            if self.found.is_none()
                && node.location().start_offset() == self.call.start as usize
                && node.location().end_offset() == self.call.end as usize
                && let Some(block) = node.block().and_then(|b| b.as_block_node())
            {
                let defs = block
                    .body()
                    .map(super::util::flatten_statements)
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|stmt| super::visibility::definition(stmt))
                    .map(|def| super::util::node_span(&def.as_node(), self.path))
                    .collect();
                self.found = walk_decl_body(block.body(), self.owner, self.path, DeclBodyMode::Instance).ok().map(|body| (body, defs));
            }
            ruby_prism::visit_call_node(self, node);
        }
        // The block a `class_eval` loop's string writes stands from the loop's second character on (#2420).
        fn visit_statements_node(&mut self, node: &ruby_prism::StatementsNode<'pr>) {
            let statements: Vec<ruby_prism::Node<'pr>> = node.body().iter().collect();
            let looped = statements.iter().find(|stmt| {
                stmt.location().start_offset() + 1 == self.call.start as usize && stmt.location().end_offset() == self.call.end as usize
            });
            if self.found.is_none()
                && let Some(stmt) = looped
            {
                let (owner, path) = (self.owner, self.path);
                self.found = super::library_class::read_loop_hook(stmt, &statements, path, |block, places| {
                    let place = |span: Span| if span.is_synthetic() { Some(span) } else { places.at(span) };
                    let end = self.call.end;
                    let defs = block
                        .body()
                        .map(super::util::flatten_statements)
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|stmt| super::visibility::definition(stmt))
                        // To the loop's end, as the walk of the module places a hook's `def`.
                        .filter_map(|def| Some(Span { end, ..place(super::util::node_span(&def.as_node(), path))? }))
                        .collect();
                    let mut body = walk_decl_body(block.body(), owner, path, DeclBodyMode::Instance).ok()?;
                    for method in &mut body.methods {
                        method.name_span = place(method.name_span)?;
                        places.place(&mut method.body);
                    }
                    for expr in body.unknown_calls.iter_mut().chain(body.ran.variables_mut()) {
                        places.place(expr);
                    }
                    Some((body, defs))
                })
                .flatten();
            }
            ruby_prism::visit_statements_node(self, node);
        }
    }
    let source = sources.get(call.file.0.checked_sub(1)? as usize)?;
    // The block was ingested, and reported on, with its module.
    let (found, _) = super::prism::scope(|| {
        super::survey::without_recording(|| {
            let parsed = super::prism::parse_silent(source.text.as_bytes());
            let mut find = Find { call, owner, path: &source.path, found: None };
            ruby_prism::Visit::visit(&mut find, &parsed.node());
            find.found
        })
    });
    found
}

/// Runs each Concern's block on the classes that include it and have not
/// run it yet. Called again once every pass that adds an include has run.
pub(super) fn carry(app: &mut App, sources: &[SourceFile], resolver: &crate::analyze::ConstResolver, carried: &mut Carried) {
    if !app.library_classes.iter().any(|c| c.is_module && c.calls().any(|call| block_body(call).is_some())) {
        return;
    }
    let mut defined: HashSet<String> = HashSet::default();
    let mut constants: HashMap<ClassId, Vec<Symbol>> = HashMap::default();
    for class in &app.library_classes {
        defined.insert(class.name.0.as_str().to_string());
        defined.extend(class.constants.iter().map(|(name, _)| format!("{}::{}", class.name.0.as_str(), name.as_str())));
        constants.entry(class.name.clone()).or_default().extend(class.constants.iter().map(|(name, _)| name.clone()));
    }
    defined.extend(app.models.iter().map(|model| model.name.0.as_str().to_string()));

    // The modules first, whose methods a class's block may alias; then a superclass: its blocks' attributes are its
    // subclasses' too.
    let mut order: Vec<usize> = (0..app.library_classes.len()).collect();
    order.sort_by_cached_key(|i| (!app.library_classes[*i].is_module, Line::of(app, &app.library_classes[*i]).ancestors.len()));
    for i in order {
        let lc = &app.library_classes[i];
        // Not into a Concern: one it includes runs its block on that one's includers.
        if lc.includes.is_empty() || (lc.is_module && is_concern(app, &lc.name)) {
            continue;
        }
        let class = lc.name.clone();
        // Not a module a superclass or an earlier opening includes: the include adds nothing, and runs no hook.
        let mut seen = super::library_concern_items::inherited_modules(app, lc.parent.as_ref());
        for opening in app.library_classes[..i].iter().filter(|c| c.is_module == lc.is_module && c.name == class) {
            seen.extend(opening.includes.iter().cloned());
        }
        seen.extend(carried.ran.iter().filter(|(c, _)| *c == class).map(|(_, m)| m.clone()));
        let file = lc.source_span().map(|s| s.file);
        let mut at: Option<Span> = None;
        let mut parts: Vec<(Part, Span)> = Vec::new();
        for k in hook_order(lc) {
            // An include another file writes runs after the one before it.
            if let Some(span) = lc.include_spans.get(k).filter(|s| !s.is_synthetic() && Some(s.file) == file) {
                at = Some(*span);
            }
            let mut ran = Vec::new();
            run(app, &lc.includes[k], &mut seen, &mut ran);
            parts.extend(ran.into_iter().map(|part| (part, at.unwrap_or_else(Span::synthetic))));
        }
        if parts.is_empty() {
            continue;
        }
        let line = Line::of(app, &app.library_classes[i]);
        if on_rails(app, &class) {
            carried.rails.insert(class.clone());
        }
        for (Part { module, call, part }, at) in parts {
            carried.ran.insert((class.clone(), module.clone()));
            carried.blocks.insert(call);
            // Read for each includer: a `cattr_*`'s instance accessors name the class.
            let body = read(call, &class, sources).map(|(mut body, defs)| {
                super::written_names::resolve_mixins(&mut body.unknown_calls, sources, resolver);
                let own = constants.get(&module).map_or(&[][..], Vec::as_slice);
                let methods = body.methods.iter_mut().map(|m| &mut m.body);
                for expr in methods.chain(&mut body.unknown_calls).chain(body.ran.variables_mut()) {
                    super::hook_class_attribute::qualify_constants(expr, module.0.as_str(), own);
                    super::app::qualify_carried_constants(expr, module.0.as_str(), &defined);
                }
                (body, defs)
            });
            let written: Vec<Expr> = included_calls(app, &module)
                .filter(|c| c.span == call)
                .filter_map(block_body)
                .flat_map(statements)
                .filter(|stmt| part.contains(stmt.span))
                .cloned()
                .collect();
            // Before it runs, so what it gives the class is a block's from then on.
            app.included_blocks.entry(class.clone()).or_default().push(IncludedBlock { part, at });
            let taken = match &body {
                Some((body, defs)) => {
                    let block = Block { module: &module, part, at, body, defs, written: &written };
                    Merge { app, i, line: &line, constants: &constants, block, taken: Vec::new(), ran: Vec::new() }.run()
                }
                None => Vec::new(),
            };
            // `before_action … if respond_to?(:before_action)` on a plain module runs nothing: it answers no such call.
            let skipped = |stmt: &Expr| {
                app.library_classes[i].is_module
                    && guarded_call(stmt).is_some_and(|name| {
                        !super::body_statements::MODULE_METHODS.contains(&name.as_str())
                            && !MODULE_DECLARATIONS.contains(&name.as_str())
                            && !app.library_classes.iter().filter(|c| c.name == class).any(|c| class_side(app, c).contains(name))
                    })
            };
            carried.left.extend(written.iter().filter(|stmt| !skipped(stmt)).filter(|stmt| !taken.iter().any(|t| stmt.span.contains(*t))).filter_map(|stmt| left(stmt, &class, sources)));
        }
    }
}

/// `name` of `name … if respond_to?(:name)`.
fn guarded_call(stmt: &Expr) -> Option<&Symbol> {
    let ExprNode::If { cond, then_branch, else_branch } = &*stmt.node else { return None };
    let ExprNode::Send { recv: None, method: called, .. } = &*then_branch.node else { return None };
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*cond.node else { return None };
    let nothing_else = match &*else_branch.node {
        ExprNode::Lit { value: Literal::Nil } => true,
        ExprNode::Seq { exprs } => exprs.is_empty(),
        _ => false,
    };
    (nothing_else && method.as_str() == "respond_to?" && args.first().and_then(symbol) == Some(called)).then_some(called)
}

/// `stmt`, which nothing took, unless it is no gap: what a hoisted `def`
/// leaves, or a named module's `include`, which is `library_concern_items`'s.
fn left(stmt: &Expr, class: &ClassId, sources: &[SourceFile]) -> Option<Left> {
    let include = match &*stmt.node {
        // A refused `def` leaves a literal that says so.
        ExprNode::Lit { .. } if !refused(stmt) => return None,
        ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "include" => {
            if args.iter().all(|a| matches!(&*a.node, ExprNode::Const { .. })) {
                return None;
            }
            true
        }
        _ => false,
    };
    let source = (stmt.span.file.0 as usize).checked_sub(1).and_then(|k| sources.get(k));
    let written = source.and_then(|s| s.text.get(stmt.span.start as usize..stmt.span.end as usize)).unwrap_or_default();
    let line = match in_loop_string(stmt.span) {
        true => statement_text(sources, stmt.span).unwrap_or_default(),
        false => written.lines().next().unwrap_or_default().trim().to_string(),
    };
    Some(Left { span: stmt.span, line, class: class.clone(), include })
}

/// What the class answers on its class side, and the methods an alias may
/// name, when a block runs.
struct Line {
    /// The class's app superclasses.
    ancestors: Vec<ClassId>,
    /// Class-side methods of its superclasses.
    inherited: HashSet<Symbol>,
    /// A superclass is a controller or a model: those classes' own passes
    /// carry a block's declarations.
    framework: bool,
}

impl Line {
    fn of(app: &App, lc: &LibraryClass) -> Self {
        let mut line = Line { ancestors: Vec::new(), inherited: HashSet::default(), framework: false };
        let mut next = lc.parent.clone();
        while let Some(id) = next.take() {
            let name = id.0.as_str().trim_start_matches("::");
            if line.ancestors.iter().any(|a| a.0.as_str() == name) || name == lc.name.0.as_str() {
                break;
            }
            line.framework |= matches!(name, "ActionController::Base" | "ActionController::API" | "ActiveRecord::Base")
                || app.controllers.iter().any(|c| c.name.0.as_str() == name)
                || app.models.iter().any(|m| m.name.0.as_str() == name);
            if name == "ActiveJob::Base" {
                for job_macro in [
                    "discard_on",
                    "retry_on",
                    "limits_concurrency",
                    "before_enqueue",
                    "after_enqueue",
                    "around_enqueue",
                    "before_perform",
                    "after_perform",
                    "around_perform",
                    "queue_as",
                ] {
                    line.inherited.insert(Symbol::from(job_macro));
                }
            }
            for opening in app.library_classes.iter().filter(|c| !c.is_module && c.name.0.as_str() == name) {
                line.inherited.extend(class_side(app, opening));
                next = next.or_else(|| opening.parent.clone());
            }
            line.ancestors.push(ClassId(Symbol::from(name)));
        }
        line
    }
}

/// The class methods a class has: its own, its Concerns' and those of the
/// modules it extends.
fn class_side(app: &App, lc: &LibraryClass) -> HashSet<Symbol> {
    let mut names: HashSet<Symbol> = class_methods(lc).collect();
    for module in included_modules(app, lc) {
        for opening in app.library_classes.iter().filter(|c| c.is_module && c.name == module) {
            names.extend(class_methods(opening));
        }
    }
    for call in lc.calls() {
        names.extend(extended_methods(app, call).into_iter().flatten());
        names.extend(attribute_methods(call));
    }
    names
}

/// The class-side reader and writer of each `class_attribute` `call` declares.
fn attribute_methods(call: &Expr) -> impl Iterator<Item = Symbol> {
    let names = super::hook_class_attribute::class_attribute_names(call).unwrap_or_default();
    names.into_iter().flat_map(|name| [Symbol::from(format!("{}=", name.as_str())), name])
}

fn class_methods(lc: &LibraryClass) -> impl Iterator<Item = Symbol> {
    lc.methods.iter().filter(|m| m.receiver == MethodReceiver::Class).map(|m| m.name.clone())
}

/// The modules `lc` includes, and theirs, nearest first.
fn included_modules(app: &App, lc: &LibraryClass) -> Vec<ClassId> {
    let mut out: Vec<ClassId> = lc.includes.iter().rev().cloned().collect();
    let mut k = 0;
    while k < out.len() {
        let more: Vec<ClassId> =
            app.library_classes.iter().filter(|c| c.is_module && c.name == out[k]).flat_map(|c| c.includes.iter().rev().cloned()).collect();
        out.extend(more.into_iter().filter(|m| !out.contains(m)).collect::<Vec<_>>());
        k += 1;
    }
    out
}

/// The app modules `extend A, B` or `prepend A` names, when all are the app's.
fn mixed_modules(app: &App, call: &Expr, method: &str) -> Option<Vec<ClassId>> {
    let ExprNode::Send { recv: None, method: called, args, block: None, .. } = &*call.node else { return None };
    if called.as_str() != method || args.is_empty() {
        return None;
    }
    args.iter()
        .map(|arg| {
            let ExprNode::Const { path } = &*arg.node else { return None };
            let name = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
            app.library_classes.iter().find(|c| c.is_module && c.name.0.as_str() == name).map(|c| c.name.clone())
        })
        .collect()
}

fn extended_methods(app: &App, call: &Expr) -> Option<Vec<Symbol>> {
    let modules = mixed_modules(app, call, "extend")?;
    Some(
        app.library_classes
            .iter()
            .filter(|c| modules.contains(&c.name))
            .flat_map(|c| c.methods.iter().filter(|m| m.receiver == MethodReceiver::Instance).map(|m| m.name.clone()))
            .collect(),
    )
}

/// One stretch of a block, as an includer runs it.
struct Block<'a> {
    module: &'a ClassId,
    part: Span,
    /// The `include` that runs it.
    at: Span,
    /// The whole block, read as the class's body.
    body: &'a DeclBody,
    /// The spans of the block's `def`s, which are not taken here.
    defs: &'a [Span],
    /// The stretch's statements, as the module holds them.
    written: &'a [Expr],
}

/// Gives class `i` what a stretch of a block declares.
struct Merge<'a> {
    app: &'a mut App,
    i: usize,
    line: &'a Line,
    constants: &'a HashMap<ClassId, Vec<Symbol>>,
    block: Block<'a>,
    /// The span of each statement the class took.
    taken: Vec<Span>,
    /// What the block ran on the class, in order.
    ran: Vec<BodyItem>,
}

/// What a block does to the class at one place.
enum Step<'a> {
    Defines(MethodDef),
    Runs(&'a Expr),
}

impl<'a> Merge<'a> {
    fn run(mut self) -> Vec<Span> {
        self.class_variable_seeds();
        self.visibility_markers();
        let mut callable = Callable::of(&self);
        let copied = self.copied_defs();
        for step in self.steps(copied) {
            match step {
                Step::Defines(method) => {
                    self.taken.push(method.name_span);
                    self.ran.push(BodyItem::Listed { span: method.name_span, step: None });
                    callable.defined(&method);
                    self.give(method);
                }
                Step::Runs(call) => {
                    self.statement(call, &mut callable);
                }
            }
        }
        // At the `include`, after what it has run so far.
        let at = if self.block.at.is_synthetic() { u32::MAX } else { self.block.at.end };
        let ran = std::mem::take(&mut self.ran).into_iter().map(|item| BodyStatement { item, at });
        self.class_mut().ran.insert(ran);
        self.taken
    }

    /// The block's steps, in the order it takes them: each sees the class
    /// as those before it left it.
    fn steps(&mut self, copied: Vec<MethodDef>) -> Vec<Step<'a>> {
        let Block { part, body, written, .. } = self.block;
        // The walk applies `private_class_method` to the methods it knows, and not to a `class_attribute`'s; and an
        // `alias_method` to the first method of the name, where a later one may have replaced it.
        let again = |s: &&Expr| {
            alias_names(s).is_some() || matches!(&*s.node, ExprNode::Send { recv: None, method, .. } if method.as_str() == "private_class_method")
        };
        let written: Vec<&Expr> = written.iter().filter(again).collect();
        let walked = |m: &MethodDef| written.iter().any(|s| s.span.contains(m.name_span));
        let mut calls: Vec<&Expr> = body.unknown_calls.iter().filter(|c| part.contains(c.span)).chain(written.iter().copied()).collect();
        calls.sort_by_key(|c| c.span.start);
        calls.dedup_by_key(|c| c.span);
        let hidden = self.accessors_a_def_hides();
        let mut steps: Vec<(u32, Step<'a>)> = self
            .accessors()
            .filter(|m| !walked(m))
            .chain(hidden)
            .chain(copied)
            .map(|m| (m.name_span.start, Step::Defines(m)))
            .chain(calls.into_iter().map(|c| (c.span.start, Step::Runs(c))))
            .collect();
        steps.sort_by_key(|(at, _)| *at);
        steps.into_iter().map(|(_, step)| step).collect()
    }

    fn class(&self) -> &LibraryClass {
        &self.app.library_classes[self.i]
    }

    fn class_mut(&mut self) -> &mut LibraryClass {
        &mut self.app.library_classes[self.i]
    }

    /// Whether a block gave the class `span`: this one so far, or one before it.
    fn from_a_block(&self, span: Span) -> bool {
        self.app.in_included_block(&self.class().name, span)
    }

    /// Whether the class itself writes `span` below the `include`.
    fn written_below(&self, span: Span) -> bool {
        let at = self.block.at;
        !at.is_synthetic()
            && !span.is_synthetic()
            && span.file == at.file
            && span.start > at.start
            && !self.from_a_block(span)
    }

    fn is_def(&self, m: &MethodDef) -> bool {
        self.block.defs.iter().any(|d| d.contains(m.name_span))
    }

    /// Adds `m`, or replaces the class's method of the name when Ruby would.
    fn give(&mut self, mut m: MethodDef) {
        m.enclosing_class = self.class().name.0.as_str().rsplit("::").next().map(Symbol::from);
        let Some(k) = self.class().methods.iter().position(|o| o.name == m.name && o.receiver == m.receiver) else {
            self.class_mut().methods.push(m);
            return;
        };
        let own = self.class().methods[k].name_span;
        let at = self.block.at;
        // The class's own, written below the `include` or where the order isn't read. One a block gave ran before this.
        let stands = (own.is_synthetic() || own.file != at.file || own.start >= at.start) && !self.from_a_block(own);
        if !stands {
            let (name, receiver) = (m.name.clone(), m.receiver);
            self.class_mut().methods[k] = m;
            // An accessor over that definition, whose place its span doesn't say, goes with it unless it is below.
            let again = |(j, o): (usize, &MethodDef)| j > k && o.name == name && o.receiver == receiver;
            if receiver == MethodReceiver::Instance
                && self.class().methods.iter().enumerate().any(again)
                && !super::hook_redefinition::OwnBody::around(at).defines(&name).1
            {
                // Not one written below: a `define_method` loop there names it only as it runs.
                let below: Vec<Span> = self.class().methods.iter().map(|o| o.name_span).filter(|span| self.written_below(*span)).collect();
                let mut j = 0;
                self.class_mut().methods.retain(|o| {
                    j += 1;
                    !again((j - 1, o)) || below.contains(&o.name_span)
                });
            }
        }
    }

    /// The block's `def`s an earlier pass has copied onto the class, taken
    /// off it: each is there only from its own step on.
    fn copied_defs(&mut self) -> Vec<MethodDef> {
        let (part, defs) = (self.block.part, self.block.defs);
        self.class_mut().methods.extract_if(.., |m| part.contains(m.name_span) && defs.iter().any(|d| d.contains(m.name_span))).collect()
    }

    /// The methods the block's `attr_*`, `cattr_*` and `class << self` make.
    fn accessors(&self) -> impl Iterator<Item = MethodDef> + '_ {
        // A class-side accessor on a controller's or model's class is those passes' own.
        let theirs = |m: &MethodDef| self.line.framework && m.receiver == MethodReceiver::Class;
        self.block.body.methods.iter().filter(move |m| !theirs(m) && !self.is_def(m) && self.block.part.contains(m.name_span)).cloned()
    }

    /// The walk keeps a block's `def` over an `attr_*` of the name wherever
    /// each stands; the later one is the class's.
    fn accessors_a_def_hides(&mut self) -> Vec<MethodDef> {
        let mut out = Vec::new();
        let mut taken = Vec::new();
        let class = &self.class().name;
        for stmt in self.block.written {
            let ExprNode::Send { recv: None, method, args, block: None, .. } = &*stmt.node else { continue };
            let (reader, writer) = match method.as_str() {
                "attr_accessor" => (true, true),
                "attr_reader" => (true, false),
                "attr_writer" => (false, true),
                _ => continue,
            };
            // A def below that calls `super` is not copied onto the class: the reader it replaces must not stand ahead of it
            let gives_way = |name: &Symbol| {
                let over = |m: &&MethodDef| m.receiver == MethodReceiver::Instance && self.is_def(m) && m.name_span.start > stmt.span.start && super::app::calls_super(&m.body);
                self.block.body.methods.iter().filter(over).any(|m| m.name == *name)
            };
            for name in args.iter().filter_map(symbol) {
                if reader && gives_way(name) {
                    taken.push(stmt.span);
                }
                let reader = (reader && !gives_way(name)).then(|| super::library_class::synth_attr_reader(class, name, MethodReceiver::Instance));
                let writer = writer.then(|| super::library_class::synth_attr_writer(class, name, MethodReceiver::Instance));
                let hidden = |a: &MethodDef| self.block.body.methods.iter().any(|m| m.name == a.name && m.receiver == a.receiver && self.is_def(m));
                out.extend(reader.into_iter().chain(writer).filter(hidden).map(|accessor| MethodDef { name_span: stmt.span, ..accessor }));
            }
        }
        self.taken.extend(taken);
        out
    }

    /// `mattr_*`'s seeds: a synthesized `@@name = …` has no place, so the
    /// block's first part takes them.
    fn class_variable_seeds(&mut self) {
        if self.line.framework {
            return;
        }
        let body = self.block.body;
        for init in body.ran.variables().filter(|init| init.span.is_synthetic()) {
            if !self.class().ran.variables().any(|own| own == init) {
                self.class_mut().ran.take(init.clone());
            }
        }
    }

    /// `private :a` of the block's own accessors: its effect is on the
    /// methods already.
    fn visibility_markers(&mut self) {
        let of_block = |name: &Symbol| self.block.body.methods.iter().any(|m| m.name == *name);
        for stmt in self.block.written {
            if let ExprNode::Send { recv: None, method, args, block: None, .. } = &*stmt.node
                && matches!(method.as_str(), "private" | "protected" | "public")
                && args.iter().all(|a| symbol(a).is_some_and(of_block))
            {
                self.taken.push(stmt.span);
            }
        }
    }

    /// A statement that runs on the class.
    fn statement(&mut self, call: &Expr, callable: &mut Callable) {
        if self.line.framework && !matches!(&*call.node, ExprNode::Send { recv: None, method, .. } if THREAD_DECLS.contains(&method.as_str())) {
            return;
        }
        if matches!(&*call.node, ExprNode::Assign { target: LValue::Ivar { .. }, .. } | ExprNode::OpAssign { target: LValue::Ivar { .. }, .. }) {
            self.taken.push(call.span);
            self.ran.push(BodyItem::Variable(call.clone()));
        } else if let Some((to, from)) = alias_names(call) {
            let Some(source) = aliased(self.app, self.i, self.line, self.block.at, &from, self.constants) else { return };
            let mut copy = super::library_class::copy_aliased_method(&source, to.as_str());
            copy.name_span = call.span;
            self.taken.push(call.span);
            self.ran.push(BodyItem::Listed { span: call.span, step: None });
            let mut hooked = copy.clone();
            let redefined = self.class().methods.iter().any(|m| m.name == to && m.receiver == MethodReceiver::Instance);
            self.give(copy);
            if redefined {
                for (span, copy) in super::hook_redefinition::OwnBody::around(self.block.at).copies_below(&mut hooked) {
                    if let Some(stale) = self.class_mut().methods.iter_mut().find(|m| m.name == copy.name && m.name_span == span) {
                        *stale = copy;
                    }
                }
            }
        } else if callable.takes(self.app, call) {
            self.taken.push(call.span);
            // Not by `==`, which leaves the span out: a block may write one statement twice.
            // Also skip when `library_concern_items` already carried this named visibility
            // directive onto `self.class()` as an `INHERITED_VISIBILITY` marker (whose span
            // was remapped to the `include` site `self.block.at`) and/or applied it directly
            // to methods on `self.class()`.
            let already_carried_visibility = matches!(
                &*call.node,
                ExprNode::Send { recv: None, method, args, block: None, .. }
                    if matches!(
                        method.as_str(),
                        "private" | "protected" | "public" | "private_class_method" | "public_class_method"
                    ) && !args.is_empty()
                    && {
                        let side = if method.as_str().ends_with("_class_method") {
                            MethodReceiver::Class
                        } else {
                            MethodReceiver::Instance
                        };
                        let carried_args: Vec<&Expr> = self
                            .class()
                            
                            .calls()
                            .filter(|c| {
                                c.decisions & crate::expr::INHERITED_VISIBILITY != 0
                                    && (c.span == call.span
                                        || (!self.block.at.is_synthetic() && c.span == self.block.at))
                            })
                            .filter_map(|c| match &*c.node {
                                ExprNode::Send { recv: None, method: m, args: a, block: None, .. }
                                    if m == method =>
                                {
                                    Some(a.iter())
                                }
                                _ => None,
                            })
                            .flatten()
                            .collect();
                        !carried_args.is_empty()
                            && args.iter().all(|arg| {
                                carried_args.iter().any(|c| *c == arg)
                                    || symbol(arg).is_some_and(|s| {
                                        self.class()
                                            .methods
                                            .iter()
                                            .any(|m| m.receiver == side && m.name == *s)
                                    })
                            })
                    }
            );
            let same = |c: &Expr| c.span == call.span && c == call;
            let taken = self.class().calls().any(same)
                || self.ran.iter().any(|item| matches!(item, BodyItem::Call(c) if same(c)));
            self.ran.push(if already_carried_visibility || taken {
                BodyItem::Listed { span: call.span, step: None }
            } else {
                BodyItem::Call(call.clone())
            });
        }
    }
}

/// What the class answers on its class side as the block runs.
struct Callable {
    /// The class methods and writers a statement may call.
    answered: HashSet<Symbol>,
    /// The class methods the class's Concerns give it.
    mixed: HashSet<Symbol>,
    /// Those two modules define. Ruby calls the last one mixed in, and the
    /// class-method splice keeps the first, so none is called.
    unsure: HashSet<Symbol>,
    /// The `class_attribute`s. ActiveSupport keeps one in no ivar, and the
    /// expansion does: `@unit` is nil in the block, not its value.
    attributes: Vec<Symbol>,
}

impl Callable {
    /// The block gave the class `method`, which a later statement may call.
    fn defined(&mut self, method: &MethodDef) {
        if method.receiver == MethodReceiver::Class {
            self.answered.insert(method.name.clone());
            self.mixed.remove(&method.name);
            self.unsure.remove(&method.name);
        }
    }

    fn of(merge: &Merge<'_>) -> Self {
        let (app, lc) = (&*merge.app, merge.class());
        let module_methods = |module: &ClassId| -> HashSet<Symbol> {
            app.library_classes.iter().filter(|c| c.is_module && c.name == *module).flat_map(class_methods).collect()
        };
        let mut answered = class_side(app, lc);
        answered.extend(merge.line.inherited.iter().cloned());
        answered.extend(module_methods(merge.block.module));
        // One the class writes below the `include` isn't there yet, where a Concern's of the name is.
        let below = lc.methods.iter().filter(|m| m.receiver == MethodReceiver::Class && merge.written_below(m.name_span)).map(|m| m.name.clone());
        let below = below.chain(lc.calls().filter(|c| merge.written_below(c.span)).flat_map(attribute_methods));
        for name in below {
            answered.remove(&name);
        }

        let own: HashSet<Symbol> = class_methods(lc).collect();
        let (mut mixed, mut unsure) = (HashSet::default(), HashSet::default());
        for name in included_modules(app, lc).iter().flat_map(module_methods) {
            if !own.contains(&name) && !mixed.insert(name.clone()) {
                unsure.insert(name);
            }
        }
        let extended = lc.calls().filter(|c| merge.from_a_block(c.span)).filter_map(|c| extended_methods(app, c)).flatten();
        unsure.extend(extended.filter(|name| mixed.contains(name)));
        let attributes = lc.calls().filter_map(super::hook_class_attribute::class_attribute_names).flatten().collect();
        Callable { answered, mixed, unsure, attributes }
    }

    /// Whether the class can run `call` as Ruby does. What it defines is
    /// there for the next one.
    fn takes(&mut self, app: &App, call: &Expr) -> bool {
        if !carries(app, call, &mut self.answered)
            || reads_ivar(call, &self.attributes)
            || matches!(&*call.node, ExprNode::Send { method, .. } if self.unsure.contains(method))
        {
            return false;
        }
        self.unsure.extend(extended_methods(app, call).into_iter().flatten().filter(|name| self.mixed.contains(name)));
        self.attributes.extend(super::hook_class_attribute::class_attribute_names(call).into_iter().flatten());
        true
    }
}

fn reads_ivar(e: &Expr, names: &[Symbol]) -> bool {
    if let ExprNode::Ivar { name } = &*e.node {
        return names.iter().any(|n| n.as_str() == name.as_str().trim_start_matches('@'));
    }
    let mut found = false;
    e.node.for_each_child(&mut |child| found |= reads_ivar(child, names));
    found
}

fn symbol(e: &Expr) -> Option<&Symbol> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value),
        _ => None,
    }
}

fn alias_names(call: &Expr) -> Option<(Symbol, Symbol)> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*call.node else { return None };
    let [to, from] = args.as_slice() else { return None };
    (method.as_str() == "alias_method" && call.decisions & crate::expr::SINGLETON_BODY == 0).then_some(())?;
    Some((symbol(to)?.clone(), symbol(from)?.clone()))
}

/// The method `from` names on class `i` when the block runs: the class's
/// own above the `include`, else its modules', else a superclass's.
fn aliased(app: &App, i: usize, line: &Line, at: Span, from: &Symbol, constants: &HashMap<ClassId, Vec<Symbol>>) -> Option<MethodDef> {
    let lc = &app.library_classes[i];
    let named = |m: &&MethodDef| m.name == *from && m.receiver == MethodReceiver::Instance;
    let there = |m: &&MethodDef| {
        m.name_span.file != at.file || m.name_span.start < at.start || app.in_included_block(&lc.name, m.name_span)
    };
    let own = lc.methods.iter().rev().find(|m| named(m) && there(m)).map(|m| (&lc.name, m));
    let found = own.or_else(|| {
        let mut owners = included_modules(app, lc);
        for ancestor in &line.ancestors {
            owners.push(ancestor.clone());
            for opening in app.library_classes.iter().filter(|c| c.name == *ancestor) {
                owners.extend(included_modules(app, opening));
            }
        }
        owners.into_iter().find_map(|owner| {
            let opening = app.library_classes.iter().rev().filter(|c| c.name == owner).find_map(|c| c.methods.iter().rev().find(named).map(|m| (&c.name, m)));
            opening
        })
    });
    let (owner, method) = found?;
    // `super` in a copy starts from this class, not from the method's owner.
    if super::app::calls_super(&method.body) {
        return None;
    }
    let mut copy = method.clone();
    if *owner != lc.name {
        super::hook_class_attribute::qualify_constants(&mut copy.body, owner.0.as_str(), constants.get(owner).map_or(&[][..], Vec::as_slice));
    }
    Some(copy)
}

/// Whether `call` is a statement the class body's passes answer for. A
/// declaration adds what it defines on the class side to `answered`.
fn carries(app: &App, call: &Expr, answered: &mut HashSet<Symbol>) -> bool {
    if call.decisions & crate::expr::SINGLETON_BODY != 0 {
        return false;
    }
    let on_self = |r: &Expr| matches!(&*r.node, ExprNode::SelfRef);
    match &*call.node {
        ExprNode::Send { recv: None, method, args, block, .. } => {
            let name = method.as_str();
            let literal = || !args.is_empty() && args.iter().all(|a| symbol(a).is_some());
            match name {
                "class_attribute" => {
                    answered.extend(attribute_methods(call));
                    super::hook_class_attribute::class_attribute_names(call).is_some()
                }
                "extend" => match extended_methods(app, call) {
                    Some(names) => {
                        answered.extend(names);
                        true
                    }
                    None => false,
                },
                "prepend" => mixed_modules(app, call, "prepend").is_some(),
                "delegate" => block.is_none(),
                "private" | "protected" | "public" | "private_class_method" => block.is_none() && literal(),
                _ if THREAD_DECLS.contains(&name) => literal(),
                _ => answered.contains(method),
            }
        }
        ExprNode::Send { recv: Some(r), method, .. } if on_self(r) => answered.contains(method),
        ExprNode::Assign { target: LValue::Attr { recv, name }, .. } | ExprNode::OpAssign { target: LValue::Attr { recv, name }, .. } => {
            on_self(recv) && answered.contains(&Symbol::from(format!("{}=", name.as_str())))
        }
        // `self.mode ||= :live`.
        ExprNode::BoolOp { right, .. } => carries(app, right, answered),
        _ => false,
    }
}

/// Once every includer has run the blocks: a statement a class did not take
/// is an error there, naming it, since the class would run without its
/// effect. Not on a class with a Rails base or mixin, a mailer or an Active
/// Model class: that part's own pass reads a block's callbacks and
/// validations. Such a block stays in its module, reported as before when
/// it is emitted; every other one an includer ran, or whose every statement
/// went into a model's or a controller's body, has nothing more to say there.
pub(super) fn finish(app: &mut App, carried: &Carried) {
    let mut reported: HashSet<Span> = HashSet::default();
    let mut kept: Vec<Span> = Vec::new();
    for Left { span, line, class, include } in &carried.left {
        // `carry` asked before a configured parent is folded (`Devise::Mailer < Devise.parent_mailer`).
        if *include || carried.rails.contains(class) || on_rails(app, class) {
            kept.push(*span);
            continue;
        }
        if !reported.insert(*span) {
            continue;
        }
        super::prism::push(crate::diagnostic::Diagnostic::unsupported(
            *span,
            None,
            "included block statement",
            format!(
                "`{}` in a Concern's `included do` runs on `{}`, which includes it, and is not carried there, so its effect would be missing",
                line,
                class.0.as_str()
            ),
        ));
    }
    // A model reads its Concerns' blocks through the concern scan, which
    // gives it every statement but those it records as dropped: each is
    // reported on the model, as one the block runs there.
    let mut models: HashMap<ClassId, ClassId> = HashMap::default();
    for model in &app.models {
        // A Concern's own Concerns run their blocks on the model too.
        let mut modules = crate::analyze::model_includes(model);
        while let Some(module) = modules.pop() {
            if models.contains_key(&module) {
                continue;
            }
            if is_concern(app, &module) {
                modules.extend(app.library_classes.iter().filter(|c| c.is_module && c.name == module).flat_map(|c| c.includes.iter().cloned()));
            }
            models.insert(module, model.name.clone());
        }
    }
    for (module, model) in &models {
        for span in app.concern_dropped.get(module).into_iter().flatten() {
            if !reported.insert(*span) {
                continue;
            }
            let line = statement_text(&app.sources, *span).unwrap_or_else(|| "a statement".to_string());
            super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                *span,
                None,
                "included block statement",
                format!(
                    "`{line}` in a Concern's `included do` runs on `{}`, which includes it, and is not carried there, so its effect would be missing",
                    model.0.as_str()
                ),
            ));
        }
    }
    let mut controllers: HashSet<ClassId> = HashSet::default();
    for controller in &app.controllers {
        controllers.extend(crate::analyze::controller_include_statements(controller).into_iter().flat_map(|(_, group)| group));
    }
    for lc in app.library_classes.iter_mut().filter(|c| c.is_module) {
        let hosted = models.contains_key(&lc.name);
        // A controller takes only some of a block's statements, so the block stays for what reports the rest.
        let by_controller = controllers.contains(&lc.name);
        lc.retain_calls(|call| {
            block_body(call).is_none()
                || by_controller
                || !(hosted || carried.blocks.contains(&call.span))
                || (hosted && block_body(call).into_iter().flat_map(statements).any(refused))
                || kept.iter().any(|stmt| call.span.contains(*stmt))
        });
    }
}

/// A statement of a loop string's block, whose place is one character of the loop: no written one is that short.
fn in_loop_string(span: Span) -> bool {
    span.end - span.start == 1
}

/// The source text of `span`, on one line, as an error names a statement
/// (the line the loop starts on, for one its string writes).
fn statement_text(sources: &[SourceFile], span: Span) -> Option<String> {
    let file = sources.get((span.file.0 as usize).checked_sub(1)?)?;
    let mut text = file.text.get(span.start as usize..span.end as usize)?;
    if in_loop_string(span) {
        let start = file.text[..span.start as usize].rfind('\n').map_or(0, |at| at + 1);
        text = file.text[start..].lines().next()?;
    }
    Some(text.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Whether ingest left a refusal in `e` (a nested `def`), which is
/// reported from where it stands.
fn refused(e: &Expr) -> bool {
    if matches!(e.diagnostic(), Some(crate::diagnostic::DiagnosticKind::Unsupported { .. })) {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |child| found |= refused(child));
    found
}

/// Whether `class` descends from, or mixes in, a part of Rails.
fn on_rails(app: &App, class: &ClassId) -> bool {
    let rails = |name: &str| {
        let name = name.trim_start_matches("::");
        name != "ActiveSupport::Concern" && super::app::FRAMEWORK_ROOTS.contains(&name.split("::").next().unwrap_or(name))
    };
    let mut next = Some(class.clone());
    let mut seen: Vec<ClassId> = Vec::new();
    while let Some(id) = next.take() {
        if rails(id.0.as_str())
            || app.models.iter().any(|m| m.name == id)
            || app.controllers.iter().any(|c| c.name == id)
        {
            return true;
        }
        if seen.contains(&id) {
            return false;
        }
        for opening in app.library_classes.iter().filter(|c| !c.is_module && c.name == id) {
            if included_modules(app, opening).iter().any(|m| rails(m.0.as_str())) {
                return true;
            }
            next = next.or_else(|| opening.parent.clone());
        }
        seen.push(id);
    }
    false
}
