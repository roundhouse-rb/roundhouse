//! Static N+1 detection (#64): `missing_preload` findings over the
//! typed query chain.
//!
//! When code iterates a relation and reads a member association the
//! originating query didn't `includes`/`preload`/`eager_load`, warn,
//! naming both sites and the one-line fix. Bullet/Prosopite observe
//! this at runtime on the traffic you happened to generate; this
//! proves it from source, whole-app, pre-deploy — and it exercises
//! exactly the inference that distinguishes roundhouse: the relation
//! is typed (`Array[Status]`), the association is known from the
//! model registry (concern-declared included), and the controller→
//! view ivar channel carries the query across the procedure boundary
//! where most real N+1s live (query in the controller, iteration in
//! the template).
//!
//! Precision posture (severity is Warning, never Error):
//! - The preload set is harvested *syntactically* from the chain
//!   (`includes`/`preload`/`eager_load` collect; `where`/`order`/…
//!   preserve; named scopes recurse into their bodies, depth-bound).
//!   A chain that passes through anything unrecognized — `merge`,
//!   custom class methods, `Arel` — is **opaque**: silently skipped,
//!   never reported as "no preloads". Not-modeled ≠ absent (the
//!   diagnostics-as-ledger rule applied to this analysis's own gaps).
//! - Per iteration, single-hop only: `s.account` needing
//!   `includes(:account)`. `s.account.avatar` is a later phase.
//! - An association read on a member of a tracked relation, or on a
//!   record a finder took from one, stays the query's: `post.comments`
//!   under `includes(comments: :user)` is loaded with its `:user`.
//!   A query method on it (`post.comments.order(…)`) queries again.
//! - Cross-procedure findings require the association missing from
//!   **every** feeding action's preload set — a shared template whose
//!   `index` preloads but `search` doesn't stays silent rather than
//!   accusing the preloading path. Under-reports by design.
//! - `find_each`/`in_batches` preserve the chain (batching doesn't
//!   preload). `strict_loading`, `default_scope` preloads, and manual
//!   `Preloader` calls are not modeled; chains through them go opaque.
//! - A collection RENDER is an iteration: `render @microposts` (or
//!   `render partial: …, collection: …`) runs the partial once per
//!   member with the member bound to the partial's local, so the
//!   partial's body is walked as the block body. The Rails tutorial
//!   iterates every collection this way and nothing else.
//! - A model METHOD whose body ends in a recognizable chain
//!   (`User#feed` → `Micropost.where(…).includes(:user, …)`) is
//!   harvested like a scope, so `current_user.feed` carries its
//!   preloads; a method whose tail is anything else stays opaque.
//! - Active Storage: `micropost.image` needs `image_attachment`
//!   preloaded (`includes(image_attachment: :blob)` or
//!   `with_attached_image`) — the attachment is an association under
//!   another name, and the read is `attached?`/`variant` per row.

use std::collections::{BTreeMap, BTreeSet};
use crate::det::HashMap;

use crate::app::App;
use crate::diagnostic::{Diagnostic, DiagnosticKind, Severity};
use crate::dialect::{ModelBodyItem, Scope};
use crate::expr::{Expr, ExprNode, LValue, Literal, OpAssignOp};
use crate::ident::{ClassId, Symbol};
use crate::span::Span;
use crate::ty::Ty;

/// Preloaded associations, each with the ones preloaded under it
/// (`includes(a: [:b, { c: :d }])`).
#[derive(Clone, Debug, Default, PartialEq)]
struct Preloads(BTreeMap<Symbol, Preloads>);

impl Preloads {
    fn contains(&self, name: &Symbol) -> bool {
        self.0.contains_key(name)
    }

    fn under(&self, name: &Symbol) -> Preloads {
        self.0.get(name).cloned().unwrap_or_default()
    }

    fn insert(&mut self, name: Symbol) {
        self.0.entry(name).or_default();
    }

    fn merge(&mut self, other: &Preloads) {
        for (name, nested) in &other.0 {
            self.0.entry(name.clone()).or_default().merge(nested);
        }
    }

    fn intersect(&mut self, other: &Preloads) {
        self.0.retain(|name, nested| {
            other.0.get(name).map(|theirs| nested.intersect(theirs)).is_some()
        });
    }
}

/// Where a relation is an association read off a tracked record.
#[derive(Clone, Debug, PartialEq)]
struct Reader {
    /// The associations from the query's model down to this one.
    path: Vec<Symbol>,
    /// The read, which is the query once a query method is sent to it.
    span: Span,
    /// The inverse `belongs_to`, set whether loaded or queried again.
    inverse: Option<Symbol>,
}

/// What we know about the relation an expression evaluates to.
#[derive(Clone, Debug, PartialEq)]
enum ChainInfo {
    /// The chain was fully recognized: these associations are
    /// preloaded (explicitly, or implicitly — see
    /// [`inverse_of_owner`]), and the query originates at `origin`.
    Known { preloads: Preloads, origin: Span, reader: Option<Reader> },
    /// The chain passed through something this pass doesn't model —
    /// no claim can be made either way.
    Opaque,
}

impl ChainInfo {
    fn query(preloads: Preloads, origin: Span) -> Self {
        ChainInfo::Known { preloads, origin, reader: None }
    }

    /// The relation a query method answers: a loaded association is
    /// queried again, without what was preloaded under it.
    fn requeried(self) -> Self {
        match self {
            ChainInfo::Known { reader: Some(Reader { span, inverse, .. }), .. } => {
                let mut preloads = Preloads::default();
                preloads.0.extend(inverse.map(|name| (name, Preloads::default())));
                ChainInfo::query(preloads, span)
            }
            other => other,
        }
    }
}

/// One record of a tracked relation, and what was preloaded on it.
#[derive(Clone, Debug, PartialEq)]
struct Member {
    preloads: Preloads,
    origin: Span,
    path: Vec<Symbol>,
    /// Bound per row. A single record's own association read is one
    /// query, so only what its query preloaded is held against it.
    per_row: bool,
}

/// The tracked names of one body. An ivar and a local may share a name.
#[derive(Clone, Debug, Default, PartialEq)]
struct Env {
    relations: HashMap<Slot, ChainInfo>,
    members: HashMap<Slot, Member>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Slot {
    Ivar(Symbol),
    Local(Symbol),
}

impl Env {
    fn remove(&mut self, slot: &Slot) {
        self.relations.remove(slot);
        self.members.remove(slot);
    }

    fn bind(&mut self, slot: Slot, bound: Bound) {
        self.remove(&slot);
        match bound {
            Bound::Relation(info) => {
                self.relations.insert(slot, info);
            }
            Bound::Member(member) => {
                self.members.insert(slot, member);
            }
            Bound::Untracked => {}
        }
    }
}

/// What a value gives the name it is assigned to.
enum Bound {
    Relation(ChainInfo),
    Member(Member),
    Untracked,
}

/// Per-model surface the detector consults: association names (own +
/// concern-folded) and scope bodies (own + concern-folded) for the
/// chain harvest.
struct ModelIndex<'a> {
    assocs: HashMap<ClassId, BTreeSet<Symbol>>,
    /// The declarations behind `assocs`, for the inverse rule.
    decls: HashMap<ClassId, Vec<&'a crate::dialect::Association>>,
    scopes: HashMap<ClassId, HashMap<Symbol, &'a Scope>>,
    /// `has_one_attached :image` / `has_many_attached :files` per
    /// model: the reader name → the association Rails preloads it
    /// through (`image_attachment`, `files_attachments`).
    attachments: HashMap<ClassId, HashMap<Symbol, Symbol>>,
    /// Model methods (instance or class side) whose body ends in a
    /// recognizable chain, harvested once: `User#feed`'s preloads ride
    /// every `current_user.feed` read.
    chain_methods: HashMap<ClassId, HashMap<Symbol, ChainInfo>>,
}

impl<'a> ModelIndex<'a> {
    fn build(app: &'a App) -> Self {
        let mut assocs: HashMap<ClassId, BTreeSet<Symbol>> = HashMap::default();
        let mut decls: HashMap<ClassId, Vec<&'a crate::dialect::Association>> = HashMap::default();
        let mut scopes: HashMap<ClassId, HashMap<Symbol, &'a Scope>> = HashMap::default();
        let mut attachments: HashMap<ClassId, HashMap<Symbol, Symbol>> = HashMap::default();
        let concern_items = &app.concern_model_items;
        for model in &app.models {
            let a = assocs.entry(model.name.clone()).or_default();
            let d = decls.entry(model.name.clone()).or_default();
            let s = scopes.entry(model.name.clone()).or_default();
            let at = attachments.entry(model.name.clone()).or_default();
            let mut fold = |items: &'a [ModelBodyItem]| {
                for item in items {
                    match item {
                        ModelBodyItem::Association { assoc, .. } => {
                            a.insert(assoc.name().clone());
                            d.push(assoc);
                        }
                        ModelBodyItem::Scope { scope, .. } => {
                            s.insert(scope.name.clone(), scope);
                        }
                        ModelBodyItem::Unknown { expr, .. } => {
                            if let Some((attr, key)) = attached_decl(expr) {
                                at.insert(attr, key);
                            }
                        }
                        _ => {}
                    }
                }
            };
            fold(&model.body);
            for module in super::model_includes(model) {
                if let Some(items) = concern_items.get(&module) {
                    fold(items);
                }
            }
        }
        let mut index =
            ModelIndex { assocs, decls, scopes, attachments, chain_methods: HashMap::default() };
        // Second pass: methods whose tail is a chain, harvested against
        // the associations/scopes just indexed. A method body binds no
        // env of its own here (locals feeding the tail — the tutorial's
        // `following_ids = "…"; Micropost.where(…)` — are SQL strings,
        // not chains).
        let mut chain_methods: HashMap<ClassId, HashMap<Symbol, ChainInfo>> = HashMap::default();
        for model in &app.models {
            for method in model.methods() {
                let tail = body_tail(&method.body);
                if let info @ ChainInfo::Known { .. } =
                    harvest_chain(tail, &index, &Env::default(), 0)
                {
                    chain_methods
                        .entry(model.name.clone())
                        .or_default()
                        .insert(method.name.clone(), info);
                }
            }
        }
        index.chain_methods = chain_methods;
        index
    }

    fn is_model(&self, id: &ClassId) -> bool {
        self.assocs.contains_key(id)
    }

    /// Rails' automatic `inverse_of`: records loaded through
    /// `owner.<has_many>` answer the inverse `belongs_to` with the
    /// already-loaded owner, no query — so `micropost.user` inside
    /// `render @user.microposts` is not an N+1, and reporting it would
    /// be the first thing a Rails reader disproves. Detected the way
    /// Rails does (`automatic_inverse_of`): a plain `has_many` (no
    /// `through:`, no scope) whose target declares a `belongs_to` back
    /// to the owner's class on the same foreign key. Returns that
    /// association's name as an implicit preload; empty otherwise.
    fn inverse_of_owner(&self, owner: &ClassId, assoc: &Symbol) -> Option<Symbol> {
        use crate::dialect::Association;
        let decl = self.decls.get(owner)?.iter().find(|a| a.name() == assoc)?;
        let Association::HasMany { target, foreign_key, through: None, scope: None, .. } = decl
        else {
            return None;
        };
        // A keyed association (`primary_key:`) is not matched on the
        // owner's id, so the loaded owner is not the inverse's record.
        if crate::lower::assoc_primary_key::custom_primary_key(decl).is_some() {
            return None;
        }
        self.decls.get(target)?.iter().find_map(|a| match a {
            Association::BelongsTo { name, target: t, foreign_key: fk, polymorphic: false, .. }
                if t == owner && fk == foreign_key =>
            {
                Some(name.clone())
            }
            _ => None,
        })
    }

    /// Is `method`, sent to `member.<assoc>`, a query that preloading
    /// cannot serve? A [`SQL_TAILS`] entry, or a scope of the
    /// association's target model (`column.cards.active`).
    fn is_sql_tail(&self, owner: &ClassId, assoc: &Symbol, method: &Symbol) -> bool {
        use crate::dialect::Association;
        if SQL_TAILS.contains(&method.as_str()) {
            return true;
        }
        let Some(decl) = self.decls.get(owner).and_then(|d| d.iter().find(|a| a.name() == assoc))
        else {
            return false;
        };
        let target = match decl {
            Association::HasMany { target, .. }
            | Association::HasAndBelongsToMany { target, .. } => target,
            _ => return false,
        };
        self.scopes.get(target).is_some_and(|s| s.contains_key(method))
    }

    /// Every per-member read this pass checks on `model`, mapped to the
    /// preload key that satisfies it: an association to itself, an
    /// attachment reader to its `<attr>_attachment(s)` association.
    fn read_keys(&self, model: &ClassId) -> Option<HashMap<Symbol, Symbol>> {
        let assocs = self.assocs.get(model)?;
        let mut out: HashMap<Symbol, Symbol> =
            assocs.iter().map(|a| (a.clone(), a.clone())).collect();
        if let Some(at) = self.attachments.get(model) {
            for (attr, key) in at {
                out.insert(attr.clone(), key.clone());
            }
        }
        Some(out)
    }
}

/// Block-taking enumerators whose block parameter binds one member of
/// the receiver collection. Deliberately the common-iteration core;
/// a miss here only under-reports.
const ITERATORS: &[&str] = &[
    "each", "map", "flat_map", "collect", "select", "filter", "reject", "find", "detect",
    "any?", "all?", "none?", "sum", "min_by", "max_by", "sort_by", "group_by", "index_by",
    "each_with_index", "each_with_object", "partition", "find_each", "count", "take_while",
    "drop_while",
];

/// Chain links that preserve the relation (and its preload set)
/// unchanged. Anything not listed here, not a preloader, and not a
/// recognized scope makes the chain opaque.
const PRESERVERS: &[&str] = &[
    "where", "not", "order", "reorder", "limit", "offset", "joins", "left_joins",
    "left_outer_joins", "references", "distinct", "group", "having", "all", "unscope",
    "rewhere", "in_order_of", "readonly", "strict_loading", "in_batches", "with_discarded", "kept",
    "page", "per", "paginate",
];

/// Methods that load one record, with its query's preloads.
const FINDERS: &[&str] = &[
    "find", "find_by", "find_by!", "find_sole_by", "first", "first!", "last", "last!", "take",
    "take!", "sole",
];

const PRELOADERS: &[&str] = &["includes", "preload", "eager_load"];

/// Methods on a loaded collection that go back to SQL anyway:
/// `product.subscribers.count` runs `SELECT COUNT(*)` per row whether
/// or not `:subscribers` was preloaded (`size`/`length`/`any?` read
/// the loaded target; `count` never does). A read under one of these
/// is still an N+1, but `.includes` is not its fix, and a message
/// that says so is worse than none — the reader who knows Rails stops
/// trusting the rest. Not here: `first`/`last`/`take`, `any?`/`empty?`,
/// `size`/`length`, which read the loaded target when there is one.
const SQL_TAILS: &[&str] = &[
    "count", "sum", "minimum", "maximum", "average", "calculate", "pluck", "pick", "ids",
    "exists?", "where", "not", "order", "reorder", "in_order_of", "limit", "offset", "group", "distinct",
    "find", "find_by", "find_by!", "select", "joins", "left_joins",
];

/// `has_one_attached :image` → (`image`, `image_attachment`);
/// `has_many_attached :files` → (`files`, `files_attachments`) — the
/// reader and the association Rails' `with_attached_<attr>` preloads.
fn attached_decl(expr: &Expr) -> Option<(Symbol, Symbol)> {
    let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { return None };
    let [arg] = args.as_slice() else { return None };
    let ExprNode::Lit { value: Literal::Sym { value: attr } } = &*arg.node else { return None };
    let key = match method.as_str() {
        "has_one_attached" => crate::lower::attached::attachment_assoc_name(attr),
        "has_many_attached" => Symbol::from(format!("{}_attachments", attr.as_str())),
        _ => return None,
    };
    Some((attr.clone(), key))
}

/// A body's value: the last expression of a `Seq`, through `Return`.
fn body_tail(body: &Expr) -> &Expr {
    match &*body.node {
        ExprNode::Seq { exprs } => exprs.last().map(body_tail).unwrap_or(body),
        ExprNode::Return { value } => body_tail(value),
        _ => body,
    }
}

/// The coverage triple's raw counts (#64: "checked N chains, M
/// findings, K unverifiable" — a clean report is only actionable with
/// its denominator). `iteration_sites` = block-iterations seen over a
/// model-typed collection; each either resolved to a `known` chain
/// (checked) or an `opaque` one (unverifiable — no claim made).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PreloadCoverage {
    pub iteration_sites: usize,
    pub known_chains: usize,
    pub opaque_chains: usize,
    pub findings: usize,
}

/// Entry point — called from [`super::diagnose_with_coverage`] (the
/// findings ride the diagnostics ledger, the coverage triple rides the
/// report skins) and from `ide::traceroute` (findings annotate the hop
/// containing the access site). Emits one Warning per (iteration site,
/// association) with both spans on the finding: anchored at the access
/// site, naming the query site in the message.
pub fn missing_preload_report(app: &App) -> (Vec<Diagnostic>, PreloadCoverage) {
    let index = ModelIndex::build(app);
    let mut walk = Walk::new(app, &index);

    // Same-procedure: controller actions, model methods/scopes — the
    // local env threads ivar/local assignments walked in order, so
    // `@statuses = Status.recent; @statuses.each {…}` resolves within
    // one body.
    for controller in &app.controllers {
        // Ivars are request-wide state: `before_action :set_requests`
        // binds the @requests an action then iterates. Seed every
        // action's env with the controller-wide union (an ivar bound
        // to different chains in different methods drops — ambiguous).
        let base_env = controller_ivar_env(controller, &index);
        for action in controller.actions() {
            let mut env = base_env.clone();
            walk.body(&action.body, &mut env);
        }
    }
    for model in &app.models {
        for method in model.methods() {
            walk.body(&method.body, &mut Env::default());
        }
    }

    // Cross-procedure: each view's ivar env is the intersection of
    // what its feeding actions bound — a finding requires the preload
    // missing from every feeder (see module docs). Partials inherit
    // their renderers' envs the same way (a partial renders in its
    // parent's view context and reads its ivars).
    let view_envs = build_view_envs(app, &index);
    // A record a render passes to a partial is only known once the
    // renderer is walked, so views are walked again while that changes.
    let mut passed: PassedRecords = HashMap::default();
    let mut views = Walk::new(app, &index);
    for _ in 0..4 {
        views = Walk::new(app, &index);
        for view in &app.views {
            let mut env = view_envs.get(&view.name).cloned().unwrap_or_default();
            for (local, member) in passed.get(&view.name).into_iter().flatten() {
                env.members.insert(Slot::Local(local.clone()), member.clone());
            }
            views.view = Some(&view.name);
            views.body(&view.body, &mut env);
        }
        if views.passed == passed {
            break;
        }
        passed = std::mem::take(&mut views.passed);
    }
    let Walk { mut out, mut cov, .. } = walk;
    out.append(&mut views.out);
    cov.iteration_sites += views.cov.iteration_sites;
    cov.known_chains += views.cov.known_chains;
    cov.opaque_chains += views.cov.opaque_chains;

    // A chain expression re-walked through nested Seq/If wrappers can
    // fire twice at one site; collapse exact duplicates.
    out.sort_by_key(|d| (d.span.file.0, d.span.start, d.message.clone()));
    out.dedup_by(|a, b| a.span == b.span && a.message == b.message);
    cov.findings = out.len();
    (out, cov)
}

/// The instance-typed model class of `M` / `M?`.
fn instance_model(ty: Option<&Ty>) -> Option<&ClassId> {
    let ty = match ty? {
        Ty::Union { variants } => variants.iter().find(|v| !matches!(v, Ty::Nil))?,
        other => other,
    };
    match ty {
        Ty::Class { id, .. } => Some(id),
        _ => None,
    }
}

/// The relation-typed element class of `Relation[M]` / `Array[M]`
/// (and their nilable forms).
///
/// Both spellings reach here: a lazy chain is `Relation { of }`, and a
/// materialized collection — `to_a`, an association read, a scope the
/// seed classifier could not recognize — is `Array[M]`. An N+1 is the
/// same defect either way (iterate a collection of `M`, touch an
/// association per element), so both answer with the element class.
fn relation_elem(ty: Option<&Ty>) -> Option<&ClassId> {
    let ty = match ty? {
        Ty::Union { variants } => variants.iter().find(|v| !matches!(v, Ty::Nil))?,
        other => other,
    };
    match ty {
        Ty::Relation { of } => Some(of),
        Ty::Array { elem } => match elem.as_ref() {
            Ty::Class { id, .. } => Some(id),
            _ => None,
        },
        _ => None,
    }
}

/// Harvest the preload set of a query-chain expression. `Some(Known)`
/// only when every link is recognized down to a model-class (or
/// typed-association) base.
fn harvest_chain(
    expr: &Expr,
    index: &ModelIndex,
    env: &Env,
    depth: u32,
) -> ChainInfo {
    if depth > 6 {
        return ChainInfo::Opaque;
    }
    match &*expr.node {
        // Chain base: the model class itself (`Status`).
        ExprNode::Const { path } => {
            let joined = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
            if index.is_model(&ClassId(Symbol::from(joined))) {
                ChainInfo::query(Preloads::default(), expr.span)
            } else {
                ChainInfo::Opaque
            }
        }
        // A local/ivar the walked body previously bound to a known chain.
        ExprNode::Var { .. } | ExprNode::Ivar { .. } => {
            slot_of(expr).and_then(|s| env.relations.get(&s).cloned()).unwrap_or(ChainInfo::Opaque)
        }
        ExprNode::Send { recv, method, args, .. } => {
            let m = method.as_str();
            if PRELOADERS.contains(&m) {
                let Some(recv) = recv else { return ChainInfo::Opaque };
                match harvest_chain(recv, index, env, depth + 1).requeried() {
                    ChainInfo::Known { mut preloads, origin, reader } => {
                        if !collect_preload_args(args, &mut preloads) {
                            return ChainInfo::Opaque;
                        }
                        ChainInfo::Known { preloads, origin, reader }
                    }
                    ChainInfo::Opaque => ChainInfo::Opaque,
                }
            } else if PRESERVERS.contains(&m) {
                let Some(recv) = recv else { return ChainInfo::Opaque };
                let info = harvest_chain(recv, index, env, depth + 1);
                // A loaded association is batched from memory.
                if m == "in_batches" { info } else { info.requeried() }
            } else if let Some(recv) = recv {
                // Association read on a typed model instance starts a
                // fresh chain (`@event.severed_relationships.…`,
                // `current_user.webauthn_credentials.each`).
                if let Some(owner) = instance_model(recv.ty.as_ref()) {
                    if index.assocs.get(owner).is_some_and(|a| a.contains(method)) {
                        return association_chain(expr, recv, owner, method, index, env, depth);
                    }
                    // A model method whose body is a chain
                    // (`current_user.feed`) — its preloads and origin
                    // are the method's.
                    if let Some(info) =
                        index.chain_methods.get(owner).and_then(|m| m.get(method))
                    {
                        return info.clone();
                    }
                }
                // Named scope on a chain that bottoms at model M: fold
                // the scope body's own preloads in (its implicit-self
                // base contributes nothing) and keep walking.
                let base = harvest_chain(recv, index, env, depth + 1).requeried();
                let ChainInfo::Known { mut preloads, origin, .. } = base else {
                    return ChainInfo::Opaque;
                };
                let Some(model) = chain_model(recv, index) else { return ChainInfo::Opaque };
                // `with_attached_<attr>` — the scope Active Storage's
                // macro declares: `includes(<attr>_attachment: :blob)`.
                if let Some(attr) = m.strip_prefix("with_attached_") {
                    if let Some(key) = index
                        .attachments
                        .get(&model)
                        .and_then(|at| at.get(&Symbol::from(attr)))
                    {
                        preloads.insert(key.clone());
                        return ChainInfo::query(preloads, origin);
                    }
                }
                // A class-side chain method (`Model.visible_to(user)`)
                // contributes its own preloads like a scope.
                if let Some(ChainInfo::Known { preloads: theirs, .. }) =
                    index.chain_methods.get(&model).and_then(|c| c.get(&Symbol::from(m)))
                {
                    preloads.merge(theirs);
                    return ChainInfo::query(preloads, origin);
                }
                if let Some(scope) = index.scopes.get(&model).and_then(|s| s.get(&Symbol::from(m)))
                {
                    match harvest_scope_body(&scope.body, index, depth + 1) {
                        Some(scope_preloads) => {
                            preloads.merge(&scope_preloads);
                            ChainInfo::query(preloads, origin)
                        }
                        None => ChainInfo::Opaque,
                    }
                } else if index
                    .assocs
                    .get(&model)
                    .is_some_and(|a| a.contains(&Symbol::from(m)))
                {
                    // Association read as a new chain base
                    // (`@account.statuses.includes(…)` walks through
                    // here when `statuses` is the recv of `includes`).
                    ChainInfo::query(Preloads::default(), expr.span)
                } else {
                    ChainInfo::Opaque
                }
            } else {
                ChainInfo::Opaque
            }
        }
        _ => ChainInfo::Opaque,
    }
}

/// The relation `recv.<assoc>` answers, `recv` being an `owner`.
fn association_chain(
    expr: &Expr,
    recv: &Expr,
    owner: &ClassId,
    assoc: &Symbol,
    index: &ModelIndex,
    env: &Env,
    depth: u32,
) -> ChainInfo {
    let inverse = index.inverse_of_owner(owner, assoc);
    let mut preloads = Preloads::default();
    preloads.0.extend(inverse.clone().map(|name| (name, Preloads::default())));
    match harvest_member(recv, index, env, depth + 1) {
        Some(member) if member.per_row || member.preloads.contains(assoc) => {
            preloads.merge(&member.preloads.under(assoc));
            let mut path = member.path;
            path.push(assoc.clone());
            ChainInfo::Known {
                preloads,
                origin: member.origin,
                reader: Some(Reader { path, span: expr.span, inverse }),
            }
        }
        _ => ChainInfo::query(preloads, expr.span),
    }
}

/// The tracked record an expression evaluates to: a bound name, a
/// singular association of one, or the record a finder takes from a
/// recognized chain (`Post.includes(:user).find(id)`).
fn harvest_member(expr: &Expr, index: &ModelIndex, env: &Env, depth: u32) -> Option<Member> {
    if depth > 6 {
        return None;
    }
    if let Some(member) = slot_of(expr).and_then(|s| env.members.get(&s)) {
        return Some(member.clone());
    }
    let ExprNode::Send { recv: Some(recv), method, block: None, .. } = &*expr.node else {
        return None;
    };
    instance_model(expr.ty.as_ref())?;
    if let Some(owner) = instance_model(recv.ty.as_ref()) {
        if !index.assocs.get(owner).is_some_and(|a| a.contains(method)) {
            return None;
        }
        let mut member = harvest_member(recv, index, env, depth + 1)?;
        if !member.per_row && !member.preloads.contains(method) {
            return None;
        }
        member.preloads = member.preloads.under(method);
        member.path.push(method.clone());
        return Some(member);
    }
    if !FINDERS.contains(&method.as_str()) {
        return None;
    }
    match harvest_chain(recv, index, env, depth + 1) {
        ChainInfo::Known { preloads, origin, reader: None } => {
            Some(Member { preloads, origin, path: Vec::new(), per_row: false })
        }
        _ => None,
    }
}

/// The name an expression reads. A partial's local is a bare send:
/// Prism sees an unbound bareword.
fn slot_of(expr: &Expr) -> Option<Slot> {
    match &*expr.node {
        ExprNode::Ivar { name } => Some(Slot::Ivar(name.clone())),
        ExprNode::Var { name, .. } => Some(Slot::Local(name.clone())),
        ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
            Some(Slot::Local(method.clone()))
        }
        _ => None,
    }
}

fn harvest_bound(value: &Expr, index: &ModelIndex, env: &Env) -> Bound {
    if let info @ ChainInfo::Known { .. } = harvest_chain(value, index, env, 0) {
        return Bound::Relation(info);
    }
    harvest_member(value, index, env, 0).map_or(Bound::Untracked, Bound::Member)
}

/// Record what an assignment binds its names to; a name bound to
/// anything untracked loses its earlier binding.
fn bind_assignment(expr: &Expr, index: &ModelIndex, env: &mut Env) {
    let slot = |target: &LValue| match target {
        LValue::Ivar { name } => Some(Slot::Ivar(name.clone())),
        LValue::Var { name, .. } => Some(Slot::Local(name.clone())),
        _ => None,
    };
    match &*expr.node {
        ExprNode::Assign { target, value } => {
            if let Some(slot) = slot(target) {
                let bound = harvest_bound(value, index, env);
                env.bind(slot, bound);
            }
        }
        ExprNode::OpAssign { target, op, value } => {
            let Some(slot) = slot(target) else { return };
            // A relation is truthy, so `||=` keeps the one there is.
            if *op == OpAssignOp::OrOr && env.relations.contains_key(&slot) {
                return;
            }
            let bound = match op {
                OpAssignOp::OrOr | OpAssignOp::AndAnd => harvest_bound(value, index, env),
                _ => Bound::Untracked,
            };
            env.bind(slot, bound);
        }
        ExprNode::MultiAssign { targets, value } => {
            // Every element is read before any name is bound.
            let bounds: Vec<Bound> =
                (0..targets.len()).map(|i| harvest_element(value, i, index, env)).collect();
            for (target, bound) in targets.iter().zip(bounds) {
                if let Some(slot) = slot(target) {
                    env.bind(slot, bound);
                }
            }
        }
        _ => {}
    }
}

/// Element `i` of a multiple assignment's right-hand side.
fn harvest_element(value: &Expr, i: usize, index: &ModelIndex, env: &Env) -> Bound {
    let element = match &*value.node {
        ExprNode::Array { elements, .. }
            if !elements.iter().any(|e| matches!(&*e.node, ExprNode::Splat { .. })) =>
        {
            elements.get(i)
        }
        // `@pagy, @posts = pagy(scope)`: the typer gives the call a
        // tuple only where it is the gem's, whose records are the scope's.
        ExprNode::Send { recv: None, method, args, .. }
            if i == 1 && method.as_str() == "pagy" && matches!(value.ty, Some(Ty::Tuple { .. })) =>
        {
            args.first()
        }
        _ => None,
    };
    element.map_or(Bound::Untracked, |e| harvest_bound(e, index, env))
}

/// The model class a recognized chain bottoms out at, for scope-name
/// resolution. Mirrors `harvest_chain`'s link set; `None` when the
/// base isn't a model class or typed association.
fn chain_model(expr: &Expr, index: &ModelIndex) -> Option<ClassId> {
    match &*expr.node {
        ExprNode::Const { path } => {
            let joined = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
            let id = ClassId(Symbol::from(joined));
            index.is_model(&id).then_some(id)
        }
        ExprNode::Send { recv, method, .. } => {
            let m = method.as_str();
            if PRELOADERS.contains(&m) || PRESERVERS.contains(&m) {
                return chain_model(recv.as_ref()?, index);
            }
            let inner = chain_model(recv.as_ref()?, index)?;
            if index.scopes.get(&inner).is_some_and(|s| s.contains_key(&Symbol::from(m)))
                || m.starts_with("with_attached_")
                || index.chain_methods.get(&inner).is_some_and(|c| c.contains_key(&Symbol::from(m)))
            {
                return Some(inner); // scopes return the same relation class
            }
            None
        }
        ExprNode::Var { .. } | ExprNode::Ivar { .. } => {
            // Typed binding: the element class rides the type.
            relation_elem(expr.ty.as_ref()).cloned()
        }
        _ => None,
    }
}

/// Preloads contributed by a scope body (`scope :with_account, -> {
/// includes(:account) }`). The body is a chain over implicit self;
/// `None` when it passes through anything unrecognized.
fn harvest_scope_body(body: &Expr, _index: &ModelIndex, depth: u32) -> Option<Preloads> {
    if depth > 6 {
        return None;
    }
    let body = match &*body.node {
        ExprNode::Lambda { body, .. } => body,
        _ => body,
    };
    let mut preloads = Preloads::default();
    let mut cur = body;
    loop {
        match &*cur.node {
            ExprNode::Send { recv, method, args, .. } => {
                let m = method.as_str();
                if PRELOADERS.contains(&m) {
                    if !collect_preload_args(args, &mut preloads) {
                        return None;
                    }
                } else if !PRESERVERS.contains(&m) {
                    return None; // scope chains through something unmodeled
                }
                match recv {
                    Some(r) => cur = r,
                    None => return Some(preloads), // implicit-self base
                }
            }
            _ => return None,
        }
    }
}

/// `includes(:account)`, `includes(:account, :media)`,
/// `includes(account: [:avatar, { roles: :user }])`, `includes([:a, :b])`,
/// with strings for symbols. False when an argument is none of these.
fn collect_preload_args(args: &[Expr], out: &mut Preloads) -> bool {
    let name = |e: &Expr| match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(Symbol::from(value.as_str())),
        _ => None,
    };
    args.iter().all(|arg| match &*arg.node {
        ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| {
            name(k).is_some_and(|k| {
                collect_preload_args(std::slice::from_ref(v), out.0.entry(k).or_default())
            })
        }),
        ExprNode::Array { elements, .. } => collect_preload_args(elements, out),
        _ => name(arg).map(|n| out.insert(n)).is_some(),
    })
}

/// Partial view name → local → the record its renders pass.
type PassedRecords = HashMap<Symbol, HashMap<Symbol, Member>>;

/// One walk over bodies, with what it found.
struct Walk<'a> {
    app: &'a App,
    index: &'a ModelIndex<'a>,
    view: Option<&'a Symbol>,
    out: Vec<Diagnostic>,
    cov: PreloadCoverage,
    passed: PassedRecords,
}

impl<'a> Walk<'a> {
    fn new(app: &'a App, index: &'a ModelIndex<'a>) -> Self {
        Walk {
            app,
            index,
            view: None,
            out: Vec::new(),
            cov: PreloadCoverage::default(),
            passed: HashMap::default(),
        }
    }

    /// Walk one body in evaluation order, threading `env` through
    /// assignments and reporting missing preloads at iteration sites.
    fn body(&mut self, expr: &Expr, env: &mut Env) {
        match &*expr.node {
            ExprNode::Assign { .. } | ExprNode::OpAssign { .. } | ExprNode::MultiAssign { .. } => {
                expr.node.for_each_child(&mut |c| self.body(c, env));
                bind_assignment(expr, self.index, env);
            }
            ExprNode::Lambda { .. } => self.block(expr, None, env),
            ExprNode::Send { recv, method, block, args, .. } => {
                if let Some(r) = recv {
                    self.body(r, env);
                }
                for a in args {
                    self.body(a, env);
                }
                if let Some(b) = block {
                    let mut row = None;
                    if let Some(r) = recv
                        && ITERATORS.contains(&method.as_str())
                        && let ExprNode::Lambda { params, body, .. } = &*b.node
                        && let Some(member) = params.first()
                    {
                        self.check_members(r, body, member, "iterating", env);
                        row = row_of(r, self.index, env);
                    }
                    self.block(b, row, env);
                }
                // A collection render is an iteration whose block is the
                // partial's body and whose block parameter is the partial's
                // local: `render @microposts` runs `_micropost` once per
                // member.
                if recv.is_none() && method.as_str() == "render" {
                    if let Some((coll, partial, local)) = collection_render(args, self.view) {
                        if let Some(pv) = self.app.views.iter().find(|v| v.name == partial) {
                            self.check_members(coll, &pv.body, &local, "rendering", env);
                        }
                        if let Some(member) = row_of(coll, self.index, env) {
                            self.pass(partial, local, member);
                        }
                    }
                    for (partial, local, value) in rendered_records(args, self.view) {
                        if let Some(member) = harvest_member(value, self.index, env, 0) {
                            self.pass(partial, local, member);
                        }
                    }
                }
            }
            _ => expr.node.for_each_child(&mut |c| self.body(c, env)),
        }
    }

    /// A block, whose parameters hide the outer names for its body only.
    /// `row` is what the first one holds, when the block iterates a
    /// tracked relation.
    fn block(&mut self, expr: &Expr, row: Option<Member>, env: &mut Env) {
        let ExprNode::Lambda { params, extra_params, rest_param, block_locals, .. } = &*expr.node
        else {
            return self.body(expr, env);
        };
        let hidden: Vec<Slot> = params
            .iter()
            .chain(extra_params.iter().map(|p| &p.name))
            .chain(rest_param)
            .chain(block_locals)
            .map(|n| Slot::Local(n.clone()))
            .collect();
        let outer: Vec<_> =
            hidden.iter().map(|s| (env.relations.remove(s), env.members.remove(s))).collect();
        if let (Some(member), Some(slot)) = (row, hidden.first()) {
            env.members.insert(slot.clone(), member);
        }
        expr.node.for_each_child(&mut |c| self.body(c, env));
        for (slot, (relation, member)) in hidden.into_iter().zip(outer) {
            env.remove(&slot);
            env.relations.extend(relation.map(|r| (slot.clone(), r)));
            env.members.extend(member.map(|m| (slot, m)));
        }
    }

    /// A partial's local holds what any of its renders passes. A read
    /// is reported only where none of their queries preloads it.
    fn pass(&mut self, partial: Symbol, local: Symbol, member: Member) {
        match self.passed.entry(partial).or_default().entry(local) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(member);
            }
            std::collections::hash_map::Entry::Occupied(mut slot) => {
                let mut member = member;
                let known = slot.get_mut();
                if member.per_row && !known.per_row {
                    std::mem::swap(known, &mut member);
                }
                known.preloads.merge(&member.preloads);
            }
        }
    }
}

/// One record of the relation `recv` evaluates to.
fn row_of(recv: &Expr, index: &ModelIndex, env: &Env) -> Option<Member> {
    match harvest_chain(recv, index, env, 0) {
        ChainInfo::Known { preloads, origin, reader } => Some(Member {
            preloads,
            origin,
            path: reader.map(|r| r.path).unwrap_or_default(),
            per_row: true,
        }),
        ChainInfo::Opaque => None,
    }
}

/// The partial, local and value of each record a render passes:
/// `render post`, `render "post", post: post` or
/// `render partial: "post", locals: { post: post }`.
fn rendered_records<'e>(args: &'e [Expr], view: Option<&Symbol>) -> Vec<(Symbol, Symbol, &'e Expr)> {
    let Some(first) = args.first() else { return Vec::new() };
    let option = |hash: &'e Expr, name: &str| match &*hash.node {
        ExprNode::Hash { entries, .. } => entries.iter().find_map(|(k, v)| match &*k.node {
            ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == name => Some(v),
            _ => None,
        }),
        _ => None,
    };
    let (name, locals) = match &*first.node {
        ExprNode::Lit { .. } => (Some(first), args.get(1)),
        ExprNode::Hash { .. } => (option(first, "partial"), option(first, "locals")),
        _ => {
            return instance_model(first.ty.as_ref())
                .and(first.ty.as_ref())
                .and_then(super::render::partial_from_receiver_type)
                .map(|(partial, local, _)| (Symbol::from(partial), Symbol::from(local), first))
                .into_iter()
                .collect();
        }
    };
    let (Some(ExprNode::Lit { value: Literal::Str { value: name } }), Some(locals), Some(view)) =
        (name.map(|n| &*n.node), locals, view)
    else {
        return Vec::new();
    };
    let ExprNode::Hash { entries, .. } = &*locals.node else { return Vec::new() };
    let partial = Symbol::from(super::render::resolve_partial_path(name, view));
    entries
        .iter()
        .filter_map(|(k, v)| match &*k.node {
            ExprNode::Lit { value: Literal::Sym { value } } => {
                Some((partial.clone(), value.clone(), v))
            }
            _ => None,
        })
        .collect()
}

/// The collection, partial view name and member local of a collection
/// render: `render @items` (partial and local from the element class,
/// as Rails derives them) or `render partial: "name", collection:
/// items[, as: :member]` (partial relative to the rendering view).
fn collection_render<'e>(
    args: &'e [Expr],
    view: Option<&Symbol>,
) -> Option<(&'e Expr, Symbol, Symbol)> {
    let first = args.first()?;
    if let ExprNode::Hash { entries, .. } = &*first.node {
        let mut partial: Option<String> = None;
        let mut coll: Option<&Expr> = None;
        let mut as_name: Option<Symbol> = None;
        for (k, v) in entries {
            let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else { continue };
            match key.as_str() {
                "partial" => {
                    if let ExprNode::Lit { value: Literal::Str { value } } = &*v.node {
                        partial = Some(value.clone());
                    }
                }
                "collection" => coll = Some(v),
                "as" => {
                    if let ExprNode::Lit { value: Literal::Sym { value } } = &*v.node {
                        as_name = Some(value.clone());
                    }
                }
                _ => {}
            }
        }
        let (partial, coll) = (partial?, coll?);
        let resolved = super::render::resolve_partial_path(&partial, view?);
        let local = as_name.unwrap_or_else(|| {
            Symbol::from(resolved.rsplit("/_").next().unwrap_or(&resolved))
        });
        return Some((coll, Symbol::from(resolved.as_str()), local));
    }
    // `render @items`: only the collection form is an iteration; a
    // single-record render (`render @user`) runs the partial once.
    let ty = first.ty.as_ref()?;
    ty.collection_elem()?;
    let (partial, local, _) = super::render::partial_from_receiver_type(ty)?;
    Some((first, Symbol::from(partial.as_str()), Symbol::from(local.as_str())))
}

impl Walk<'_> {
    /// One iteration site — a block iteration or a collection render:
    /// the receiver must be a typed model relation with a recognized
    /// chain; every single-hop association (or attachment) read on
    /// `member` inside `body` that isn't preloaded is a finding. `how`
    /// names the site in the message ("iterating" / "rendering").
    fn check_members(
        &mut self,
        recv: &Expr,
        body: &Expr,
        member: &Symbol,
        how: &str,
        env: &Env,
    ) {
        let (index, app) = (self.index, self.app);
        let Some(model) = relation_elem(recv.ty.as_ref()) else { return };
        let Some(keys) = index.read_keys(model) else { return };
        self.cov.iteration_sites += 1;
        let ChainInfo::Known { preloads, origin, reader } = harvest_chain(recv, index, env, 0) else {
            self.cov.opaque_chains += 1;
            return; // opaque: no claim either way
        };
        self.cov.known_chains += 1;

        let mut reads: Vec<(Symbol, Span, Option<Symbol>)> = Vec::new();
        collect_member_assoc_reads(body, member, &keys, None, &mut reads);
        for r in &mut reads {
            if r.2.as_ref().is_some_and(|q| !index.is_sql_tail(model, &r.0, q)) {
                r.2 = None;
            }
        }
        // One finding per association per shape: a `.count` and an
        // `.each` on the same association are two different fixes.
        reads.sort_by(|a, b| a.0.cmp(&b.0).then(a.2.cmp(&b.2)).then(a.1.start.cmp(&b.1.start)));
        reads.dedup_by(|a, b| a.0 == b.0 && a.2 == b.2);
        for (read, span, sql_tail) in reads {
            let key = &keys[&read];
            if preloads.contains(key) && sql_tail.is_none() {
                continue;
            }
            let nested = nest(reader.as_ref().map_or(&[], |r| r.path.as_slice()), key);
            let query_site =
                render_site(app, origin).map(|s| format!(" at {s}")).unwrap_or_default();
            let message = if let Some(q) = &sql_tail {
                // The read is a query in its own right; the preload is
                // beside the point and the honest fix is structural.
                let fix = match q.as_str() {
                    "count" => format!(
                        "read `.size` over `.includes({nested})`, or add a `counter_cache`"
                    ),
                    "exists?" => format!("read `.any?` over `.includes({nested})`"),
                    _ => "move it into a scoped association (`has_many :…, -> { … }`) and \
                          preload that, or into the query itself"
                        .to_string(),
                };
                format!(
                    "{how} this relation runs `{}.{}.{}` per row — a query that preloading \
                     {nested}{query_site} would not avoid; {fix}",
                    member.as_str(),
                    read.as_str(),
                    q.as_str(),
                )
            } else {
                let fix = if key == &read {
                    format!("`.includes({nested})`")
                } else if reader.is_some() {
                    let blob = format!("{{ {}: :blob }}", key.as_str());
                    format!("`.includes({})`", nested.replace(&format!(":{}", key.as_str()), &blob))
                } else {
                    // An attachment: Rails' own scope, or its expansion.
                    format!(
                        "`.with_attached_{}` (or `.includes({}: :blob)`)",
                        read.as_str(),
                        key.as_str()
                    )
                };
                format!(
                    "{how} this relation reads `{}.{}`, but the query{query_site} does not \
                     preload {nested} — add {fix}",
                    member.as_str(),
                    read.as_str(),
                )
            };
            self.out.push(Diagnostic {
                span,
                kind: DiagnosticKind::MissingPreload { association: key.clone(), query_span: origin },
                severity: Severity::Warning,
                message,
            });
        }
    }
}

/// `includes` arguments reaching `key` through `path`: `:user`,
/// `comments: :user`, `comments: { likes: :user }`.
fn nest(path: &[Symbol], key: &Symbol) -> String {
    let mut out = format!(":{}", key.as_str());
    for (depth, name) in path.iter().rev().enumerate() {
        out = if depth == 0 { format!("{}: {out}", name.as_str()) } else { format!("{}: {{ {out} }}", name.as_str()) };
    }
    out
}

/// `member.<read>` sends inside the body (single hop, direct receiver
/// only), for every read in `keys`. Descends everything including
/// nested blocks — a read inside a nested `map` still runs per member.
///
/// `tail` is the method the enclosing send applies to this expression
/// (`member.assoc` as the receiver of `.count`), recorded with the
/// read so the caller can tell a query from a load — a bare `sum`
/// with a block is Ruby, `sum(:column)` is SQL, and only the caller
/// has the model to say which names are scopes.
fn collect_member_assoc_reads(
    expr: &Expr,
    member: &Symbol,
    keys: &HashMap<Symbol, Symbol>,
    tail: Option<&Symbol>,
    out: &mut Vec<(Symbol, Span, Option<Symbol>)>,
) {
    if let ExprNode::Send { recv: Some(r), method, args, block, .. } = &*expr.node {
        // A block parameter reads as a `Var`; a partial's local reads
        // as a bare no-arg `Send` (Prism sees an unbound bareword and
        // ingest lifts it that way — see `ingest::expr`'s `defined?`
        // note). Same member, two spellings.
        let is_member = match &*r.node {
            ExprNode::Var { name, .. } => name == member,
            ExprNode::Send { recv: None, method: m, args, block: None, .. } => {
                m == member && args.is_empty()
            }
            _ => false,
        };
        if is_member && keys.contains_key(method) {
            out.push((method.clone(), expr.span, tail.cloned()));
        }
        // `assoc.sum { … }` / `assoc.count { … }` enumerate the loaded
        // target; only the block-less form is a query.
        let applied = if block.is_none() { Some(method) } else { None };
        collect_member_assoc_reads(r, member, keys, applied, out);
        for a in args {
            collect_member_assoc_reads(a, member, keys, None, out);
        }
        if let Some(b) = block {
            collect_member_assoc_reads(b, member, keys, None, out);
        }
        return;
    }
    expr.node.for_each_child(&mut |c| collect_member_assoc_reads(c, member, keys, None, out));
}

fn render_site(app: &App, span: Span) -> Option<String> {
    if span.is_synthetic() {
        return None;
    }
    let src = app.sources.get((span.file.0 as usize).checked_sub(1)?)?;
    let (line, _) = src.line_col(span.start);
    Some(format!("{}:{line}", src.path))
}

/// View ivar envs from the controller→view channel: for each action,
/// harvest every ivar whose assigned expression is a recognized chain
/// and key it by the action's view. Multiple feeders intersect —
/// preload set = intersection, and an ivar any feeder binds opaquely
/// drops out entirely (missing-from-ALL rule).
fn build_view_envs(
    app: &App,
    index: &ModelIndex,
) -> HashMap<Symbol, Env> {
    let mut envs: HashMap<Symbol, Env> = HashMap::default();
    let mut seen_feeders: HashMap<Symbol, u32> = HashMap::default();
    for controller in &app.controllers {
        for action in controller.actions() {
            let Some(view) = super::view_name_for_action(&controller.name, action) else {
                continue;
            };
            // Harvest this action's chain-bound ivars (walk in order so
            // locals feeding ivars resolve), layered over the
            // controller-wide env (filters bind ivars views iterate).
            let mut local = controller_ivar_env(controller, index);
            harvest_assignments(&action.body, index, &mut local);
            // A template sees the action's ivars, not its locals.
            local.relations.retain(|slot, _| matches!(slot, Slot::Ivar(_)));
            local.members.retain(|slot, _| matches!(slot, Slot::Ivar(_)));
            let n = seen_feeders.entry(view.clone()).or_insert(0);
            *n += 1;
            let entry = envs.entry(view.clone()).or_default();
            if *n == 1 {
                *entry = local;
            } else {
                intersect_env(entry, &local);
            }
        }
    }
    // Partials: a partial's env is the intersection of its renderers'
    // envs, closed over partial-renders-partial edges (bounded — the
    // render graph is shallow and a cycle would only re-intersect).
    for _ in 0..4 {
        let mut next = envs.clone();
        let mut seen: HashMap<Symbol, u32> = HashMap::default();
        for (renderer, partials) in &app.render_edges {
            let Some(renv) = envs.get(renderer) else { continue };
            for partial in partials {
                let n = seen.entry(partial.clone()).or_insert(0);
                *n += 1;
                let entry = next.entry(partial.clone()).or_default();
                if *n == 1 {
                    *entry = renv.clone();
                } else {
                    intersect_env(entry, renv);
                }
            }
        }
        if next == envs {
            break;
        }
        envs = next;
    }
    envs
}

/// Keep the ivars both envs bind to a known chain, with the
/// intersection of their preloads (the missing-from-ALL rule).
fn intersect_env(entry: &mut Env, other: &Env) {
    entry.relations.retain(|k, v| {
        let (Some(ChainInfo::Known { preloads: theirs, .. }), ChainInfo::Known { preloads, .. }) =
            (other.relations.get(k), v)
        else {
            return false;
        };
        preloads.intersect(theirs);
        true
    });
    // A record's preloads only ever silence a report, so one feeder's are enough.
    for (slot, theirs) in &other.members {
        match entry.members.get_mut(slot) {
            Some(member) => member.preloads.merge(&theirs.preloads),
            None => {
                entry.members.insert(slot.clone(), theirs.clone());
            }
        }
    }
}

/// Controller-wide ivar→chain env: the union over every method's
/// chain-bound ivars, dropping names bound inconsistently. Mirrors the
/// controller-wide ivar *type* seeding in `run_typing_passes` — same
/// Ruby semantics (ivars are shared mutable request state), applied to
/// the preload fact.
fn controller_ivar_env(controller: &crate::dialect::Controller, index: &ModelIndex) -> Env {
    fn agree<T: PartialEq>(merged: &mut HashMap<Slot, Option<T>>, local: HashMap<Slot, T>) {
        for (slot, value) in local {
            match merged.get_mut(&slot) {
                None => {
                    merged.insert(slot, Some(value));
                }
                Some(prev) if prev.as_ref() == Some(&value) => {}
                Some(prev) => *prev = None,
            }
        }
    }
    let mut relations = HashMap::default();
    let mut members = HashMap::default();
    for action in controller.actions() {
        let mut local = Env::default();
        harvest_assignments(&action.body, index, &mut local);
        agree(&mut relations, local.relations);
        agree(&mut members, local.members);
    }
    Env {
        relations: relations.into_iter().filter_map(|(k, v)| Some((k, v?))).collect(),
        members: members.into_iter().filter_map(|(k, v)| Some((k, v?))).collect(),
    }
}

/// Ivar/local chain bindings from one body, in evaluation order.
fn harvest_assignments(expr: &Expr, index: &ModelIndex, env: &mut Env) {
    expr.node.for_each_child(&mut |c| harvest_assignments(c, index, env));
    bind_assignment(expr, index, env);
}
