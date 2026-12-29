//! `record.update!(creator: user)` → `record.update!(creator_id: user.id)`.
//!
//! Rails routes a mass-assignment hash through the model's writers, so
//! an ASSOCIATION NAME is as assignable as a column. The synthesized
//! `update` / `update!` enumerate columns and virtual writers and
//! deliberately claim association names without emitting anything for
//! them (see `model_to_library::schema`'s note): an attrs Hash is
//! `HashMap<String, serde_json::Value>` on every strict target, and a
//! model instance cannot be a `serde_json::Value`, so reading
//! `attrs[:creator].id` out of one is a compile error rather than a
//! feature.
//!
//! That note priced the cost at nil. It was not nil — it was a SILENT
//! DROP. campfire's `rooms_controller_test` writes
//! `rooms(:designers).update! creator: users(:jz)` and then expects the
//! new creator to be able to destroy the room; the assignment vanished,
//! `can_administer?` stayed false, and the test read as a permissions
//! failure with nothing pointing at mass assignment.
//!
//! The fix belongs at the CALL SITE, which is the one place the record
//! is still a typed expression rather than a hash value — exactly the
//! treatment `where(user: user)` already gets from
//! `scope_chain::lower_relation_args`, and for exactly the same reason.
//! The key becomes the foreign-key column and the value becomes its
//! `id`, so what reaches the attrs Hash is an Integer.
//!
//! SECOND, AFTER [`super::update_kwargs`], and the order is the whole
//! division of labour. That pass INLINES the same shape into typed
//! writer assignments (`record.creator = user; record.save!`) whenever
//! its own gates hold, and a `belongs_to` writer is the better target —
//! it caches an UNSAVED record where an id column cannot. Running first
//! rewrote the key out from under it and silently downgraded every site
//! it already served (measured on lobsters' `@invitation.update(used_at:
//! …, new_user: @new_user)`); running second leaves exactly the sites it
//! declined — an untyped receiver, a receiver that is not an
//! effect-free reader, which is every mass-assignment in a TEST body.
//!
//! KEYED ON THE NAME, NOT ON A TYPE, under the uniqueness rule this
//! codebase holds association names to everywhere else
//! (`has_many_by_name`, `sole_scope_owner`, `owner_model_from_name`).
//! MEASURED, not assumed: the receivers at these sites analyze to
//! `None` / `Untyped` / an open `Ty::Var` — a test body's
//! `rooms(:designers)` carries no stamped type at all — so a
//! type-directed gate fires on nothing. What IS knowable is that
//! `creator` names a `belongs_to` whose foreign key is `creator_id` on
//! every model that declares it; two models disagreeing on the fk, or a
//! COLUMN anywhere in the app sharing the name, both decline.
//!
//! A LITERAL `nil` value declines too, with residue: Rails writes NULL
//! and `<nil>.id` would raise. A non-literal that happens to be nil at
//! runtime raises rather than silently dropping, which is the trade
//! this whole pass is making.

use crate::det::HashMap;

use crate::app::App;
use crate::diagnostic::Diagnostic;
use crate::dialect::Association;
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;
use crate::ty::Ty;

/// The mass-assignment entries that take an attrs hash on a RECORD.
/// `create!` / `new` are NOT here: `synth_initialize` already reads an
/// association key through a Cast, and rust's constructor path strips
/// the statement that would otherwise not compile.
const ASSIGNERS: &[&str] = &["update", "update!", "assign_attributes"];

/// belongs_to name -> (foreign-key column, nullable_fk), when every model
/// declaring the name agrees on the foreign key. A disagreement removes the entry;
/// `nullable_fk` is true only when every declaring model allows NULL (`optional: true`
/// or nullable FK column in schema).
type BelongsTo = HashMap<Symbol, (Symbol, bool)>;

/// Class-level lookups that take a CONDITION hash. `where` is not here:
/// `scope_chain` already translates its keys wherever it seeds a
/// relation, but it visits only bodies that mention a scope or an
/// association lookup — a bare `Vote.find_by(user: @user, story:
/// @story, comment: nil)` (lobsters' story page) reached SQL as
/// `WHERE user = '#<User…>'`.
const FINDERS: &[&str] = &["find_by", "find_by!", "exists?"];

/// Per-model belongs_to name -> (foreign key, nullable_fk), polymorphic ones left out
/// (their condition needs the type column too).
type ModelBelongsTo = HashMap<crate::ident::ClassId, HashMap<Symbol, (Symbol, bool)>>;
fn fk_is_nullable(app: &App, model: &crate::dialect::Model, fk: &Symbol, optional: bool) -> bool {
    if optional {
        return true;
    }
    app.schema
        .tables
        .get(&model.table.0)
        .and_then(|t| t.columns.iter().find(|c| &c.name == fk))
        .is_some_and(|c| c.nullable)
}

/// `bind_temps`: the target renders a temp bound inside an expression
/// (`(t = v) && t.id`), as the Ruby family and Spinel do.
pub fn apply_assoc_attr_key_lowering(app: &mut App, bind_temps: bool) -> Vec<Diagnostic> {
    let mut per_model: ModelBelongsTo = HashMap::default();
    for m in &app.models {
        for a in m.associations() {
            if let Association::BelongsTo { name, foreign_key, polymorphic: false, optional, .. } = a {
                let nullable = fk_is_nullable(app, m, foreign_key, *optional);
                per_model
                    .entry(m.name.clone())
                    .or_default()
                    .insert(name.clone(), (foreign_key.clone(), nullable));
            }
        }
    }
    if !per_model.is_empty() {
        super::for_each_hook_body(app, &mut |b| rewrite_conditions(b, &per_model));
        super::for_each_test_body(app, &mut |b| rewrite_conditions(b, &per_model));
    }
    let mut table: BelongsTo = HashMap::default();
    let mut conflicted: crate::det::HashSet<Symbol> = crate::det::HashSet::default();
    for m in &app.models {
        for a in m.associations() {
            if let Association::BelongsTo { name, foreign_key, polymorphic, optional, .. } = a {
                // Polymorphic belongs_to writes both `<name>_id` and `<name>_type`;
                // rewriting only the foreign key would leave `<name>_type` stale.
                if *polymorphic {
                    conflicted.insert(name.clone());
                    continue;
                }
                let nullable = fk_is_nullable(app, m, foreign_key, *optional);
                match table.get_mut(name) {
                    Some((existing, _)) if existing != foreign_key => {
                        conflicted.insert(name.clone());
                    }
                    Some((_, all_nullable)) => {
                        *all_nullable = *all_nullable && nullable;
                    }
                    None => {
                        table.insert(name.clone(), (foreign_key.clone(), nullable));
                    }
                }
            }
        }
    }
    // A name that is also a COLUMN or a virtual writer (`attr_accessor`,
    // `attr_writer`, `attribute`, or custom `def <name>=`) on a model that
    // does not declare `belongs_to :<name>` is not unambiguously an
    // association key — rewriting `guideline.update!(restored_from: first.id)`
    // because another model declares `belongs_to :restored_from` would drop
    // the virtual attribute and call `.id` on the value.
    for t in app.schema.tables.values() {
        for c in &t.columns {
            conflicted.insert(c.name.clone());
        }
    }
    // Not into `conflicted`: a model's own receiverless `update!(creator: user)` is still its belongs_to's.
    let mut written_elsewhere: crate::det::HashSet<Symbol> = crate::det::HashSet::default();
    for m in &app.models {
        let own_bt = per_model.get(&m.name);
        let mut mark_virtual = |sym: &Symbol| {
            if own_bt.is_none_or(|bt| !bt.contains_key(sym)) {
                written_elsewhere.insert(sym.clone());
            }
        };
        for item in &m.body {
            match item {
                crate::dialect::ModelBodyItem::Method { method, .. }
                    if method.receiver == crate::dialect::MethodReceiver::Instance =>
                {
                    if let Some(stem) = method.name.as_str().strip_suffix('=') {
                        mark_virtual(&Symbol::from(stem));
                    }
                }
                crate::dialect::ModelBodyItem::Unknown { expr, .. } => {
                    if let ExprNode::Send { recv: None, method, args, .. } = &*expr.node
                        && matches!(method.as_str(), "attr_accessor" | "attr_writer" | "attribute")
                    {
                        // `attribute :starts_on, :date`: the second is a type.
                        let names = if method.as_str() == "attribute" { 1 } else { args.len() };
                        for arg in args.iter().take(names) {
                            match &*arg.node {
                                ExprNode::Lit { value: Literal::Sym { value } } => mark_virtual(value),
                                ExprNode::Lit { value: Literal::Str { value } } => mark_virtual(&Symbol::from(value.as_str())),
                                _ => {}
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    for n in conflicted.iter().chain(&written_elsewhere) {
        table.remove(n);
    }
    if table.is_empty() && !per_model.values().flat_map(|names| names.keys()).any(|n| !conflicted.contains(n)) {
        return Vec::new();
    }
    let mut diags = Vec::new();
    super::for_each_hook_body(app, &mut |b| rewrite_body(b, &table, None, bind_temps, &mut diags));
    // A receiverless `update!(winning_bid: w)` is the record's own: only a
    // model's INSTANCE method rewrites it, and only by that model's
    // belongs_to — never a library class's `update(user: u)` by some
    // model's, nor a class method's call to a class-side `update(winner:)`.
    let no_receivered = BelongsTo::default();
    for model in &mut app.models {
        let Some(names) = per_model.get(&model.name) else { continue };
        let own: BelongsTo =
            names.iter().filter(|(n, _)| !conflicted.contains(*n)).map(|(n, fk)| (n.clone(), fk.clone())).collect();
        if own.is_empty() {
            continue;
        }
        for method in model.methods_mut() {
            if method.receiver == crate::dialect::MethodReceiver::Instance {
                let mut used = collect_local_names(&method.body);
                for p in &method.params {
                    used.insert(p.name.as_str().to_string());
                }
                rewrite(&mut method.body, &no_receivered, Some(&own), bind_temps, &mut used, &mut diags);
            }
        }
    }
    super::for_each_test_body(app, &mut |b| rewrite_body(b, &table, None, bind_temps, &mut diags));
    for view in &mut app.views {
        rewrite_body(&mut view.body, &table, None, bind_temps, &mut diags);
    }
    diags
}

fn residue(expr: &Expr, assoc: &str, reason: &str) -> Diagnostic {
    crate::lower::residue_diagnostic(
        "assoc_attr_key",
        "association mass-assignment",
        expr.span,
        reason,
        format!(
            "`{assoc}:` in a mass-assignment hash is left as-is ({reason}) — the \
             synthesized `update` writes columns, so the key is DROPPED; pass \
             `{assoc}_id:` or give the value a resolvable model type"
        ),
    )
}

/// `Vote.find_by(user: u, comment: nil)` → `Vote.find_by(user_id: u,
/// comment_id: nil)`. Only the KEY changes: the runtime's condition
/// builder reads a record value as its id and `nil` as `IS NULL`
/// (`Relation#column_predicate`), which is exactly what Rails renders
/// for each — so unlike a write, a literal nil is correct here.
fn rewrite_conditions(expr: &mut Expr, per_model: &ModelBelongsTo) {
    expr.node.for_each_child_mut(&mut |c| rewrite_conditions(c, per_model));
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &mut *expr.node else {
        return;
    };
    if !FINDERS.contains(&method.as_str()) || args.len() != 1 {
        return;
    }
    let ExprNode::Const { path } = &*r.node else { return };
    let class = crate::ident::ClassId(Symbol::from(
        path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::").as_str(),
    ));
    let Some(belongs) = per_model.get(&class) else { return };
    let ExprNode::Hash { entries, .. } = &mut *args[0].node else { return };
    for (k, _) in entries.iter_mut() {
        let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else { continue };
        let Some((fk, _)) = belongs.get(key) else { continue };
        let mut new_key = Expr::new(k.span, ExprNode::Lit { value: Literal::Sym { value: fk.clone() } });
        new_key.ty = Some(Ty::Sym);
        *k = new_key;
    }
}

pub(super) fn collect_local_names(expr: &Expr) -> crate::det::HashSet<String> {
    fn walk(e: &Expr, out: &mut crate::det::HashSet<String>) {
        match &*e.node {
            ExprNode::Var { name, .. } => {
                out.insert(name.as_str().to_string());
            }
            ExprNode::Assign { target: crate::expr::LValue::Var { name, .. }, .. } => {
                out.insert(name.as_str().to_string());
            }
            ExprNode::Let { name, .. } => {
                out.insert(name.as_str().to_string());
            }
            ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. } => {
                for p in params {
                    out.insert(p.as_str().to_string());
                }
                if let Some(r) = rest_param {
                    out.insert(r.as_str().to_string());
                }
                for p in extra_params {
                    out.insert(p.name.as_str().to_string());
                }
                if let Some(b) = block_param {
                    out.insert(b.as_str().to_string());
                }
                for l in block_locals {
                    out.insert(l.as_str().to_string());
                }
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, out));
    }
    let mut out = crate::det::HashSet::default();
    walk(expr, &mut out);
    out
}

fn fresh_assoc_temp(used: &mut crate::det::HashSet<String>) -> Symbol {
    let mut i = 0usize;
    loop {
        let candidate = format!("__assoc_key_{i}");
        if used.insert(candidate.clone()) {
            return Symbol::from(candidate);
        }
        i += 1;
    }
}

fn rewrite_body(expr: &mut Expr, table: &BelongsTo, implicit: Option<&BelongsTo>, bind_temps: bool, diags: &mut Vec<Diagnostic>) {
    let mut used = collect_local_names(expr);
    rewrite(expr, table, implicit, bind_temps, &mut used, diags);
}

/// `implicit`: the owning model's own belongs_to, which a receiverless
/// call (`update!(winning_bid: w)` in its method) is rewritten by.
fn rewrite(
    expr: &mut Expr,
    table: &BelongsTo,
    implicit: Option<&BelongsTo>,
    bind_temps: bool,
    used: &mut crate::det::HashSet<String>,
    diags: &mut Vec<Diagnostic>,
) {
    expr.node.for_each_child_mut(&mut |c| rewrite(c, table, implicit, bind_temps, used, diags));
    let table = match &*expr.node {
        ExprNode::Send { recv: Some(_), method, args, block: None, .. }
            if ASSIGNERS.contains(&method.as_str()) && args.len() == 1 && matches!(&*args[0].node, ExprNode::Hash { .. }) =>
        {
            table
        }
        ExprNode::Send { recv: None, method, args, block: None, .. }
            if ASSIGNERS.contains(&method.as_str()) && args.len() == 1 && matches!(&*args[0].node, ExprNode::Hash { .. }) =>
        {
            let Some(own) = implicit else { return };
            own
        }
        _ => return,
    };
    let span = expr.span;
    let ExprNode::Send { args, .. } = &mut *expr.node else { unreachable!() };
    let ExprNode::Hash { entries, .. } = &mut *args[0].node else { unreachable!() };
    for (k, v) in entries.iter_mut() {
        let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else {
            continue;
        };
        let Some((fk, nullable_fk)) = table.get(key) else { continue };
        if matches!(&*v.node, ExprNode::Lit { value: Literal::Nil }) {
            if *nullable_fk {
                // `record.update!(parent: nil)` on a nullable foreign key writes
                // SQL NULL directly: rewrite the key to `parent_id` and keep `nil`.
                let mut new_key =
                    Expr::new(k.span, ExprNode::Lit { value: Literal::Sym { value: fk.clone() } });
                new_key.ty = Some(Ty::Sym);
                *k = new_key;
            } else {
                diags.push(residue(&*k, key.as_str(), "an explicit nil is left to the writer"));
            }
            continue;
        }
        let nilable = matches!(&v.ty, Some(Ty::Union { variants }) if variants.iter().any(|t| matches!(t, Ty::Nil)))
            || (bind_temps && *nullable_fk && !matches!(&*v.node, ExprNode::Lit { .. }));
        let plain = matches!(&*v.node, ExprNode::Var { .. } | ExprNode::Ivar { .. });
        // A nilable call is bound once to a temp inside the argument, which
        // a strict target's emitter does not render (Rust writes the
        // assignment as a `let`): reported there, not emitted broken.
        if nilable && !plain && !bind_temps {
            diags.push(residue(&*k, key.as_str(), "a nilable value that is not a local is bound once only on the Ruby family"));
            continue;
        }
        let mut id_read = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(v.clone()),
                method: Symbol::from("id"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        );
        id_read.ty = Some(Ty::Int);
        // A value that may be nil (`winner = high_bid`) writes NULL when it
        // is, as Rails' association writer does, while distinguishing `false`
        // from `nil` (so `false` still fails `.id` rather than casting to 0).
        // A value that is not a plain read is bound once in a fresh `Let` local
        // so it is not evaluated twice and cannot collide with locals in scope.
        if nilable {
            let opt_int = Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() };
            let nil_lit = Expr {
                ty: Some(Ty::Nil),
                ..Expr::new(span, ExprNode::Lit { value: Literal::Nil })
            };
            if plain {
                let is_nil = Expr {
                    ty: Some(Ty::Bool),
                    ..Expr::new(
                        span,
                        ExprNode::Send {
                            recv: Some(v.clone()),
                            method: Symbol::from("nil?"),
                            args: vec![],
                            block: None,
                            parenthesized: false,
                        },
                    )
                };
                id_read = Expr {
                    ty: Some(opt_int),
                    ..Expr::new(span, ExprNode::If { cond: is_nil, then_branch: nil_lit, else_branch: id_read })
                };
            } else {
                let temp = fresh_assoc_temp(used);
                let read = || Expr {
                    ty: v.ty.clone(),
                    ..Expr::new(v.span, ExprNode::Var { id: crate::ident::VarId(0), name: temp.clone() })
                };
                let is_nil = Expr {
                    ty: Some(Ty::Bool),
                    ..Expr::new(
                        span,
                        ExprNode::Send {
                            recv: Some(read()),
                            method: Symbol::from("nil?"),
                            args: vec![],
                            block: None,
                            parenthesized: false,
                        },
                    )
                };
                let id_of_temp = Expr {
                    ty: Some(Ty::Int),
                    ..Expr::new(
                        span,
                        ExprNode::Send {
                            recv: Some(read()),
                            method: Symbol::from("id"),
                            args: vec![],
                            block: None,
                            parenthesized: false,
                        },
                    )
                };
                let check = Expr {
                    ty: Some(opt_int.clone()),
                    ..Expr::new(span, ExprNode::If { cond: is_nil, then_branch: nil_lit, else_branch: id_of_temp })
                };
                id_read = Expr {
                    ty: Some(opt_int),
                    ..Expr::new(v.span, ExprNode::Let { id: crate::ident::VarId(0), name: temp, value: v.clone(), body: check })
                };
            }
        }
        *v = id_read;
        let mut new_key =
            Expr::new(k.span, ExprNode::Lit { value: Literal::Sym { value: fk.clone() } });
        new_key.ty = Some(Ty::Sym);
        *k = new_key;
    }
}
