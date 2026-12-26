//! A concern's `included do … end` runs on every class that includes it,
//! not only models: mission_control-jobs' `ActiveJob::Executing` gives
//! `ActiveJob::Base` its `attr_accessor :status, …` and its
//! `thread_cattr_accessor :current_queue_adapter` that way. Models take
//! the block through `splice_concerns_into_models`; a library class takes
//! the modules the block includes here, which then carry their class-method
//! module and their own `included` block to it, and the block's `def`s, and
//! everything else in [`super::included_blocks`].

use crate::app::App;
use crate::dialect::{LibraryClass, MethodDef, MethodReceiver, ModelBodyItem};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};
use crate::span::Span;

pub(super) fn splice(
    app: &mut App,
    hook_include_origins: &crate::det::HashMap<(usize, usize), (Span, usize, usize)>,
    hook_include_hops: &crate::det::HashMap<ClassId, Vec<ClassId>>,
    concerns: &crate::det::HashSet<ClassId>,
    concern_deps: &crate::det::HashMap<ClassId, Vec<ClassId>>,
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
    // Classes that already carry concern-driven or inherited visibility
    // directives in an earlier opening so a later `class Tool; public :token`
    // opening still carries its override even when no hook runs there.
    let mut classes_with_carried_visibility: crate::det::HashSet<ClassId> = app
        .library_classes
        .iter()
        .filter(|c| !c.is_module && c.unknown_calls.iter().any(|u| u.decisions & crate::expr::INHERITED_VISIBILITY != 0))
        .map(|c| c.name.clone())
        .collect();
    // The hook defs copied so far, by opening: a later opening's copy of the
    // name replaces them, as its hook runs later.
    let mut copied: Vec<(usize, Symbol)> = Vec::new();
    for i in 0..app.library_classes.len() {
        let lc = &app.library_classes[i];
        // Not into a module: a concern included by a concern runs its block on that one's includers.
        // Still drain transient local-only visibility markers captured during library ingest so
        // they cannot be marked as body statements or replayed on helper modules whose instance
        // methods are promoted to module functions.
        if lc.is_module {
            let LibraryClass { methods, unknown_calls, .. } = &mut app.library_classes[i];
            unknown_calls.retain(|c| !is_local_only_marker(c, methods));
            continue;
        }
        // An `include` in the block mixes into the includer, and the module
        // it names runs its own block there in turn, as on a model.
        let mut includes: Vec<ClassId> = lc.includes.clone();
        let mut added: Vec<(ClassId, Span, usize)> = Vec::new();
        // The class's own include that brought each of `includes`.
        let mut through: Vec<usize> = (0..includes.len()).collect();
        let mut k = 0;
        while k < includes.len() {
            let module = includes[k].clone();
            k += 1;
            let Some(items) = app.concern_model_items.get(&module) else { continue };
            for item in items {
                let ModelBodyItem::Unknown { expr, .. } = item else { continue };
                let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { continue };
                if method.as_str() != "include" {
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
                        through.push(through[k - 1]);
                        added.push((id, expr.span, through[k - 1]));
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
            .find_map(|c| (!c.is_module && c.name == class).then_some(c.parent.as_ref()).flatten())
            .cloned();
        let inherited = inherited_modules_with_hops(app, effective_parent.as_ref(), hook_include_hops);
        // Nor one an earlier opening of this class includes (or pulls in via a
        // concern's module-body dependencies or `included do` includes): the
        // repeated include runs no hook either. A def any opening writes is the
        // class's own (`written_by_class`), as is one the block's accessors
        // define (below).
        let mut earlier: crate::det::HashSet<ClassId> = app.library_classes[..i]
            .iter()
            .filter(|c| !c.is_module && c.name == class)
            .flat_map(|c| c.includes.iter().cloned())
            .collect();
        expand_module_deps(app, hook_include_hops, &mut earlier);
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
        // one `include A, B`, deferred Concern dependencies before the
        // dependent hook, ordinary module-body ancestors entering effective
        // ancestry without replaying their hooks, and DFS when an `included do`
        // block includes another module. Synthetic includes added by plain
        // `self.included` hooks stay at their triggering include's position
        // rather than sorting to offset 0.
        let mut marker_order: Vec<(Option<Span>, Expr, crate::det::HashSet<ClassId>)> = Vec::new();
        // The instance defs the same hooks make, in the order they run.
        let mut hook_runs: Vec<(Option<Span>, ClassId, MethodDef)> = Vec::new();
        let mut direct_exec: Vec<(ClassId, Option<Span>)> = Vec::new();
        {
            let has_spans = direct.include_spans.len() == direct.includes.len();
            let stmt_first = super::included_hook_includes::include_stmt_first_indices(direct);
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
            let mut ancestry: crate::det::HashSet<ClassId> = inherited.union(&earlier).cloned().collect();
            let mut ran_hooks: crate::det::HashSet<ClassId> = crate::det::HashSet::default();
            #[allow(clippy::too_many_arguments)]
            fn walk_hook_markers(
                app: &App,
                module: &ClassId,
                exec_span: Option<Span>,
                concerns: &crate::det::HashSet<ClassId>,
                concern_deps: &crate::det::HashMap<ClassId, Vec<ClassId>>,
                ancestry: &mut crate::det::HashSet<ClassId>,
                ran_hooks: &mut crate::det::HashSet<ClassId>,
                out: &mut Vec<(Option<Span>, Expr, crate::det::HashSet<ClassId>)>,
                runs: &mut Vec<(Option<Span>, ClassId, MethodDef)>,
            ) {
                if ancestry.contains(module) {
                    return;
                }
                if concerns.contains(module) {
                    // Visit post-`extend ActiveSupport::Concern` Concern
                    // dependencies first (`@_dependencies`).
                    if let Some(deps) = concern_deps.get(module) {
                        for dep in deps {
                            walk_hook_markers(app, dep, exec_span, concerns, concern_deps, ancestry, ran_hooks, out, runs);
                        }
                    }
                    // `module` and any non-deferred module-body ancestors now
                    // enter effective ancestry without replaying their hooks.
                    ancestry.insert(module.clone());
                    add_plain_module_ancestors(app, module, concern_deps.get(module), ancestry);
                    if !ran_hooks.insert(module.clone()) {
                        return;
                    }
                    let Some(items) = app.concern_model_items.get(module) else { return };
                    for item in items {
                        if let ModelBodyItem::Method { method, .. } = item
                            && method.receiver == MethodReceiver::Instance
                            && !method.name_span.is_synthetic()
                        {
                            runs.push((exec_span, module.clone(), method.clone()));
                        }
                        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
                        let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { continue };
                        if expr.decisions & crate::expr::INHERITED_VISIBILITY != 0 {
                            out.push((exec_span, expr.clone(), ancestry.clone()));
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
                                let id = resolve_include_const_arg(app, module, arg, path);
                                walk_hook_markers(app, &id, exec_span, concerns, concern_deps, ancestry, ran_hooks, out, runs);
                            }
                        }
                    }
                } else {
                    // Plain module (e.g. `Wrapper` including `HideToken`):
                    // enters effective ancestry along with its ordinary
                    // module-body ancestors without replaying their hooks, so
                    // a later `include HideToken` skips the already-inherited
                    // hook. Plain `def self.included` hops are separate entries
                    // in `direct_exec` and still execute right after this.
                    ancestry.insert(module.clone());
                    add_plain_module_ancestors(app, module, None, ancestry);
                }
            }
            for (module, span) in &direct_exec {
                walk_hook_markers(app, module, *span, concerns, concern_deps, &mut ancestry, &mut ran_hooks, &mut marker_order, &mut hook_runs);
            }
        }
        let redefined = redefined_by_hooks(app, i, &includes, &hook_runs);
        for Redefined { def, ran_at, stands, carried, .. } in &redefined {
            hook_defs.retain(|(hook, _)| hook.name != def.name);
            for opening in app.library_classes[..=i].iter_mut().filter(|c| *stands && !c.is_module && c.name == class) {
                opening.methods.retain(|m| !(m.receiver == MethodReceiver::Instance && m.name == def.name));
                super::delegate::declarations::drop_forwarder(&mut opening.unknown_calls, &def.name);
                opening.unknown_calls.retain_mut(|call| {
                    // A marker above the `include` named the def that is gone; the copy has its own visibility.
                    let stale = *carried || call.span.file != ran_at.file || call.span.start < ran_at.start;
                    if stale && is_direct_named_marker_ir(call) && let ExprNode::Send { method, args, .. } = &mut *call.node && !method.as_str().ends_with("_class_method") {
                        args.retain(|arg| !names(arg, &def.name));
                        return !args.is_empty();
                    }
                    !defines_method(call, &def.name)
                });
            }
        }
        let lc = &mut app.library_classes[i];
        for Redefined { def, stands, carried, copies, .. } in redefined {
            for (span, copy) in copies {
                if let Some(stale) = lc.methods.iter_mut().find(|m| m.receiver == MethodReceiver::Instance && m.name == copy.name && m.name_span == span) {
                    *stale = copy;
                }
            }
            if stands && carried {
                lc.methods.push(def);
            }
        }
        for (id, span, own) in added {
            crate::dialect::include_statements::appended(&mut lc.include_statements, &lc.include_spans, lc.includes.len(), span);
            lc.includes.push(id);
            lc.include_spans.push(span);
            let at = lc.include_spans.get(own).filter(|own| !own.is_synthetic()).map_or(u32::MAX, |own| own.end);
            crate::class_body::record_at(lc, at);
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
        // hook visibility markers OR an earlier opening of the same class
        // carried visibility overrides (so `class Tool; public :token; end`
        // overrides an earlier opening's concern-hidden method).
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
            classes_with_carried_visibility.insert(class.clone());
        }
        if !marker_order.is_empty() || classes_with_carried_visibility.contains(&class) {
            let mut local_inherited_markers: Vec<Expr> = Vec::new();
            lc.unknown_calls.retain(|c| {
                if c.decisions & crate::expr::INHERITED_VISIBILITY == 0 && is_direct_named_marker_ir(c) {
                    local_inherited_markers.push(c.clone());
                    false
                } else {
                    true
                }
            });
            // (exec_span, is_local, is_local_inherited, seq, expr, hook_ancestry)
            let mut events: Vec<(Option<Span>, bool, bool, usize, Expr, Option<crate::det::HashSet<ClassId>>)> = Vec::new();
            let mut seq = 0usize;
            for (inc_span, expr, anc) in marker_order {
                events.push((inc_span, false, false, seq, expr, Some(anc)));
                seq += 1;
            }
            for expr in local_markers {
                let s = (!expr.span.is_synthetic()).then_some(expr.span);
                events.push((s, true, false, seq, expr, None));
                seq += 1;
            }
            for expr in local_inherited_markers {
                let s = (!expr.span.is_synthetic()).then_some(expr.span);
                events.push((s, true, true, seq, expr, None));
                seq += 1;
            }
            events.sort_by_key(|(span, _, _, order, _, _)| {
                let pos = match span {
                    Some(s) if !s.is_synthetic() => (0u8, s.start),
                    _ => (1u8, u32::MAX),
                };
                (pos, *order)
            });
            // Release mutable borrow of `app.library_classes[i]` while
            // checking whether a target overridden later in this opening
            // already existed on an ancestor/module at the event's position.
            let mut method_vis_updates: Vec<(usize, crate::dialect::MethodVisibility)> = Vec::new();
            let mut carried_calls: Vec<Expr> = Vec::new();
            for (event_span, is_local, is_local_inherited, _, marker_expr, hook_ancestry) in events {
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
                let lc_ro = &app.library_classes[i];
                let mut unmatched_args: Vec<Expr> = Vec::new();
                for arg in args {
                    let target_name = match &*arg.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => value.as_str(),
                        ExprNode::Lit { value: Literal::Str { value } } => value.as_str(),
                        _ => continue,
                    };
                    let mut matched_live = false;
                    let mut defined_later = false;
                    for (m_idx, m) in lc_ro.methods.iter().enumerate() {
                        if m.receiver == side && m.name.as_str() == target_name {
                            if is_after_event(m) {
                                defined_later = true;
                            } else {
                                method_vis_updates.push((m_idx, visibility));
                                matched_live = true;
                            }
                        }
                    }
                    // A target not defined locally before this event (e.g.
                    // defined on a concern module, earlier opening, or
                    // superclass) must still apply locally at this point even
                    // if redefined later in the opening, while true forward-
                    // only references with no existing target are dropped.
                    if (!is_local || is_local_inherited) && !matched_live {
                        let keep = if !defined_later {
                            true
                        } else {
                            let modules_here = match &hook_ancestry {
                                Some(anc) => anc.clone(),
                                None => {
                                    let mut mods: crate::det::HashSet<ClassId> = inherited.union(&earlier).cloned().collect();
                                    for (m_id, m_span) in &direct_exec {
                                        let before = match (m_span, event_span) {
                                            (Some(ms), Some(es)) if ms.file == es.file => ms.start < es.start,
                                            _ => true,
                                        };
                                        if before {
                                            mods.insert(m_id.clone());
                                        }
                                    }
                                    expand_module_deps(app, hook_include_hops, &mut mods);
                                    mods
                                }
                            };
                            target_exists_before_event(
                                app,
                                i,
                                &class,
                                effective_parent.as_ref(),
                                &modules_here,
                                side,
                                target_name,
                                event_span,
                            )
                        };
                        if keep {
                            unmatched_args.push(arg.clone());
                        }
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
                    carried_calls.push(carried);
                }
            }
            let lc = &mut app.library_classes[i];
            for (m_idx, vis) in method_vis_updates {
                lc.methods[m_idx].visibility = vis;
            }
            lc.unknown_calls.extend(carried_calls);
        }
        let class = app.library_classes[i].name.clone();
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

/// A def an included block makes over a definition the class writes above the `include`.
struct Redefined {
    def: MethodDef,
    ran_at: Span,
    /// No definition of the class's own follows the `include`.
    stands: bool,
    /// The class takes a copy; otherwise the module's answers.
    carried: bool,
    /// What the aliases below the `include` copy, each with the alias's span.
    copies: Vec<(Span, MethodDef)>,
}

fn names(arg: &Expr, name: &Symbol) -> bool {
    match &*arg.node {
        ExprNode::Lit { value: Literal::Sym { value } } => value == name,
        ExprNode::Lit { value: Literal::Str { value } } => value.as_str() == name.as_str(),
        _ => false,
    }
}

fn defines_method(call: &Expr, name: &Symbol) -> bool {
    matches!(&*call.node, ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "define_method" && args.first().is_some_and(|arg| names(arg, name)))
}

/// The defs of `hook_runs` that replace a definition the class of opening `at` writes above the `include` that ran them.
fn redefined_by_hooks(
    app: &App,
    at: usize,
    includes: &[ClassId],
    hook_runs: &[(Option<Span>, ClassId, MethodDef)],
) -> Vec<Redefined> {
    use super::hook_redefinition::{OwnBody, module_defines, qualify};
    let class = &app.library_classes[at];
    let mut out = Vec::new();
    for (k, (ran_at, module, def)) in hook_runs.iter().enumerate() {
        if hook_runs[k + 1..].iter().any(|(_, _, later)| later.name == def.name) {
            continue;
        }
        let written = |c: &LibraryClass| {
            c.methods.iter().any(|m| m.receiver == MethodReceiver::Instance && m.name == def.name)
                || c.unknown_calls.iter().any(|call| super::delegate::declarations::declares_forwarder(call, def.name.as_str()) || defines_method(call, &def.name))
        };
        let openings = || app.library_classes.iter().enumerate().filter(|(_, c)| !c.is_module && c.name == class.name);
        let Some(ran_at) = ran_at.filter(|span| !span.is_synthetic() && openings().any(|(_, c)| written(c))) else { continue };
        // Another opening's def is above the `include` only where the same file writes both.
        let elsewhere: Vec<bool> = openings()
            .filter(|(j, c)| *j != at && written(c))
            .map(|(j, c)| {
                j < at
                    && c.methods
                        .iter()
                        .filter(|m| m.receiver == MethodReceiver::Instance && m.name == def.name)
                        .all(|m| m.name_span.file == ran_at.file && m.name_span.start < ran_at.start)
            })
            .collect();
        let body = OwnBody::around(ran_at);
        let (above, below) = body.defines(&def.name);
        // Not the statements alone: a `define_method` loop's names are read only where it is unrolled.
        let below = below
            || class.methods.iter().any(|m| {
                m.receiver == MethodReceiver::Instance && m.name == def.name && m.name_span.file == ran_at.file && m.name_span.start > ran_at.start
            });
        if elsewhere.contains(&false) || !(above || elsewhere.contains(&true)) {
            continue;
        }
        // Such an alias is resolved later, from the `delegate` or `define_method` the hook's def leaves without the name.
        let forwarded = class.unknown_calls.iter().find(|call| {
            matches!(&*call.node, ExprNode::Send { recv: None, method, args, .. }
                if method.as_str() == "alias_method"
                    && matches!(args.get(1).map(|a| &*a.node), Some(ExprNode::Lit { value: Literal::Sym { value } }) if *value == def.name))
        });
        if let Some(alias) = forwarded.filter(|_| !below) {
            super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                alias.span,
                None,
                "alias",
                format!("an alias of `{}`, which `delegate` or `define_method` defines and `{}`'s included block defines again", def.name.as_str(), module.0.as_str()),
            ));
            continue;
        }
        let mut def = def.clone();
        let copies = body.copies_below(&mut def);
        let lexical = |mut def: MethodDef| {
            qualify(&mut def, &app.library_classes, module);
            def
        };
        // The module carries the same def: a copy on the class would call it again with `super`.
        let carried = !super::app::calls_super(&def.body) || module_defines(&app.library_classes, module, &def.name);
        let rival = includes.iter().any(|m| m != module && app.library_classes.iter().any(|c| c.is_module && c.name == *m && c.methods.iter().any(|d| d.receiver == MethodReceiver::Instance && d.name == def.name)));
        if !below && !carried && rival {
            super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                ran_at,
                None,
                "include",
                format!("`{}` defines `{}` with `super` in its included block, and another module `{}` includes defines it too", module.0.as_str(), def.name.as_str(), class.name.0.as_str()),
            ));
            continue;
        }
        out.push(Redefined {
            def: lexical(def),
            ran_at,
            stands: !below,
            carried,
            copies: copies.into_iter().map(|(span, copy)| (span, lexical(copy))).collect(),
        });
    }
    out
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

/// Resolve a module include path written inside `scope` without re-applying
/// lexical prefix search to an ID `written_names` already canonicalized.
fn resolve_module_ref(app: &App, scope: &ClassId, written: &str) -> ClassId {
    if let Some(top) = written.strip_prefix("::") {
        return ClassId(Symbol::from(top));
    }
    let is_known = |name: &str| {
        app.library_classes.iter().any(|o| o.is_module && o.name.0.as_str() == name)
    };
    if is_known(written) {
        return ClassId(Symbol::from(written));
    }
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

fn resolve_include_const_arg(app: &App, scope: &ClassId, arg: &Expr, path: &[Symbol]) -> ClassId {
    if path.first().is_some_and(|s| s.as_str().is_empty()) {
        let joined = path
            .iter()
            .filter(|s| !s.as_str().is_empty())
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join("::");
        return ClassId(Symbol::from(joined));
    }
    let written = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
    if arg.decisions & crate::expr::RESOLVED_MIXIN != 0
        && app.library_classes.iter().any(|o| o.is_module && o.name.0.as_str() == written)
    {
        return ClassId(Symbol::from(written));
    }
    resolve_module_ref(app, scope, &written)
}

/// Add `module`'s ordinary (non-deferred) module-body ancestors into `out`
/// without running their hooks or expanding plain `self.included` hops.
fn add_plain_module_ancestors(
    app: &App,
    module: &ClassId,
    skip_deferred: Option<&Vec<ClassId>>,
    out: &mut crate::det::HashSet<ClassId>,
) {
    let mut queue: Vec<ClassId> = Vec::new();
    for opening in app.library_classes.iter().filter(|o| o.is_module && o.name == *module) {
        for included in &opening.includes {
            let resolved = resolve_module_ref(app, module, included.0.as_str());
            if resolved == *module || skip_deferred.is_some_and(|d| d.contains(&resolved)) {
                continue;
            }
            if out.insert(resolved.clone()) {
                queue.push(resolved);
            }
        }
    }
    while let Some(cur) = queue.pop() {
        for opening in app.library_classes.iter().filter(|o| o.is_module && o.name == cur) {
            for included in &opening.includes {
                let resolved = resolve_module_ref(app, &cur, included.0.as_str());
                if out.insert(resolved.clone()) {
                    queue.push(resolved);
                }
            }
        }
        if let Some(items) = app.concern_model_items.get(&cur) {
            for item in items {
                let ModelBodyItem::Unknown { expr, .. } = item else { continue };
                let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else {
                    continue;
                };
                if method.as_str() != "include" {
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
                    let id = resolve_include_const_arg(app, &cur, arg, path);
                    if out.insert(id.clone()) {
                        queue.push(id);
                    }
                }
            }
        }
    }
}

fn expand_module_deps(
    app: &App,
    hook_include_hops: &crate::det::HashMap<ClassId, Vec<ClassId>>,
    out: &mut crate::det::HashSet<ClassId>,
) {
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
        if let Some(hops) = hook_include_hops.get(&module) {
            for hop in hops {
                if out.insert(hop.clone()) {
                    queue.push(hop.clone());
                }
            }
        }
        if let Some(items) = app.concern_model_items.get(&module) {
            for item in items {
                let ModelBodyItem::Unknown { expr, .. } = item else { continue };
                let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else {
                    continue;
                };
                if method.as_str() != "include" {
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
                    let id = resolve_include_const_arg(app, &module, arg, path);
                    if out.insert(id.clone()) {
                        queue.push(id);
                    }
                }
            }
        }
    }
}

/// Whether `(side, target_name)` already exists on `class` at `event_span` via
/// an earlier opening, a superclass, an already-included module, or an
/// extended module — distinct from a forward-only reference to a later `def`.
#[allow(clippy::too_many_arguments)]
fn target_exists_before_event(
    app: &App,
    opening_idx: usize,
    class: &ClassId,
    effective_parent: Option<&ClassId>,
    modules_here: &crate::det::HashSet<ClassId>,
    side: MethodReceiver,
    target_name: &str,
    event_span: Option<Span>,
) -> bool {
    if app.library_classes[..opening_idx]
        .iter()
        .filter(|c| !c.is_module && c.name == *class)
        .any(|c| c.methods.iter().any(|m| m.receiver == side && m.name.as_str() == target_name))
    {
        return true;
    }
    let mut extended_mods: Vec<ClassId> = Vec::new();
    let collect_extends = |c: &LibraryClass, before: Option<Span>, out: &mut Vec<ClassId>| {
        for call in &c.unknown_calls {
            let ExprNode::Send { recv: None, method, args, block: None, .. } = &*call.node else {
                continue;
            };
            if method.as_str() != "extend" {
                continue;
            }
            if let Some(es) = before
                && !es.is_synthetic()
                && !call.span.is_synthetic()
                && call.span.file == es.file
                && call.span.start >= es.start
            {
                continue;
            }
            for arg in args {
                let ExprNode::Const { path } = &*arg.node else { continue };
                out.push(resolve_include_const_arg(app, &c.name, arg, path));
            }
        }
    };
    if side == MethodReceiver::Class {
        for c in app.library_classes[..opening_idx].iter().filter(|c| !c.is_module && c.name == *class) {
            collect_extends(c, None, &mut extended_mods);
        }
        collect_extends(&app.library_classes[opening_idx], event_span, &mut extended_mods);
    }
    let mut walked: Vec<ClassId> = Vec::new();
    let mut next = effective_parent.cloned();
    while let Some(parent_id) = next.take() {
        if walked.contains(&parent_id) {
            break;
        }
        for c in app.library_classes.iter().filter(|c| !c.is_module && c.name == parent_id) {
            if c.methods.iter().any(|m| m.receiver == side && m.name.as_str() == target_name) {
                return true;
            }
            if side == MethodReceiver::Class {
                collect_extends(c, None, &mut extended_mods);
            }
            next = next.or_else(|| c.parent.clone());
        }
        for model in app.models.iter().filter(|m| m.name == parent_id) {
            if model.methods().any(|m| m.receiver == side && m.name.as_str() == target_name) {
                return true;
            }
            if side == MethodReceiver::Class
                && model.scopes().any(|s| s.name.as_str() == target_name)
            {
                return true;
            }
            if side == MethodReceiver::Instance {
                if model.associations().any(|a| a.name().as_str() == target_name) {
                    return true;
                }
                if (0..model.body.len()).any(|idx| {
                    crate::lower::model_to_library::body_item_accessor_methods_at(model, idx)
                        .iter()
                        .any(|n| n == target_name)
                }) {
                    return true;
                }
            }
            next = next.or_else(|| model.parent.clone());
        }
        walked.push(parent_id);
    }
    if side == MethodReceiver::Instance {
        for mod_id in modules_here {
            if app
                .library_classes
                .iter()
                .filter(|o| o.is_module && o.name == *mod_id)
                .any(|o| o.methods.iter().any(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == target_name))
            {
                return true;
            }
        }
        return false;
    }
    for mod_id in modules_here {
        extended_mods.push(ClassId(Symbol::from(format!("{}::ClassMethods", mod_id.0.as_str()))));
    }
    let mut seen_mods: crate::det::HashSet<ClassId> = crate::det::HashSet::default();
    while let Some(mod_id) = extended_mods.pop() {
        if !seen_mods.insert(mod_id.clone()) {
            continue;
        }
        for o in app.library_classes.iter().filter(|o| o.is_module && o.name == mod_id) {
            if o.methods.iter().any(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == target_name) {
                return true;
            }
            for inc in &o.includes {
                extended_mods.push(resolve_module_ref(app, &mod_id, inc.0.as_str()));
            }
        }
    }
    false
}

/// The modules the classes above `parent` and `parent` itself include, with
/// what those modules include in turn: a library class's, model's, or
/// controller's.
pub(super) fn inherited_modules(app: &App, parent: Option<&ClassId>) -> crate::det::HashSet<ClassId> {
    inherited_modules_with_hops(app, parent, &crate::det::HashMap::default())
}

fn inherited_modules_with_hops(
    app: &App,
    parent: Option<&ClassId>,
    hook_include_hops: &crate::det::HashMap<ClassId, Vec<ClassId>>,
) -> crate::det::HashSet<ClassId> {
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
        for model in app.models.iter().filter(|m| m.name == class) {
            out.extend(crate::analyze::model_includes(model));
            next = next.or_else(|| model.parent.clone());
        }
        for controller in app.controllers.iter().filter(|c| c.name == class) {
            out.extend(crate::analyze::controller_include_statements(controller).into_iter().flat_map(|(_, group)| group));
            next = next.or_else(|| controller.parent.clone());
        }
        walked.push(class);
    }
    expand_module_deps(app, hook_include_hops, &mut out);
    out
}

fn is_direct_named_marker_ir(expr: &Expr) -> bool {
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
}

fn is_local_only_marker(expr: &Expr, methods: &[MethodDef]) -> bool {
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
}
