//! `obj.extend Mod` on an INSTANCE mixes `Mod`'s instance methods into
//! that one object. Spinel has no runtime method table; it links the
//! call only when it can see the receiver's single write is
//! `<UserClass>.new(...)` and `Mod` is a module it can copy onto a
//! synthesized subclass (`register_singleton_defs` in matz/spinel).
//! The subclass is the per-object method table: `class` stays the
//! original class, a sibling `.new` does not receive the methods, and
//! a later call — including one inside a method of the parent class —
//! dispatches to the copy after the `extend` statement flips the
//! object's class id.
//!
//! Two source shapes hide that write from Spinel, and both show up in
//! campfire's TLS-failure test:
//!
//! * `Module.new { private def begin_transport(*) = raise ... }` — a
//!   `def` in the block is not a module body. Ingest stamps it
//!   `nested def` and Spinel refuses a `def` inside `Module.new`.
//! * `pinned_connection(server).extend(mod)` — the receiver is a call,
//!   and the helper returns `HTTP.new(...).tap { ... }`, which is not
//!   itself a `.new` write.
//!
//! When the block is only method definitions and the receiver explodes
//! to one `.new` of a class this program declares (not an ActiveRecord
//! model), the module is hoisted to a real `module` and the receiver
//! becomes a local whose only write is that `.new`. The `extend` stays
//! in the IR, so MRI and Spinel both run it. Anything else is the
//! raise stub this file has always written: one leftover `.extend`
//! keeps a whole Spinel test file from linking, so a test that still
//! has one is replaced wholesale.
//!
//! `extend Foo` with no receiver, or `Foo.extend Bar` on a constant,
//! is the class-body form. Ingest and `fold_extended_modules` own it.

use crate::det::HashSet;

use crate::app::App;
use crate::diagnostic::{Diagnostic, DiagnosticKind, NESTED_DEF, Severity};
use crate::dialect::{LibraryClass, MethodDef, MethodReceiver, MethodVisibility, Param};
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::{ClassId, Symbol};
use crate::span::Span;

mod region;
mod rewrite;

const CONSTRUCT: &str = "Object#extend";
const DETAIL: &str = "mixing a module into one live object needs a per-object method \
                      table, which no compiled target has; the site raises";

pub fn apply_object_extend_stub(app: &mut App) -> Vec<Diagnostic> {
    apply_object_extend_stub_for(app, crate::build_target::BuildTarget::Ruby)
}

pub fn apply_object_extend_stub_for(
    app: &mut App,
    target: crate::build_target::BuildTarget,
) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    let native = app.native_object_extend;
    mark_hook_bases(app);
    if !native {
        lift_fresh_builtin_extends(app);
        if target == crate::build_target::BuildTarget::Spinel {
            lift_net_http_socket_rbuf_fill_extends(app);
        }
        super::for_each_hook_body(app, &mut |e| stub_sites(e, &mut diags));
        for view in &mut app.views {
            stub_sites(&mut view.body, &mut diags);
        }
    }
    let library = library_index(app);
    let base_extend_defined = (!native).then(|| extend_defined_names(&app.library_classes));
    // Split borrow: read `app.library_classes` directly without cloning the entire
    // program AST, and only clone per-test class/module sets when a body actually
    // contains an anonymous `Module.new` / `Class.new` or non-native rewriting.
    let library_classes = &app.library_classes;
    for tm in &mut app.test_modules {
        if !native
            && let Some(setup) = &mut tm.setup
        {
            stub_sites(setup, &mut diags);
        }
        let setup_has_cls = tm.setup.as_ref().is_some_and(|s| may_hoist_anonymous(s).1);
        let test_hoists: Vec<(bool, bool)> = tm.tests.iter().map(|t| may_hoist_anonymous(&t.body)).collect();
        let helper_has_cls: Vec<bool> = tm.helpers.iter().map(|m| may_hoist_anonymous(&m.body).1).collect();
        let any_hoist = setup_has_cls
            || test_hoists.iter().any(|&(m, c)| m || c)
            || helper_has_cls.iter().any(|&c| c);
        if native && !any_hoist {
            continue;
        }
        let helpers = if native { Vec::new() } else { factories(tm) };
        let mut classes = library.classes.clone();
        let mut base_modules = library.modules.clone();
        for lc in &tm.inner_classes {
            note_class(lc, &library.models, &mut classes, &mut base_modules);
        }
        let tm_extend_defined: Option<HashSet<String>> = (!native && !tm.inner_classes.is_empty())
            .then(|| extend_defined_names(library_classes.iter().chain(tm.inner_classes.iter())));
        let extend_defined: Option<&HashSet<String>> = tm_extend_defined
            .as_ref()
            .or(base_extend_defined.as_ref());
        let home_constants: Vec<Symbol> = tm.constants.iter().map(|(name, _)| name.clone()).collect();
        if setup_has_cls
            && let Some(setup) = &mut tm.setup
        {
            let mut absolute = classes.clone();
            absolute.extend(base_modules.iter().cloned());
            hoist_anonymous_classes(
                setup,
                &mut tm.inner_classes,
                &mut classes,
                &tm.name,
                &home_constants,
                &absolute,
            );
        }
        for (t, (has_mod, has_cls)) in tm.tests.iter_mut().zip(test_hoists) {
            let mut owned_modules: Option<HashSet<String>> = None;
            let mut added = 0;
            if has_mod || has_cls {
                let mut absolute = classes.clone();
                absolute.extend(base_modules.iter().cloned());
                if has_mod {
                    let modules = owned_modules.insert(base_modules.clone());
                    added += hoist_anonymous_modules(
                        &mut t.body,
                        &mut tm.inner_classes,
                        modules,
                        &tm.name,
                        &home_constants,
                        &absolute,
                    );
                }
                if has_cls {
                    added += hoist_anonymous_classes(
                        &mut t.body,
                        &mut tm.inner_classes,
                        &mut classes,
                        &tm.name,
                        &home_constants,
                        &absolute,
                    );
                }
            }
            if !native {
                let modules_ref = owned_modules.as_ref().unwrap_or(&base_modules);
                let mut seq = 0u32;
                rewrite::rewrite_scope(&mut t.body, &classes, modules_ref, &helpers, &mut seq);
                if let Some(d) = first_untraced(
                    &t.body,
                    &classes,
                    modules_ref,
                    extend_defined.expect("computed for non-native target"),
                ) {
                    let keep = tm.inner_classes.len() - added;
                    tm.inner_classes.truncate(keep);
                    diags.push(d);
                    t.body = stub_expr(t.body.span);
                }
            }
        }
        for (m, has_cls) in tm.helpers.iter_mut().zip(helper_has_cls) {
            if has_cls {
                let mut absolute = classes.clone();
                absolute.extend(base_modules.iter().cloned());
                hoist_anonymous_classes(
                    &mut m.body,
                    &mut tm.inner_classes,
                    &mut classes,
                    &tm.name,
                    &home_constants,
                    &absolute,
                );
            }
            if !native {
                stub_sites(&mut m.body, &mut diags);
            }
        }
    }
    diags
}

/// Fast conservative pre-check for whether `expr` can trigger
/// `hoist_anonymous_modules` (`Module.new { ... }`) or
/// `hoist_anonymous_classes` (`Class.new(...) { ... }`).
fn may_hoist_anonymous(expr: &Expr) -> (bool, bool) {
    fn walk(e: &Expr, has_mod: &mut bool, has_cls: &mut bool) {
        if *has_mod && *has_cls {
            return;
        }
        if let ExprNode::Send {
            recv: Some(recv),
            method,
            block: Some(_),
            ..
        } = &*e.node
            && method.as_str() == "new"
            && let ExprNode::Const { path } = &*recv.node
            && let Some(last) = path.last()
        {
            match last.as_str().trim_start_matches("::") {
                "Module" => *has_mod = true,
                "Class" => *has_cls = true,
                _ => {}
            }
        }
        e.node.for_each_child(&mut |c| walk(c, has_mod, has_cls));
    }
    let (mut has_mod, mut has_cls) = (false, false);
    walk(expr, &mut has_mod, &mut has_cls);
    (has_mod, has_cls)
}

/// `def self.extended(base); base.extend(Api); end` (version_gem's Basic): Ruby hands the hook the class or module
/// that extends it, so its parameter's `extend` is that class's, as `Foo.extend Api` is.
fn mark_hook_bases(app: &mut App) {
    fn mark(e: &mut Expr, base: &Symbol) {
        if let ExprNode::Send { recv: Some(recv), method, .. } = &mut *e.node
            && method.as_str() == "extend"
            && var_is(recv, base)
        {
            recv.decisions |= crate::expr::MIXIN_HOOK_BASE;
        }
        e.node.for_each_child_mut(&mut |c| mark(c, base));
    }
    for lc in &mut app.library_classes {
        if !lc.is_module {
            continue;
        }
        for m in &mut lc.methods {
            // (not `included`: ingest carries an included hook's `base.extend(ClassMethods)` as the includer's class methods)
            if m.receiver != MethodReceiver::Class
                || m.name.as_str() != "extended"
                || m.params.len() != 1
            {
                continue;
            }
            let base = m.params[0].name.clone();
            mark(&mut m.body, &base);
        }
    }
}

/// `@line_ends = []` then `@line_ends.extend RangeSearch` (parslet's
/// LineCache, on every parse): the receiver is a fresh Array, not the
/// `.new` of a class Spinel can subclass. A fresh empty Array or Hash
/// extended with one of the program's modules right after is made an
/// instance of a synthesized subclass that includes the module
/// (`ArrayWithParslet__Source__RangeSearch < Array`), and the `extend` goes:
/// the object answers the module's methods, is an Array, and holds what
/// it held. What differs from Ruby is its `class`, which is the subclass.
fn lift_fresh_builtin_extends(app: &mut App) {
    // Not a module with a hook: `extended` / `extend_object` would not run, and `included` would run for the subclass instead.
    let modules: HashSet<String> = app
        .library_classes
        .iter()
        .filter(|c| c.is_module)
        .filter(|c| !c.methods.iter().any(|m| {
            m.receiver == crate::dialect::MethodReceiver::Class
                && matches!(m.name.as_str(), "extended" | "extend_object" | "included" | "append_features")
        }))
        .map(|c| c.name.0.to_string())
        .collect();
    let taken: HashSet<String> = app.library_classes.iter().map(|c| c.name.0.to_string()).collect();
    let mut synthesized: Vec<(String, String, String, Span)> = Vec::new();
    for lc in &mut app.library_classes {
        let owner = lc.name.0.to_string();
        for m in &mut lc.methods {
            lift_in(&mut m.body, &owner, &modules, &taken, &mut synthesized);
        }
    }
    for (name, base, module, site) in synthesized {
        if app.library_classes.iter().any(|c| c.name.0.as_str() == name) {
            continue;
        }
        app.library_classes.push(LibraryClass {
            parent: Some(ClassId(Symbol::from(base.as_str()))),
            parent_span: site,
            includes: vec![ClassId(Symbol::from(module.as_str()))],
            include_spans: vec![site],
            ..LibraryClass::new(ClassId(Symbol::from(name.as_str())))
        });
    }
}

fn lift_in(
    e: &mut Expr,
    owner: &str,
    modules: &HashSet<String>,
    taken: &HashSet<String>,
    out: &mut Vec<(String, String, String, Span)>,
) {
    e.node.for_each_child_mut(&mut |c| lift_in(c, owner, modules, taken, out));
    let ExprNode::Seq { exprs } = &mut *e.node else { return };
    for i in 0..exprs.len().saturating_sub(1) {
        let (target, base) = match &*exprs[i].node {
            ExprNode::Assign { target, value } => match fresh_builtin(value) {
                Some(base) => (target.clone(), base),
                None => continue,
            },
            _ => continue,
        };
        let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*exprs[i + 1].node else { continue };
        let same = match (&target, &*recv.node) {
            (LValue::Var { name: a, .. }, ExprNode::Var { name: b, .. }) => a == b,
            (LValue::Ivar { name: a }, ExprNode::Ivar { name: b }) => a == b,
            _ => false,
        };
        if method.as_str() != "extend" || !same || args.len() != 1 {
            continue;
        }
        let Some(written) = const_name(&args[0]) else { continue };
        // The module as Ruby finds it from where the call is written (`RangeSearch` in `Parslet::Source::LineCache`).
        let mut scope = owner;
        let module = loop {
            let candidate = if scope.is_empty() { written.clone() } else { format!("{scope}::{written}") };
            if modules.contains(&candidate) {
                break Some(candidate);
            }
            if scope.is_empty() {
                break None;
            }
            scope = scope.rsplit_once("::").map_or("", |(outer, _)| outer);
        };
        let Some(module) = module else { continue };
        // Not `::` dropped: `A::BC` and `AB::C` would share one class.
        let name = format!("{base}With{}", module.replace("::", "__"));
        // Not a name the program already has, or one minted for another module: the site keeps the unsupported path.
        if taken.contains(&name) || out.iter().any(|(n, b, m, _)| *n == name && (b != base || *m != module)) {
            continue;
        }
        let span = exprs[i].span;
        if let ExprNode::Assign { value, .. } = &mut *exprs[i].node {
            *value = Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(Expr::new(span, ExprNode::Const { path: vec![Symbol::from(name.as_str())] })),
                    method: Symbol::from("new"),
                    args: Vec::new(),
                    block: None,
                    parenthesized: false,
                },
            );
        }
        exprs[i + 1] = Expr::new(exprs[i + 1].span, ExprNode::Seq { exprs: Vec::new() });
        out.push((name, base.to_string(), module, span));
    }
}

/// `[]`, `Array.new`, `{}`, `Hash.new`: a fresh empty builtin whose class an `extend` would hide.
fn fresh_builtin(value: &Expr) -> Option<&'static str> {
    match &*value.node {
        ExprNode::Array { elements, .. } if elements.is_empty() => Some("Array"),
        ExprNode::Hash { entries, .. } if entries.is_empty() => Some("Hash"),
        ExprNode::Send { recv: Some(r), method, args, block: None, .. } if method.as_str() == "new" && args.is_empty() => {
            match const_name(r).as_deref() {
                Some("Array") => Some("Array"),
                Some("Hash") => Some("Hash"),
                _ => None,
            }
        }
        _ => None,
    }
}

/// On Spinel, `Net::HTTP` reads directly from `@socket`/`@tls` inside
/// `wire_receive(n)` rather than through CRuby's `Net::BufferedIO#rbuf_fill`.
/// When a `Net::HTTP` subclass extends `@socket` with a module whose instance
/// methods are a `super`-forwarding `rbuf_fill` hook plus optional pure ivar
/// accessors (`attr_accessor` / `attr_reader` / `attr_writer`, e.g.
/// `@socket.extend(FirstByte).call_log = log`), lower the extend site to an
/// instance flag (`@_rh_rbuf_fill_active`) plus per-accessor state on the
/// subclass and synthesize `private def wire_receive(n)` running the hook's
/// body around `super(n)`. When every write to an accessor passes a constant
/// (such as a `Module`), store an integer tag and dispatch statically so Spinel
/// never dispatches dynamically on a runtime `Module` value. Also restates
/// `Mod#rbuf_fill(...)` to `def rbuf_fill` with `super()` (its CRuby 0-arg
/// signature) so Spinel's forwarding gate does not refuse the module itself.
fn lift_net_http_socket_rbuf_fill_extends(app: &mut App) {
    const MAX_CONST_DISPATCH_ARMS: usize = 16;

    struct RbufCandidate {
        rbuf_method: MethodDef,
        readers: HashSet<Symbol>,
        writers: HashSet<Symbol>,
    }

    enum AccessorKind {
        Reader(Symbol),
        Writer(Symbol),
    }

    enum AttrStorage {
        /// Every write passed a constant path; store 1-based tag in `ivar`
        /// and dispatch statically in `wire_receive(n)` (tag `0` means unset -> `nil`).
        ConstTags {
            ivar: Symbol,
            paths: Vec<Vec<Symbol>>,
        },
        /// Runtime value stored directly in `ivar`.
        Runtime {
            ivar: Symbol,
        },
    }

    fn unwrap_single_seq(mut e: &Expr) -> &Expr {
        while let ExprNode::Seq { exprs } = &*e.node {
            if exprs.len() == 1 {
                e = &exprs[0];
            } else {
                break;
            }
        }
        e
    }

    fn pure_ivar_accessor(m: &MethodDef) -> Option<AccessorKind> {
        if m.has_anonymous_block || m.unsupported_formals.is_some() || m.block_param.is_some() {
            return None;
        }
        let body = unwrap_single_seq(&m.body);
        if m.params.is_empty() {
            if let ExprNode::Ivar { name } = &*body.node
                && name.as_str() == m.name.as_str()
            {
                return Some(AccessorKind::Reader(name.clone()));
            }
        } else if m.params.len() == 1
            && let Some(attr) = m.name.as_str().strip_suffix('=')
            && let ExprNode::Assign {
                target: LValue::Ivar { name },
                value,
            } = &*body.node
            && name.as_str() == attr
            && matches!(&*unwrap_single_seq(value).node, ExprNode::Var { name: vn, .. } if *vn == m.params[0].name)
        {
            return Some(AccessorKind::Writer(name.clone()));
        }
        None
    }

    fn forwards_only_to_super(e: &Expr) -> bool {
        match &*e.node {
            ExprNode::ForwardArgs => false,
            ExprNode::Super { args: Some(args), .. }
                if args.len() == 1 && matches!(&*args[0].node, ExprNode::ForwardArgs) =>
            {
                true
            }
            _ => {
                let mut ok = true;
                e.node.for_each_child(&mut |c| ok = ok && forwards_only_to_super(c));
                ok
            }
        }
    }

    /// True when `rbuf_fill`'s body does not depend on the socket `self` receiver
    /// (aside from `super` and reads of the module's own pure ivar accessors).
    /// Copying a body that references `self`, arbitrary ivars, ivar writes, or
    /// receiverless methods into `Connection#wire_receive` would bind them to the
    /// `Net::HTTP` connection instead of the socket.
    fn rbuf_body_independent_of_socket(
        e: &Expr,
        readers: &HashSet<Symbol>,
        all_attrs: &HashSet<Symbol>,
    ) -> bool {
        match &*e.node {
            ExprNode::SelfRef | ExprNode::Defined { .. } => false,
            ExprNode::Ivar { name } => all_attrs.contains(name),
            ExprNode::MethodRef { recv: None, .. } => false,
            ExprNode::Send {
                recv,
                method,
                args,
                block,
                ..
            } => {
                let on_implicit_or_self = match recv {
                    None => true,
                    Some(r) => matches!(&*r.node, ExprNode::SelfRef),
                };
                if on_implicit_or_self {
                    return args.is_empty() && block.is_none() && readers.contains(method);
                }
                let mut ok = true;
                e.node.for_each_child(&mut |c| {
                    ok = ok && rbuf_body_independent_of_socket(c, readers, all_attrs);
                });
                ok
            }
            ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => {
                if matches!(target, LValue::Ivar { .. }) {
                    return false;
                }
                let mut ok = true;
                e.node.for_each_child(&mut |c| {
                    ok = ok && rbuf_body_independent_of_socket(c, readers, all_attrs);
                });
                ok
            }
            ExprNode::MultiAssign { targets, .. } => {
                if targets.iter().any(|t| matches!(t, LValue::Ivar { .. })) {
                    return false;
                }
                let mut ok = true;
                e.node.for_each_child(&mut |c| {
                    ok = ok && rbuf_body_independent_of_socket(c, readers, all_attrs);
                });
                ok
            }
            _ => {
                let mut ok = true;
                e.node.for_each_child(&mut |c| {
                    ok = ok && rbuf_body_independent_of_socket(c, readers, all_attrs);
                });
                ok
            }
        }
    }

    fn collect_pattern_locals(p: &crate::expr::Pattern, out: &mut HashSet<Symbol>) {
        match p {
            crate::expr::Pattern::Bind { name, .. } => {
                out.insert(name.clone());
            }
            crate::expr::Pattern::Array { elems, .. } => {
                for e in elems {
                    collect_pattern_locals(e, out);
                }
            }
            crate::expr::Pattern::Record { fields, .. } => {
                for (_, fp) in fields {
                    collect_pattern_locals(fp, out);
                }
            }
            crate::expr::Pattern::Wildcard
            | crate::expr::Pattern::Lit { .. }
            | crate::expr::Pattern::Expr { .. } => {}
        }
    }

    fn collect_used_local_names(e: &Expr, out: &mut HashSet<Symbol>) {
        match &*e.node {
            ExprNode::Var { name, .. } | ExprNode::Let { name, .. } => {
                out.insert(name.clone());
            }
            ExprNode::Assign {
                target: LValue::Var { name, .. },
                ..
            }
            | ExprNode::OpAssign {
                target: LValue::Var { name, .. },
                ..
            } => {
                out.insert(name.clone());
            }
            ExprNode::MultiAssign { targets, .. } => {
                for t in targets {
                    if let LValue::Var { name, .. } = t {
                        out.insert(name.clone());
                    }
                }
            }
            ExprNode::Lambda {
                params,
                rest_param,
                extra_params,
                block_param,
                block_locals,
                ..
            } => {
                for p in params {
                    out.insert(p.clone());
                }
                if let Some(r) = rest_param {
                    out.insert(r.clone());
                }
                for ep in extra_params {
                    out.insert(ep.name.clone());
                }
                if let Some(bp) = block_param {
                    out.insert(bp.clone());
                }
                for bl in block_locals {
                    out.insert(bl.clone());
                }
            }
            ExprNode::BeginRescue { rescues, .. } => {
                for r in rescues {
                    if let Some(b) = &r.binding {
                        out.insert(b.clone());
                    }
                }
            }
            ExprNode::Case { arms, .. } => {
                for arm in arms {
                    collect_pattern_locals(&arm.pattern, out);
                }
            }
            ExprNode::CaseMatch { arms, .. } => {
                let mut names = Vec::new();
                for arm in arms {
                    arm.pattern.bound_names(&mut names);
                }
                for n in names {
                    out.insert(n);
                }
            }
            ExprNode::MatchPredicate { pattern, .. } | ExprNode::MatchRequired { pattern, .. } => {
                let mut names = Vec::new();
                pattern.bound_names(&mut names);
                for n in names {
                    out.insert(n);
                }
            }
            _ => {}
        }
        e.node
            .for_each_child(&mut |c| collect_used_local_names(c, out));
    }

    fn collect_used_ivars(e: &Expr, out: &mut HashSet<Symbol>) {
        match &*e.node {
            ExprNode::Ivar { name } => {
                out.insert(name.clone());
            }
            ExprNode::Assign {
                target: LValue::Ivar { name },
                ..
            }
            | ExprNode::OpAssign {
                target: LValue::Ivar { name },
                ..
            } => {
                out.insert(name.clone());
            }
            ExprNode::MultiAssign { targets, .. } => {
                for t in targets {
                    if let LValue::Ivar { name } = t {
                        out.insert(name.clone());
                    }
                }
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| collect_used_ivars(c, out));
    }

    fn alloc_fresh_ivar(base: String, used: &mut HashSet<Symbol>) -> Symbol {
        let mut candidate = Symbol::from(base.as_str());
        if used.insert(candidate.clone()) {
            return candidate;
        }
        let mut idx = 2usize;
        loop {
            candidate = Symbol::from(format!("{base}_{idx}").as_str());
            if used.insert(candidate.clone()) {
                return candidate;
            }
            idx += 1;
        }
    }

    fn fresh_receive_param(body: &Expr) -> Symbol {
        let mut used = HashSet::default();
        collect_used_local_names(body, &mut used);
        if !used.contains(&Symbol::from("n")) {
            return Symbol::from("n");
        }
        let mut idx = 0usize;
        loop {
            let name = if idx == 0 {
                Symbol::from("_rh_wire_n")
            } else {
                Symbol::from(format!("_rh_wire_n_{idx}").as_str())
            };
            if !used.contains(&name) {
                return name;
            }
            idx += 1;
        }
    }

    fn is_forwarding_super(e: &Expr) -> bool {
        match &*e.node {
            ExprNode::Super { args: None, .. } => true,
            ExprNode::Super { args: Some(args), .. } => {
                args.is_empty() || (args.len() == 1 && matches!(&*args[0].node, ExprNode::ForwardArgs))
            }
            _ => false,
        }
    }

    // Not any hook: `wire_receive` answers the hook's value, and Spinel's `wire_gets` reads a nil one as EOF where
    // CRuby's `rbuf_fill` result is ignored, so the hook must end in `super` or the local it bound from `super`.
    fn returns_transport_read(body: &Expr) -> bool {
        fn has_return(e: &Expr) -> bool {
            let mut found = matches!(&*e.node, ExprNode::Return { .. });
            e.node.for_each_child(&mut |c| found |= has_return(c));
            found
        }
        fn writes(e: &Expr, name: &str) -> bool {
            let is_name = |t: &crate::expr::LValue| matches!(t, crate::expr::LValue::Var { name: n, .. } if n.as_str() == name);
            // A pattern's bindings aren't walked: any match after the bind counts as a write.
            let mut found = match &*e.node {
                ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => is_name(target),
                ExprNode::MultiAssign { targets, .. } => targets.iter().any(is_name),
                ExprNode::BeginRescue { rescues, .. } => rescues.iter().any(|r| r.binding.as_ref().is_some_and(|b| b.as_str() == name)),
                ExprNode::CaseMatch { .. } | ExprNode::MatchPredicate { .. } | ExprNode::MatchRequired { .. } => true,
                _ => false,
            };
            e.node.for_each_child(&mut |c| found |= writes(c, name));
            found
        }
        if has_return(body) {
            return false;
        }
        let stmts: Vec<&Expr> = match &*body.node {
            ExprNode::Seq { exprs } => exprs.iter().collect(),
            _ => vec![body],
        };
        let Some((last, rest)) = stmts.split_last() else { return false };
        if is_forwarding_super(last) {
            return true;
        }
        let ExprNode::Var { name, .. } = &*last.node else { return false };
        let Some(bind) = rest.iter().position(|e| {
            matches!(&*e.node, ExprNode::Assign { target: crate::expr::LValue::Var { name: n, .. }, value } if n == name && is_forwarding_super(value))
        }) else {
            return false;
        };
        !rest[bind + 1..].iter().any(|e| writes(e, name.as_str()))
    }

    fn rewrite_supers(e: &mut Expr, arg_name: Option<&str>) {
        if is_forwarding_super(e) {
            let span = e.span;
            let existing_block = match &mut *e.node {
                ExprNode::Super { block, .. } => block.take(),
                _ => None,
            };
            let args = match arg_name {
                Some(name) => vec![Expr::new(
                    span,
                    ExprNode::Var {
                        id: crate::ident::VarId(0),
                        name: Symbol::from(name),
                    },
                )],
                None => Vec::new(),
            };
            *e.node = ExprNode::Super { args: Some(args), block: existing_block };
            return;
        }
        e.node.for_each_child_mut(&mut |c| rewrite_supers(c, arg_name));
    }

    fn resolve_module(
        owner: &str,
        written: &str,
        candidates: &crate::det::HashMap<String, RbufCandidate>,
    ) -> Option<String> {
        let mut scope = owner;
        loop {
            let candidate = if scope.is_empty() {
                written.to_string()
            } else {
                format!("{scope}::{written}")
            };
            if candidates.contains_key(&candidate) {
                return Some(candidate);
            }
            if scope.is_empty() {
                return None;
            }
            scope = scope.rsplit_once("::").map_or("", |(outer, _)| outer);
        }
    }

    fn resolve_module_arg(
        arg: &Expr,
        owner: &str,
        candidates: &crate::det::HashMap<String, RbufCandidate>,
    ) -> Option<String> {
        let ExprNode::Const { path } = &*arg.node else {
            return None;
        };
        if path.is_empty() {
            return None;
        }
        // Prefer the analyzer-resolved module identity when available so an
        // explicitly rooted or outer reference cannot be redirected to a
        // same-named nested candidate.
        if let Some(crate::ty::Ty::Class { id, .. }) = &arg.ty {
            let resolved = id.0.as_str().trim_start_matches("::");
            return candidates
                .contains_key(resolved)
                .then(|| resolved.to_string());
        }
        let rooted = path[0].as_str().is_empty();
        let written = path
            .iter()
            .filter(|s| !s.as_str().is_empty())
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join("::");
        if written.is_empty() {
            return None;
        }
        if rooted {
            return candidates.contains_key(&written).then_some(written);
        }
        resolve_module(owner, &written, candidates)
    }

    fn match_socket_extend(
        e: &Expr,
        owner: &str,
        candidates: &crate::det::HashMap<String, RbufCandidate>,
    ) -> Option<String> {
        if let ExprNode::Send {
            recv: Some(recv),
            method,
            args,
            block: None,
            ..
        } = &*e.node
            && method.as_str() == "extend"
            && args.len() == 1
            && matches!(&*recv.node, ExprNode::Ivar { name } if name.as_str() == "socket")
            && let Some(resolved) = resolve_module_arg(&args[0], owner, candidates)
        {
            return Some(resolved);
        }
        None
    }

    fn collect_socket_extends(
        e: &Expr,
        owner: &str,
        candidates: &crate::det::HashMap<String, RbufCandidate>,
        found: &mut Vec<String>,
        writes: &mut crate::det::HashMap<Symbol, Vec<Option<Vec<Symbol>>>>,
    ) {
        if let ExprNode::Send {
            recv: Some(recv),
            method,
            args,
            block: None,
            ..
        } = &*e.node
            && args.len() == 1
            && let Some(attr) = method.as_str().strip_suffix('=')
            && let Some(resolved) = match_socket_extend(recv, owner, candidates)
            && let Some(cand) = candidates.get(&resolved)
        {
            // Require a supported writer on the module before lowering a
            // chained setter. If the module has no such writer (e.g. only
            // `attr_reader`), leave this site unlowered rather than
            // synthesizing a write or dropping the setter.
            if cand.writers.contains(&Symbol::from(attr)) {
                found.push(resolved);
                let const_path = match &*unwrap_single_seq(&args[0]).node {
                    ExprNode::Const { path } => Some(path.clone()),
                    _ => None,
                };
                writes
                    .entry(Symbol::from(attr))
                    .or_default()
                    .push(const_path);
            }
            collect_socket_extends(&args[0], owner, candidates, found, writes);
            return;
        }
        if let Some(resolved) = match_socket_extend(e, owner, candidates) {
            found.push(resolved);
            return;
        }
        e.node
            .for_each_child(&mut |c| collect_socket_extends(c, owner, candidates, found, writes));
    }

    fn rewrite_socket_extends(
        e: &mut Expr,
        owner: &str,
        target_mod: &str,
        candidates: &crate::det::HashMap<String, RbufCandidate>,
        flag: &Symbol,
        storage: &crate::det::HashMap<Symbol, AttrStorage>,
        value_used: bool,
    ) -> bool {
        // Check chained `@socket.extend(Mod).attr = val` BEFORE recursing into `recv`,
        // so we replace the whole setter send rather than rewriting the inner extend first.
        if let ExprNode::Send {
            recv: Some(recv),
            method,
            args,
            block: None,
            ..
        } = &mut *e.node
            && args.len() == 1
            && let Some(attr) = method.as_str().strip_suffix('=')
            && match_socket_extend(recv, owner, candidates)
                .is_some_and(|r| r == target_mod)
        {
            let Some(attr_storage) = storage.get(&Symbol::from(attr)) else {
                // Module lacks a writer for this attribute: leave this
                // chained setter untouched (do not rewrite the inner extend).
                return rewrite_socket_extends(
                    &mut args[0],
                    owner,
                    target_mod,
                    candidates,
                    flag,
                    storage,
                    true,
                );
            };
            rewrite_socket_extends(
                &mut args[0],
                owner,
                target_mod,
                candidates,
                flag,
                storage,
                true,
            );
            let span = e.span;
            let rhs = args.pop().expect("len == 1");
            let mut seq = vec![Expr::new(
                span,
                ExprNode::Assign {
                    target: LValue::Ivar { name: flag.clone() },
                    value: Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: true } }),
                },
            )];
            match attr_storage {
                AttrStorage::ConstTags { ivar, paths } => {
                    let tag = match &*unwrap_single_seq(&rhs).node {
                        ExprNode::Const { path } => {
                            paths.iter().position(|p| p == path).map_or(0i64, |i| (i + 1) as i64)
                        }
                        _ => 0i64,
                    };
                    seq.push(Expr::new(
                        span,
                        ExprNode::Assign {
                            target: LValue::Ivar { name: ivar.clone() },
                            value: Expr::new(
                                span,
                                ExprNode::Lit { value: Literal::Int { value: tag } },
                            ),
                        },
                    ));
                    // Preserve the assigned value when the caller consumes the
                    // setter expression's result (e.g. `selected = (@socket.extend(M).x = C)`).
                    if value_used {
                        seq.push(rhs);
                    }
                }
                AttrStorage::Runtime { ivar } => seq.push(Expr::new(
                    span,
                    ExprNode::Assign {
                        target: LValue::Ivar { name: ivar.clone() },
                        value: rhs,
                    },
                )),
            }
            *e = Expr::new(span, ExprNode::Seq { exprs: seq });
            return true;
        }

        let mut hit = false;
        match &mut *e.node {
            ExprNode::Seq { exprs } => {
                let last = exprs.len().saturating_sub(1);
                for (i, child) in exprs.iter_mut().enumerate() {
                    let child_used = if i == last { value_used } else { false };
                    if rewrite_socket_extends(
                        child,
                        owner,
                        target_mod,
                        candidates,
                        flag,
                        storage,
                        child_used,
                    ) {
                        hit = true;
                    }
                }
            }
            ExprNode::If {
                cond,
                then_branch,
                else_branch,
            } => {
                hit |= rewrite_socket_extends(cond, owner, target_mod, candidates, flag, storage, true);
                hit |= rewrite_socket_extends(
                    then_branch,
                    owner,
                    target_mod,
                    candidates,
                    flag,
                    storage,
                    value_used,
                );
                hit |= rewrite_socket_extends(
                    else_branch,
                    owner,
                    target_mod,
                    candidates,
                    flag,
                    storage,
                    value_used,
                );
            }
            ExprNode::While { cond, body, .. } => {
                hit |= rewrite_socket_extends(cond, owner, target_mod, candidates, flag, storage, true);
                hit |= rewrite_socket_extends(body, owner, target_mod, candidates, flag, storage, false);
            }
            ExprNode::BeginRescue {
                body,
                rescues,
                else_branch,
                ensure,
                ..
            } => {
                hit |= rewrite_socket_extends(body, owner, target_mod, candidates, flag, storage, value_used);
                for r in rescues {
                    for c in &mut r.classes {
                        hit |= rewrite_socket_extends(c, owner, target_mod, candidates, flag, storage, true);
                    }
                    hit |= rewrite_socket_extends(&mut r.body, owner, target_mod, candidates, flag, storage, value_used);
                }
                if let Some(el) = else_branch {
                    hit |= rewrite_socket_extends(el, owner, target_mod, candidates, flag, storage, value_used);
                }
                if let Some(en) = ensure {
                    hit |= rewrite_socket_extends(en, owner, target_mod, candidates, flag, storage, false);
                }
            }
            _ => {
                e.node.for_each_child_mut(&mut |c| {
                    if rewrite_socket_extends(c, owner, target_mod, candidates, flag, storage, true) {
                        hit = true;
                    }
                });
            }
        }
        if match_socket_extend(e, owner, candidates).is_some_and(|r| r == target_mod) {
            let span = e.span;
            *e = Expr::new(
                span,
                ExprNode::Seq {
                    exprs: vec![
                        Expr::new(
                            span,
                            ExprNode::Assign {
                                target: LValue::Ivar { name: flag.clone() },
                                value: Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: true } }),
                            },
                        ),
                        Expr::new(
                            span,
                            ExprNode::Ivar {
                                name: Symbol::from("socket"),
                            },
                        ),
                    ],
                },
            );
            return true;
        }
        hit
    }

    fn is_attr_read_expr(e: &Expr, attr: &Symbol, has_reader: bool) -> bool {
        match &*e.node {
            ExprNode::Ivar { name } => name == attr,
            ExprNode::Send {
                recv,
                method,
                args,
                block: None,
                ..
            } if has_reader => {
                method == attr
                    && args.is_empty()
                    && recv
                        .as_ref()
                        .map_or(true, |r| matches!(&*r.node, ExprNode::SelfRef))
            }
            _ => false,
        }
    }

    fn body_reads_attr(e: &Expr, attr: &Symbol, has_reader: bool) -> bool {
        if is_attr_read_expr(e, attr, has_reader) {
            return true;
        }
        let mut found = false;
        e.node.for_each_child(&mut |c| {
            if !found {
                found = body_reads_attr(c, attr, has_reader);
            }
        });
        found
    }

    fn replace_attr_reads_with_const(
        e: &mut Expr,
        attr: &Symbol,
        has_reader: bool,
        path: &[Symbol],
    ) {
        if is_attr_read_expr(e, attr, has_reader) {
            let span = e.span;
            let mut c = Expr::new(span, ExprNode::Const { path: path.to_vec() });
            c.decisions |= crate::expr::GENERATED_CONST_REF;
            *e = c;
            return;
        }
        e.node.for_each_child_mut(&mut |c| {
            replace_attr_reads_with_const(c, attr, has_reader, path)
        });
    }

    fn replace_attr_reads_with_nil(e: &mut Expr, attr: &Symbol, has_reader: bool) {
        if is_attr_read_expr(e, attr, has_reader) {
            let span = e.span;
            *e = Expr::new(span, ExprNode::Lit { value: Literal::Nil });
            return;
        }
        e.node
            .for_each_child_mut(&mut |c| replace_attr_reads_with_nil(c, attr, has_reader));
    }

    fn replace_attr_reads_with_ivar(
        e: &mut Expr,
        attr: &Symbol,
        has_reader: bool,
        ivar: &Symbol,
    ) {
        if is_attr_read_expr(e, attr, has_reader) {
            let span = e.span;
            *e = Expr::new(span, ExprNode::Ivar { name: ivar.clone() });
            return;
        }
        e.node
            .for_each_child_mut(&mut |c| replace_attr_reads_with_ivar(c, attr, has_reader, ivar));
    }

    // Collect candidate modules across ALL openings sharing a module name:
    // one `rbuf_fill` hook plus optional pure ivar accessors, no mixin hooks,
    // and no socket-receiver dependencies in the hook body.
    let mut module_openings: std::collections::BTreeMap<String, Vec<&LibraryClass>> =
        std::collections::BTreeMap::new();
    for lc in &app.library_classes {
        if lc.is_module {
            module_openings
                .entry(lc.name.0.to_string())
                .or_default()
                .push(lc);
        }
    }

    let mut candidates: crate::det::HashMap<String, RbufCandidate> = Default::default();
    for (mod_name, openings) in module_openings {
        let has_hook = openings.iter().any(|lc| {
            lc.methods.iter().any(|m| {
                m.receiver == MethodReceiver::Class
                    && matches!(
                        m.name.as_str(),
                        "extended" | "extend_object" | "included" | "append_features"
                    )
            })
        });
        if has_hook {
            continue;
        }
        let mut rbuf: Option<&MethodDef> = None;
        let mut readers: HashSet<Symbol> = HashSet::default();
        let mut writers: HashSet<Symbol> = HashSet::default();
        let mut valid = true;
        'openings: for lc in &openings {
            for m in lc
                .methods
                .iter()
                .filter(|m| m.receiver == MethodReceiver::Instance)
            {
                if m.name.as_str() == "rbuf_fill" {
                    if rbuf.is_some()
                        || m.has_anonymous_block
                        || m.unsupported_formals.is_some()
                    {
                        valid = false;
                        break 'openings;
                    }
                    let params_ok =
                        m.params.is_empty() || (m.params.len() == 1 && m.params[0].forwarding);
                    if !params_ok || !forwards_only_to_super(&m.body) {
                        valid = false;
                        break 'openings;
                    }
                    rbuf = Some(m);
                } else if let Some(kind) = pure_ivar_accessor(m) {
                    match kind {
                        AccessorKind::Reader(attr) => {
                            readers.insert(attr);
                        }
                        AccessorKind::Writer(attr) => {
                            writers.insert(attr);
                        }
                    }
                } else {
                    valid = false;
                    break 'openings;
                }
            }
        }
        if let (true, Some(m)) = (valid, rbuf) {
            let mut all_attrs: HashSet<Symbol> = readers.clone();
            all_attrs.extend(writers.iter().cloned());
            if !rbuf_body_independent_of_socket(&m.body, &readers, &all_attrs) || !returns_transport_read(&m.body) {
                continue;
            }
            candidates.insert(
                mod_name,
                RbufCandidate {
                    rbuf_method: m.clone(),
                    readers,
                    writers,
                },
            );
        }
    }
    if candidates.is_empty() {
        return;
    }

    let mut lowered_modules: HashSet<String> = HashSet::default();

    for lc in &mut app.library_classes {
        if lc.is_module {
            continue;
        }
        let is_net_http = lc
            .parent
            .as_ref()
            .is_some_and(|p| p.0.as_str().trim_start_matches("::") == "Net::HTTP");
        if !is_net_http {
            continue;
        }
        if lc
            .methods
            .iter()
            .any(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == "wire_receive")
        {
            continue;
        }
        let owner = lc.name.0.to_string();
        let mut found = Vec::new();
        let mut writes: crate::det::HashMap<Symbol, Vec<Option<Vec<Symbol>>>> = Default::default();
        for m in &lc.methods {
            if m.receiver == MethodReceiver::Instance {
                collect_socket_extends(&m.body, &owner, &candidates, &mut found, &mut writes);
            }
        }
        let Some(first_mod) = found.first().cloned() else {
            continue;
        };
        if !found.iter().all(|m| m == &first_mod) {
            continue;
        }
        let Some(candidate) = candidates.get(&first_mod) else {
            continue;
        };

        // Allocate distinct ivar slots across the activation flag and each
        // writable accessor's storage kind so runtime values and tag slots can
        // never collide (e.g. `:log` ConstTags vs `:log_tag` Runtime).
        let mut used_ivars: HashSet<Symbol> = HashSet::default();
        for m in &lc.methods {
            collect_used_ivars(&m.body, &mut used_ivars);
        }
        let flag = alloc_fresh_ivar("_rh_rbuf_fill_active".to_string(), &mut used_ivars);

        // Plan per-writer storage deterministically.
        let mut sorted_writers: Vec<Symbol> = candidate.writers.iter().cloned().collect();
        sorted_writers.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        let mut storage: crate::det::HashMap<Symbol, AttrStorage> = Default::default();
        for attr in &sorted_writers {
            let vals = writes.get(attr);
            let all_const = vals.is_some_and(|v| !v.is_empty() && v.iter().all(Option::is_some));
            if all_const {
                let mut paths: Vec<Vec<Symbol>> = Vec::new();
                for p in vals.unwrap().iter().flatten() {
                    if !paths.contains(p) {
                        paths.push(p.clone());
                    }
                }
                let ivar = alloc_fresh_ivar(
                    format!("_rh_rbuf_fill_{}_tag", attr.as_str()),
                    &mut used_ivars,
                );
                storage.insert(attr.clone(), AttrStorage::ConstTags { ivar, paths });
            } else {
                let ivar = alloc_fresh_ivar(
                    format!("_rh_rbuf_fill_{}_val", attr.as_str()),
                    &mut used_ivars,
                );
                storage.insert(attr.clone(), AttrStorage::Runtime { ivar });
            }
        }

        // Check static tag-dispatch size budget BEFORE mutating any call site.
        let mut total_dispatch_arms: usize = 1;
        let mut within_budget = true;
        for attr in &sorted_writers {
            if let AttrStorage::ConstTags { paths, .. } = &storage[attr] {
                let has_reader = candidate.readers.contains(attr);
                if body_reads_attr(&candidate.rbuf_method.body, attr, has_reader) {
                    let factor = paths.len().saturating_add(1);
                    match total_dispatch_arms.checked_mul(factor) {
                        Some(n) if n <= MAX_CONST_DISPATCH_ARMS => total_dispatch_arms = n,
                        _ => {
                            within_budget = false;
                            break;
                        }
                    }
                }
            }
        }
        if !within_budget {
            continue;
        }

        let mut any_rewrote = false;
        for m in &mut lc.methods {
            if m.receiver != MethodReceiver::Instance {
                continue;
            }
            let root_value_used = m.name.as_str() != "connect";
            if rewrite_socket_extends(
                &mut m.body,
                &owner,
                &first_mod,
                &candidates,
                &flag,
                &storage,
                root_value_used,
            ) {
                any_rewrote = true;
            }
        }
        if !any_rewrote {
            continue;
        }

        // Reset activation and accessor state on `connect` whenever this class
        // receives the lowering, even when `connect` delegates `@socket.extend`
        // to a helper method.
        for m in &mut lc.methods {
            if m.receiver == MethodReceiver::Instance && m.name.as_str() == "connect" {
                let span = m.body.span;
                let mut exprs = vec![Expr::new(
                    span,
                    ExprNode::Assign {
                        target: LValue::Ivar { name: flag.clone() },
                        value: Expr::new(
                            span,
                            ExprNode::Lit {
                                value: Literal::Bool { value: false },
                            },
                        ),
                    },
                )];
                for attr in &sorted_writers {
                    match &storage[attr] {
                        AttrStorage::ConstTags { ivar, .. } => {
                            exprs.push(Expr::new(
                                span,
                                ExprNode::Assign {
                                    target: LValue::Ivar { name: ivar.clone() },
                                    value: Expr::new(
                                        span,
                                        ExprNode::Lit {
                                            value: Literal::Int { value: 0 },
                                        },
                                    ),
                                },
                            ));
                        }
                        AttrStorage::Runtime { ivar } => {
                            exprs.push(Expr::new(
                                span,
                                ExprNode::Assign {
                                    target: LValue::Ivar { name: ivar.clone() },
                                    value: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
                                },
                            ));
                        }
                    }
                }
                let prev = std::mem::replace(
                    &mut m.body,
                    Expr::new(span, ExprNode::Seq { exprs: Vec::new() }),
                );
                match *prev.node {
                    ExprNode::Seq { exprs: old } => exprs.extend(old),
                    other => exprs.push(Expr {
                        node: Box::new(other),
                        ..prev
                    }),
                }
                m.body = Expr::new(span, ExprNode::Seq { exprs });
            }
        }

        let rbuf_method = &candidate.rbuf_method;
        let span = rbuf_method.body.span;
        let recv_arg = fresh_receive_param(&rbuf_method.body);
        let mut then_body = rbuf_method.body.clone();
        rewrite_supers(&mut then_body, Some(recv_arg.as_str()));

        let super_arg = || {
            Expr::new(
                span,
                ExprNode::Super {
                    args: Some(vec![Expr::new(
                        span,
                        ExprNode::Var {
                            id: crate::ident::VarId(0),
                            name: recv_arg.clone(),
                        },
                    )]),
                    block: None,
                },
            )
        };

        // Reader-only accessors have no writer on the module, so they always
        // read as `nil`.
        let mut sorted_readers: Vec<Symbol> = candidate.readers.iter().cloned().collect();
        sorted_readers.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        for attr in &sorted_readers {
            if !candidate.writers.contains(attr) {
                replace_attr_reads_with_nil(&mut then_body, attr, true);
            }
        }

        // Substitute runtime-stored accessors first, then wrap in static tag
        // dispatch for any read constant-valued accessors.
        for attr in &sorted_writers {
            let has_reader = candidate.readers.contains(attr);
            if let AttrStorage::Runtime { ivar } = &storage[attr] {
                replace_attr_reads_with_ivar(&mut then_body, attr, has_reader, ivar);
            }
        }
        for attr in &sorted_writers {
            if let AttrStorage::ConstTags { ivar, paths } = &storage[attr] {
                let has_reader = candidate.readers.contains(attr);
                if !body_reads_attr(&then_body, attr, has_reader) {
                    continue;
                }
                // Tag 0 (unset accessor): run the hook with reads replaced by `nil`
                // rather than skipping the hook.
                let mut dispatch = then_body.clone();
                replace_attr_reads_with_nil(&mut dispatch, attr, has_reader);
                for (idx, path) in paths.iter().enumerate().rev() {
                    let mut arm = then_body.clone();
                    replace_attr_reads_with_const(&mut arm, attr, has_reader, path);
                    let cond = Expr::new(
                        span,
                        ExprNode::Send {
                            recv: Some(Expr::new(span, ExprNode::Ivar { name: ivar.clone() })),
                            method: Symbol::from("=="),
                            args: vec![Expr::new(
                                span,
                                ExprNode::Lit {
                                    value: Literal::Int {
                                        value: (idx + 1) as i64,
                                    },
                                },
                            )],
                            block: None,
                            parenthesized: false,
                        },
                    );
                    dispatch = Expr::new(
                        span,
                        ExprNode::If {
                            cond,
                            then_branch: arm,
                            else_branch: dispatch,
                        },
                    );
                }
                then_body = dispatch;
            }
        }

        let wire_body = Expr::new(
            span,
            ExprNode::If {
                cond: Expr::new(span, ExprNode::Ivar { name: flag.clone() }),
                then_branch: then_body,
                else_branch: super_arg(),
            },
        );
        let mut wire_recv = rbuf_method.clone();
        wire_recv.name = Symbol::from("wire_receive");
        wire_recv.visibility = MethodVisibility::Private;
        wire_recv.params = vec![Param::positional(recv_arg)];
        wire_recv.has_anonymous_block = false;
        wire_recv.unsupported_formals = None;
        wire_recv.body = wire_body;
        wire_recv.signature = None;
        wire_recv.enclosing_class = lc
            .name
            .0
            .as_str()
            .rsplit("::")
            .next()
            .map(Symbol::from);
        lc.methods.push(wire_recv);
        lowered_modules.insert(first_mod);
    }

    // Restate `def rbuf_fill(...)` -> `def rbuf_fill` with `super()` on each
    // lowered module so Spinel's full-forwarding check does not refuse it.
    if !lowered_modules.is_empty() {
        for lc in &mut app.library_classes {
            if !lc.is_module || !lowered_modules.contains(lc.name.0.as_str()) {
                continue;
            }
            for m in &mut lc.methods {
                if m.receiver == MethodReceiver::Instance
                    && m.name.as_str() == "rbuf_fill"
                    && m.params.len() == 1
                    && m.params[0].forwarding
                {
                    m.params.clear();
                    rewrite_supers(&mut m.body, None);
                }
            }
        }
    }
}

struct LibraryIndex {
    models: HashSet<String>,
    /// Classes this program declares that are not ActiveRecord models.
    /// Spinel builds the singleton subclass from the `.new` receiver,
    /// and a model instance is not that layout.
    classes: HashSet<String>,
    /// Modules whose instance methods can be copied. A module that
    /// defines `self.extended` is refused by Spinel: the hook would
    /// have to run at the call.
    modules: HashSet<String>,
}

fn library_index(app: &App) -> LibraryIndex {
    let models: HashSet<String> = app
        .models
        .iter()
        .map(|m| m.name.0.as_str().to_string())
        .collect();
    let mut classes = HashSet::default();
    let mut modules = HashSet::default();
    for lc in &app.library_classes {
        note_class(lc, &models, &mut classes, &mut modules);
    }
    LibraryIndex {
        models,
        classes,
        modules,
    }
}

fn defines_instance_extend(lc: &LibraryClass) -> bool {
    lc.methods
        .iter()
        .any(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == "extend")
}

/// `prepend Mod` is not an `include` entry. The prepended `extend` is
/// still the method the instance calls.
fn prepends_defined_extend(lc: &LibraryClass, defined: &HashSet<String>) -> bool {
    lc.calls().any(|call| {
        let ExprNode::Send {
            recv: None,
            method,
            args,
            ..
        } = &*call.node
        else {
            return false;
        };
        method.as_str() == "prepend"
            && args.len() == 1
            && const_name(&args[0]).is_some_and(|name| defined.contains(&name))
    })
}

/// A class, and any class under it, whose `extend` is not `Object#extend`.
fn extend_defined_names<'a>(
    classes: impl IntoIterator<Item = &'a LibraryClass>,
) -> HashSet<String> {
    let classes: Vec<&LibraryClass> = classes.into_iter().collect();
    let mut out = HashSet::default();
    let mut grew = true;
    while grew {
        grew = false;
        for lc in &classes {
            let name = lc.name.0.as_str().to_string();
            if out.contains(&name) {
                continue;
            }
            let parent_defines = lc
                .parent
                .as_ref()
                .is_some_and(|p| out.contains(p.0.as_str()));
            let include_defines = lc.includes.iter().any(|inc| out.contains(inc.0.as_str()));
            if defines_instance_extend(lc)
                || parent_defines
                || include_defines
                || prepends_defined_extend(lc, &out)
            {
                out.insert(name);
                grew = true;
            }
        }
    }
    out
}

fn note_class(
    lc: &LibraryClass,
    models: &HashSet<String>,
    classes: &mut HashSet<String>,
    modules: &mut HashSet<String>,
) {
    let name = lc.name.0.as_str();
    if lc.is_module {
        if !defines_extended(lc) {
            modules.insert(name.to_string());
        }
    } else if !models.contains(&name.to_string()) {
        classes.insert(name.to_string());
    }
}

fn defines_extended(lc: &LibraryClass) -> bool {
    lc.methods
        .iter()
        .any(|m| m.receiver == MethodReceiver::Class && m.name.as_str() == "extended")
}

struct Factory {
    name: Symbol,
    params: Vec<Param>,
    body: Expr,
    /// Class or module whose lexical scope the body was written in.
    owner: ClassId,
    /// Class the body is copied into. Differs from `owner` for an
    /// included module, where a bare constant is not the test class's.
    home: ClassId,
    /// Constants assigned on `owner`.
    constants: Vec<Symbol>,
    /// The method `yield`s, calls `super`, or takes a block. Copying
    /// the body would run that against the test method.
    yields: bool,
}

fn yields_to_caller(method: &MethodDef) -> bool {
    method.block_param.is_some() || method.has_anonymous_block || expr_yields(&method.body)
}

fn expr_yields(expr: &Expr) -> bool {
    if matches!(&*expr.node, ExprNode::Yield { .. } | ExprNode::Super { .. }) {
        return true;
    }
    let mut found = false;
    expr.node.for_each_child(&mut |child| {
        if !found {
            found = expr_yields(child);
        }
    });
    found
}

fn factories(tm: &crate::dialect::TestModule) -> Vec<Factory> {
    let mut out = Vec::new();
    for m in tm
        .helpers
        .iter()
        .filter(|m| m.receiver == MethodReceiver::Instance)
    {
        out.push(Factory {
            name: m.name.clone(),
            params: m.params.clone(),
            body: m.body.clone(),
            owner: tm.name.clone(),
            home: tm.name.clone(),
            constants: Vec::new(),
            yields: yields_to_caller(m),
        });
    }
    // The last `include` wins, as Ruby's ancestor chain does.
    for inc in tm.includes.iter().rev() {
        let Some(lc) = tm.inner_classes.iter().find(|c| &c.name == inc) else {
            continue;
        };
        let constants: Vec<Symbol> = lc.constants.iter().map(|(n, _)| n.clone()).collect();
        for m in lc
            .methods
            .iter()
            .filter(|m| m.receiver == MethodReceiver::Instance)
        {
            if out.iter().any(|f| f.name == m.name) {
                continue;
            }
            out.push(Factory {
                name: m.name.clone(),
                params: m.params.clone(),
                body: m.body.clone(),
                owner: lc.name.clone(),
                home: tm.name.clone(),
                constants: constants.clone(),
                yields: yields_to_caller(m),
            });
        }
    }
    out
}

/// `name = Module.new { def ... }` becomes a real module. The local's
/// reads in `extend` arguments become that module's constant. Returns
/// how many modules were appended to `inner`.
fn hoist_anonymous_modules(
    body: &mut Expr,
    inner: &mut Vec<LibraryClass>,
    modules: &mut HashSet<String>,
    home: &ClassId,
    home_constants: &[Symbol],
    absolute: &HashSet<String>,
) -> usize {
    let mut found = Vec::new();
    collect_module_assigns(body, &mut found);
    let before = inner.len();
    // The survey borrows `body`. The names are taken before the loop
    // rewrites the statements.
    let sole: HashSet<Symbol> = {
        let reads = region::survey(body);
        found
            .iter()
            .filter(|(local, _)| reads.sole_local(local))
            .map(|(local, _)| local.clone())
            .collect()
    };
    let mut n = 0u32;
    for (local, methods) in found {
        if !sole.contains(&local) {
            continue;
        }
        let name = fresh_const(&mut n, |c| {
            inner.iter().any(|lc| lc.name.0.as_str() == c) || modules.contains(c)
        });
        let id = ClassId(Symbol::from(name.as_str()));
        let mut defs = Vec::new();
        let mut anchored = true;
        for (vis, mut def) in methods {
            // The module is emitted at file scope. A bare `LABEL` written
            // in the test class would otherwise resolve at the top level.
            if !anchor_method(&mut def, home, home_constants, absolute) {
                anchored = false;
                break;
            }
            def.visibility = vis;
            def.enclosing_class = Some(id.0.clone());
            defs.push(def);
        }
        if !anchored || defs.is_empty() {
            continue;
        }
        // `self.extended` runs at the call. Spinel refuses the module,
        // then refuses `Object#extend`, and the test file does not link.
        if defs
            .iter()
            .any(|m| m.receiver == MethodReceiver::Class && m.name.as_str() == "extended")
        {
            continue;
        }
        inner.push(LibraryClass {
            is_module: true,
            methods: defs,
            ..LibraryClass::new(id)
        });
        modules.insert(name.clone());
        let constant = Expr::new(
            Span::synthetic(),
            ExprNode::Const {
                path: vec![Symbol::from(name.as_str())],
            },
        );
        replace_extend_arg(body, &local, &constant);
        delete_assign(body, &local);
    }
    inner.len() - before
}

fn anchor_method(
    def: &mut MethodDef,
    home: &ClassId,
    constants: &[Symbol],
    absolute: &HashSet<String>,
) -> bool {
    for param in &mut def.params {
        if let Some(default) = &mut param.default {
            if !rewrite::anchor_constants(default, home, constants, absolute) {
                return false;
            }
        }
    }
    if let Some(param) = &mut def.block_param {
        if let Some(default) = &mut param.default {
            if !rewrite::anchor_constants(default, home, constants, absolute) {
                return false;
            }
        }
    }
    rewrite::anchor_constants(&mut def.body, home, constants, absolute)
}

fn fresh_const(n: &mut u32, taken: impl Fn(&str) -> bool) -> String {
    loop {
        *n += 1;
        let name = format!("RhInstanceExtend{n}");
        if !taken(&name) {
            return name;
        }
    }
}

fn collect_module_assigns(
    expr: &Expr,
    out: &mut Vec<(Symbol, Vec<(MethodVisibility, MethodDef)>)>,
) {
    collect_module_statements(expr, out);
}

/// Only a statement assignment is hoisted. `foo(failing = Module.new { ... })`
/// uses the assignment's value; replacing it with nil would change `foo`.
fn collect_module_statements(
    expr: &Expr,
    out: &mut Vec<(Symbol, Vec<(MethodVisibility, MethodDef)>)>,
) {
    match &*expr.node {
        ExprNode::Seq { exprs } => {
            for stmt in exprs {
                collect_one_statement(stmt, out);
            }
        }
        _ => collect_one_statement(expr, out),
    }
}

fn collect_one_statement(expr: &Expr, out: &mut Vec<(Symbol, Vec<(MethodVisibility, MethodDef)>)>) {
    if let ExprNode::Assign {
        target: LValue::Var { name, .. },
        value,
    } = &*expr.node
    {
        if let Some(methods) = module_new_methods(value) {
            out.push((name.clone(), methods));
        }
    }
    if let ExprNode::Lambda { body, .. } = &*expr.node {
        collect_module_statements(body, out);
        return;
    }
    if let ExprNode::Send { block, .. } = &*expr.node {
        if let Some(block) = block {
            collect_module_statements(block, out);
        }
    }
}

/// `Class.new([Parent]) { def ... }` becomes a real named class on `inner`
/// and the `Class.new` expression is replaced in-place by that constant, so
/// `Class.new(SimpleDelegator) { def mask(text) ... end }.new(obj)` lowers
/// cleanly without hitting `nested def` stubbing.
fn hoist_anonymous_classes(
    body: &mut Expr,
    inner: &mut Vec<LibraryClass>,
    classes: &mut HashSet<String>,
    home: &ClassId,
    home_constants: &[Symbol],
    absolute: &HashSet<String>,
) -> usize {
    let before = inner.len();
    let mut n = 0u32;
    fn walk(
        expr: &mut Expr,
        inner: &mut Vec<LibraryClass>,
        classes: &mut HashSet<String>,
        home: &ClassId,
        home_constants: &[Symbol],
        absolute: &HashSet<String>,
        n: &mut u32,
    ) {
        if let Some((parent, parent_span, methods)) = class_new_methods(expr)
            && parent.as_ref().is_none_or(|p| {
                let first_seg = p.0.as_str().split("::").next().unwrap_or("");
                !inner.iter().any(|lc| lc.name == *p || lc.name.0.as_str() == first_seg)
                    && !home_constants.iter().any(|c| c.as_str() == first_seg)
            })
        {
            let owner_tag: String = home
                .0
                .as_str()
                .replace("::", "__")
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            let name = loop {
                *n += 1;
                let candidate = format!("RhAnon_{owner_tag}_Class{n}");
                if !inner.iter().any(|lc| lc.name.0.as_str() == candidate)
                    && !classes.contains(&candidate)
                {
                    break candidate;
                }
            };
            let id = ClassId(Symbol::from(name.as_str()));
            let mut defs = Vec::new();
            let mut anchored = true;
            for (vis, mut def) in methods {
                if !anchor_method(&mut def, home, home_constants, absolute) {
                    anchored = false;
                    break;
                }
                def.visibility = vis;
                def.enclosing_class = Some(id.0.clone());
                defs.push(def);
            }
            if anchored && !defs.is_empty() {
                inner.push(LibraryClass {
                    parent,
                    parent_span,
                    methods: defs,
                    ..LibraryClass::new(id)
                });
                classes.insert(name.clone());
                *expr = Expr::new(
                    expr.span,
                    ExprNode::Const {
                        path: vec![Symbol::from(name.as_str())],
                    },
                );
                return;
            }
        }
        expr.node.for_each_child_mut(&mut |c| {
            walk(c, inner, classes, home, home_constants, absolute, n);
        });
    }
    walk(body, inner, classes, home, home_constants, absolute, &mut n);
    inner.len() - before
}

fn class_new_methods(expr: &Expr) -> Option<(Option<ClassId>, Span, Vec<(MethodVisibility, MethodDef)>)> {
    let ExprNode::Send {
        recv: Some(recv),
        method,
        args,
        block: Some(block),
        ..
    } = &*expr.node
    else {
        return None;
    };
    if method.as_str() != "new" || args.len() > 1 || !const_is(recv, "Class") {
        return None;
    }
    let (parent, parent_span) = match args.as_slice() {
        [] => (None, Span::synthetic()),
        [sup] => match &*sup.node {
            ExprNode::Const { path } if !path.is_empty() => {
                let joined: Vec<&str> = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect();
                if joined.is_empty() {
                    return None;
                }
                (Some(ClassId(Symbol::from(joined.join("::").as_str()))), sup.span)
            }
            _ => return None,
        },
        _ => return None,
    };
    let methods = block_def_methods(block)?;
    Some((parent, parent_span, methods))
}

fn block_def_methods(block: &Expr) -> Option<Vec<(MethodVisibility, MethodDef)>> {
    let ExprNode::Lambda {
        params,
        rest_param,
        extra_params,
        body,
        ..
    } = &*block.node
    else {
        return None;
    };
    if !params.is_empty() || rest_param.is_some() || !extra_params.is_empty() {
        return None;
    }
    let mut vis = MethodVisibility::Public;
    let mut out = Vec::new();
    for stmt in statements(body) {
        match &*stmt.node {
            ExprNode::Send {
                recv: None,
                method,
                args,
                block: None,
                ..
            } if args.is_empty() && visibility_name(method.as_str()).is_some() => {
                vis = visibility_name(method.as_str()).unwrap();
            }
            ExprNode::Send {
                recv: None,
                method,
                args,
                block: None,
                ..
            } if args.len() == 1 && is_nested_def(&args[0]) => {
                let Some(v) = visibility_name(method.as_str()) else {
                    return None;
                };
                out.push((v, args[0].nested_def()?.clone()));
            }
            _ if is_nested_def(stmt) => out.push((vis, stmt.nested_def()?.clone())),
            _ => return None,
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

fn module_new_methods(expr: &Expr) -> Option<Vec<(MethodVisibility, MethodDef)>> {
    let ExprNode::Send {
        recv: Some(recv),
        method,
        args,
        block: Some(block),
        ..
    } = &*expr.node
    else {
        return None;
    };
    if method.as_str() != "new" || !args.is_empty() || !const_is(recv, "Module") {
        return None;
    }
    block_def_methods(block)
}

fn visibility_name(name: &str) -> Option<MethodVisibility> {
    match name {
        "private" => Some(MethodVisibility::Private),
        "protected" => Some(MethodVisibility::Protected),
        "public" => Some(MethodVisibility::Public),
        _ => None,
    }
}

fn is_nested_def(expr: &Expr) -> bool {
    matches!(expr.diagnostic(), Some(DiagnosticKind::Unsupported { construct, .. }) if construct.as_str() == NESTED_DEF)
}

fn replace_extend_arg(expr: &mut Expr, name: &Symbol, constant: &Expr) {
    if let ExprNode::Send { method, args, .. } = &mut *expr.node {
        if method.as_str() == "extend" && args.len() == 1 && var_is(&args[0], name) {
            args[0] = constant.clone();
        }
    }
    expr.node
        .for_each_child_mut(&mut |c| replace_extend_arg(c, name, constant));
}

fn delete_assign(expr: &mut Expr, name: &Symbol) {
    if let ExprNode::Seq { exprs } = &mut *expr.node {
        exprs.retain(|e| !is_plain_assign_to(e, name));
    }
    if is_plain_assign_to(expr, name) {
        *expr = Expr::new(
            expr.span,
            ExprNode::Lit {
                value: Literal::Nil,
            },
        );
        return;
    }
    expr.node
        .for_each_child_mut(&mut |c| delete_assign(c, name));
}

fn first_untraced(
    body: &Expr,
    classes: &HashSet<String>,
    modules: &HashSet<String>,
    extend_defined: &HashSet<String>,
) -> Option<Diagnostic> {
    let survey = region::survey(body);
    for site in survey.instance_extends() {
        if site_supported(&site, classes, modules, extend_defined) {
            continue;
        }
        let mut d = Diagnostic::unsupported(site.expr.span, None, CONSTRUCT, DETAIL);
        d.severity = Severity::Warning;
        return Some(d);
    }
    None
}

/// Spinel flips the class at one `extend` statement whose receiver is
/// the single straight-line `.new` and whose argument is one module.
fn site_supported(
    site: &region::ExtendSite<'_>,
    classes: &HashSet<String>,
    modules: &HashSet<String>,
    extend_defined: &HashSet<String>,
) -> bool {
    if site.delayed || !site.is_stmt || site.preceded || site.gated {
        return false;
    }
    let ExprNode::Send { args, .. } = &*site.expr.node else {
        return false;
    };
    // A second argument (`extend(Mod, other)`) is not the call Spinel
    // transplants, and leaving it in the file refuses the link.
    if args.len() != 1 {
        return false;
    }
    let Some(mod_name) = const_name(&args[0]) else {
        return false;
    };
    if !modules.contains(&mod_name) {
        return false;
    }
    let Some(class_name) = site.reaching_class.as_deref() else {
        return false;
    };
    // `def extend` on the class is that method. Replacing the call with
    // the receiver drops the value it returns.
    !extend_defined.contains(class_name) && classes.contains(class_name)
}

/// `if` / `&&` / `||` (and the other short-circuit forms) run only some
/// of their children. A write there is not the one straight-line definition.
pub(super) fn gates_control(expr: &Expr) -> bool {
    match &*expr.node {
        ExprNode::If { .. }
        | ExprNode::BoolOp { .. }
        | ExprNode::Case { .. }
        | ExprNode::CaseMatch { .. }
        | ExprNode::While { .. }
        | ExprNode::RescueModifier { .. }
        | ExprNode::BeginRescue { .. } => true,
        ExprNode::OpAssign { op, .. } => {
            matches!(
                op,
                crate::expr::OpAssignOp::OrOr | crate::expr::OpAssignOp::AndAnd
            )
        }
        _ => false,
    }
}

fn instance_extend(expr: &Expr) -> Option<(&Expr, ())> {
    let ExprNode::Send {
        recv: Some(recv),
        method,
        ..
    } = &*expr.node
    else {
        return None;
    };
    if method.as_str() != "extend" {
        return None;
    }
    if matches!(&*recv.node, ExprNode::Const { .. } | ExprNode::SelfRef) || recv.decisions & crate::expr::MIXIN_HOOK_BASE != 0 {
        return None;
    }
    Some((recv, ()))
}

fn plain_new_class(expr: &Expr) -> Option<String> {
    let ExprNode::Send {
        recv: Some(recv),
        method,
        block: None,
        ..
    } = &*expr.node
    else {
        return None;
    };
    if method.as_str() != "new" {
        return None;
    }
    const_name(recv)
}

fn statements(expr: &Expr) -> Vec<&Expr> {
    match &*expr.node {
        ExprNode::Seq { exprs } => exprs.iter().collect(),
        _ => vec![expr],
    }
}

fn const_name(expr: &Expr) -> Option<String> {
    let ExprNode::Const { path } = &*expr.node else {
        return None;
    };
    if path.is_empty() {
        return None;
    }
    Some(
        path.iter()
            .filter(|s| !s.as_str().is_empty())
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join("::"),
    )
}

fn const_is(expr: &Expr, name: &str) -> bool {
    const_name(expr).as_deref() == Some(name)
}

fn var_name(expr: &Expr) -> Option<Symbol> {
    match &*expr.node {
        ExprNode::Var { name, .. } => Some(name.clone()),
        _ => None,
    }
}

fn var_is(expr: &Expr, name: &Symbol) -> bool {
    matches!(&*expr.node, ExprNode::Var { name: n, .. } if n == name)
}

fn is_plain_assign_to(expr: &Expr, name: &Symbol) -> bool {
    matches!(&*expr.node, ExprNode::Assign { target: LValue::Var { name: n, .. }, .. } if n == name)
}

fn stub_sites(expr: &mut Expr, diags: &mut Vec<Diagnostic>) {
    expr.node.for_each_child_mut(&mut |c| stub_sites(c, diags));
    if instance_extend(expr).is_none() {
        return;
    }
    let mut d = Diagnostic::unsupported(expr.span, None, CONSTRUCT, DETAIL);
    d.severity = Severity::Warning;
    diags.push(d);
    let unreached = expr.decisions & crate::expr::UNCALLED_DEFINER;
    *expr = stub_expr(expr.span);
    expr.decisions |= unreached;
}

/// A nil carrying the report — the ruby emitter renders it as the raise.
fn stub_expr(span: crate::span::Span) -> Expr {
    let mut e = Expr::new(
        span,
        ExprNode::Lit {
            value: Literal::Nil,
        },
    );
    e.set_diagnostic(Some(DiagnosticKind::Unsupported {
        target: None,
        construct: Symbol::from(CONSTRUCT),
        detail: DETAIL.to_string(),
    }));
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_expr(src: &str) -> Expr {
        let parsed = ruby_prism::parse(src.as_bytes());
        let stmts = parsed.node().as_program_node().unwrap().statements().as_node();
        crate::ingest::ingest_expr(&stmts, "test.rb").unwrap()
    }

    #[test]
    fn may_hoist_anonymous_detects_module_and_class_new_and_skips_plain_bodies() {
        let plain = parse_expr("x = Foo.new { 1 }; x.bar");
        assert_eq!(may_hoist_anonymous(&plain), (false, false));

        let anon_mod = parse_expr("m = Module.new { def hi; 1; end }");
        assert_eq!(may_hoist_anonymous(&anon_mod), (true, false));

        let anon_cls = parse_expr("::Class.new(Object) { def hi; 1; end }.new");
        assert_eq!(may_hoist_anonymous(&anon_cls), (false, true));
    }
}
