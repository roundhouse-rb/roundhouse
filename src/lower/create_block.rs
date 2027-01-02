//! Block-form record-factory inlining: Rails'
//! `X.create! do |kv| ... end` becomes the call-site sequence
//!
//!   kv = X.new(attrs)
//!   <block body>
//!   raise ActiveRecord::RecordInvalid, kv unless kv.save   # bang form
//!   kv
//!
//! The runtime's `create`/`create!` stay BLOCKLESS on purpose — a
//! `yield` there forces a block param onto all twelve transpiled
//! runtimes (breaking their 1-arg callers), and under spinel AOT the
//! inherited-factory yield types the block param as Base rather than
//! the calling subclass (matz/spinel#2158). Inlining sidesteps both:
//! `kv` is a plain local born from `X.new`, typed concretely
//! everywhere. Semantics match the runtime bodies (yield-before-save;
//! the bang form's raise-unless-save).
//!
//! A record created through an owner's has_many `through:` a join is its
//! list's to save, with the row that joins it. On the Ruby family, where
//! that list is a Relation (`emit::ruby::list_writes`):
//!
//!   __list = post.tags
//!   __list.refuse_unsaved_owner
//!   kv = Tag.new(__list.scope_attributes.merge(attrs))
//!   <block body>
//!   __list.save_in_list(kv, true)
//!   kv
//!
//! A list kept in a name (`list = post.tags`) may be any has_many's: it
//! makes the record itself, by `new_in_scope`.
//!
//! Through any other has_many it is refused first while its owner is not
//! saved, as Rails refuses it, where the owner is a name to ask:
//!
//!   raise ActiveRecord::RecordNotSaved, "…" unless post.persisted?
//!
//! and the record is its owner's to hold only once it is saved, or known
//! not to be valid: one whose save raises does not wait on the list.
//!
//! Runs on the post-analyze hook (`apply_post_analyze_lowerings`) so
//! every target consumes the inlined form, and a model's `new`/`build`
//! with a block too. On the Ruby family a block that cannot be inlined
//! (it leaves early, rebinds its parameter, is a proc) runs through
//! `tap`. What is left stays put and joins the residue ledger: the
//! blockless runtime factory would silently ignore the block (Ruby
//! doesn't fault an unused block), which is a behavior change worth a
//! name, not a silence.

use crate::app::App;
use crate::dialect::{Association, Model};
use crate::diagnostic::Diagnostic;
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};
use crate::ingest::has_many_hold::lineage;
use crate::lower::typing::with_ty;
use crate::ty::Ty;

/// Each has_many, by the class that has it or inherits it.
type Lists = crate::det::HashMap<(ClassId, Symbol), List>;

struct List {
    /// The class of its records.
    target: ClassId,
    /// Whether it runs `through:` a join and its owner holds what is started on it (`ingest::has_many_hold`, the Ruby family).
    joined: bool,
}

/// Inline block-form `create`/`create!` sends across every hook body.
/// Returns the residue ledger: block-carrying factory calls left in
/// source shape, with the reason.
pub fn apply_create_block_inline(app: &mut App) -> Vec<Diagnostic> {
    apply_create_block_inline_for(app, true)
}

pub(crate) fn apply_create_block_inline_for(app: &mut App, tap: bool) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    let mut deferred = super::first_or_create::deferring_models(app);
    let takers = super::first_or_create::flag_takers(app);
    let called_back: crate::det::HashSet<(crate::ident::ClassId, String)> = app
        .models
        .iter()
        .flat_map(|m| m.methods().filter_map(|d| Some((m.name.clone(), d.name.as_str().strip_prefix(ADDS)?.to_string()))))
        .collect();
    let mut models: crate::det::HashSet<crate::ident::ClassId> = app.models.iter().map(|m| m.name.clone()).collect();
    // Not `app.models` alone: a class under a model (`class Quill < Pen`) is a library class.
    loop {
        let under: Vec<_> = app
            .library_classes
            .iter()
            .filter(|lc| !models.contains(&lc.name) && lc.parent.as_ref().is_some_and(|p| models.contains(p)))
            .map(|lc| lc.name.clone())
            .collect();
        if under.is_empty() {
            break;
        }
        for lc in app.library_classes.iter().filter(|lc| under.contains(&lc.name)) {
            let own_hook = lc.methods().any(|m| {
                m.receiver == crate::dialect::MethodReceiver::Instance && matches!(m.name.as_str(), "initialize" | "after_initialize")
            });
            if !own_hook && lc.parent.as_ref().is_some_and(|p| deferred.contains(p)) {
                deferred.insert(lc.name.clone());
            }
        }
        models.extend(under);
    }
    let non_model_classes: crate::det::HashSet<crate::ident::ClassId> = app
        .library_classes
        .iter()
        .filter(|lc| !models.contains(&lc.name))
        .map(|lc| lc.name.clone())
        .collect();
    let held: crate::det::HashSet<(crate::ident::ClassId, String)> = app
        .models
        .iter()
        .flat_map(|m| m.methods().filter_map(|d| Some((m.name.clone(), d.name.as_str().strip_prefix("__hold_")?.to_string()))))
        .collect();
    let lists = lists(&app.models);
    let own: crate::det::HashSet<crate::ident::ClassId> = {
        let index = crate::analyze::SourceMethodIndex::new(app);
        models.iter().filter(|m| ["create", "create!", "new"].iter().any(|name| index.class_method(m, name))).cloned().collect()
    };
    if called_back.is_empty() && held.is_empty() && lists.is_empty() {
        let mut inline = |body: &mut Expr, tests: Option<&crate::det::HashSet<crate::ident::ClassId>>| {
            let names = local_name_counts(body);
            let cx = Cx { models: &models, non_model_classes: &non_model_classes, adder: &|_| None, holder: &|_| None, unknown: &|_| false, owner: None, lists: &lists, deferred: &deferred, takers: &takers, tap, tests, names: &names };
            rewrite_create_block(body, &cx, &mut diags)
        };
        super::for_each_hook_body(app, &mut |body| inline(body, None));
        super::for_each_test_body(app, &mut |body| inline(body, Some(&own)));
        return diags;
    }
    let scopes: crate::det::HashSet<Symbol> = app.models.iter().flat_map(|m| m.scopes().map(|s| s.name.clone())).collect();
    let narrows = |hop: &Symbol| crate::catalog::is_relation_builder_name(hop.as_str()) || scopes.contains(hop);
    let mut inline = |class: Option<&crate::ident::ClassId>, body: &mut Expr, tests: Option<&crate::det::HashSet<crate::ident::ClassId>>| {
        let adder = |recv: &Expr| association_owner(recv, class, &called_back, &narrows);
        let holder = |recv: &Expr| association_owner(recv, class, &held, &narrows);
        let unknown = |recv: &Expr| {
            matches!(&*recv.node, ExprNode::Send { recv: Some(owner), method, args, .. }
                if args.is_empty()
                    && !matches!(owner.ty.as_ref().map(Ty::peel_nilable), Some(Ty::Class { id, .. }) if models.contains(id))
                    && called_back.iter().any(|(_, name)| name == method.as_str()))
        };
        let names = local_name_counts(body);
        let cx = Cx { models: &models, non_model_classes: &non_model_classes, adder: &adder, holder: &holder, unknown: &unknown, owner: class, lists: &lists, deferred: &deferred, takers: &takers, tap, tests, names: &names };
        rewrite_create_block(body, &cx, &mut diags)
    };
    super::for_each_owned_hook_body(app, &mut |class, body| inline(class, body, None));
    super::for_each_test_body(app, &mut |body| inline(None, body, Some(&own)));
    diags
}

/// What `ingest::has_many_hold` names the save that runs an association's callbacks.
const ADDS: &str = "__create_bang_";

/// The owner and the name of the association `recv` reads, or narrows, when its adds run callbacks.
/// Not past a call that leaves the association: `tracks.first.notes` is a track's own.
fn association_owner(
    recv: &Expr,
    class: Option<&crate::ident::ClassId>,
    called_back: &crate::det::HashSet<(crate::ident::ClassId, String)>,
    narrows: &dyn Fn(&Symbol) -> bool,
) -> Option<(Expr, String)> {
    let mut read = recv;
    loop {
        let ExprNode::Send { recv, method, args, block, .. } = &*read.node else { return None };
        let owner = recv.clone().unwrap_or_else(|| Expr::new(read.span, ExprNode::SelfRef));
        let model = match (&*owner.node, owner.ty.as_ref().map(Ty::peel_nilable)) {
            (ExprNode::SelfRef, _) => class.cloned(),
            (ExprNode::Var { .. } | ExprNode::Ivar { .. }, Some(Ty::Class { id, .. })) => Some(id.clone()),
            _ => None,
        };
        if args.is_empty() && block.is_none() && model.is_some_and(|m| called_back.contains(&(m, method.as_str().to_string()))) {
            return Some((owner, method.as_str().to_string()));
        }
        if !narrows(method) {
            return None;
        }
        read = recv.as_ref()?;
    }
}

fn is_core_or_stdlib_const(name: &str) -> bool {
    crate::ruby_core::CORE_CONSTANTS.binary_search(&name).is_ok()
}

fn is_non_model_const(
    path: &[Symbol],
    models: &crate::det::HashSet<crate::ident::ClassId>,
    non_model_classes: &crate::det::HashSet<crate::ident::ClassId>,
) -> bool {
    let joined = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
    if is_core_or_stdlib_const(&joined) {
        return true;
    }
    if !models.is_empty() {
        let cid = crate::ident::ClassId(Symbol::from(joined.as_str()));
        if !models.contains(&cid) && non_model_classes.contains(&cid) {
            return true;
        }
    }
    false
}

fn lists(models: &[Model]) -> Lists {
    let mut lists = Lists::default();
    for model in models {
        for class in lineage(models, model) {
            // The last declaration of a name is the one Rails keeps.
            for assoc in class.associations().collect::<Vec<_>>().into_iter().rev() {
                if let Association::HasMany { name, target, through, .. } = assoc {
                    let joined = through.is_some() && class.methods().any(|m| m.name.as_str() == format!("__hold_{name}"));
                    lists.entry((model.name.clone(), name.clone())).or_insert_with(|| List { target: target.clone(), joined });
                }
            }
        }
    }
    lists
}

/// The list that `e`, in a body of `owner`, is or is chained from, and what it is read on (none for `self`).
fn list_read<'a, 'l>(e: &'a Expr, owner: Option<&ClassId>, lists: &'l Lists) -> Option<(Option<&'a Expr>, &'l List)> {
    let ExprNode::Send { recv, method, args, .. } = &*e.node else { return None };
    if !matches!(&e.ty, Some(Ty::Relation { .. } | Ty::Array { .. })) {
        return None;
    }
    let class = match recv {
        Some(r) if !matches!(&*r.node, ExprNode::SelfRef) => match &r.ty {
            Some(Ty::Class { id, .. }) => Some(id),
            _ => None,
        },
        _ => owner,
    };
    match class.filter(|_| args.is_empty()).and_then(|class| lists.get(&(class.clone(), method.clone()))) {
        Some(list) => Some((recv.as_ref(), list)),
        None => list_read(recv.as_ref()?, owner, lists),
    }
}

/// The class of the records of a list kept in a name, or of a part of it.
fn list_in_a_name<'a>(e: &'a Expr, models: &crate::det::HashSet<ClassId>) -> Option<&'a ClassId> {
    // A list of the target's own rows is typed as their Array, which has no `create` of its own.
    let of = |e: &'a Expr| match &e.ty {
        Some(Ty::Relation { of }) => Some(of),
        Some(Ty::Array { elem }) => match &**elem {
            Ty::Class { id, .. } if models.contains(id) => Some(id),
            _ => None,
        },
        _ => None,
    };
    let mut root = e;
    loop {
        of(root)?;
        match &*root.node {
            ExprNode::Var { .. } | ExprNode::Ivar { .. } => return of(e),
            ExprNode::Send { recv: Some(recv), .. } => root = recv,
            _ => return None,
        }
    }
}

/// `raise ActiveRecord::RecordNotSaved, "…" unless owner.persisted?`. None for an owner that is a call, which would run twice.
fn refuse_unsaved(owner: Option<&Expr>, span: crate::span::Span) -> Option<Expr> {
    if owner.is_some_and(|o| !matches!(&*o.node, ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::SelfRef)) {
        return None;
    }
    let send = |recv: Option<Expr>, method: &str, args| {
        Expr::new(span, ExprNode::Send { recv, method: Symbol::from(method), args, block: None, parenthesized: false })
    };
    let error = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("ActiveRecord"), Symbol::from("RecordNotSaved")] });
    let text = Expr::new(span, ExprNode::Lit { value: Literal::Str { value: "You cannot call create unless the parent is saved".to_string() } });
    Some(Expr::new(
        span,
        ExprNode::If {
            cond: with_ty(send(owner.cloned(), "persisted?", vec![]), Ty::Bool),
            then_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
            else_branch: send(None, "raise", vec![error, text]),
        },
    ))
}

fn residue(expr: &Expr, reason: &str) -> Diagnostic {
    crate::lower::residue_diagnostic(
        "create_block_inline",
        "create-with-block",
        expr.span,
        reason,
        format!(
            "block-form `create` left uninlined ({reason}) — the runtime \
             factory is blockless and would silently ignore the block"
        ),
    )
}

fn assigns(body: &Expr, owner: &Expr) -> bool {
    use crate::expr::LValue;
    let mut found = match (&*body.node, &*owner.node) {
        (ExprNode::Assign { target: LValue::Var { name, .. }, .. } | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. }, ExprNode::Var { name: own, .. }) => name == own,
        (ExprNode::Assign { target: LValue::Ivar { name, .. }, .. } | ExprNode::OpAssign { target: LValue::Ivar { name, .. }, .. }, ExprNode::Ivar { name: own, .. }) => name == own,
        (ExprNode::MultiAssign { .. }, ExprNode::Var { .. } | ExprNode::Ivar { .. }) => true,
        _ => false,
    };
    body.node.for_each_child(&mut |c| found = found || assigns(c, owner));
    found
}

struct Cx<'a> {
    models: &'a crate::det::HashSet<crate::ident::ClassId>,
    non_model_classes: &'a crate::det::HashSet<crate::ident::ClassId>,
    adder: &'a dyn Fn(&Expr) -> Option<(Expr, String)>,
    holder: &'a dyn Fn(&Expr) -> Option<(Expr, String)>,
    unknown: &'a dyn Fn(&Expr) -> bool,
    /// The class of the body, and the lists of each.
    owner: Option<&'a ClassId>,
    lists: &'a Lists,
    deferred: &'a crate::det::HashSet<crate::ident::ClassId>,
    takers: &'a super::first_or_create::FlagTakers,
    tap: bool,
    /// The models that define a `create`, `create!` or `new` of their own, in a test's body: there it is that one that runs.
    tests: Option<&'a crate::det::HashSet<crate::ident::ClassId>>,
    names: &'a crate::det::HashMap<Symbol, usize>,
}

fn local_name_counts(body: &Expr) -> crate::det::HashMap<Symbol, usize> {
    let mut names = Vec::new();
    crate::ingest::test::local_names(body, &mut names);
    let mut counts = crate::det::HashMap::default();
    for name in names {
        *counts.entry(name).or_insert(0) += 1;
    }
    counts
}

fn block_over_record(call: &Expr, block: &Expr, cx: &Cx<'_>) -> Result<(Symbol, Expr), &'static str> {
    let mut fresh = Symbol::from(format!("__record_{}", call.span.start));
    while cx.names.contains_key(&fresh) {
        fresh = Symbol::from(format!("{fresh}_"));
    }
    if let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, block_locals, body, .. } = &*block.node
        && params.len() <= 1
        && extra_params.is_empty()
        && block_locals.is_empty()
        && !leaves_block(body)
        && !(cx.tap && shares_a_local(block, body, cx))
    {
        let numbered = if params.is_empty() { crate::ingest::test::numbered_reads(body) } else { Vec::new() };
        let mut body = body.clone();
        match params.first() {
            Some(name) if !super::params_permit::assigns_local(&body, name) => {
                let own = local_name_counts(block).get(name).copied().unwrap_or(0);
                // Not the block's own name where the body around it has one: the block's parameter leaves that local alone.
                if cx.names.get(name).copied().unwrap_or(0) <= own {
                    return Ok((name.clone(), body));
                }
                rename_read(&mut body, name, &fresh);
                return Ok((fresh, body));
            }
            None if numbered.iter().all(|n| n == "_1") => {
                crate::ingest::test::rename_numbered_one(&mut body, &fresh);
                return Ok((fresh, body));
            }
            _ => {}
        }
    }
    if !cx.tap {
        return Err("this target cannot run a block of this form over the record");
    }
    if matches!(&*block.node, ExprNode::Lambda { body, .. } if breaks(body)) {
        return Err("the block breaks out of the call");
    }
    // Not a bare `tap(&block)`: a method hands its own block on as `&block`, nil where it was given none.
    if !matches!(&*block.node, ExprNode::Lambda { .. } | ExprNode::MethodRef { .. }) {
        let local = matches!(&*block.node, ExprNode::Var { .. });
        let held = Expr::new(block.span, ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from(format!("{fresh}_block")) });
        let passed = if local { block.clone() } else { held.clone() };
        let run = ExprNode::If {
            cond: passed.clone(),
            then_branch: tap_over(&fresh, &passed),
            else_branch: with_ty(Expr::new(block.span, ExprNode::Lit { value: Literal::Nil }), Ty::Nil),
        };
        let run = Expr::new(block.span, run);
        if local {
            return Ok((fresh, run));
        }
        let ExprNode::Var { id, name } = &*held.node else { unreachable!() };
        let target = crate::expr::LValue::Var { id: *id, name: name.clone() };
        let bind = Expr::new(block.span, ExprNode::Assign { target, value: block.clone() });
        return Ok((fresh, Expr::new(block.span, ExprNode::Seq { exprs: vec![bind, run] })));
    }
    let run = tap_over(&fresh, block);
    Ok((fresh, run))
}

fn tap_over(record: &Symbol, block: &Expr) -> Expr {
    let record = Expr::new(block.span, ExprNode::Var { id: crate::ident::VarId(0), name: record.clone() });
    let tap = ExprNode::Send { recv: Some(record), method: Symbol::from("tap"), args: vec![], block: Some(block.clone()), parenthesized: false };
    Expr::new(block.span, tap)
}

fn shares_a_local(block: &Expr, body: &Expr, cx: &Cx<'_>) -> bool {
    let own = local_name_counts(block);
    fn assigned(e: &Expr, out: &mut Vec<Symbol>) {
        if let ExprNode::Assign { target: crate::expr::LValue::Var { name, .. }, .. }
        | ExprNode::OpAssign { target: crate::expr::LValue::Var { name, .. }, .. } = &*e.node
        {
            out.push(name.clone());
        }
        e.node.for_each_child(&mut |c| assigned(c, out));
    }
    let mut names = Vec::new();
    assigned(body, &mut names);
    names.iter().any(|n| cx.names.get(n).copied().unwrap_or(0) > own.get(n).copied().unwrap_or(0))
}

fn outside_lambdas(e: &Expr, hit: &dyn Fn(&ExprNode) -> bool) -> bool {
    if matches!(&*e.node, ExprNode::Lambda { .. }) {
        return false;
    }
    let mut found = hit(&e.node);
    e.node.for_each_child(&mut |c| found = found || outside_lambdas(c, hit));
    found
}

fn leaves_block(body: &Expr) -> bool {
    outside_lambdas(body, &|n| matches!(n, ExprNode::Next { .. } | ExprNode::Break { .. } | ExprNode::Redo))
}

fn breaks(body: &Expr) -> bool {
    outside_lambdas(body, &|n| matches!(n, ExprNode::Break { .. }))
}

fn rename_read(e: &mut Expr, from: &Symbol, to: &Symbol) {
    match &mut *e.node {
        ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. }
            if params.contains(from)
                || rest_param.as_ref() == Some(from)
                || extra_params.iter().any(|p| &p.name == from)
                || block_param.as_ref() == Some(from)
                || block_locals.contains(from) =>
        {
            return;
        }
        ExprNode::Var { name, .. } if name == from => *name = to.clone(),
        _ => {}
    }
    e.node.for_each_child_mut(&mut |c| rename_read(c, from, to));
}

fn rewrite_create_block(expr: &mut Expr, cx: &Cx<'_>, diags: &mut Vec<Diagnostic>) {
    let Cx { models, non_model_classes, unknown, .. } = *cx;
    expr.node.for_each_child_mut(&mut |c| rewrite_create_block(c, cx, diags));
    let recognized = match &*expr.node {
        ExprNode::Send { method, block: Some(_), .. } if matches!(method.as_str(), "create" | "create!") => true,
        ExprNode::Send { recv, method, block: Some(_), .. } if matches!(method.as_str(), "new" | "build") => {
            let of_model = |ty: &Option<Ty>| matches!(ty, Some(Ty::Class { id, .. }) if models.contains(id));
            // Not by the call's type alone: a model's own `new` is typed as an instance of whichever class runs it.
            (of_model(&expr.ty) || (matches!(expr.ty, Some(Ty::SelfInstance)) && recv.as_ref().is_some_and(|r| of_model(&r.ty))))
                && (method.as_str() == "new" || recv.is_some())
        }
        _ => false,
    };
    if !recognized {
        return;
    }
    let builds = matches!(&*expr.node, ExprNode::Send { method, .. } if matches!(method.as_str(), "new" | "build"));
    let adder = if builds { cx.holder } else { cx.adder };
    // Never inline Ruby core/stdlib classes (e.g. `Tempfile.create { |f| ... }`)
    // or non-model library classes: their `.create` is not an ActiveRecord
    // record factory, and rewriting it to `.new` + `.save` breaks runtime calls
    // even when analysis leaves the expression type open or as the block value.
    if let ExprNode::Send { recv: Some(r), .. } = &*expr.node {
        if let ExprNode::Const { path } = &*r.node
            && cx.tests.is_some_and(|own| own.iter().any(|id| path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).eq(id.0.as_str().split("::"))))
        {
            return;
        }
        if let ExprNode::Const { path } = &*r.node {
            if is_non_model_const(path, models, non_model_classes) {
                return;
            }
        }
        if let Some(Ty::Class { id, args }) = &r.ty {
            let id = match (id.0.as_str(), args.as_slice()) {
                ("Class", [Ty::Class { id: inner, .. }]) => inner,
                _ => id,
            };
            if is_core_or_stdlib_const(id.0.as_str())
                || (!models.is_empty() && non_model_classes.contains(id))
            {
                return;
            }
        }
    }
    // Not a `create` analysis typed as another class than a model's (sitemap_generator's LinkSet#create, which
    // yields itself): it is no record factory, and its own block runs where it is.
    if matches!(&expr.ty, Some(Ty::Class { id, .. }) if !models.contains(id)) {
        return;
    }
    if let ExprNode::Send { block: Some(b), .. } = &*expr.node {
        if let ExprNode::Lambda { params, extra_params, body, .. } = &*b.node {
            if params.len() == 1 && extra_params.is_empty() {
                if let Some(Ty::Class { id, .. }) = find_var_ty(body, &params[0]) {
                    if is_core_or_stdlib_const(id.0.as_str())
                        || (!models.is_empty() && !models.contains(&id))
                    {
                        return;
                    }
                }
            }
        }
    }
    let ExprNode::Send { block: Some(block), .. } = &*expr.node else { return };
    let (name, body) = match block_over_record(expr, block, cx) {
        Ok(over) => over,
        Err(reason) => {
            diags.push(residue(expr, reason));
            return;
        }
    };
    if let ExprNode::Send { recv: Some(recv), block: Some(block), .. } = &*expr.node
        && let Some((owner, _)) = adder(recv)
        && assigns(block, &owner)
    {
        diags.push(residue(expr, "the block assigns the association's owner, which the save after it reads"));
        return;
    }
    // Inlined, the record would be added where it is built: with no type for its owner, nothing can add it after the block.
    if let ExprNode::Send { recv: Some(recv), .. } = &*expr.node
        && adder(recv).is_none()
        && unknown(recv)
    {
        diags.push(residue(expr, "the association runs callbacks and its owner has no type"));
        return;
    }
    let span = expr.span;
    // Analysis typed the `create` call as the record it builds.
    let created_ty = match (&expr.ty, &*expr.node) {
        (Some(Ty::SelfInstance), ExprNode::Send { recv: Some(r), .. }) => r.ty.clone(),
        (ty, _) => ty.clone(),
    };
    let node = std::mem::replace(&mut *expr.node, ExprNode::Seq { exprs: vec![] });
    let ExprNode::Send { recv, method, mut args, .. } = node else { unreachable!() };
    // Reuse the block body's own VarId for the binding so the body's
    // reads reference the local we assign.
    let var_id = find_var_id(&body, &name).unwrap_or(crate::ident::VarId(0));
    // This runs after analysis, so what it builds is typed here: the
    // record (the `create` call's type, else the block parameter's) and
    // `save`'s Bool. An untyped `X.new` reads to the post-lowering
    // diagnostics as a method the class does not have.
    let record_ty = created_ty
        .filter(|t| matches!(t, Ty::Class { .. }))
        .or_else(|| find_var_ty(&body, &name));
    let typed = |e: Expr, ty: Option<Ty>| match ty {
        Some(t) => with_ty(e, t),
        None => e,
    };
    let var = |sp| typed(Expr::new(sp, ExprNode::Var { id: var_id, name: name.clone() }), record_ty.clone());

    let read = recv.as_ref().filter(|_| !builds).and_then(|list| list_read(list, cx.owner, cx.lists));
    let refusal = read.and_then(|(list_owner, _)| refuse_unsaved(list_owner, span));
    let joined = read.is_some_and(|(_, list)| list.joined);
    let target = match read {
        Some((_, list)) if joined => Some(&list.target),
        None if cx.tap && !builds => recv.as_ref().and_then(|list| list_in_a_name(list, models)),
        _ => None,
    };
    if let Some(list) = recv.as_ref()
        && let Some(target) = target
        && !matches!(args.first(), Some(given) if matches!(&given.ty, Some(Ty::Array { .. })))
    {
        let relation = Ty::Relation { of: target.clone() };
        let record = Ty::Class { id: target.clone(), args: vec![].into() };
        let kept = Symbol::from(format!("__list_{}", span.start));
        let send = |recv: Expr, method: &str, args: Vec<Expr>, ty: Ty| {
            with_ty(Expr::new(span, ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block: None, parenthesized: true }), ty)
        };
        let assign = |id, name: &Symbol, value: Expr| {
            let ty = value.ty.clone().expect("typed where it is built");
            with_ty(Expr::new(span, ExprNode::Assign { target: crate::expr::LValue::Var { id, name: name.clone() }, value }), ty)
        };
        let read = || with_ty(Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: kept.clone() }), relation.clone());
        let attributes = Ty::Hash { key: Ty::Sym.into(), value: Ty::Untyped.into() };
        // As below, its initialization callbacks wait for the block.
        let deferred = joined && cx.deferred.contains(target);
        let made = if joined {
            let scoped = send(read(), "scope_attributes", vec![], attributes.clone());
            let given = if args.is_empty() { scoped } else { send(scoped, "merge", args, attributes) };
            let flag = deferred.then(|| with_ty(Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: true } }), Ty::Bool));
            let class = with_ty(Expr::new(span, ExprNode::Const { path: target.0.as_str().split("::").map(Symbol::from).collect() }), record.clone());
            send(class, "new", std::iter::once(given).chain(flag).collect(), record.clone())
        } else {
            if args.is_empty() {
                args.push(with_ty(Expr::new(span, ExprNode::Hash { entries: vec![], kwargs: false }), attributes));
            }
            send(read(), "new_in_scope", args, record.clone())
        };
        let hook = deferred.then(|| send(var(span), "after_initialize", vec![], Ty::Nil));
        let bang = with_ty(Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: method.as_str() == "create!" } }), Ty::Bool);
        let mut exprs = vec![
            assign(crate::ident::VarId(0), &kept, with_ty(list.clone(), relation.clone())),
            send(read(), "refuse_unsaved_owner", vec![], Ty::Nil),
            assign(var_id, &name, made),
            body,
        ];
        exprs.extend(hook);
        exprs.extend([send(read(), "save_in_list", vec![var(span), bang], Ty::Bool), var(span)]);
        *expr.node = ExprNode::Seq { exprs };
        expr.ty = Some(record);
        return;
    }

    // In a class-method body `self.new` and bare `new` are identical
    // Ruby; emit the bare form (spinel's explicit-self dispatch fix
    // doesn't cover the builtin `new` yet — noted on matz/spinel#2157).
    let new_recv = match &recv {
        Some(r) if matches!(&*r.node, ExprNode::SelfRef) => None,
        other => other.clone(),
    };
    let added = recv.as_ref().and_then(adder);
    // A list that its owner holds takes the record after its save.
    let held = recv.as_ref().filter(|_| !builds && added.is_none() && record_ty.is_some()).and_then(cx.holder).filter(|(owner, _)| !assigns(&body, owner));
    let on_held = held.is_some();
    // Not `new` as written: Rails yields the record before its initialization callbacks (`lower::first_or_create`).
    // Nor a relation's `new` or `create`, which take no flag.
    let on_class = recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef) || matches!(r.ty, Some(Ty::Class { .. })));
    // The class it names: analysis types a subclass's `create` as its base, and a lookup over one writes it with no type.
    let named = match recv.as_ref().map(|r| &*r.node) {
        Some(ExprNode::Const { path }) => {
            Some(crate::ident::ClassId(Symbol::from(path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::"))))
        }
        _ => None,
    };
    let named = |set: &crate::det::HashSet<crate::ident::ClassId>| named.as_ref().is_some_and(|id| set.contains(id));
    let defer = added.is_none()
        && args.len() <= 1
        && method.as_str() != "build"
        && (named(&cx.takers.takes)
            || (on_class
                && matches!(&record_ty, Some(Ty::Class { id, .. }) if cx.deferred.contains(id))
                && !named(&cx.takers.refuses)));
    if defer {
        if args.is_empty() {
            let ty = Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Untyped) };
            args.push(with_ty(Expr::new(span, ExprNode::Hash { entries: vec![], kwargs: false }), ty));
        }
        if let ExprNode::Hash { kwargs, .. } = &mut *args[0].node {
            *kwargs = false;
        }
        args.push(with_ty(Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: true } }), Ty::Bool));
    }
    // `new` there is asked of the reader's Array: only `build` is written out with its owner in a test.
    let of_an_association = cx.tests.is_some() && matches!(recv.as_ref().and_then(|r| r.ty.as_ref()), Some(Ty::Array { .. }));
    let assign = Expr::new(
        span,
        ExprNode::Assign {
            target: crate::expr::LValue::Var { id: var_id, name: name.clone() },
            value: Expr::new(
                span,
                ExprNode::Send {
                    recv: new_recv,
                    method: Symbol::from(if added.is_some() || on_held || method.as_str() == "build" || of_an_association { "build" } else { "new" }),
                    args,
                    block: None,
                    parenthesized: true,
                },
            ),
        },
    );
    let assign = match (assign, &record_ty) {
        (mut a, Some(t)) => {
            if let ExprNode::Assign { value, .. } = &mut *a.node {
                value.ty = Some(t.clone());
                if added.is_some() || on_held {
                    value.decisions |= crate::expr::ADDED_AFTER_BLOCK;
                }
            }
            with_ty(a, t.clone())
        }
        (a, None) => a,
    };
    let save = with_ty(
        Expr::new(
            span,
            ExprNode::Send {
                recv: Some(var(span)),
                method: Symbol::from("save"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        ),
        Ty::Bool,
    );
    let held_after = added.is_some() && record_ty.is_some();
    let bang = with_ty(Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: method.as_str() == "create!" } }), Ty::Bool);
    let on_owner = |(owner, name): (Expr, String), prefix: &str, rest: Option<Expr>| {
        Expr::new(
            span,
            ExprNode::Send {
                recv: (!matches!(&*owner.node, ExprNode::SelfRef)).then_some(owner),
                method: Symbol::from(format!("{prefix}{name}")),
                args: std::iter::once(var(span)).chain(rest).collect(),
                block: None,
                parenthesized: true,
            },
        )
    };
    let save_step = if let Some(list) = added.filter(|_| record_ty.is_some()) {
        let prefix = match method.as_str() {
            "create!" => ADDS,
            "create" => "__create_",
            _ => "__hold_",
        };
        on_owner(list, prefix, None)
    } else if let Some(list) = held {
        on_owner(list, "__save_new_", Some(bang))
    } else if method.as_str() == "create!" {
        // raise ActiveRecord::RecordInvalid, kv unless kv.save
        Expr::new(
            span,
            ExprNode::If {
                cond: save,
                then_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
                else_branch: Expr::new(
                    span,
                    ExprNode::Send {
                        recv: None,
                        method: Symbol::from("raise"),
                        args: vec![
                            Expr::new(
                                span,
                                ExprNode::Const {
                                    path: vec![
                                        Symbol::from("ActiveRecord"),
                                        Symbol::from("RecordInvalid"),
                                    ],
                                },
                            ),
                            var(span),
                        ],
                        block: None,
                        parenthesized: false,
                    },
                ),
            },
        )
    } else {
        save
    };
    let mut exprs: Vec<Expr> = refusal.into_iter().chain([assign, body]).collect();
    if defer {
        let hook = ExprNode::Send { recv: Some(var(span)), method: Symbol::from("after_initialize"), args: vec![], block: None, parenthesized: false };
        exprs.push(with_ty(Expr::new(span, hook), Ty::Nil));
    }
    if !builds || held_after {
        exprs.push(save_step);
    }
    exprs.push(var(span));
    *expr.node = ExprNode::Seq { exprs };
    expr.ty = record_ty;
}

/// The type analysis gave a read of the local `name` in `e`,
/// ignoring nested scopes that shadow `name`.
fn find_var_ty(e: &Expr, name: &Symbol) -> Option<Ty> {
    match &*e.node {
        ExprNode::Var { name: n, .. } if n == name && e.ty.is_some() => return e.ty.clone(),
        ExprNode::Let { name: bound, value, body, .. } => {
            if let Some(ty) = find_var_ty(value, name) {
                return Some(ty);
            }
            return if bound == name { None } else { find_var_ty(body, name) };
        }
        ExprNode::Lambda {
            params,
            rest_param,
            extra_params,
            block_param,
            block_locals,
            body,
            ..
        } => {
            for p in extra_params {
                if let Some(default) = &p.default {
                    if let Some(ty) = find_var_ty(default, name) {
                        return Some(ty);
                    }
                }
            }
            let shadows = params.iter().any(|p| p == name)
                || rest_param.as_ref() == Some(name)
                || extra_params.iter().any(|p| &p.name == name)
                || block_param.as_ref() == Some(name)
                || block_locals.iter().any(|p| p == name);
            return if shadows { None } else { find_var_ty(body, name) };
        }
        _ => {}
    }
    let mut found = None;
    e.node.for_each_child(&mut |c| {
        if found.is_none() {
            found = find_var_ty(c, name);
        }
    });
    found
}

pub(crate) fn find_var_id(e: &Expr, name: &Symbol) -> Option<crate::ident::VarId> {
    if let ExprNode::Var { id, name: n } = &*e.node {
        if n == name {
            return Some(*id);
        }
    }
    let mut found = None;
    e.node.for_each_child(&mut |c| {
        if found.is_none() {
            found = find_var_id(c, name);
        }
    });
    found
}
