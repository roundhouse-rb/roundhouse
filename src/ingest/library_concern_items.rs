//! A concern's `included do … end` runs on every class that includes it,
//! not only models: mission_control-jobs' `ActiveJob::Executing` gives
//! `ActiveJob::Base` its `attr_accessor :status, …` and its
//! `thread_cattr_accessor :current_queue_adapter` that way. Models take
//! the block through `splice_concerns_into_models`; a library class takes
//! the modules the block includes here, which then carry their class-method
//! module and their own `included` block to it, and the block's `def`s, and
//! everything else in [`super::included_blocks`].

use super::app::ModuleOrder;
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
        .filter(|c| !c.is_module && c.calls().any(|u| u.decisions & crate::expr::INHERITED_VISIBILITY != 0))
        .map(|c| c.name.clone())
        .collect();
    define_hooks_on_plain_modules(app);
    let mut order: Option<ModuleOrder> = None;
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
            let LibraryClass { methods, ran, .. } = &mut app.library_classes[i];
            ran.retain_calls(|c| !is_local_only_marker(c, methods));
            continue;
        }
        // An `include` in the block mixes into the includer, and the module
        // it names runs its own block there in turn, as on a model.
        let mut includes: Vec<ClassId> = lc.includes.clone();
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
                        includes.push(id);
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
        let prepended = settle_prepends(app, i, &inherited, &earlier, hook_include_hops, concerns, concern_deps);
        let direct = &app.library_classes[i];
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
        let mut hooks = HookRuns::default();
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
            let mut direct_at: Vec<usize> = Vec::new();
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
                direct_at.push(idx);
            }
            let mut ancestry: crate::det::HashSet<ClassId> = inherited.union(&earlier).cloned().collect();
            // A concern the class prepends is there already for a later `include`
            ancestry.extend(prepended);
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
                own: usize,
                hooks: &mut HookRuns,
            ) {
                if ancestry.contains(module) {
                    return;
                }
                if concerns.contains(module) {
                    // Visit post-`extend ActiveSupport::Concern` Concern
                    // dependencies first (`@_dependencies`).
                    if let Some(deps) = concern_deps.get(module) {
                        for dep in deps {
                            walk_hook_markers(app, dep, exec_span, concerns, concern_deps, ancestry, ran_hooks, out, runs, own, hooks);
                        }
                    }
                    // `module` and any non-deferred module-body ancestors now
                    // enter effective ancestry without replaying their hooks.
                    ancestry.insert(module.clone());
                    add_plain_module_ancestors(app, module, concern_deps.get(module), ancestry);
                    if !ran_hooks.insert(module.clone()) {
                        return;
                    }
                    hooks.ran.push(module.clone());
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
                                if !ancestry.contains(&id) {
                                    hooks.includes.push((ClassId(Symbol::from(segs.join("::"))), expr.span, own));
                                }
                                walk_hook_markers(app, &id, exec_span, concerns, concern_deps, ancestry, ran_hooks, out, runs, own, hooks);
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
            for ((module, span), own) in direct_exec.iter().zip(direct_at) {
                walk_hook_markers(app, module, *span, concerns, concern_deps, &mut ancestry, &mut ran_hooks, &mut marker_order, &mut hook_runs, own, &mut hooks);
            }
        }
        add_hook_includes(&mut app.library_classes[i], std::mem::take(&mut hooks.includes));
        let hook_defs = hook_definitions(app, i, &hooks.ran, &inherited, &written_by_class, &mut order);
        // Every name a hook run here defines: it runs after the hooks of the
        // class's earlier openings, so their copies of the name give way,
        // whether or not this one is copied.
        let hook_names = hook_defs.names;
        let mut hook_defs = hook_defs.copies;
        let redefined = redefined_by_hooks(app, i, &includes, &hook_runs);
        for Redefined { def, ran_at, stands, carried, .. } in &redefined {
            hook_defs.retain(|(hook, _)| hook.name != def.name);
            for opening in app.library_classes[..=i].iter_mut().filter(|c| *stands && !c.is_module && c.name == class) {
                opening.methods.retain(|m| !(m.receiver == MethodReceiver::Instance && m.name == def.name));
                opening.retain_calls_mut(|call| super::delegate::declarations::drop_forwarder(call, &def.name));
                opening.retain_calls_mut(|call| {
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
        let taken: Vec<Symbol> = redefined.iter().filter(|r| r.stands).map(|r| r.def.name.clone()).collect();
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
        let lc = &app.library_classes[i];
        let own: Vec<&MethodDef> = lc.methods.iter().filter(|m| m.receiver == MethodReceiver::Instance && !taken.contains(&m.name)).collect();
        if hook_names.iter().any(|name| own.iter().any(|m| m.name == *name && super::app::calls_super(&m.body))) {
            let statements = super::app::include_statements(lc);
            let chain = order.get_or_insert_with(|| module_order(&app.library_classes)).chain(&statements, &inherited);
            refuse_super_into_hooks(&app.library_classes, &class, &own, &chain, &hooks.ran);
        }
        let lc = &mut app.library_classes[i];
        // Always drain transient local-only visibility markers from
        // `LibraryClass::calls` so they never leak to emission; evaluate them in
        // source order with concern hook markers whenever this opening has any
        // hook visibility markers OR an earlier opening of the same class
        // carried visibility overrides (so `class Tool; public :token; end`
        // overrides an earlier opening's concern-hidden method).
        let mut local_markers: Vec<Expr> = Vec::new();
        let methods_snapshot = &lc.methods;
        lc.ran.retain_calls(|c| {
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
            lc.retain_calls(|c| {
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
            carried_calls.into_iter().for_each(|call| lc.add_call(call));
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

/// What the hooks of a class's includes did.
#[derive(Default)]
struct HookRuns {
    /// The modules whose hooks ran, in order.
    ran: Vec<ClassId>,
    /// The modules those hooks include, in order: each with its statement and the class's own include that led to it.
    includes: Vec<(ClassId, Span, usize)>,
}

/// Puts what the hooks include where they ran: right behind the include whose hook it was (#2278).
fn add_hook_includes(lc: &mut LibraryClass, added: Vec<(ClassId, Span, usize)>) {
    if added.is_empty() {
        return;
    }
    let firsts = super::included_hook_includes::include_stmt_first_indices(lc);
    let spanned = lc.include_spans.len() == lc.includes.len();
    if lc.include_statements.is_empty() && spanned {
        // Spans alone read a hook's `include A, B`, run one by one here, as one statement
        lc.include_statements = crate::dialect::include_statements::of_spans(&lc.include_spans);
    }
    // From the last one on, so the places ahead stay as they are.
    let mut owners: Vec<usize> = added.iter().map(|(_, _, own)| *own).collect();
    owners.sort_unstable();
    owners.dedup();
    for own in owners.into_iter().rev() {
        let here = added.iter().filter(|(_, _, o)| *o == own);
        let at = lc.include_spans.get(own).filter(|own| !own.is_synthetic()).map_or(u32::MAX, |own| own.end);
        if firsts[own] < own && spanned {
            // Of `include A, Hooked`, Ruby takes `Hooked` first: its hook's modules go in ahead of `A`
            for (id, _, _) in here {
                if lc.include_statements.len() == lc.includes.len() {
                    lc.include_statements.insert(own, lc.include_statements[own]);
                }
                lc.include_spans.insert(own, lc.include_spans[own]);
                lc.includes.insert(own, id.clone());
            }
            continue;
        }
        let mut next = firsts.iter().rposition(|first| *first == firsts[own]).map_or(lc.includes.len(), |last| last + 1);
        for (id, span, _) in here {
            crate::dialect::include_statements::added(&mut lc.include_statements, lc.includes.len(), next);
            if spanned {
                lc.include_spans.insert(next, *span);
            }
            lc.includes.insert(next, id.clone());
            next += 1;
        }
        crate::class_body::record_at(lc, at);
    }
}

/// The instance defs the `included` blocks of `module` make; the last of a name stands.
fn hook_defs_of<'a>(classes: &'a [LibraryClass], module: &ClassId) -> Vec<&'a MethodDef> {
    let all: Vec<&MethodDef> = classes
        .iter()
        .filter(|o| o.is_module && o.name == *module)
        .flat_map(|o| o.methods.iter().filter(move |m| m.receiver == MethodReceiver::Instance && in_included_hook(o, m)))
        .collect();
    (0..all.len()).filter(|&at| !all[at + 1..].iter().any(|later| later.name == all[at].name)).map(|at| all[at]).collect()
}

/// The def of `name` each module of `chain` answers with as emitted: one its hook makes stands on the module too.
fn definers<'a>(classes: &'a [LibraryClass], chain: &[ClassId], name: &Symbol) -> Vec<&'a MethodDef> {
    chain
        .iter()
        .filter_map(|module| {
            let openings = classes.iter().filter(|o| o.is_module && o.name == *module);
            openings.flat_map(|o| &o.methods).filter(|m| m.receiver == MethodReceiver::Instance && m.name == *name).last()
        })
        .collect()
}

/// Whether the `super` of `def`, copied ahead of `behind`, reaches `def` again.
fn super_repeats(def: &MethodDef, behind: &[&MethodDef]) -> bool {
    if !super::app::calls_super(&def.body) {
        return false;
    }
    let passed = behind.iter().position(|d| !super::app::calls_super(&d.body)).map_or(behind.len(), |last| last + 1);
    behind[..passed].iter().any(|d| d.name_span == def.name_span)
}

fn module_order(classes: &[LibraryClass]) -> ModuleOrder {
    let mut order = ModuleOrder::default();
    for module in classes.iter().filter(|c| c.is_module) {
        order.open(module);
    }
    order
}

/// Reports a def of `includer`'s own whose `super` reaches one a hook of `ran` made: Ruby's own def replaced that one,
/// and the module still holds it.
fn refuse_super_into_hooks(classes: &[LibraryClass], includer: &ClassId, own: &[&MethodDef], chain: &[ClassId], ran: &[ClassId]) {
    for def in own.iter().filter(|m| super::app::calls_super(&m.body)) {
        let behind = definers(classes, chain, &def.name);
        let passed = behind.iter().position(|d| !super::app::calls_super(&d.body)).map_or(behind.len(), |last| last + 1);
        let hooked = |d: &&&MethodDef| d.name_span != def.name_span && ran.iter().any(|m| hook_defs_of(classes, m).iter().any(|h| h.name_span == d.name_span));
        if behind[..passed].iter().any(|d| hooked(&d)) {
            super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                def.name_span,
                None,
                "super",
                format!("`super` in `{}` of `{}` reaches the def an included block made, which `{}`'s own replaced", def.name.as_str(), includer.0.as_str(), includer.0.as_str()),
            ));
        }
    }
}

/// Leaves a model one definition where a hook's def that calls `super` stands on it and on its module.
pub(super) fn settle_model_supers(model: &mut crate::dialect::Model, hooks: &[super::hook_redefinition::HookDef], classes: &[LibraryClass], order: &mut Option<ModuleOrder>, generated: impl Fn(&crate::dialect::Model, &Symbol) -> bool) {
    let method = |item: &ModelBodyItem| match item {
        ModelBodyItem::Method { method, .. } if method.receiver == MethodReceiver::Instance && super::app::calls_super(&method.body) => Some(method.clone()),
        _ => None,
    };
    let calling: Vec<MethodDef> = model.body.iter().filter_map(method).filter(|m| hooks.iter().any(|h| h.name == m.name)).collect();
    if calling.is_empty() {
        return;
    }
    let chain = order.get_or_insert_with(|| module_order(classes)).chain(&crate::app::model_include_groups(model), &Default::default());
    for def in calling {
        let behind = definers(classes, &chain, &def.name);
        let Some(hook) = hooks.iter().find(|h| h.name == def.name && h.name_span == def.name_span) else {
            refuse_super_into_hooks(classes, &model.name, &[&def], &chain, &chain);
            continue;
        };
        // Over a column's reader, `super` reads the column
        if generated(model, &def.name) || !super_repeats(&def, &behind) {
            continue;
        }
        if behind.first().is_some_and(|found| found.name_span == hook.name_span) {
            model.body.retain(|item| !matches!(item, ModelBodyItem::Method { method, .. } if method.name_span == hook.name_span && method.name == hook.name));
        } else if let Some(module) = chain.iter().find(|m| hook_defs_of(classes, m).iter().any(|h| h.name_span == hook.name_span)) {
            refuse_repeated_super(&def, module, &model.name);
        }
    }
}

/// The def a concern's `included` block makes that the module, as emitted, answers itself: `prepend` runs no such
/// block, so Ruby finds none there.
pub(super) fn def_only_a_hook_makes<'a>(classes: &'a [LibraryClass], module: &ClassId) -> Option<&'a MethodDef> {
    hook_defs_of(classes, module).into_iter().find(|def| definers(classes, std::slice::from_ref(module), &def.name).first().is_some_and(|d| d.name_span == def.name_span))
}

pub(super) fn refuse_prepended_hook(at: Span, module: &ClassId, def: &MethodDef) {
    super::prism::push(crate::diagnostic::Diagnostic::unsupported(
        at,
        None,
        "prepend",
        format!("`{}` defines `{}` in its included block, which a prepend does not run, and the module holds it here", module.0.as_str(), def.name.as_str()),
    ));
}

pub(super) fn refuse_prepended_block(at: Span, module: &ClassId) {
    super::prism::push(crate::diagnostic::Diagnostic::unsupported(
        at,
        None,
        "prepend",
        format!("`{}`'s `prepended do` runs on the class, and only a model's is carried", module.0.as_str()),
    ));
}

/// The concerns opening `at` prepends, with what they defer. One the class has already, `prepend_features` skips:
/// its argument goes (#2278).
fn settle_prepends(
    app: &mut App,
    at: usize,
    inherited: &crate::det::HashSet<ClassId>,
    earlier: &crate::det::HashSet<ClassId>,
    hook_include_hops: &crate::det::HashMap<ClassId, Vec<ClassId>>,
    concerns: &crate::det::HashSet<ClassId>,
    concern_deps: &crate::det::HashMap<ClassId, Vec<ClassId>>,
) -> Vec<ClassId> {
    let is_prepend = |call: &Expr| matches!(&*call.node, ExprNode::Send { recv: None, method, block: None, .. } if method.as_str() == "prepend");
    let class = &app.library_classes[at];
    let mut prepended: Vec<ClassId> = Vec::new();
    let mut settled: Vec<Expr> = Vec::new();
    for call in class.calls().filter(|call| is_prepend(call)) {
        let mut call = call.clone();
        let span = call.span;
        let ExprNode::Send { args, .. } = &mut *call.node else { continue };
        let mut has: crate::det::HashSet<ClassId> = inherited.union(earlier).cloned().collect();
        let above = class.includes.iter().zip(&class.include_spans).filter(|(_, s)| s.file == span.file && s.start < span.start);
        let mut included: crate::det::HashSet<ClassId> = above.map(|(m, _)| m.clone()).collect();
        expand_module_deps(app, hook_include_hops, &mut included);
        has.extend(included);
        let mut kept = Vec::new();
        for arg in std::mem::take(args).into_iter().rev() {
            let ExprNode::Const { path } = &*arg.node else {
                kept.insert(0, arg);
                continue;
            };
            let module = resolve_include_const_arg(app, &class.name, &arg, path);
            if concerns.contains(&module) || app.concern_prepended_items.contains_key(&module) {
                if has.contains(&module) || prepended.contains(&module) {
                    continue;
                }
                let mut queue = vec![module.clone()];
                while let Some(next) = queue.pop() {
                    if has.contains(&next) || prepended.contains(&next) {
                        continue;
                    }
                    if let Some(def) = def_only_a_hook_makes(&app.library_classes, &next) {
                        refuse_prepended_hook(span, &next, def);
                    }
                    if app.concern_prepended_items.contains_key(&next) {
                        refuse_prepended_block(span, &next);
                    }
                    queue.extend(concern_deps.get(&next).into_iter().flatten().cloned());
                    prepended.push(next);
                }
            }
            kept.insert(0, arg);
        }
        *args = kept;
        settled.push(call);
    }
    let mut settled = settled.into_iter();
    app.library_classes[at].ran.retain_calls_mut(|call| {
        if !is_prepend(call) {
            return true;
        }
        if let Some(new) = settled.next() {
            *call = new;
        }
        !matches!(&*call.node, ExprNode::Send { args, .. } if args.is_empty())
    });
    prepended
}

struct HookDefinitions {
    /// Every name a hook that ran here defines.
    names: Vec<Symbol>,
    /// The defs the class takes as its own, each with whether a reader the hooks declare gives way to it.
    copies: Vec<(MethodDef, bool)>,
}

/// Which defs of the hooks `ran` on opening `at` its class needs as its own (#2278): a def a hook makes is the
/// includer's, ahead of every module, and the emitted module holds it instead.
fn hook_definitions(
    app: &App,
    at: usize,
    ran: &[ClassId],
    inherited: &crate::det::HashSet<ClassId>,
    written: &crate::det::HashSet<(ClassId, Symbol)>,
    order: &mut Option<ModuleOrder>,
) -> HookDefinitions {
    let mut out = HookDefinitions { names: Vec::new(), copies: Vec::new() };
    let made: Vec<(usize, &MethodDef)> = ran.iter().enumerate().flat_map(|(k, module)| hook_defs_of(&app.library_classes, module).into_iter().map(move |def| (k, def))).collect();
    if made.is_empty() {
        return out;
    }
    out.names = made.iter().map(|(_, def)| def.name.clone()).collect();
    let class = &app.library_classes[at];
    let statements: Vec<Vec<ClassId>> = app.library_classes[..=at]
        .iter()
        .filter(|c| !c.is_module && c.name == class.name)
        .flat_map(super::app::include_statements)
        .collect();
    let chain = order.get_or_insert_with(|| module_order(&app.library_classes)).chain(&statements, inherited);
    for (n, (k, def)) in made.iter().enumerate() {
        let replaced = made[n + 1..].iter().any(|(_, later)| later.name == def.name);
        // A reader a later hook declares replaces the def
        let read_later = ran[k + 1..].iter().any(|m| declares_hook_reader(app, m, &def.name));
        if replaced || read_later || written.contains(&(class.name.clone(), def.name.clone())) {
            continue;
        }
        let reader = reader_above(app, &ran[*k], def)
            || (ran[..*k].iter().any(|m| declares_hook_reader(app, m, &def.name)) && !declares_hook_reader(app, &ran[*k], &def.name));
        let behind = definers(&app.library_classes, &chain, &def.name);
        if behind.first().is_some_and(|found| found.name_span == def.name_span) {
            if reader && !super::app::calls_super(&def.body) {
                out.copies.push(((*def).clone(), true));
            }
        } else if super_repeats(def, &behind) {
            refuse_repeated_super(def, &ran[*k], &class.name);
        } else {
            out.copies.push(((*def).clone(), reader));
        }
    }
    out
}

fn refuse_repeated_super(def: &MethodDef, module: &ClassId, includer: &ClassId) {
    super::prism::push(crate::diagnostic::Diagnostic::unsupported(
        def.name_span,
        None,
        "super",
        format!(
            "`{}`'s included block defines `{}` on `{}`, ahead of another module's, and that one's `super` reaches the copy `{}` holds",
            module.0.as_str(),
            def.name.as_str(),
            includer.0.as_str(),
            module.0.as_str()
        ),
    ));
}

/// A plain module that includes a concern has the concern's hook run on it: the defs the hook makes are the module's
/// own, ahead of what it includes. Written on it where another module's would be found first (#2278).
fn define_hooks_on_plain_modules(app: &mut App) {
    let hooked: crate::det::HashSet<ClassId> = app
        .library_classes
        .iter()
        .filter(|c| c.is_module && c.methods.iter().any(|m| m.receiver == MethodReceiver::Instance && in_included_hook(c, m)))
        .map(|c| c.name.clone())
        .collect();
    if hooked.is_empty() {
        return;
    }
    let order = module_order(&app.library_classes);
    let mut made: Vec<(usize, MethodDef, Option<Span>)> = Vec::new();
    for (at, module) in app.library_classes.iter().enumerate() {
        // The first opening with includes stands for them all
        if !module.is_module || module.includes.is_empty() || app.library_classes[..at].iter().any(|c| c.is_module && c.name == module.name && !c.includes.is_empty()) {
            continue;
        }
        let (statements, hooks) = order.hooks_run_on(&module.name);
        let ran: Vec<&ClassId> = hooks.iter().filter(|m| hooked.contains(*m)).collect();
        if ran.is_empty() {
            continue;
        }
        let chain = order.chain(&statements, &Default::default());
        let defs: Vec<(&ClassId, &MethodDef)> = ran.iter().flat_map(|m| hook_defs_of(&app.library_classes, m).into_iter().map(move |def| (*m, def))).collect();
        for (n, (from, def)) in defs.iter().enumerate() {
            if defs[n + 1..].iter().any(|(_, later)| later.name == def.name) {
                continue;
            }
            let own = app
                .library_classes
                .iter()
                .filter(|c| c.is_module && c.name == module.name)
                .flat_map(|c| &c.methods)
                .filter(|m| m.receiver == MethodReceiver::Instance && m.name == def.name)
                .last();
            let included = module.include_spans.iter().find(|span| !span.is_synthetic());
            let replaced = match (own, included) {
                (Some(own), Some(include)) if own.name_span.file == include.file && own.name_span.start < include.start => Some(own.name_span),
                (Some(own), _) => {
                    let ran: Vec<ClassId> = ran.iter().map(|m| (*m).clone()).collect();
                    refuse_super_into_hooks(&app.library_classes, &module.name, &[own], &chain, &ran);
                    continue;
                }
                (None, _) => None,
            };
            let behind = definers(&app.library_classes, &chain, &def.name);
            if replaced.is_none() && behind.first().is_some_and(|found| found.name_span == def.name_span) {
                continue;
            }
            if super_repeats(def, &behind) {
                refuse_repeated_super(def, from, &module.name);
                continue;
            }
            let mut copy = (*def).clone();
            super::hook_redefinition::qualify(&mut copy, &app.library_classes, from);
            made.push((at, copy, replaced));
        }
    }
    for (at, def, replaced) in made {
        let methods = &mut app.library_classes[at].methods;
        methods.retain(|m| Some(m.name_span) != replaced);
        methods.push(def);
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
                || c.calls().any(|call| super::delegate::declarations::declares_forwarder(call, def.name.as_str()) || defines_method(call, &def.name))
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
        let forwarded = class.calls().find(|call| {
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
        && lc.calls().any(|call| {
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
    let Some(block) = app.library_classes.iter().filter(|o| o.is_module && o.name == *module).flat_map(|o| o.calls()).find_map(|call| {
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
        for call in c.calls() {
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
