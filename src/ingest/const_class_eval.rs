//! A library body's `Const.class_eval { def … }` and `Const.instance_eval {
//! def … }` (#2519): regexp_parser defines `terminal?` on its expression
//! classes this way, from the body of `module Regexp::Expression`:
//!
//! ```ruby
//! module Gadget
//!   Shared.class_eval { def terminal?; self.class.terminal? end }
//!   Group.instance_eval { def terminal?; false end }
//! end
//! ```
//!
//! Ruby runs the block with `self` the receiver, so a `def` in a
//! `class_eval` (`module_eval`, `class_exec`, `module_exec`) block is an
//! instance method of it and a `def self.m` a class method; in an
//! `instance_eval` block both are singleton methods of it. Ingest kept the
//! statement only as a class-body call of the enclosing class, which no
//! tree replays, so the methods never existed.
//!
//! Each such statement whose block takes no parameters and holds nothing
//! but `def`s on its `self`, on a receiver Rubydex resolves (lexically, from
//! where the statement is written) to a class or module the program
//! declares, becomes one more opening of that class holding the methods,
//! placed where the statement runs among the class's openings in its file,
//! so a later definition stands over an earlier one.
//!
//! A concern's `ClassMethods` is no class here: ingest folds its methods into
//! the module around it, as the class methods each includer gets. A
//! `ClassMethods.class_eval` block's `def`s join them the same way, unless
//! the module defines one of them again after the statement.
//!
//! Anything else stays a class-body call and is reported as dropped, as before:
//! - a block with any other statement, a `def Other.m`, or parameters;
//! - a block that touches a class variable: Ruby looks it up from the
//!   block's lexical scope, where an opening would find the class's;
//! - a statement inside an opening of the receiver itself (directly or in
//!   a class or module that opening encloses) whose opening, after the
//!   statement, defines a method of the same name and kind again: Ruby's
//!   later `def` stands over the block's, and an opening placed beside
//!   that one cannot come between them;
//! - a block whose methods read a bare constant that the opening, written
//!   in the receiver's own namespace, would find elsewhere than Ruby does
//!   from the block's scope (#2206 keeps initializer blocks the same way);
//! - a receiver that is not a class or module of the program.

use crate::App;
use crate::analyze::ConstResolver;
use crate::dialect::{LibraryClass, MethodDef, MethodReceiver};
use crate::expr::{Expr, ExprNode};
use crate::ident::{ClassId, Symbol};
use crate::span::{SourceFile, Span};
use crate::ingest::prism_api::PrismLocation;

use super::library_class::ConcernClassMethodSpans;

/// The methods one statement defines, and on which class.
struct Lifted {
    target: ClassId,
    /// `target` is the module around a `ClassMethods` the methods join.
    carrier: bool,
    methods: Vec<MethodDef>,
    statement: Span,
}

pub(super) fn lift(app: &mut App, sources: &[SourceFile], resolver: &ConstResolver, carriers: &mut [ConcernClassMethodSpans]) {
    let declared: crate::det::HashSet<String> = app
        .library_classes
        .iter()
        .flat_map(|c| {
            std::iter::once(c.name.0.as_str().to_string())
                .chain(c.constants.iter().map(move |(n, _)| format!("{}::{}", c.name.0.as_str(), n.as_str())))
        })
        .chain(app.models.iter().map(|m| m.name.0.as_str().to_string()))
        .chain(resolver.defined_names().into_iter().map(str::to_string))
        .collect();
    let mut lifted: Vec<Lifted> = Vec::new();
    for lc in &app.library_classes {
        for call in lc.calls() {
            if let Some(found) = lifted_call(app, sources, resolver, &declared, carriers, call) {
                lifted.push(found);
            }
        }
    }
    if lifted.is_empty() {
        return;
    }
    let taken: crate::det::HashSet<Span> = lifted.iter().map(|l| l.statement).collect();
    for lc in &mut app.library_classes {
        lc.retain_calls(|call| !taken.contains(&call.span));
    }
    for Lifted { target, carrier, methods, statement } in lifted {
        if carrier && let Some(spans) = carriers.iter_mut().find(|c| c.owner == target && c.has_nested_carrier) {
            spans.methods.extend(methods.iter().map(|m| m.name_span));
            app.concern_class_side_spans.extend(methods.iter().map(|m| m.name_span));
        }
        let is_module = app.library_classes.iter().find(|c| c.name == target).is_some_and(|c| c.is_module);
        let opening = LibraryClass {
            is_module,
            methods,
            ..LibraryClass::new(target.clone())
        };
        // Before the first opening of the class its file writes after the
        // statement, else after the class's last opening: the emit keeps a
        // name's openings in this order within a file.
        let same_file_after = |c: &LibraryClass| {
            c.name == target && c.source_span().is_some_and(|s| s.file == statement.file && s.start > statement.end)
        };
        let at = match app.library_classes.iter().position(same_file_after) {
            Some(at) => at,
            None => app.library_classes.iter().rposition(|c| c.name == target).map_or(app.library_classes.len(), |at| at + 1),
        };
        app.library_classes.insert(at, opening);
    }
}

fn lifted_call(
    app: &App,
    sources: &[SourceFile],
    resolver: &ConstResolver,
    declared: &crate::det::HashSet<String>,
    carriers: &[ConcernClassMethodSpans],
    call: &Expr,
) -> Option<Lifted> {
    let ExprNode::Send { recv: Some(recv), method, args, block: Some(block), .. } = &*call.node else { return None };
    let singleton = match method.as_str() {
        "class_eval" | "module_eval" | "class_exec" | "module_exec" => false,
        "instance_eval" => true,
        _ => return None,
    };
    if !args.is_empty() {
        return None;
    }
    let ExprNode::Const { path } = &*recv.node else { return None };
    let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. } = &*block.node else {
        return None;
    };
    if !params.is_empty() || !extra_params.is_empty() {
        return None;
    }
    let named = resolver.namespace(recv.span, path)?.clone();
    let carrier = !app.library_classes.iter().any(|c| c.name == named);
    let target = if carrier {
        let owner = ClassId(Symbol::from(named.0.as_str().strip_suffix("::ClassMethods")?));
        // Its own singleton methods are not the includers'.
        if singleton || !carriers.iter().any(|c| c.owner == owner && c.has_nested_carrier) || !app.library_classes.iter().any(|c| c.name == owner && c.is_module) {
            return None;
        }
        owner
    } else {
        named.clone()
    };
    let text = source_text(sources, call.span)?;
    let statement = text.get(call.span.start as usize..call.span.end as usize)?;
    if !block_defines_only_on_self(statement) {
        return None;
    }
    let statements: Vec<&Expr> = match &*body.node {
        ExprNode::Seq { exprs } => exprs.iter().collect(),
        _ => vec![body],
    };
    let mut methods = Vec::new();
    for statement in statements {
        let mut def = statement.nested_def()?.clone();
        if carrier && def.receiver != MethodReceiver::Instance {
            return None;
        }
        if singleton || carrier {
            def.receiver = MethodReceiver::Class;
        }
        def.enclosing_class = Some(target.0.clone());
        methods.push(def);
    }
    if methods.is_empty() || !methods.iter().all(|m| constants_agree(app, resolver, declared, &named, m)) {
        return None;
    }
    let redefined = match carrier {
        true => defined_later(app, &target, call.span, &methods).next().is_some(),
        false => redefined_later_in_its_opening(app, text, &target, call.span, &methods),
    };
    if redefined {
        return None;
    }
    Some(Lifted { target, carrier, methods, statement: call.span })
}

fn source_text(sources: &[SourceFile], span: Span) -> Option<&str> {
    sources.get((span.file.0 as usize).checked_sub(1)?).map(|f| f.text.as_str())
}

/// Whether the statement's block, parsed, touches no class variable
/// (`@@` inside a string is not one) and each `def` in it with a receiver
/// has exactly `self` (`def Other.m` defines on `Other`). The statement's
/// own text parses alone: it is one whole call.
fn block_defines_only_on_self(statement: &str) -> bool {
    let parsed = ruby_prism::parse(statement.as_bytes());
    let Some(program) = parsed.node().as_program_node() else { return false };
    let body = program.statements().body();
    let mut statements = body.iter();
    let (Some(call), None) = (statements.next().and_then(|n| n.as_call_node()), statements.next()) else { return false };
    let Some(block) = call.block().and_then(|b| b.as_block_node()) else { return false };
    if super::library_class::refers_to_class_variable(&block.as_node()) {
        return false;
    }
    let Some(body) = block.body() else { return true };
    super::util::flatten_statements(body).iter().all(|stmt| {
        stmt.as_def_node().is_some_and(|def| def.receiver().is_none_or(|r| r.as_self_node().is_some()))
    })
}

/// Where `target`'s openings in the statement's file define one of `methods` again after it.
fn defined_later<'a>(app: &'a App, target: &'a ClassId, statement: Span, methods: &'a [MethodDef]) -> impl Iterator<Item = Span> + 'a {
    app.library_classes
        .iter()
        .filter(move |c| c.name == *target)
        .flat_map(|c| c.methods.iter())
        .filter(move |m| {
            m.name_span.file == statement.file
                && m.name_span.start > statement.end
                && methods.iter().any(|l| l.name == m.name && l.receiver == m.receiver)
        })
        .map(|m| m.name_span)
}

/// Whether the statement sits inside an opening of `target` (directly, or
/// in a class or module that opening encloses) whose body, after the
/// statement, defines one of `methods` again, with the same name and kind.
/// Ruby's later `def` wins there; the lifted opening, placed before or
/// after that whole opening, cannot come between the two.
fn redefined_later_in_its_opening(app: &App, text: &str, target: &ClassId, statement: Span, methods: &[MethodDef]) -> bool {
    let later: Vec<Span> = defined_later(app, target, statement, methods).collect();
    if later.is_empty() {
        return false;
    }
    let openings = namespace_ranges(text);
    // The opening that holds a method is the innermost class or module around its name.
    later.iter().any(|name| {
        openings
            .iter()
            .filter(|(start, end)| *start <= name.start as usize && name.end as usize <= *end)
            .min_by_key(|(start, end)| end - start)
            .is_some_and(|(start, end)| *start <= statement.start as usize && statement.end as usize <= *end)
    })
}

/// The byte range of every `class` and `module` body written in `text`.
fn namespace_ranges(text: &str) -> Vec<(usize, usize)> {
    struct Ranges(Vec<(usize, usize)>);
    impl<'pr> ruby_prism::Visit<'pr> for Ranges {
        fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
            self.0.push((node.location().start_offset(), node.location().end_offset()));
            ruby_prism::visit_class_node(self, node);
        }
        fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
            self.0.push((node.location().start_offset(), node.location().end_offset()));
            ruby_prism::visit_module_node(self, node);
        }
    }
    let parsed = ruby_prism::parse(text.as_bytes());
    let mut ranges = Ranges(Vec::new());
    ruby_prism::Visit::visit(&mut ranges, &parsed.node());
    ranges.0
}

/// Whether every constant `method` reads names the same thing from the
/// opening as from where the block is written. The opening sits in
/// `target`'s own namespace: a bare name is looked up in `target` and each
/// enclosing namespace, then in `target`'s ancestors.
fn constants_agree(
    app: &App,
    resolver: &ConstResolver,
    declared: &crate::det::HashSet<String>,
    target: &ClassId,
    method: &MethodDef,
) -> bool {
    let mut reads: Vec<(Span, Vec<Symbol>)> = Vec::new();
    collect_constants(&method.body, &mut reads);
    for param in &method.params {
        if let Some(default) = &param.default {
            collect_constants(default, &mut reads);
        }
    }
    reads.into_iter().all(|(span, path)| {
        if path.first().is_some_and(|s| s.as_str().is_empty()) || resolver.rooted(span, &path) {
            return true;
        }
        let written = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
        let from_block = resolver.resolved_name(span, &path).map(str::to_string);
        let from_opening = from_opening(app, declared, target, &written);
        match (&from_block, &from_opening) {
            (Some(block), Some(opening)) => block == opening,
            // Neither finds it in a namespace of the program: the top level's, or nobody's.
            (None, None) => true,
            (Some(block), None) => *block == written,
            (None, Some(_)) => false,
        }
    })
}

/// What `written`, read in an opening of `target`, names among the
/// program's declarations: `target`'s own and each enclosing namespace's,
/// then each ancestor's. None when only the top level could hold it.
fn from_opening(app: &App, declared: &crate::det::HashSet<String>, target: &ClassId, written: &str) -> Option<String> {
    let mut scope = Some(target.0.as_str());
    while let Some(prefix) = scope {
        let candidate = format!("{prefix}::{written}");
        if declared.contains(&candidate) {
            return Some(candidate);
        }
        scope = prefix.rsplit_once("::").map(|(p, _)| p);
    }
    let mut pending = vec![target.clone()];
    let mut seen: crate::det::HashSet<ClassId> = crate::det::HashSet::default();
    while let Some(current) = pending.pop() {
        if !seen.insert(current.clone()) {
            continue;
        }
        let candidate = format!("{}::{written}", current.0.as_str());
        if current != *target && declared.contains(&candidate) {
            return Some(candidate);
        }
        for c in app.library_classes.iter().filter(|c| c.name == current) {
            pending.extend(c.parent.iter().cloned());
            pending.extend(c.includes.iter().cloned());
        }
    }
    None
}

fn collect_constants(expr: &Expr, out: &mut Vec<(Span, Vec<Symbol>)>) {
    if let ExprNode::Const { path } = &*expr.node {
        out.push((expr.span, path.clone()));
    }
    // `for_each_child` does not yield `defined?`'s operand; its constants are read all the same.
    if let ExprNode::Defined { operand } = &*expr.node {
        collect_constants(operand, out);
    }
    expr.node.for_each_child(&mut |child| collect_constants(child, out));
}
