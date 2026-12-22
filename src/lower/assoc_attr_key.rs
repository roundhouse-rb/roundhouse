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
/// `nullable_fk` is true only when every declaring model's fk column is nullable.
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

/// `bind_temps`: the target renders a temp bound inside an expression
/// (`(t = v) && t.id`), as the Ruby family and Spinel do.
pub fn apply_assoc_attr_key_lowering(app: &mut App, bind_temps: bool) -> Vec<Diagnostic> {
    let mut per_model: ModelBelongsTo = HashMap::default();
    for m in &app.models {
        let model_table = app.schema.tables.get(&m.table.0);
        for a in m.associations() {
            if let Association::BelongsTo { name, foreign_key, polymorphic: false, .. } = a {
                let nullable = model_table
                    .and_then(|t| t.columns.iter().find(|c| c.name == *foreign_key))
                    .is_some_and(|c| c.nullable);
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
        let model_table = app.schema.tables.get(&m.table.0);
        for a in m.associations() {
            if let Association::BelongsTo { name, foreign_key, polymorphic, .. } = a {
                let nullable = !*polymorphic
                    && model_table
                        .and_then(|t| t.columns.iter().find(|c| c.name == *foreign_key))
                        .is_some_and(|c| c.nullable);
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
    // A name that is also a COLUMN somewhere is not unambiguously an
    // association key — the column loop in the synthesized `update`
    // already claims it, and rewriting would send the value through the
    // wrong slot.
    for t in app.schema.tables.values() {
        for c in &t.columns {
            conflicted.insert(c.name.clone());
        }
    }
    for n in &conflicted {
        table.remove(n);
    }
    if table.is_empty() {
        return Vec::new();
    }
    let mut diags = Vec::new();
    super::for_each_hook_body(app, &mut |b| rewrite(b, &table, None, bind_temps, &mut diags));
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
                rewrite(&mut method.body, &no_receivered, Some(&own), bind_temps, &mut diags);
            }
        }
    }
    super::for_each_test_body(app, &mut |b| rewrite(b, &table, None, bind_temps, &mut diags));
    for view in &mut app.views {
        rewrite(&mut view.body, &table, None, bind_temps, &mut diags);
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

/// `implicit`: the owning model's own belongs_to, which a receiverless
/// call (`update!(winning_bid: w)` in its method) is rewritten by.
fn rewrite(expr: &mut Expr, table: &BelongsTo, implicit: Option<&BelongsTo>, bind_temps: bool, diags: &mut Vec<Diagnostic>) {
    expr.node.for_each_child_mut(&mut |c| rewrite(c, table, implicit, bind_temps, diags));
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
        let nilable = matches!(&v.ty, Some(Ty::Union { variants }) if variants.iter().any(|t| matches!(t, Ty::Nil)));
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
        // is, as Rails' association writer does: `w && w.id`, ingest's
        // spelling of `w&.id`. A value that is not a plain read is bound once
        // first (`(__assoc_key17 = high_bid) && __assoc_key17.id`), as
        // ingest binds a safe-nav receiver: it is not evaluated twice.
        if nilable {
            let (left, right) = if plain {
                (v.clone(), id_read)
            } else {
                let temp = Symbol::from(format!("__assoc_key{}", v.span.end));
                let mut read = Expr::new(v.span, ExprNode::Var { id: crate::ident::VarId(0), name: temp.clone() });
                read.ty = v.ty.clone();
                let mut bound = Expr::new(v.span, ExprNode::Assign {
                    target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: temp },
                    value: v.clone(),
                });
                bound.ty = v.ty.clone();
                let mut id_of_temp = Expr::new(span, ExprNode::Send {
                    recv: Some(read),
                    method: Symbol::from("id"),
                    args: vec![],
                    block: None,
                    parenthesized: false,
                });
                id_of_temp.ty = Some(Ty::Int);
                (bound, id_of_temp)
            };
            let mut guarded = Expr::new(
                span,
                ExprNode::BoolOp {
                    op: crate::expr::BoolOpKind::And,
                    surface: crate::expr::BoolOpSurface::Symbol,
                    left,
                    right,
                },
            );
            guarded.ty = Some(Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() });
            id_read = guarded;
        }
        *v = id_read;
        let mut new_key =
            Expr::new(k.span, ExprNode::Lit { value: Literal::Sym { value: fk.clone() } });
        new_key.ty = Some(Ty::Sym);
        *k = new_key;
    }
}
