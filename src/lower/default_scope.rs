//! `default_scope { where(…) }` — the shapes lowered.
//!
//! Rails applies a model's default scope to every relation built on it,
//! when the relation is built: class finders and terminals (`count`,
//! `find`, `find_by`, `exists?`, `first`/`last`), association readers
//! (`shelf.gadgets`, `note.gadget`), `joins`/`includes` of the model, and
//! bulk writes (`update_all`, `delete_all`). `unscoped`, `unscoped { }`
//! and `unscope(where: :col)` lift it; `reload` and the UPDATE or DELETE
//! of a loaded record go by primary key and never see it. A new record
//! takes the scope's attributes before the ones it is given.
//!
//! The scope is applied in ONE place, the runtime Relation's
//! constructor (`runtime/ruby/active_record/relation.rb`), which asks
//! the model for `_default_scope_where`. So a scoped model is only ever
//! queried through the Relation: every lowering that writes SQL at
//! transpile time declines for it ([`ClassInfo::default_scoped`] in the
//! arel builder), the join tails carry the scope's predicate, and the
//! targets without a runtime Relation report the chain as residue
//! rather than read the whole table.
//!
//! Three shapes are lowered ([`DefaultScope`]):
//!
//! - `where(col: literal, …)`: `_default_scope_where` answers the
//!   literals, and `new` starts from them.
//! - `where(col: <expr>, …)`, optionally under a trailing `if <cond>` or
//!   `unless <cond>` (`where(account_id: Current.account.id) if
//!   Current.account`): `_default_scope_where` evaluates the block's
//!   expression each time it is called, so each relation keeps the
//!   values of the moment it was built, and a guard that turns the scope
//!   off (the block's `nil`) applies nothing. `new` reads the same
//!   method. A join into such a model is not composed at transpile time
//!   (no SQL written there can read the values).
//!
//! - any other block that builds a relation on the one it is given: an SQL
//!   condition, `where.not`, an `order`, a chain, a call of one of the
//!   model's own scopes or class methods, under a trailing `if` or not,
//!   and more than one declaration. Each declaration becomes a scope of
//!   the model ([`name_relation_scopes`]), so its body is typed, checked
//!   and lowered as `scope :name, -> { … }`'s is, and
//!   `_apply_default_scopes` runs them in order on each relation built.
//!   `new` takes the equality values of the relation they build.
//!
//! What is left (`all_queries:`, a block with parameters, a body that does
//! not start from the relation, one on an abstract class) stays the reported
//! model-DSL gap.
//!
//! [`ClassInfo::default_scoped`]: crate::analyze::ClassInfo

use crate::dialect::{Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};
use crate::ty::Ty;

/// The `default_scope` call sites in the model's body.
pub(super) fn declarations(model: &Model) -> impl Iterator<Item = &Expr> {
    model.body.iter().filter_map(|item| {
        let ModelBodyItem::Unknown { expr, .. } = item else { return None };
        let ExprNode::Send { recv, method, .. } = &*expr.node else { return None };
        let own = recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef));
        (own && method.as_str() == "default_scope").then_some(expr)
    })
}

/// A claim belongs to the declaration the relation actually uses.
pub(crate) fn claims(model: &Model, expr: &Expr) -> bool {
    declarations(model).any(|decl| std::ptr::eq(decl, expr)) && default_scope(model).is_some()
}

/// The scopes [`name_relation_scopes`] adds, numbered in source order.
const RELATION_SCOPE: &str = "_default_scope_";

/// Give each `default_scope` of a model that no single `where(…)` hash
/// says ([`static_default_scope`], [`dynamic_default_scope`]) a scope of
/// its own. All of a model's declarations or none: one that stays a gap
/// must not leave the others applied beside a reported error. Nor those of
/// an abstract class: the models below it inherit them in Rails, while each
/// model's own SQL is written from its own declarations. Nor a model
/// [`stays_a_gap`] names.
pub fn name_relation_scopes(app: &mut crate::App) {
    let gaps = stays_a_gap(app);
    for model in &mut app.models {
        if gaps.contains(&model.name)
            || relation_scopes(model).is_some()
            || default_scope(model).is_some()
            || super::model_to_library::markers::is_abstract_class(model)
        {
            continue;
        }
        let Some(bodies) = declarations(model)
            .map(|decl| {
                let body = block_body(decl)?;
                builds_on_the_relation(body).then(|| body.clone())
            })
            .collect::<Option<Vec<Expr>>>()
        else {
            continue;
        };
        for (i, mut body) in bodies.into_iter().enumerate() {
            crate::ingest::scope_tail_to_relation(&mut body);
            model.body.push(ModelBodyItem::Scope {
                scope: crate::dialect::Scope {
                    name: Symbol::from(format!("{RELATION_SCOPE}{}", i + 1)),
                    params: Vec::new(),
                    body,
                },
                leading_comments: Vec::new(),
                leading_blank_line: false,
            });
        }
    }
}

/// The models whose `default_scope` stays the error main reports, because
/// something about the model would make the lowered scope answer wrongly:
///
/// * a `new` that is not the framework's, or an aliased `initialize`: the
///   factories hand `new` the sentinel attributes rather than build the
///   scope while a row loads (`schema::loads_without_its_scope`), and such
///   a `new` may not take them.
/// * a table a second model reads as well: the exception a running scope
///   grants is keyed by table (`Relation.unscoped_tables`), so that model
///   would lose its own scope while this one runs.
/// * a declaration carried in from a concern: the splice brings the body
///   in unqualified, so the concern's own constants would read the
///   includer's, and in source order, where Ruby runs the `included`
///   hooks of `include A, B` the other way about.
fn stays_a_gap(app: &crate::App) -> Vec<ClassId> {
    use crate::analyze::forwarding::ConstructorContract;
    let constructors = crate::analyze::forwarding::constructor_contracts(app);
    app.models
        .iter()
        .filter(|model| {
            matches!(
                constructors.get(&model.name),
                Some(ConstructorContract::CustomNew(_) | ConstructorContract::UnknownLookup)
            ) || model
                .body
                .iter()
                .any(|item| matches!(item, ModelBodyItem::Alias { new, .. } if new.as_str() == "initialize"))
                || app.models.iter().filter(|m| m.table.0.as_str() == model.table.0.as_str()).count() > 1
                || declarations(model).any(|decl| decl.span.file != model.span.file)
        })
        .map(|model| model.name.clone())
        .collect()
}

/// The names of the scopes [`name_relation_scopes`] gave this model.
fn relation_scopes(model: &Model) -> Option<Vec<Symbol>> {
    let names: Vec<Symbol> = model
        .scopes()
        .filter(|s| s.name.as_str().strip_prefix(RELATION_SCOPE).is_some_and(|n| n.parse::<usize>().is_ok()))
        .map(|s| s.name.clone())
        .collect();
    (!names.is_empty()).then_some(names)
}

/// Whether a scope block answers the relation it runs on, narrowed: its
/// value is a call chain that starts at the implicit self, or an `if` that
/// picks between such chains and nothing. `Other.all` or `[]` is not one.
fn builds_on_the_relation(body: &Expr) -> bool {
    match &*body.node {
        ExprNode::If { then_branch, else_branch, .. } => {
            let branch = |b: &Expr| is_nil(b) || builds_on_the_relation(b);
            !(is_nil(then_branch) && is_nil(else_branch)) && branch(then_branch) && branch(else_branch)
        }
        ExprNode::Seq { exprs } => matches!(exprs.as_slice(), [only] if builds_on_the_relation(only)),
        ExprNode::Send { recv: None, .. } => true,
        ExprNode::Send { recv: Some(recv), .. } => matches!(&*recv.node, ExprNode::Send { .. }) && builds_on_the_relation(recv),
        _ => false,
    }
}

/// Whether a join into the model has a condition of its default scope to
/// carry: one that only orders or eager loads leaves the ON clause alone.
pub fn narrows_a_join(model: &Model) -> bool {
    match default_scope(model) {
        None => false,
        Some(DefaultScope::Relation(names)) => !model
            .scopes()
            .filter(|s| names.contains(&s.name))
            .all(|s| join_scope_conditions(model, Vec::new(), &s.body).is_some_and(|conditions| conditions.is_empty())),
        Some(_) => true,
    }
}

/// Whether one row of the model, looked up by its key, can tell that the
/// default scope is there: it may be hidden, or be loaded `readonly`.
pub fn shows_in_one_row(model: &Model) -> bool {
    let is_readonly = |s: &crate::dialect::Scope| calls(&s.body, "readonly");
    narrows_a_join(model)
        || matches!(default_scope(model), Some(DefaultScope::Relation(names)) if model.scopes().any(|s| names.contains(&s.name) && is_readonly(s)))
}

fn calls(expr: &Expr, name: &str) -> bool {
    let mut found = matches!(&*expr.node, ExprNode::Send { method, .. } if method.as_str() == name);
    expr.node.for_each_child(&mut |c| found = found || calls(c, name));
    found
}

/// The class methods the runtime Relation's constructor asks of a model
/// with [`DefaultScope::Relation`], as Ruby source. Each scope runs on what
/// the one before it answered, as Rails folds a model's default scopes, and
/// one that answers nil (`default_scope { visible }`, where `visible` has
/// nothing to hide) leaves the relation as it was.
///
/// ```ruby
/// def self._default_scoped?
///   true
/// end
///
/// def self._apply_default_scopes(relation)
///   relation = Gadget._default_scope_1(relation) || relation
///   relation = Gadget._default_scope_2(relation) || relation
///   relation
/// end
/// ```
pub fn relation_scope_methods_source(model: &Model) -> Option<String> {
    let names = relation_scopes(model)?;
    let class = model.name.0.as_str();
    let applied: String =
        names.iter().map(|name| format!("  relation = {class}.{}(relation) || relation\n", name.as_str())).collect();
    Some(format!("def self._default_scoped?\n  true\nend\n\ndef self._apply_default_scopes(relation)\n{applied}  relation\nend\n"))
}

/// A model's one `default_scope` in a shape the runtime Relation applies.
#[derive(Debug, Clone)]
pub enum DefaultScope {
    /// `where(col: literal, …)`: the same conditions on every relation.
    Static(Vec<(Symbol, Literal)>),
    /// `where(col: <expr>, …)`, optionally under a trailing `if <cond>` or
    /// `unless <cond>`: evaluated each time a relation is built.
    Dynamic(DynamicScope),
    /// Any other body that builds on the relation: the model's scopes that
    /// hold them, run in order on each relation built.
    Relation(Vec<Symbol>),
}

/// `default_scope { where(account_id: Current.account.id) if Current.account }`.
/// `body` is the block's own expression with each `where(…)` call in it
/// replaced by its condition hash and each `nil` branch left as it is:
/// either the bare hash, or an `If` whose one branch is the hash and the
/// other `nil` (Ruby's modifier `if`/`unless`). `columns` are the hash's
/// keys, in source order.
#[derive(Debug, Clone)]
pub struct DynamicScope {
    pub body: Expr,
    pub columns: Vec<Symbol>,
}

impl DefaultScope {
    /// The columns the scope's `where` names.
    pub fn columns(&self) -> Vec<Symbol> {
        match self {
            DefaultScope::Static(pairs) => pairs.iter().map(|(c, _)| c.clone()).collect(),
            DefaultScope::Dynamic(d) => d.columns.clone(),
            // Not known here. No reader is taken to replace the scope
            // ([`scope_is_foreign_key`]): the AND answers fewer rows than
            // Rails may, never more.
            DefaultScope::Relation(_) => Vec::new(),
        }
    }
}

/// The model's one `default_scope`, when the runtime Relation can apply
/// it: [`static_default_scope`], or a `where(…)` whose values are read
/// when each relation is built ([`DynamicScope`]). `None` for no scope
/// and for every shape that stays a reported gap.
pub fn default_scope(model: &Model) -> Option<DefaultScope> {
    if let Some(pairs) = static_default_scope(model) {
        return Some(DefaultScope::Static(pairs));
    }
    if let Some(scope) = dynamic_default_scope(model) {
        return Some(DefaultScope::Dynamic(scope));
    }
    relation_scopes(model).map(DefaultScope::Relation)
}

/// The block's body expression of the model's one `default_scope`, when
/// it is a block (or lambda argument) with no parameters.
fn scope_body(model: &Model) -> Option<&Expr> {
    let mut decls = declarations(model);
    let decl = decls.next()?;
    if decls.next().is_some() {
        return None;
    }
    block_body(decl)
}

/// The expression a `default_scope` declaration's block, or lambda
/// argument, with no parameters evaluates.
fn block_body(decl: &Expr) -> Option<&Expr> {
    let ExprNode::Send { args, block, .. } = &*decl.node else { return None };
    let lambda = match (block, args.as_slice()) {
        (Some(b), []) => b,
        (None, [l]) => l,
        _ => return None,
    };
    let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. } =
        &*lambda.node
    else {
        return None;
    };
    if !params.is_empty() || !extra_params.is_empty() {
        return None;
    }
    let mut body = body;
    while let ExprNode::Seq { exprs } = &*body.node {
        let [only] = exprs.as_slice() else { return None };
        body = only;
    }
    Some(body)
}

/// `where(col: <expr>, …)` [`if`|`unless` <cond>] whose values or guard
/// read state at the time the relation is built. Each value and the
/// guard must mean the same thing in a class method and in `initialize`
/// (both evaluate the block here): constants, literals, and calls on
/// them (`Current.account.id`, `Current.account&.id`). A bare method
/// call, `self`, an instance variable or a block keeps the shape a gap,
/// and so does a scope whose values are all literals with no guard
/// (that is [`static_default_scope`]'s, or a literal it refused).
fn dynamic_default_scope(model: &Model) -> Option<DynamicScope> {
    let body = scope_body(model)?;
    let (guarded, where_call) = match &*body.node {
        ExprNode::If { cond, then_branch, else_branch } => {
            if !portable(cond, &[]) {
                return None;
            }
            match (is_nil(then_branch), is_nil(else_branch)) {
                (false, true) => (true, then_branch),
                (true, false) => (true, else_branch),
                _ => return None,
            }
        }
        _ => (false, body),
    };
    let (hash, columns, all_literal) = where_hash(model, where_call)?;
    if !guarded && all_literal {
        return None;
    }
    let rebuilt = match &*body.node {
        ExprNode::If { cond, then_branch, else_branch } => {
            let swap = |b: &Expr| if is_nil(b) { b.clone() } else { hash.clone() };
            let mut e = Expr::new(
                body.span,
                ExprNode::If { cond: cond.clone(), then_branch: swap(then_branch), else_branch: swap(else_branch) },
            );
            e.ty = None;
            e
        }
        _ => hash,
    };
    Some(DynamicScope { body: rebuilt, columns })
}

fn is_nil(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Lit { value: Literal::Nil })
}

/// `where(col: v, …)` over the model's own columns, each column once,
/// every value [`portable`] and every literal one its column holds. The
/// condition hash, its columns, and whether every value is a literal.
fn where_hash(model: &Model, call: &Expr) -> Option<(Expr, Vec<Symbol>, bool)> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*call.node else {
        return None;
    };
    if method.as_str() != "where" {
        return None;
    }
    let [hash] = args.as_slice() else { return None };
    let ExprNode::Hash { entries, .. } = &*hash.node else { return None };
    if entries.is_empty() {
        return None;
    }
    let mut columns: Vec<Symbol> = Vec::new();
    let mut all_literal = true;
    for (k, v) in entries {
        let ExprNode::Lit { value: Literal::Sym { value: col } } = &*k.node else { return None };
        let column = model.attributes.fields.get(col)?;
        if columns.contains(col) {
            return None;
        }
        match &*v.node {
            ExprNode::Lit { value } => {
                if !literal_fits(value, column) {
                    return None;
                }
            }
            _ => {
                if !portable(v, &[]) {
                    return None;
                }
                all_literal = false;
            }
        }
        columns.push(col.clone());
    }
    Some((hash.clone(), columns, all_literal))
}

/// An expression that reads the same in any method of the model: built
/// from literals, constants and calls on them, with `&&`/`||`/`!` and
/// the locals a `&.` desugars to. No bare (implicit-self) call, `self`,
/// instance variable, block, assignment or control flow.
fn portable(e: &Expr, bound: &[Symbol]) -> bool {
    match &*e.node {
        ExprNode::Lit { value } => !matches!(value, Literal::Regex { .. }),
        ExprNode::Const { .. } => true,
        // A local is portable only when a `Let` inside the expression
        // binds it: one captured from outside the block does not exist
        // in the method the expression is lowered into.
        ExprNode::Var { name, .. } => bound.contains(name),
        ExprNode::Send { recv: Some(recv), args, block: None, .. } => {
            portable(recv, bound) && args.iter().all(|a| portable(a, bound))
        }
        ExprNode::BoolOp { left, right, .. } => portable(left, bound) && portable(right, bound),
        ExprNode::Let { name, value, body, .. } => {
            let mut inner = bound.to_vec();
            inner.push(name.clone());
            portable(value, bound) && portable(body, &inner)
        }
        ExprNode::If { cond, then_branch, else_branch } => {
            portable(cond, bound) && portable(then_branch, bound) && portable(else_branch, bound)
        }
        ExprNode::Array { elements, .. } => elements.iter().all(|a| portable(a, bound)),
        ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| portable(k, bound) && portable(v, bound)),
        _ => false,
    }
}

/// Is `target`'s default scope a condition on `foreign_key` alone? Then
/// Rails' association scope REPLACES it with the owner's key rather than
/// ANDing both: `b.projects` under `default_scope { where(account_id:
/// Current.account.id) }` reads b's projects, where
/// `Project.where(account_id: b.id)` reads none (Rails 8.1.4). A scope
/// over more columns is not replaced here: it keeps the AND, which
/// answers fewer rows, never more.
///
/// Rails' preloader does NOT replace it: `includes(:projects)` ANDs the
/// scope with the owners' keys. So a model with such a reader always
/// gets its batch loaders (`emit::ruby::library::apply_preload_lowering`):
/// a preload hint never falls back to the replacing lazy reader.
pub fn scope_is_foreign_key(models: &[Model], target: &ClassId, foreign_key: &Symbol) -> bool {
    models
        .iter()
        .find(|m| &m.name == target)
        .and_then(default_scope)
        .is_some_and(|s| s.columns() == [foreign_key.clone()])
}

/// Whether `scope` names the column `key`, or the association it is the key of, in a Symbol or in SQL.
pub(crate) fn names_key(scope: &Expr, key: &Symbol) -> bool {
    let association = key.as_str().strip_suffix("_id").unwrap_or(key.as_str());
    let mut found = match &*scope.node {
        ExprNode::Lit { value: Literal::Sym { value } } => value.as_str() == association || value.as_str().contains(key.as_str()),
        ExprNode::Lit { value: Literal::Str { value } } => value.contains(key.as_str()),
        ExprNode::StringInterp { .. } => true,
        _ => false,
    };
    scope.node.for_each_child(&mut |c| found |= names_key(c, key));
    found
}

/// Whether a `default_scope` declaration calls a method of the model's, a named scope say, whose conditions are not in it.
fn calls_own(scope: &Expr) -> bool {
    let mut found = matches!(&*scope.node, ExprNode::Send { recv, method, .. }
        if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
            && !matches!(method.as_str(), "default_scope" | "lambda" | "proc" | "where" | "order" | "limit" | "distinct" | "includes" | "preload" | "eager_load" | "joins"));
    scope.node.for_each_child(&mut |c| found |= calls_own(c));
    found
}

/// Whether the default scope of `target`, or of a model it inherits from, may name `key`.
pub(crate) fn default_names_key(models: &[Model], target: &ClassId, key: &Symbol) -> bool {
    let mut at = Some(target.clone());
    for _ in 0..32 {
        let Some(model) = at.as_ref().and_then(|id| models.iter().find(|m| m.name == *id)) else { return false };
        if declarations(model).any(|scope| names_key(scope, key) || calls_own(scope)) {
            return true;
        }
        at = model.parent.clone();
    }
    true
}

/// Does this association's reader replace its target's default scope on
/// the key ([`scope_is_foreign_key`])? Only a plain has_many: no
/// `through:`, `as:` or association scope. Those are exactly the readers
/// with a batch loader (`emit::ruby::library::preload_targets`), so an
/// eager load of one never falls back to the replacing reader; the
/// others keep the AND, which answers fewer rows than Rails, never more.
pub fn reader_replaces_scope(models: &[Model], assoc: &crate::dialect::Association) -> bool {
    matches!(assoc, crate::dialect::Association::HasMany {
        target, foreign_key, through: None, as_interface: None, scope: None, ..
    } if scope_is_foreign_key(models, target, foreign_key))
}

/// The `(column, literal)` pairs of the model's one `default_scope`
/// when it is `where(col: literal, …)` over its own columns, in source
/// order. `None` for no default scope and for every other shape.
pub fn static_default_scope(model: &Model) -> Option<Vec<(Symbol, Literal)>> {
    let body = scope_body(model)?;
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*body.node else {
        return None;
    };
    if method.as_str() != "where" {
        return None;
    }
    let [hash] = args.as_slice() else { return None };
    let ExprNode::Hash { entries, .. } = &*hash.node else { return None };
    if entries.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for (k, v) in entries {
        let ExprNode::Lit { value: Literal::Sym { value: col } } = &*k.node else { return None };
        let ExprNode::Lit { value } = &*v.node else { return None };
        let column = model.attributes.fields.get(col)?;
        if !literal_fits(value, column) || out.iter().any(|(c, _)| c == col) {
            return None;
        }
        out.push((col.clone(), value.clone()));
    }
    Some(out)
}

/// The `(column, literal)` conditions of a join into `target` through an
/// association whose `scope` runs over the target's default scope
/// (`defaults`), as Rails builds the join's ON clause: the scope is
/// evaluated on the default-scoped relation, so `unscope(where: :col)`
/// drops the default's condition on `col` and `where(col: literal)` adds
/// one. Ordering, eager loading, `references` and `readonly` leave the ON
/// clause alone, as Rails joins on the scope's conditions only; a named scope of the target is read by its body. `None` for any
/// other call, a column the target lacks, or a `where` on a column a
/// condition already names, which this does not render.
pub fn join_scope_conditions(
    target: &Model,
    defaults: Vec<(Symbol, Literal)>,
    scope: &Expr,
) -> Option<Vec<(Symbol, Literal)>> {
    scope_conditions(target, defaults, scope, 0)
}

fn scope_conditions(
    target: &Model,
    defaults: Vec<(Symbol, Literal)>,
    scope: &Expr,
    depth: usize,
) -> Option<Vec<(Symbol, Literal)>> {
    let (recv, method, args) = match &*scope.node {
        ExprNode::Send { recv, method, args, block: None, .. } => (recv, method, args),
        _ => return None,
    };
    let mut out = match recv.as_ref().map(|r| (r, &*r.node)) {
        None | Some((_, ExprNode::SelfRef)) => defaults,
        Some((r, _)) => scope_conditions(target, defaults, r, depth)?,
    };
    match (method.as_str(), args.as_slice()) {
        ("order" | "reorder" | "includes" | "preload" | "eager_load" | "references" | "readonly", _) => {}
        ("where", [hash]) => {
            let ExprNode::Hash { entries, .. } = &*hash.node else { return None };
            for (k, v) in entries {
                let ExprNode::Lit { value: Literal::Sym { value: col } } = &*k.node else { return None };
                let ExprNode::Lit { value } = &*v.node else { return None };
                let column = target.attributes.fields.get(col)?;
                if !literal_fits(value, column) || out.iter().any(|(c, _)| c == col) {
                    return None;
                }
                out.push((col.clone(), value.clone()));
            }
        }
        ("unscope", [hash]) => {
            let ExprNode::Hash { entries, .. } = &*hash.node else { return None };
            for (k, v) in entries {
                if !matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "where") {
                    return None;
                }
                let cols: Vec<&Expr> = match &*v.node {
                    ExprNode::Array { elements, .. } => elements.iter().collect(),
                    _ => vec![v],
                };
                for col in cols {
                    let ExprNode::Lit { value: Literal::Sym { value: col } } = &*col.node else { return None };
                    out.retain(|(c, _)| c != col);
                }
            }
        }
        // A named scope, `running` in `-> { running.order(:days) }`. Not past a scope that names itself.
        (name, []) if depth < 8 => {
            let named = target.scopes().filter(|s| s.name.as_str() == name).last().filter(|s| s.params.is_empty())?;
            return scope_conditions(target, out, &named.body, depth + 1);
        }
        _ => return None,
    }
    Some(out)
}

/// A literal a column of type `ty` stores as written. A Symbol is left
/// out: on an enum column it names a stored value, elsewhere a String.
fn literal_fits(value: &Literal, ty: &Ty) -> bool {
    let wanted = match value {
        Literal::Nil => return true,
        Literal::Bool { .. } => Ty::Bool,
        Literal::Int { .. } => Ty::Int,
        Literal::Float { .. } => Ty::Float,
        Literal::Str { .. } => Ty::Str,
        Literal::Sym { .. } | Literal::Regex { .. } => return false,
    };
    match ty {
        Ty::Union { variants } => variants.iter().any(|v| *v == wanted),
        other => *other == wanted,
    }
}

/// `col = literal` as SQL, for an association join's ON clause. `None`
/// for a literal this does not render. The column is quoted when it needs
/// to be (`targets."order" = 1`).
pub fn sql_predicate(table: &str, col: &Symbol, value: &Literal) -> Option<String> {
    let col = crate::naming::sql_ident(col.as_str());
    let rhs = match value {
        Literal::Nil => return Some(format!("{table}.{col} IS NULL")),
        Literal::Bool { value: true } => "TRUE".to_string(),
        Literal::Bool { value: false } => "FALSE".to_string(),
        Literal::Int { value } => value.to_string(),
        Literal::Float { value } if value.is_finite() => format!("{value:?}"),
        Literal::Str { value } => format!("'{}'", value.replace('\'', "''")),
        _ => return None,
    };
    Some(format!("{table}.{col} = {rhs}"))
}

/// `def self._default_scope_where; { archived: false }; end` — the
/// conditions the runtime Relation's constructor adds (`where!`), and
/// so also the attributes a record built through it starts with.
/// `ActiveRecord::Base` answers `{}`.
pub fn synth_default_scope_where(model: &Model, scope: &[(Symbol, Literal)]) -> crate::dialect::MethodDef {
    use crate::dialect::{AccessorKind, MethodDef, MethodReceiver, MethodVisibility};
    use crate::effect::EffectSet;
    use crate::span::Span;
    let lit_ty = |l: &Literal| match l {
        Literal::Bool { .. } => Ty::Bool,
        Literal::Int { .. } => Ty::Int,
        Literal::Float { .. } => Ty::Float,
        Literal::Str { .. } => Ty::Str,
        _ => Ty::Nil,
    };
    let mut value_ty = None::<Ty>;
    for (_, l) in scope {
        let t = lit_ty(l);
        value_ty = match value_ty {
            None => Some(t),
            Some(prev) if prev == t => Some(prev),
            Some(_) => Some(Ty::Untyped),
        };
    }
    let hash_ty = Ty::Hash {
        key: std::sync::Arc::new(Ty::Sym),
        value: std::sync::Arc::new(value_ty.unwrap_or(Ty::Untyped)),
    };
    let entries = scope
        .iter()
        .map(|(col, l)| {
            let mut k = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Sym { value: col.clone() } });
            k.ty = Some(Ty::Sym);
            let mut v = Expr::new(Span::synthetic(), ExprNode::Lit { value: l.clone() });
            v.ty = Some(lit_ty(l));
            (k, v)
        })
        .collect();
    let mut body = Expr::new(Span::synthetic(), ExprNode::Hash { entries, kwargs: false });
    body.ty = Some(hash_ty.clone());
    MethodDef {
        visibility: MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: Span::synthetic(),
        name: Symbol::from("_default_scope_where"),
        receiver: MethodReceiver::Class,
        params: Vec::new(),
        body,
        signature: Some(crate::lower::model_to_library::fn_sig(vec![], hash_ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(model.name.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// `_default_scope_where` for a [`DynamicScope`]: the block's expression,
/// read when the runtime Relation's constructor calls it, so each
/// relation keeps the values of the moment it was built. A `nil` branch
/// (the guard turned the scope off) answers `{}`, which applies nothing.
///
/// ```ruby
/// def self._default_scope_where
///   if Current.account
///     { account_id: Current.account.id }
///   else
///     {}
///   end
/// end
/// ```
pub fn synth_dynamic_default_scope_where(model: &Model, scope: &DynamicScope) -> crate::dialect::MethodDef {
    use crate::dialect::{AccessorKind, MethodDef, MethodReceiver, MethodVisibility};
    use crate::effect::EffectSet;
    use crate::span::Span;
    let hash_of = |e: &Expr| -> Option<Expr> {
        matches!(&*e.node, ExprNode::Hash { .. }).then(|| e.clone())
    };
    let hash = match &*scope.body.node {
        ExprNode::If { then_branch, else_branch, .. } => hash_of(then_branch).or_else(|| hash_of(else_branch)),
        _ => hash_of(&scope.body),
    }
    .expect("a dynamic default scope carries its condition hash");
    let mut value_ty = None::<Ty>;
    if let ExprNode::Hash { entries, .. } = &*hash.node {
        for (_, v) in entries {
            let t = v.ty.clone().unwrap_or(Ty::Untyped);
            value_ty = match value_ty {
                None => Some(t),
                Some(prev) if prev == t => Some(prev),
                Some(_) => Some(Ty::Untyped),
            };
        }
    }
    let hash_ty = Ty::Hash {
        key: std::sync::Arc::new(Ty::Sym),
        value: std::sync::Arc::new(value_ty.unwrap_or(Ty::Untyped)),
    };
    let typed_hash = |mut e: Expr| {
        if let ExprNode::Hash { kwargs, .. } = &mut *e.node {
            *kwargs = false;
        }
        e.ty = Some(hash_ty.clone());
        e
    };
    let empty = || {
        let mut e = Expr::new(Span::synthetic(), ExprNode::Hash { entries: Vec::new(), kwargs: false });
        e.ty = Some(hash_ty.clone());
        e
    };
    let branch = |b: &Expr| if is_nil(b) { empty() } else { typed_hash(b.clone()) };
    let body = match &*scope.body.node {
        ExprNode::If { cond, then_branch, else_branch } => {
            let mut e = Expr::new(
                Span::synthetic(),
                ExprNode::If { cond: cond.clone(), then_branch: branch(then_branch), else_branch: branch(else_branch) },
            );
            e.ty = Some(hash_ty.clone());
            e
        }
        _ => typed_hash(scope.body.clone()),
    };
    MethodDef {
        visibility: MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: Span::synthetic(),
        name: Symbol::from("_default_scope_where"),
        receiver: MethodReceiver::Class,
        params: Vec::new(),
        body,
        signature: Some(crate::lower::model_to_library::fn_sig(vec![], hash_ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(model.name.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}
