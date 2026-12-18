//! A concern's `included do … end` runs on every class that includes it,
//! not only models: mission_control-jobs' `ActiveJob::Executing` gives
//! `ActiveJob::Base` its `attr_accessor :status, …` and its
//! `thread_cattr_accessor :current_queue_adapter` that way. Models take
//! the block through `splice_concerns_into_models`; a library class takes
//! the accessors here, before `thread_mattr` lowers the thread-local ones,
//! and the modules the block includes, which then carry their class-method
//! module and their own `included` block to it.

use crate::app::App;
use crate::dialect::{LibraryClass, MethodDef, MethodReceiver, ModelBodyItem};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};
use crate::span::Span;

const THREAD_DECLS: &[&str] = &[
    "thread_mattr_accessor",
    "thread_mattr_reader",
    "thread_mattr_writer",
    "thread_cattr_accessor",
    "thread_cattr_reader",
    "thread_cattr_writer",
];

pub(super) fn splice(
    app: &mut App,
    hook_include_origins: &crate::det::HashMap<(usize, usize), (Span, usize, usize)>,
    concerns: &crate::det::HashSet<ClassId>,
) {
    // The defs each class writes itself, before this splice copies any hook
    // def onto one of its openings: an earlier opening's copy is not the
    // class's own (#2278).
    let written_by_class: crate::det::HashSet<(ClassId, Symbol)> = app
        .library_classes
        .iter()
        .filter(|c| !c.is_module)
        .flat_map(|c| c.methods.iter().filter(|m| m.receiver == MethodReceiver::Instance).map(move |m| (c.name.clone(), m.name.clone())))
        .collect();
    // The hook defs copied so far, by opening: a later opening's copy of the
    // name replaces them, as its hook runs later.
    let mut copied: Vec<(usize, Symbol)> = Vec::new();
    for i in 0..app.library_classes.len() {
        let lc = &app.library_classes[i];
        // Not into a module: a concern included by a concern runs its block on that one's includers.
        if lc.is_module {
            continue;
        }
        // An `include` in the block mixes into the includer, and the module
        // it names runs its own block there in turn, as on a model.
        let mut includes: Vec<ClassId> = lc.includes.clone();
        let mut added: Vec<(ClassId, Span)> = Vec::new();
        let mut statements: Vec<Expr> = Vec::new();
        let mut k = 0;
        while k < includes.len() {
            let module = includes[k].clone();
            k += 1;
            let Some(items) = app.concern_model_items.get(&module) else { continue };
            for item in items {
                let ModelBodyItem::Unknown { expr, .. } = item else { continue };
                let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else {
                    statements.push(expr.clone());
                    continue;
                };
                if method.as_str() != "include" {
                    statements.push(expr.clone());
                    continue;
                }
                for arg in args {
                    let ExprNode::Const { path } = &*arg.node else { continue };
                    let segs: Vec<&str> = path.iter().map(|p| p.as_str()).collect();
                    if crate::ingest::util::is_view_helper_marker_include(&segs)
                        || crate::ingest::util::is_serialization_marker_include(&segs)
                        || crate::ingest::util::is_concern_marker_include(&segs)
                    {
                        continue;
                    }
                    let id = ClassId(Symbol::from(segs.join("::")));
                    if !includes.contains(&id) {
                        includes.push(id.clone());
                        added.push((id, expr.span));
                    }
                }
            }
        }
        // A def the block makes is the includer's own, ahead of the module.
        // The concern hoist carries it on the module, which the same lookup
        // finds, unless the module's own def of the name (a later opening's)
        // shadows it there: then this class takes the block's def as its own
        // (#2278). One the class writes itself stays; Ruby keeps it when it is
        // written below the `include`.
        // Not a module a superclass has already: Ruby's `include` adds nothing
        // for it, and ActiveSupport runs no hook. Resolve the effective
        // superclass across all openings of this class so a later `class Child`
        // reopening still sees its parent's modules.
        let class = app.library_classes[i].name.clone();
        let effective_parent = app
            .library_classes
            .iter()
            .find_map(|c| (!c.is_module && c.name == class).then_some(c.parent.as_ref()).flatten());
        let inherited = inherited_modules(app, effective_parent);
        // Nor one an earlier opening of this class includes (or pulls in via a
        // concern's module-body dependencies): the repeated include runs no
        // hook either. A def any opening writes is the class's own
        // (`written_by_class`), as is one the block's accessors define (below).
        let mut earlier: crate::det::HashSet<ClassId> = app.library_classes[..i]
            .iter()
            .filter(|c| !c.is_module && c.name == class)
            .flat_map(|c| c.includes.iter().cloned())
            .collect();
        expand_module_deps(app, &mut earlier);
        // Where a direct include runs its hook: statement order, and within
        // one `include A, B` the last argument first. A repeated include runs
        // no hook again, so a module's first include is where it ran. A
        // module a hook includes runs at a point not read here.
        let direct = &app.library_classes[i];
        let run_at = |module: &ClassId| {
            if direct.include_spans.len() != direct.includes.len() {
                return None;
            }
            direct.includes.iter().enumerate().filter(|(_, m)| *m == module).map(|(k, _)| (direct.include_spans[k].start, std::cmp::Reverse(k))).min()
        };
        // The last hook def of each name per module, whether the module's own
        // def of the name shadows it, and whether the block declares a reader
        // of the name above it.
        let mut ran: Vec<(&MethodDef, bool, &ClassId, bool)> = Vec::new();
        let mut seen: Vec<&ClassId> = Vec::new();
        for module in includes.iter().filter(|m| !inherited.contains(*m) && !earlier.contains(*m)) {
            if seen.contains(&module) {
                continue;
            }
            seen.push(module);
            let openings = || app.library_classes.iter().filter(|o| o.is_module && o.name == *module);
            let own: Vec<&Symbol> = openings()
                .flat_map(|o| o.methods.iter().filter(move |m| m.receiver == MethodReceiver::Instance && !in_included_hook(o, m)))
                .map(|m| &m.name)
                .collect();
            // The last opening's def of a name is the one Ruby keeps.
            let hooked: Vec<&MethodDef> = openings()
                .flat_map(|o| o.methods.iter().filter(move |m| m.receiver == MethodReceiver::Instance && in_included_hook(o, m)))
                .collect();
            for (at, def) in hooked.iter().enumerate() {
                if !hooked[at + 1..].iter().any(|later| later.name == def.name) {
                    ran.push((*def, own.contains(&&def.name), module, reader_above(app, module, def)));
                }
            }
        }
        // Every name a hook run here defines: it runs after the hooks of the
        // class's earlier openings, so their copies of the name give way,
        // whether or not this one is copied.
        let hook_names: Vec<Symbol> = ran.iter().map(|r| r.0.name.clone()).collect();
        let mut hook_defs: Vec<(MethodDef, bool)> = Vec::new();
        for (def, shadowed, module, reader) in &ran {
            // Of two hooks that define the name, the one that runs last wins.
            // When one of them runs at a point not read, they stay as the
            // modules have them.
            let rivals: Option<Vec<_>> = ran.iter().filter(|r| r.0.name == def.name).map(|r| run_at(r.2)).collect();
            let last = match rivals {
                Some(at) if at.len() > 1 => at.into_iter().max() == run_at(module),
                _ => ran.iter().filter(|r| r.0.name == def.name).count() == 1,
            };
            let written = written_by_class.contains(&(class.clone(), def.name.clone()));
            // A def below the block's own reader replaces it on the includer,
            // where the module's def would stand behind the reader. Not one
            // that calls `super` with no reopening: the module keeps the
            // hoisted copy of the same def, which `super` would run again.
            // Neither, shadowed or not, when a hook that runs later declares a
            // reader of the name, which replaces the def again, or one whose
            // order isn't read: that reader stands.
            let later_reader = seen.iter().filter(|m| **m != *module && declares_hook_reader(app, m, &def.name)).any(|m| match (run_at(m), run_at(module)) {
                (Some(other), Some(this)) => other > this,
                _ => true,
            });
            let below_reader = *reader && !later_reader && !super::app::calls_super(&def.body);
            if (*shadowed || below_reader) && last && !written && !later_reader {
                hook_defs.push(((*def).clone(), *reader));
            }
        }
        // Collect inherited visibility markers ONLY from modules whose hooks
        // actually execute on this opening, in actual Ruby hook execution order:
        // source order across `include` statements, reverse argument order within
        // one `include A, B`, module-body concern dependencies before the
        // dependent hook, and DFS when an `included do` block includes another
        // module. Synthetic includes added by plain `self.included` hooks stay
        // at their triggering include's position rather than sorting to offset 0.
        let mut marker_order: Vec<(Option<Span>, Expr)> = Vec::new();
        {
            let has_spans = direct.include_spans.len() == direct.includes.len();
            let stmt_first = super::included_hook_includes::include_stmt_first_indices(direct);
            let mut direct_exec: Vec<(ClassId, Option<Span>)> = Vec::new();
            let mut seen_direct: crate::det::HashSet<ClassId> = crate::det::HashSet::default();
            // For a module mentioned more than once, its first execution point wins.
            let mut ordered_indices: Vec<usize> = (0..direct.includes.len()).collect();
            ordered_indices.sort_by_key(|&idx| {
                if let Some(&(trigger_span, trigger_idx, seq)) = hook_include_origins.get(&(i, idx)) {
                    if !trigger_span.is_synthetic() {
                        (0u8, trigger_span.start, stmt_first[trigger_idx], std::cmp::Reverse(trigger_idx), 1 + seq)
                    } else {
                        (1u8, trigger_idx as u32, 0usize, std::cmp::Reverse(0usize), 1 + seq)
                    }
                } else if has_spans && !direct.include_spans[idx].is_synthetic() {
                    (0u8, direct.include_spans[idx].start, stmt_first[idx], std::cmp::Reverse(idx), 0usize)
                } else {
                    (2u8, u32::MAX, idx, std::cmp::Reverse(0usize), 0usize)
                }
            });
            for idx in ordered_indices {
                let module = &direct.includes[idx];
                if !seen_direct.insert(module.clone()) {
                    continue;
                }
                let span = if let Some(&(trigger_span, _, _)) = hook_include_origins.get(&(i, idx)) {
                    (!trigger_span.is_synthetic()).then_some(trigger_span)
                } else if has_spans && !direct.include_spans[idx].is_synthetic() {
                    Some(direct.include_spans[idx])
                } else {
                    None
                };
                direct_exec.push((module.clone(), span));
            }
            let mut ran_hooks: crate::det::HashSet<ClassId> = crate::det::HashSet::default();
            fn walk_hook_markers(
                app: &App,
                module: &ClassId,
                exec_span: Option<Span>,
                concerns: &crate::det::HashSet<ClassId>,
                inherited: &crate::det::HashSet<ClassId>,
                earlier: &crate::det::HashSet<ClassId>,
                ran_hooks: &mut crate::det::HashSet<ClassId>,
                out: &mut Vec<(Option<Span>, Expr)>,
            ) {
                if inherited.contains(module) || earlier.contains(module) || !ran_hooks.insert(module.clone()) {
                    return;
                }
                // Visit resolved deferred Concern dependencies before this
                // Concern's own hook (`ActiveSupport::Concern` only defers
                // Concern includes into `@_dependencies`; a plain module runs
                // any included Concern's hook on itself, not on its includers).
                if concerns.contains(module) {
                    let mut deps: Vec<ClassId> = Vec::new();
                    for opening in app.library_classes.iter().filter(|o| o.is_module && o.name == *module) {
                        for idx in super::included_hook_includes::include_exec_order(opening) {
                            let dep = resolve_module_ref(app, module, opening.includes[idx].0.as_str());
                            if dep != *module && concerns.contains(&dep) && !deps.contains(&dep) {
                                deps.push(dep);
                            }
                        }
                    }
                    for dep in deps {
                        walk_hook_markers(app, &dep, exec_span, concerns, inherited, earlier, ran_hooks, out);
                    }
                }
                let Some(items) = app.concern_model_items.get(module) else { return };
                for item in items {
                    let ModelBodyItem::Unknown { expr, .. } = item else { continue };
                    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { continue };
                    if expr.decisions & crate::expr::INHERITED_VISIBILITY != 0 {
                        out.push((exec_span, expr.clone()));
                        continue;
                    }
                    if method.as_str() == "include" {
                        // Within one `include A, B`, Ruby runs B's hook before A's.
                        for arg in args.iter().rev() {
                            let ExprNode::Const { path } = &*arg.node else { continue };
                            let segs: Vec<&str> = path.iter().map(|p| p.as_str()).collect();
                            if crate::ingest::util::is_view_helper_marker_include(&segs)
                                || crate::ingest::util::is_serialization_marker_include(&segs)
                                || crate::ingest::util::is_concern_marker_include(&segs)
                            {
                                continue;
                            }
                            let id = resolve_module_ref(app, module, &segs.join("::"));
                            walk_hook_markers(app, &id, exec_span, concerns, inherited, earlier, ran_hooks, out);
                        }
                    }
                }
            }
            for (module, span) in direct_exec {
                walk_hook_markers(app, &module, span, concerns, &inherited, &earlier, &mut ran_hooks, &mut marker_order);
            }
        }
        let lc = &mut app.library_classes[i];
        for (id, span) in added {
            crate::dialect::include_statements::appended(&mut lc.include_statements, &lc.include_spans, lc.includes.len(), span);
            lc.includes.push(id);
            lc.include_spans.push(span);
        }
        for stmt in statements {
            let ExprNode::Send { recv: None, method, args, block: None, .. } = &*stmt.node else { continue };
            if stmt.decisions & crate::expr::INHERITED_VISIBILITY != 0 {
                continue;
            }
            let names: Option<Vec<Symbol>> = args
                .iter()
                .map(|a| match &*a.node {
                    ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
                    _ => None,
                })
                .collect();
            let Some(names) = names.filter(|n| !n.is_empty()) else { continue };
            let kw = method.as_str();
            if THREAD_DECLS.contains(&kw) {
                if !lc.unknown_calls.iter().any(|c| *c == stmt) {
                    lc.unknown_calls.push(stmt.clone());
                }
                continue;
            }
            let (reader, writer) = match kw {
                "attr_accessor" => (true, true),
                "attr_reader" => (true, false),
                "attr_writer" => (false, true),
                _ => continue,
            };
            for name in names {
                let defines = |lc: &crate::dialect::LibraryClass, n: &str| {
                    lc.methods.iter().any(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == n)
                };
                if reader && !defines(lc, name.as_str()) {
                    lc.methods.push(super::library_class::synth_attr_reader(&lc.name, &name, MethodReceiver::Instance));
                }
                if writer && !defines(lc, &format!("{}=", name.as_str())) {
                    lc.methods.push(super::library_class::synth_attr_writer(&lc.name, &name, MethodReceiver::Instance));
                }
            }
        }
        // After the block's accessors: an `attr_reader` the block declares
        // after its def replaces the def on the includer, as it does here,
        // and one declared above the def gives way to it.
        let mut pushed: Vec<Symbol> = Vec::new();
        for (def, below_reader) in hook_defs {
            if below_reader {
                lc.methods.retain(|m| !(m.receiver == MethodReceiver::Instance && m.name == def.name));
            }
            if !lc.methods.iter().any(|m| m.receiver == MethodReceiver::Instance && m.name == def.name) {
                pushed.push(def.name.clone());
                lc.methods.push(def);
            }
        }
        // Always drain transient local-only visibility markers from
        // `unknown_calls` so they never leak to emission; evaluate them in
        // source order with concern hook markers whenever this opening has any
        // hook visibility markers so a later `public :token` overrides an
        // earlier concern hook.
        let is_direct_named_marker_ir = |expr: &Expr| -> bool {
            matches!(
                &*expr.node,
                ExprNode::Send { recv: None, method, args, block: None, .. }
                    if matches!(
                        method.as_str(),
                        "public" | "protected" | "private" | "private_class_method" | "public_class_method"
                    ) && !args.is_empty()
                        && args.iter().all(|a| matches!(
                            &*a.node,
                            ExprNode::Lit { value: Literal::Sym { .. } | Literal::Str { .. } }
                        ))
            )
        };
        let is_local_only_marker = |expr: &Expr, methods: &[MethodDef]| -> bool {
            if expr.decisions & crate::expr::INHERITED_VISIBILITY != 0
                || expr.span.is_synthetic()
                || !is_direct_named_marker_ir(expr)
            {
                return false;
            }
            let ExprNode::Send { method, args, .. } = &*expr.node else { return false };
            let side = if method.as_str().ends_with("_class_method") {
                MethodReceiver::Class
            } else {
                MethodReceiver::Instance
            };
            args.iter().all(|a| {
                let target_name = match &*a.node {
                    ExprNode::Lit { value: Literal::Sym { value } } => value.as_str(),
                    ExprNode::Lit { value: Literal::Str { value } } => value.as_str(),
                    _ => return false,
                };
                methods.iter().any(|m| {
                    m.receiver == side
                        && m.name.as_str() == target_name
                        && !m.name_span.is_synthetic()
                        && m.name_span.file == expr.span.file
                        && m.name_span.start < expr.span.start
                })
            })
        };
        let mut local_markers: Vec<Expr> = Vec::new();
        let methods_snapshot = &lc.methods;
        lc.unknown_calls.retain(|c| {
            if is_local_only_marker(c, methods_snapshot) {
                local_markers.push(c.clone());
                false
            } else {
                true
            }
        });
        if !marker_order.is_empty() {
            let mut local_inherited_markers: Vec<Expr> = Vec::new();
            lc.unknown_calls.retain(|c| {
                if c.decisions & crate::expr::INHERITED_VISIBILITY == 0 && is_direct_named_marker_ir(c) {
                    local_inherited_markers.push(c.clone());
                    false
                } else {
                    true
                }
            });
            // (exec_span, is_local, is_local_inherited, seq, expr)
            let mut events: Vec<(Option<Span>, bool, bool, usize, Expr)> = Vec::new();
            let mut seq = 0usize;
            for (inc_span, expr) in marker_order {
                events.push((inc_span, false, false, seq, expr));
                seq += 1;
            }
            for expr in local_markers {
                let s = (!expr.span.is_synthetic()).then_some(expr.span);
                events.push((s, true, false, seq, expr));
                seq += 1;
            }
            for expr in local_inherited_markers {
                let s = (!expr.span.is_synthetic()).then_some(expr.span);
                events.push((s, true, true, seq, expr));
                seq += 1;
            }
            events.sort_by_key(|(span, _, _, order, _)| {
                let pos = match span {
                    Some(s) if !s.is_synthetic() => (0u8, s.start),
                    _ => (1u8, u32::MAX),
                };
                (pos, *order)
            });
            for (event_span, is_local, is_local_inherited, _, marker_expr) in events {
                let ExprNode::Send { method, args, .. } = &*marker_expr.node else { continue };
                let visibility = match method.as_str() {
                    "public" | "public_class_method" => crate::dialect::MethodVisibility::Public,
                    "protected" => crate::dialect::MethodVisibility::Protected,
                    _ => crate::dialect::MethodVisibility::Private,
                };
                let side = if method.as_str().ends_with("_class_method") {
                    MethodReceiver::Class
                } else {
                    MethodReceiver::Instance
                };
                let is_after_event = |m: &MethodDef| {
                    event_span.is_some_and(|s| {
                        !s.is_synthetic()
                            && !m.name_span.is_synthetic()
                            && m.name_span.file == s.file
                            && m.name_span.start > s.start
                    })
                };
                let mut unmatched_args: Vec<Expr> = Vec::new();
                for arg in args {
                    let target_name = match &*arg.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => value.as_str(),
                        ExprNode::Lit { value: Literal::Str { value } } => value.as_str(),
                        _ => continue,
                    };
                    let mut matched_live = false;
                    let mut defined_later = false;
                    for m in lc.methods.iter_mut().filter(|m| m.receiver == side && m.name.as_str() == target_name) {
                        if is_after_event(m) {
                            defined_later = true;
                        } else {
                            m.visibility = visibility;
                            matched_live = true;
                        }
                    }
                    // A target not defined locally on this opening (e.g. defined
                    // only on the concern module or a superclass) must still apply
                    // locally to this includer without changing the ancestor.
                    if (!is_local || is_local_inherited) && !matched_live && !defined_later {
                        unmatched_args.push(arg.clone());
                    }
                }
                if !unmatched_args.is_empty() {
                    let mut carried = marker_expr.clone();
                    if let Some(s) = event_span {
                        carried.span = s;
                    }
                    if let ExprNode::Send { args: ref mut carried_args, .. } = *carried.node {
                        *carried_args = unmatched_args;
                    }
                    carried.decisions |= crate::expr::INHERITED_VISIBILITY;
                    lc.unknown_calls.push(carried);
                }
            }
        }
        let class = lc.name.clone();
        for name in hook_names {
            for (j, earlier) in copied.iter().filter(|(_, n)| *n == name) {
                let other = &mut app.library_classes[*j];
                if other.name == class {
                    other.methods.retain(|m| !(m.receiver == MethodReceiver::Instance && m.name == *earlier));
                }
            }
            copied.retain(|(j, n)| !(*n == name && app.library_classes[*j].name == class));
        }
        copied.extend(pushed.into_iter().map(|name| (i, name)));
    }
}

/// Whether `module`'s `included` block declares a reader of `name`
/// (`attr_reader` or `attr_accessor`).
fn declares_hook_reader(app: &App, module: &ClassId, name: &Symbol) -> bool {
    app.concern_model_items.get(module).into_iter().flatten().any(|item| {
        let ModelBodyItem::Unknown { expr, .. } = item else { return false };
        let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { return false };
        matches!(method.as_str(), "attr_reader" | "attr_accessor")
            && args.iter().any(|a| matches!(&*a.node, ExprNode::Lit { value: Literal::Sym { value } } if value == name))
    })
}

/// Whether `m` is written in one of `lc`'s `included do` blocks (or `self.included do`): a def the hook makes on the includer.
pub(super) fn in_included_hook(lc: &LibraryClass, m: &MethodDef) -> bool {
    let at = m.name_span;
    !at.is_synthetic()
        && lc.unknown_calls.iter().any(|call| {
            matches!(&*call.node, ExprNode::Send { recv, method, block: Some(_), .. }
                if method.as_str() == "included" && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)))
                && call.span.file == at.file
                && call.span.start <= at.start
                && at.end <= call.span.end
        })
}

/// Whether the `included` block that writes `def` declares a reader of its
/// name (`attr_reader` or `attr_accessor`) above it, and none below it: a
/// reader below replaces the def again.
fn reader_above(app: &App, module: &ClassId, def: &MethodDef) -> bool {
    let at = def.name_span;
    let Some(block) = app.library_classes.iter().filter(|o| o.is_module && o.name == *module).flat_map(|o| &o.unknown_calls).find_map(|call| {
        let hook = matches!(&*call.node, ExprNode::Send { recv, method, block: Some(_), .. }
            if method.as_str() == "included" && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)));
        (hook && call.span.file == at.file && call.span.start <= at.start && at.end <= call.span.end).then_some(call.span)
    }) else {
        return false;
    };
    let readers: Vec<Span> = app
        .concern_model_items
        .get(module)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let ModelBodyItem::Unknown { expr, .. } = item else { return None };
            let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { return None };
            (matches!(method.as_str(), "attr_reader" | "attr_accessor")
                && args.iter().any(|a| matches!(&*a.node, ExprNode::Lit { value: Literal::Sym { value } } if *value == def.name))
                && expr.span.file == block.file
                && block.start <= expr.span.start
                && expr.span.end <= block.end)
                .then_some(expr.span)
        })
        .collect();
    readers.iter().any(|r| r.end <= at.start) && !readers.iter().any(|r| r.start >= at.end)
}

/// Resolve a module include path written inside `scope` from `scope` outward
/// against the app's module openings.
fn resolve_module_ref(app: &App, scope: &ClassId, written: &str) -> ClassId {
    if let Some(top) = written.strip_prefix("::") {
        return ClassId(Symbol::from(top));
    }
    let is_known = |name: &str| {
        app.library_classes.iter().any(|o| o.is_module && o.name.0.as_str() == name)
    };
    let mut prefix = Some(scope.0.as_str());
    while let Some(p) = prefix {
        let candidate = format!("{p}::{written}");
        if is_known(&candidate) {
            return ClassId(Symbol::from(candidate));
        }
        prefix = p.rsplit_once("::").map(|(outer, _)| outer);
    }
    ClassId(Symbol::from(written))
}

fn expand_module_deps(app: &App, out: &mut crate::det::HashSet<ClassId>) {
    let mut queue: Vec<ClassId> = out.iter().cloned().collect();
    while let Some(module) = queue.pop() {
        for opening in app.library_classes.iter().filter(|o| o.is_module && o.name == module) {
            for included in &opening.includes {
                let resolved = resolve_module_ref(app, &module, included.0.as_str());
                if out.insert(resolved.clone()) {
                    queue.push(resolved);
                }
            }
        }
    }
}

/// The modules the classes above `parent` and `parent` itself include, with
/// what those modules include in turn: a library class's or a controller's.
fn inherited_modules(app: &App, parent: Option<&ClassId>) -> crate::det::HashSet<ClassId> {
    let mut out: crate::det::HashSet<ClassId> = crate::det::HashSet::default();
    let mut walked: Vec<ClassId> = Vec::new();
    let mut next = parent.cloned();
    while let Some(class) = next.take() {
        if walked.contains(&class) {
            break;
        }
        for lc in app.library_classes.iter().filter(|c| !c.is_module && c.name == class) {
            out.extend(lc.includes.iter().cloned());
            next = next.or_else(|| lc.parent.clone());
        }
        for controller in app.controllers.iter().filter(|c| c.name == class) {
            out.extend(crate::analyze::controller_include_statements(controller).into_iter().flat_map(|(_, group)| group));
            next = next.or_else(|| controller.parent.clone());
        }
        walked.push(class);
    }
    expand_module_deps(app, &mut out);
    out
}
