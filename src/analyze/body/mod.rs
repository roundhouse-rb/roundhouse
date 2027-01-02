//! Body-typer: the Rails-agnostic core of type inference.
//!
//! Given an [`Expr`] + a [`Ctx`] + a method dispatch table (a
//! `HashMap<ClassId, ClassInfo>`), walks the tree and annotates each
//! node's `ty` field. This module knows nothing about schemas,
//! controllers, `before_action` chains, or any other Rails dialect —
//! it's pure "Ruby body type inference against known signatures."
//!
//! The Rails-aware [`super::Analyzer`] pre-computes the dispatch
//! table from `App.models` and then threads a [`BodyTyper`] over each
//! method body, action body, and view body.
//!
//! Runtime-extraction code (src/runtime_src.rs) uses the same
//! [`BodyTyper`] with a simpler dispatch table (no user classes, just
//! the primitive method tables).

use crate::det::HashMap;
use rubydex::model::identity_maps::IdentityHashMap;
use rubydex::model::ids::{DeclarationId, declaration_id_from_lookup_name};

use crate::expr::{Expr, ExprNode, HashRest, LValue, Literal, MatchPattern};
use crate::ident::{ClassId, Symbol, TyVar};
use crate::ty::{Row, Ty};

/// A break in a bytes block can replace the method's String result. Nested
/// lambdas/iterators and while/until loops own their breaks independently.
// `Class[C]` is a class object that dispatch unwraps to `C`.
fn instance_shaped(ty: &Ty) -> bool {
    match ty {
        Ty::Class { id, .. } => id.0.as_str() != "Class",
        Ty::Union { variants } => variants.iter().all(|v| matches!(v, Ty::Nil) || instance_shaped(v)),
        _ => false,
    }
}

fn singleton_shaped(ty: &Ty) -> bool {
    match ty {
        Ty::Union { variants } => !variants.is_empty() && variants.iter().all(singleton_shaped),
        _ => super::singleton_of(Some(ty)).is_some(),
    }
}

/// Whether `body` raises `ActiveRecord::Rollback` outside a nested transaction, which would catch it there.
fn raises_rollback(body: &Expr) -> bool {
    match &*body.node {
        ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "raise" => matches!(
            args.first().map(|a| &*a.node),
            Some(ExprNode::Const { path })
                if path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>() == ["ActiveRecord", "Rollback"]
        ),
        ExprNode::Send { method, block: Some(_), .. } if matches!(method.as_str(), "transaction" | "with_lock") => false,
        // Not a lambda value's body: making one runs nothing; a call's attached block is walked as its child below.
        ExprNode::Lambda { .. } => false,
        ExprNode::Send { recv, args, block, .. } => {
            recv.iter().chain(args.iter()).any(raises_rollback)
                || block.as_ref().is_some_and(|b| match &*b.node {
                    ExprNode::Lambda { body, .. } => raises_rollback(body),
                    _ => raises_rollback(b),
                })
        }
        _ => {
            let mut found = false;
            body.node.for_each_child(&mut |c| found = found || raises_rollback(c));
            found
        }
    }
}

fn collect_escaping_block_exit_types(e: &Expr, out: &mut Vec<Ty>) {
    match &*e.node {
        ExprNode::Break { value } | ExprNode::Next { value } => {
            out.push(
                value
                    .as_ref()
                    .map(|v| v.ty.clone().unwrap_or(Ty::Untyped))
                    .unwrap_or(Ty::Nil),
            );
        }
        ExprNode::Lambda { .. } | ExprNode::While { .. } => {}
        _ => {
            e.node.for_each_child(&mut |child| collect_escaping_block_exit_types(child, out));
        }
    }
}

fn bytes_block_has_escaping_break(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Break { .. } => true,
        ExprNode::Lambda { .. } | ExprNode::While { .. } => false,
        _ => {
            let mut found = false;
            e.node.for_each_child(&mut |child| found |= bytes_block_has_escaping_break(child));
            found
        }
    }
}

/// A forwarded `&local` whose binding may be nil at runtime — Ruby then
/// passes no block. Bare `Nil` is handled separately as definite absence.
fn forwarded_block_may_be_nil(ty: &Ty) -> bool {
    matches!(ty, Ty::Union { variants } if variants.iter().any(|v| matches!(v, Ty::Nil)))
}

mod class_side_miss;
mod diagnostic;
mod imported_errors;
mod session_keys;
pub(crate) use session_keys::app_session_key_types;
pub(crate) use diagnostic::some_operands_take_it;
mod const_resolution;
mod lambda_local;
pub(crate) use const_resolution::{ConstResolver, ConstResolverTask, definition_index, has_ambiguous_namespace, is_core_runtime_namespace, is_core_value_constant, platform_constant_type};
pub use const_resolution::DefinitionIndex;
pub use const_resolution::PreparedConstResolver;
use const_resolution::ResolvedConstant;
mod narrowing;
mod pagy;
mod association_relation;
pub(crate) mod send;
pub(crate) use send::HashEnumerator;
pub(crate) use send::is_bigdecimal;
mod active_storage;
mod buffered_stdlib;
pub(crate) use send::{ENUMERABLE_METHODS, PARAM_VALUE, is_param_value, is_request_row};
pub(crate) use send::{creates_rows, indexed_pluck, string_answers};
#[cfg(test)]
pub(crate) use send::counted_first_last;

/// Typed constants for generated expressions without Ruby source spans.
/// The class's constants shadow the shared app registry. Source-backed
/// expressions use Rubydex declaration IDs instead of this scope.
#[derive(Clone, Default)]
pub struct ConstScope {
    own: std::sync::Arc<HashMap<Symbol, Ty>>,
    global: std::sync::Arc<HashMap<Symbol, Ty>>,
}

impl ConstScope {
    /// Just the app-wide registry.
    pub fn global(map: HashMap<Symbol, Ty>) -> Self {
        Self { own: Default::default(), global: std::sync::Arc::new(map) }
    }

    /// This scope's registry with `own` layered over it (a later entry
    /// wins, as `extend` would).
    pub fn with_own(&self, own: impl IntoIterator<Item = (Symbol, Ty)>) -> Self {
        Self { own: std::sync::Arc::new(own.into_iter().collect()), global: self.global.clone() }
    }

    pub fn get(&self, name: &Symbol) -> Option<&Ty> {
        self.own.get(name).or_else(|| self.global.get(name))
    }

    /// Only the constants this scope's class declares itself.
    pub fn get_own(&self, name: &Symbol) -> Option<&Ty> {
        self.own.get(name)
    }

    /// Only the app-wide, by-bare-name registry.
    pub fn get_global(&self, name: &Symbol) -> Option<&Ty> {
        self.global.get(name)
    }
}

const RUNTIME_MIXIN: &str = "Module mixin at run time";

/// Recursion context — what `self` is, what locals/ivars are in scope.
/// Immutable during descent; clone to enter a new scope (Let body,
/// block body, Seq walk with new ivar/local bindings).
#[derive(Clone, Default)]
pub struct Ctx {
    pub self_ty: Option<Ty>,
    /// What `self_ty` was before a self binding (`T.bind(self, T)`,
    /// `#: self as T`) replaced it for the rest of a body. Names in a
    /// declared type still resolve in the lexical namespace, not in
    /// the one `self` was bound to. `None` while nothing is bound.
    pub lexical_self: Option<Ty>,
    /// Ivar bindings observed as a `Seq` walks its statements in order.
    /// `@post = Post.find(...)` in stmt 1 lets `@post.destroy` in stmt 2
    /// dispatch correctly.
    pub ivar_bindings: HashMap<Symbol, Ty>,
    /// Local-variable bindings in the current scope: let-bound names,
    /// assignments accumulated through a `Seq`, and block parameters
    /// seeded from a receiver-aware dispatch.
    pub local_bindings: HashMap<Symbol, Ty>,
    /// Tuple aliases follow the same nested scopes as local bindings.
    pub tuple_flow: TupleFlow,
    /// Flow-sensitive boolean predicate aliases and reader-narrowed markers.
    pub pred_aliases: narrowing::PredAliases,
    /// Locals whose assigned value is proven to be a class/module object.
    /// Nominal instance types alone do not establish this identity.
    pub class_objects: crate::det::HashSet<Symbol>,
    /// Locals an `is_a?(Class)` / `is_a?(Module)` guard proved class objects of unknown identity: Module queries only (`answers_module_queries`).
    pub query_class_objects: crate::det::HashSet<Symbol>,
    /// The method's parameters no write in its body rebinds but `||=`: their type is what the call
    /// sites pass, so a `p ||= v` over one typed never nil nor false never assigns (`expr::DEAD_OR_ASSIGN`).
    /// Not any local's: a destructured `before, after = row` types an element it may not hold.
    pub call_site_params: crate::det::HashSet<Symbol>,
    /// The parameters a `p ||= v` in the body assigns whose call sites
    /// have not been read yet: in the typing pass before the first
    /// unification, which has no parameter rows, or in a production round
    /// whose row still has the slot pending. Such a `||=` leaves `p`
    /// unbound instead of binding it to `v`'s type: whether `v` ever runs
    /// is the callers' to say, and a `v` bound now and written through a
    /// hash the callers read back (`_kinds[label] = kind`, `add(label,
    /// _kinds[label])`) would return with them in every later round.
    pub unseen_params: crate::det::HashSet<Symbol>,
    /// Module/class-level typed constants such as
    /// `STATUS_CODES = { ok: 200, ... }.freeze`. Rubydex IDs resolve
    /// source-backed reads; this scope types generated expressions.
    ///
    /// SHARED, not owned: written once when a context is built and only
    /// read after, while `Ctx` is cloned for every block, branch and
    /// method the typer enters. As an owned map each of those clones
    /// copied the whole registry — every constant in the app, merged
    /// into each class's view of it — and on Mastodon that copying was
    /// most of the analysis time.
    pub constants: ConstScope,
    /// When set, the body-typer writes back `Some(SelfRef)` on the
    /// recv slot of bare Sends that resolve via `self_ty`'s dispatch
    /// table. Off by default — opt-in per call site so targets that
    /// model self differently (e.g. Crystal's module-of-self-actions
    /// controller shape, Python/Elixir/Go's similar) aren't forced to
    /// recognize a new IR shape across every existing per-target
    /// rewriter at once. Enable for paths that consume the
    /// LibraryClass directly as instance methods (runtime/ruby/* via
    /// parse_library_with_rbs, view_to_library's body-typer pass,
    /// the upcoming TS controller_thin path).
    pub annotate_self_dispatch: bool,
    /// Set when typing a view/layout body. In that context `yield` renders
    /// content to a String (bare `yield` → the layout's `body` String param;
    /// `yield :slot` → `ViewHelpers.get_slot` → String — see
    /// `lower/view_to_library/partial.rs::emit_yield`), so the Yield arm types
    /// it `String` instead of the generic `Untyped`. Off elsewhere, where a
    /// block's return type isn't tracked through the method signature.
    pub in_view: bool,
    /// The template being typed (`articles/_form`), for a lazy `t(".key")`.
    pub view_name: Option<Symbol>,
    /// Set while typing the body of a class-side method (`def self.x`,
    /// `class << self; def x`). `self` there is the class object, so an
    /// implicit-self `new` answers "an instance of whichever class
    /// received the call", not of the class the `def` sits in.
    pub class_side: bool,
    /// Set while typing a class-method whose name is a first-class model
    /// DSL lowerer (`has_markdown`, `has_rich_text`, …). Those bodies are
    /// macro templates: association/`scope`/`class_eval` leftovers are
    /// claimed by the dedicated lowerer at call sites, so attaching
    /// `ActiveRecord::Base … lacks a shared runtime` on the template
    /// itself is noise that hides the real ledger.
    pub claimed_macro_template: bool,
    // `!class_side` cannot stand in: scope bodies type with it false, and their bare `active` is the scope.
    pub instance_body: bool,
    // `class_side` cannot stand in: a `class_eval` block in an initializer is class-side too, and its `include` runs at load
    pub method_body: bool,
    /// Implicit `self` is a class still being assembled: a Module hook's
    /// receiver, or a `Class.new`/`Module.new` block's new class.
    pub building_self: bool,
    /// Locals bound to a class the program already has (a constant, or
    /// `self` on the class side), not one `Class.new` is building.
    pub live_class_locals: crate::det::HashSet<Symbol>,
    /// Locals a statement of this body last assigned a has_many read the lowering seeds (`analyze::relation_params`).
    pub has_many_locals: HashMap<Symbol, Vec<Symbol>>,
    /// Typing an `app/helpers` module's body. Its `self` may be the
    /// module's sole includer (a controller), but the emitted body runs
    /// in the view, where a bare `render` is ActionView's String.
    pub helper_body: bool,
    /// The method whose body this is (its class, name and side), which a `super` in it continues.
    pub super_method: Option<(ClassId, Symbol, bool)>,
}

impl Ctx {
    /// Whether `name` is a real local binding rather than a `VarKey::Reader`
    /// promoted into `local_bindings` by narrowing.
    pub(super) fn is_real_local(&self, name: &Symbol) -> bool {
        self.local_bindings.contains_key(name) && !self.pred_aliases.is_reader_narrowed(name)
    }

    /// Runtime files and application libraries share receiver and argument binding.
    pub(crate) fn library_method(
        owner: &ClassId,
        binder: Option<&std::sync::Arc<crate::ty::ClassParams>>,
        m: &crate::dialect::MethodDef,
        ivars: &HashMap<Symbol, Ty>,
    ) -> Self {
        let mut ctx = Self::default();
        ctx.annotate_self_dispatch = true;
        ctx.ivar_bindings = ivars.clone();
        ctx.self_ty = Some(Ty::Class { id: owner.clone(), args: Default::default() });
        if let Some(binder) = binder {
            ctx.class_side = m.receiver == crate::dialect::MethodReceiver::Class;
            ctx.instance_body = !ctx.class_side;
            ctx.super_method = Some((owner.clone(), m.name.clone(), ctx.class_side));
            if ctx.instance_body {
                ctx.self_ty = Some(binder.instance_type());
            }
        }
        if let Some(Ty::Fn(sig)) = &m.signature {
            for (p, t) in m.params.iter().zip(&sig.params) {
                ctx.local_bindings.insert(p.name.clone(), (*t.ty).clone());
            }
        }
        ctx
    }
}

/// User-class dispatch data: table name (if any), instance shape,
/// class/instance method tables. Built by [`super::Analyzer`] from
/// Rails schema + conventions; the body-typer reads it.
#[derive(Default, Clone)]
pub struct ClassInfo {
    /// `request.env[KEY]` a middleware on the stack writes (`ActionDispatch::Request` only).
    pub env_keys: HashMap<String, Ty>,
    /// The values a call no method answers reads through `method_missing`, by name, where a gem documents them
    /// (`ingest::gem_hooks::method_missing_readers`: OmniAuth's AuthHash `info`).
    pub missing_readers: HashMap<Symbol, Ty>,
    pub upload_array_fields: std::collections::BTreeMap<(Symbol, Vec<Symbol>, Vec<String>), std::collections::BTreeSet<Symbol>>,
    /// The enum columns a query answers by label (`pluck(:status)`), as the reader does: the Ruby family's.
    pub label_columns: std::collections::BTreeSet<Symbol>,
    /// Kind of the indexed source declaration; never inferred from its name.
    pub is_module: bool,
    /// `@@name` storage a `cattr_*`/`mattr_*` declares, typed by its default.
    pub class_vars: HashMap<Symbol, Ty>,
    /// Constant values declared by external gem RBI/RBS files.
    pub constants: HashMap<Symbol, Ty>,
    /// If this class maps to a database table, which one.
    pub table: Option<crate::ident::TableRef>,
    /// Source ancestry grants ActiveRecord's query API; a table name alone does not.
    pub active_record_model: bool,
    /// Lowered from `class X < ActiveSupport::CurrentAttributes`: `X.set(k: v) { ... }`
    /// is lowered at compile time by `lower::current_set`.
    pub is_current_attributes: bool,
    /// A graphql-ruby input object: `object[:name]` reads its declared argument `name`.
    pub reads_arguments_by_key: bool,
    /// An include already has a load-time refusal; its method ownership is unknown.
    pub unresolved_include: bool,
    /// Retained inclusion/extension hooks can install singleton methods.
    pub unknown_class_side_hook: bool,
    /// Several source declarations have no combined finder ownership contract.
    pub finder_ownership_ambiguous: bool,
    /// Literal, unconditional registrations on the hook's target. These
    /// prove an emitted implementation exists, without proving its owner/type.
    pub class_side_hook_methods: crate::det::HashSet<Symbol>,
    /// Explicit extensions contribute instance methods to singleton dispatch.
    pub class_method_extensions: Vec<ClassId>,
    /// The modules a mixin hook `extend`s this class with (version_gem's `base.extend(Api)`): their methods run
    /// with this class as self. Not in `class_method_extensions`: what the hook installs is `class_side_hook_methods`.
    pub hook_extensions: Vec<ClassId>,
    /// Explicit and hook-installed class extensions in Ruby execution order (earliest first;
    /// LIFO lookups pop from the end so later extensions win). Populated when order is known.
    pub ordered_class_extensions: Vec<ClassId>,
    /// True when both explicit and hook-installed class extensions exist and their relative
    /// Ruby execution order cannot be determined from source spans.
    pub class_extension_order_unknown: bool,
    pub primary_key: Option<Symbol>,
    /// The model declares a `default_scope` the runtime Relation applies
    /// (`lower::default_scope`): a query on it must not be folded to SQL
    /// at transpile time, which would read the rows the scope hides.
    pub default_scoped: bool,
    /// The columns a `serialize … coder:` reads and writes through its coder (`lower::serialize`): a `where` on one
    /// compares what the coder dumps, which SQL composed here from the literal would not, so it stays on the
    /// runtime Relation.
    pub coded_columns: crate::det::HashSet<Symbol>,
    /// Columns declared via `self.ignored_columns += [...]` (or inherited from
    /// an ancestor model): omitted from `from_stmt`, SQL `SELECT` projections,
    /// accessors, and `column_names` for this model without affecting STI
    /// siblings sharing the same table.
    pub ignored_columns: crate::det::HashSet<Symbol>,
    /// Instance-state shape (columns + attr_accessor).
    pub attributes: Row,
    /// Attributes of `attributes` that the app's own `def` replaces. A
    /// `def confidence` computes whatever it likes, so two reads of it need
    /// not agree and a guard on one says nothing about the other.
    pub overridden_attributes: crate::det::HashSet<Symbol>,
    /// Methods callable on the class itself: `Post.all`, `Post.find(id)`.
    pub class_methods: HashMap<Symbol, Ty>,
    /// Catalog entries and source methods can have the same gradual
    /// return type, so a call-site refinement needs their provenance.
    pub source_class_methods: crate::det::HashSet<Symbol>,
    /// Instance methods a model, library class or controller defines in
    /// source, known before the first harvest registers their returns.
    pub source_instance_methods: crate::det::HashSet<Symbol>,
    /// The `private` / `protected` ones among `source_instance_methods`:
    /// what `respond_to?` (public only, by default) answers `false` for
    /// although the class defines it (`lower::respond_to`).
    pub nonpublic_instance_methods: crate::det::HashSet<Symbol>,
    /// Names whose only `instance_methods` entry is a sidecar signature
    /// (`app.rbs_signatures`), which names class methods too: nothing
    /// generated (a column, association, `attr_accessor`, ...) had
    /// registered the name before it. `lower::respond_to` does not take
    /// such an entry for an instance method when the source defines it
    /// class-side.
    pub sidecar_only_instance_methods: crate::det::HashSet<Symbol>,
    /// The public ones. A name in both sets has a public and a non-public
    /// definition across reopenings, and which one Ruby keeps is load
    /// order, so `lower::respond_to` answers it neither way.
    pub public_instance_methods: crate::det::HashSet<Symbol>,
    /// Source declares its own class-side `new`, whose result need not be self.
    pub declares_constructor: bool,
    /// A source `new` that calls `super` still needs the inherited constructor.
    pub constructor_calls_super: bool,
    /// Source class methods that call `super`, reaching the inherited one.
    pub delegating_class_methods: crate::det::HashSet<Symbol>,
    /// Source instance overrides that still reach an inherited implementation.
    pub delegating_instance_methods: crate::det::HashSet<Symbol>,
    /// Instance methods whose signature still carries an ingest-flattened keyword
    /// parameter (`Param::from_keyword`), so `normalize_trailing_kwargs` must
    /// not rewrite trailing `k: v` calls into a positional Hash literal.
    pub from_keyword_instance_methods: crate::det::HashSet<Symbol>,
    /// Class methods whose signature still carries an ingest-flattened keyword
    /// parameter (`Param::from_keyword`).
    pub from_keyword_class_methods: crate::det::HashSet<Symbol>,
    /// Source supplies an initializer body without delegating to `super`.
    pub implements_initializer: bool,
    /// Which of `class_methods` had their return type inferred FROM a
    /// query chain over this model — every `scope`, plus any class
    /// method whose body tail is such a chain.
    ///
    /// Relation- and Array-receiver dispatch delegates to the element
    /// model's class-method table, and this is the membership test that
    /// keeps the delegation honest. Forwarding arbitrary class methods
    /// would be Rails' method_missing semantics; an unresolved send
    /// should surface rather than silently forward. But a method whose
    /// body IS a relation chain over this model is exactly what Rails
    /// delegates through `scoping`, and it is the one case where the
    /// answer is knowable rather than guessed.
    ///
    /// The relation-RETURNING half of that surface already delegated by
    /// matching on `Ty::Relation`. This set extends it to the half that
    /// TERMINATES — campfire's `def self.original; order(:created_at)
    /// .first; end`, reached as `Current.user.rooms.original`, whose
    /// return is a record and so matches no relation shape. Without it
    /// the chain typed to nothing and `room_url(…)` rendered
    /// `/rooms/#<Room:0x…>`.
    pub relation_derived: crate::det::HashSet<Symbol>,
    /// Scopes whose body the seed classifier read as ending in a
    /// MATERIALIZING terminal — `ordered.last(PAGE_SIZE)` — as opposed
    /// to the ones it could not read at all. Both kinds may carry the
    /// `Array[Self]` seed (the counted terminal by classification, the
    /// unreadable body as the conservative stand-in), and only this set
    /// tells them apart at a Relation receiver: a materializing scope
    /// answers its Array, an unclassified one is assumed to still be a
    /// query and re-wraps as the relation.
    pub materializing_scopes: crate::det::HashSet<Symbol>,
    /// Scopes and class methods whose own chain has a `group(...)`.
    pub grouping_scopes: crate::det::HashSet<Symbol>,
    /// Methods whose every return is the value of the BLOCK they were
    /// called with — `yield` on each path, or the block handed on to
    /// another such method (lobsters' `get_from_cache(opts, &)`, which
    /// answers `yield` uncached and `Rails.cache.fetch(key, &)` cached).
    /// No signature can say that without method generics, which the RBS
    /// reader does not model, so dispatch answers the CALL SITE's block
    /// type for these, the way it already does for `then` and
    /// `transaction`. Harvested each fixpoint round
    /// (`Analyzer::harvest_method_returns`).
    pub block_value_methods: crate::det::HashSet<Symbol>,
    /// Methods callable on an instance: `post.title`, `post.destroy`.
    pub instance_methods: HashMap<Symbol, Ty>,
    /// AccessorKind per method — lets the body-typer flag Method
    /// dispatches so emitters add parens. AttributeReader/Writer
    /// dispatches keep `parenthesized` as ingested. Default `Method`
    /// is assumed when a name isn't present.
    pub class_method_kinds: HashMap<Symbol, crate::dialect::AccessorKind>,
    pub instance_method_kinds: HashMap<Symbol, crate::dialect::AccessorKind>,
    /// Parent class for inheritance lookups. The force-parens check
    /// in the Send arm walks this chain so methods inherited from
    /// (e.g.) ActiveRecord::Base resolve when called on a subclass
    /// (`new Article(...).save` looks up `save` on Article first,
    /// then ApplicationRecord, then Base — finding it as
    /// `AccessorKind::Method` and forcing the parens). Class lookups
    /// use the same `ClassId` shape the registry keys use.
    pub parent: Option<crate::ident::ClassId>,
    /// `has_many :memberships do def grant_to(users) … end end` — the
    /// methods an association EXTENSION BLOCK declares, keyed
    /// `(association, method)`.
    ///
    /// They cannot live in `instance_methods` of either class
    /// involved: they are not the owner's (you call them on the
    /// association) and not the target's (`Membership` has no
    /// `grant_to`). And the association read types `Array<Membership>`,
    /// which has forgotten which association produced it — so the
    /// dispatch arms cannot find them from the receiver's TYPE at all.
    /// The Send arm looks them up from the receiver's SHAPE instead,
    /// which is the same two hops the emit-time flattening reads
    /// (`room.memberships.grant_to(u)` → `room.memberships_grant_to(u)`).
    pub assoc_extensions: HashMap<(Symbol, Symbol), Ty>,
    /// has_many readers without `through:` — the ones `lower::scope_chain`
    /// roots onto a relation, so a relation terminal on them runs as SQL.
    pub direct_has_many: crate::det::HashSet<Symbol>,
    /// The `direct_has_many` names the model HOLDS records for
    /// (`ingest::has_many_hold`: the model has a generated
    /// `__hold_<name>`). `lower::scope_chain` rewrites
    /// `<owner>.<name>.update(attrs)` to `__<name>_update` only for these,
    /// so the analyzer types that call only for these too.
    pub held_has_many: crate::det::HashSet<Symbol>,
    /// Modules mixed in via `include` (e.g. a controller's
    /// `include IntervalHelper`). A mixed-in module's instance methods
    /// become instance methods of the includer, so dispatch consults
    /// these (their own instance_methods in the registry) after the
    /// class's own methods and before walking the parent. Empty for
    /// most classes.
    pub includes: Vec<crate::ident::ClassId>,
    /// The class's own `each` hands its block straight to a collection's
    /// `each` (`delegate :each, to: :values`, `def each(&b) = @items.each(&b)`):
    /// what it yields is that collection's elements, and what it answers is
    /// the collection, so the answer's type names what an `include
    /// Enumerable` method over it iterates.
    pub each_forwards_block: bool,
    /// Declared by a gem's RBI rather than by the app or the catalog
    /// (`crate::gem_boundary`). Its own table is the gem's whole
    /// declared surface, so a miss on the class itself is a real miss --
    /// but an APP class that inherits from it also inherits whatever the
    /// gem's macros generate, which no declaration lists.
    pub gem_boundary: bool,
    /// The surface cannot be enumerated (`method_missing`, an unresolved
    /// mixin, an ancestor the RBI could not name): a lookup that misses
    /// is unknown, not wrong.
    pub open: bool,
    /// An app library class whose class-side surface the registry holds
    /// whole (`registry::class_side`). A class-side call it does not
    /// answer is a NoMethodError, not a gradual escape.
    pub class_side_closed: bool,
    /// Declared in the app's own source (a model, controller, or
    /// library class), as opposed to the framework catalog. An app class
    /// is reachable from a bare name only through Ruby's constant
    /// lookup (the lexical scope, then the ancestors), never by its last
    /// segment alone.
    pub app_declared: bool,
    /// A module no file says anything of but the classes in it (`module Press; class Sheet`): a value where it is read,
    /// and no type a name in a signature could mean, nor a class a built name could find.
    pub holds_only_classes: bool,
    /// Declared inside a test file or test support file (`TestModule::inner_classes`),
    /// such as a `Struct.new(...)` or `Data.define(...)` helper class. Kept distinct
    /// from `app_declared` so `respond_to?` folding still treats test classes as open,
    /// while constant resolution recognizes them as defined classes.
    pub test_declared: bool,
    pub positional_struct: bool,
    pub keyword_struct: bool,
}

impl ClassInfo {
    pub(crate) fn class_method_implementation_exists(classes: &HashMap<ClassId, ClassInfo>, model: &ClassId, method: &Symbol) -> bool {
        use crate::dialect::MethodReceiver::{Class, Instance};
        let mut pending = vec![(model, Class)];
        let mut seen = crate::det::HashSet::default();
        while let Some((id, side)) = pending.pop() {
            if !seen.insert((id, side)) { continue; }
            let Some(class) = classes.get(id) else { continue };
            if class.finder_ownership_ambiguous { return false; }
            let methods = if side == Class { &class.source_class_methods } else { &class.source_instance_methods };
            if methods.contains(method) || (side == Class && class.class_side_hook_methods.contains(method)) { return true; }
            pending.extend(class.parent.iter().map(|id| (id, side)));
            if side == Class {
                pending.extend(class.class_method_extensions.iter().chain(&class.hook_extensions).map(|id| (id, Instance)));
            } else {
                pending.extend(class.includes.iter().map(|id| (id, Instance)));
            }
        }
        false
    }

    pub(crate) fn class_method_ownership_unknown(classes: &HashMap<ClassId, ClassInfo>, model: &ClassId, method: &Symbol) -> bool {
        use crate::dialect::MethodReceiver::{Class, Instance};
        let mut pending = vec![(model, Class)];
        let mut seen = crate::det::HashSet::default();
        while let Some((id, side)) = pending.pop() {
            if !seen.insert((id, side)) { continue; }
            // An extension without a table may supply methods or install hooks.
            // Known inert SDK exceptions are registered explicitly; an absent
            // extension table therefore keeps ownership unknown.
            let Some(class) = classes.get(id) else {
                if side == Instance { return true; }
                continue;
            };
            if class.finder_ownership_ambiguous || class.unresolved_include || class.unknown_class_side_hook { return true; }
            let methods = if side == Class { &class.source_class_methods } else { &class.source_instance_methods };
            if methods.contains(method) { return false; }
            pending.extend(class.parent.iter().map(|id| (id, side)));
            if side == Class {
                if class.class_extension_order_unknown { return true; }
                pending.extend(class.ordered_class_extensions.iter().map(|id| (id, Instance)));
            } else {
                pending.extend(class.includes.iter().map(|id| (id, Instance)));
            }
        }
        false
    }
    pub(crate) fn active_record_class(classes: &HashMap<ClassId, ClassInfo>, model: &ClassId) -> bool {
        let mut current = Some(model);
        let mut seen = crate::det::HashSet::default();
        while let Some(id) = current {
            if id.0.as_str() == "ActiveRecord::Base" { return true; }
            if !seen.insert(id) { break; }
            let Some(class) = classes.get(id) else { break; };
            if class.active_record_model { return true; }
            current = class.parent.as_ref();
        }
        false
    }

    pub(crate) fn schema_column_owner<'a>(
        classes: &'a HashMap<ClassId, ClassInfo>, model: &'a ClassId, name: &Symbol,
    ) -> Option<&'a ClassId> {
        let mut current = Some(model);
        let mut seen = crate::det::HashSet::default();
        while let Some(id) = current {
            if !seen.insert(id) { break; }
            let class = classes.get(id)?;
            if class.has_schema_column(name) { return Some(id); }
            current = class.parent.as_ref();
        }
        None
    }

    pub(crate) fn source_class_method(
        classes: &HashMap<ClassId, ClassInfo>, model: &ClassId, method: &Symbol,
    ) -> bool {
        Self::source_class_method_owner(classes, model, method).is_some()
    }

    /// Singleton ancestry follows parents and explicit instance-method
    /// extensions. Plain includes never contribute a module's singleton table.
    pub(crate) fn source_class_method_owner(
        classes: &HashMap<ClassId, ClassInfo>, model: &ClassId, method: &Symbol,
    ) -> Option<(ClassId, crate::dialect::MethodReceiver)> {
        use crate::dialect::MethodReceiver::{Class, Instance};
        let mut pending = vec![(model, Class)];
        let mut seen = crate::det::HashSet::default();
        while let Some((id, side)) = pending.pop() {
            if !seen.insert((id, side)) { continue; }
            let Some(class) = classes.get(id) else {
                if side == Instance { return None; }
                continue;
            };
            if class.finder_ownership_ambiguous || class.unresolved_include || class.unknown_class_side_hook { return None; }
            let methods = if side == Class { &class.source_class_methods } else { &class.source_instance_methods };
            if methods.contains(method) {
                return Some((id.clone(), side));
            }
            pending.extend(class.parent.iter().map(|id| (id, side)));
            if side == Class {
                if class.class_extension_order_unknown { return None; }
                pending.extend(class.ordered_class_extensions.iter().map(|id| (id, Instance)));
            } else {
                pending.extend(class.includes.iter().map(|id| (id, Instance)));
            }
        }
        None
    }

    pub(crate) fn source_class_method_type<'a>(classes: &'a HashMap<ClassId, ClassInfo>, model: &ClassId, method: &Symbol) -> Option<&'a Ty> {
        let (owner, side) = Self::source_class_method_owner(classes, model, method)?;
        let class = classes.get(&owner)?;
        if side == crate::dialect::MethodReceiver::Class { class.class_methods.get(method) } else { class.instance_methods.get(method) }
    }

    /// Whether `name` is one of this model's real SCHEMA TABLE columns.
    /// `attributes` is built once, straight off `Schema::tables` (see
    /// `ingest::model::row_from_table`), never merged with method-only
    /// surface like a `has_secure_password` reader or a plain `def` —
    /// so this is a strictly narrower, more precise test than "does
    /// `instance_methods` know this name," which also answers yes for
    /// synthesized non-column readers (`password_reset_token`). Shared
    /// by the body-typer's and the arel lowerer's dynamic-finder
    /// handling (#558) so a per-column check can't drift between them.
    pub fn has_schema_column(&self, name: &Symbol) -> bool {
        self.attributes.fields.contains_key(name)
    }
}

/// Resolve a single-segment Const ref (like `Const { path:
/// ["HashWithIndifferentAccess"] }` from app source) to a fully-
/// qualified ClassId by walking the class registry. Returns the
/// fully-qualified `Symbol` when exactly one registry key matches —
/// "matches" meaning the key has `::` separator(s) AND the last
/// segment equals `name`. App-class single-segment keys (`Article`,
/// `Comment`) don't match (no `::`), so they stay bare. Multiple
/// matches (rare — would be e.g. `ActiveRecord::Base` and
/// `ActionController::Base`) leave the ref bare too — body-typer
/// can't disambiguate without lexical scope, and the bare form
/// still types via the registry's last-segment alias entry.
/// The class a written owner path names, resolved the way Ruby
/// resolves a constant: the enclosing scopes from the inside out, then
/// the top level.
///
/// `DEFAULT_MODE = Mode::Fill` inside `UI::Selector` means
/// `UI::Selector::Mode`, and nothing else does — which matters in an
/// app where a dozen components each declare their own `Mode`. Walking
/// the nesting is what tells them apart; a suffix match over the class
/// registry cannot, and gives up on the ambiguity instead.
/// A class name written inside `scope` (a qualified class name),
/// resolved lexically: `scope::name`, then each enclosing namespace,
/// and finally the name as written. `None` when no registered class
/// answers, so an unknown name (a gem's class) is left as written.
pub(crate) fn lexical_class<T: NamedInTypes>(
    written: &ClassId,
    scope: &str,
    classes: &HashMap<ClassId, T>,
) -> Option<ClassId> {
    let name = written.0.as_str();
    let mut parts: Vec<&str> = scope.split("::").filter(|s| !s.is_empty()).collect();
    while !parts.is_empty() {
        let candidate = ClassId(Symbol::from(format!("{}::{name}", parts.join("::")).as_str()));
        if classes.get(&candidate).is_some_and(T::named) {
            return Some(candidate);
        }
        parts.pop();
    }
    classes.get(written).is_some_and(T::named).then(|| written.clone())
}

/// What a name written in a signature or a mixin can mean.
pub(crate) trait NamedInTypes {
    fn named(&self) -> bool;
}

impl NamedInTypes for () {
    fn named(&self) -> bool {
        true
    }
}

impl NamedInTypes for ClassInfo {
    fn named(&self) -> bool {
        !self.holds_only_classes
    }
}

/// Reusable body-type walker. Holds a borrow of the dispatch table so
/// repeated `analyze_expr` calls reuse the same lookup structures
/// without cloning.
pub struct BodyTyper<'a> {
    classes: &'a HashMap<ClassId, ClassInfo>,
    module_self_types: Option<&'a HashMap<ClassId, (ClassId, Ty)>>,
    materialized_associations: Option<&'a crate::det::HashSet<Symbol>>,
    const_resolver: Option<std::sync::Arc<ConstResolver>>,
    typed_constants: Option<&'a IdentityHashMap<DeclarationId, Ty>>,
    data_factories: Option<&'a HashMap<crate::span::Span, Ty>>,
    class_factories: Option<&'a HashMap<crate::span::Span, Ty>>,
    class_object_readers: Option<&'a HashMap<(ClassId, crate::dialect::MethodReceiver, Symbol), super::ClassObjectReaderKind>>,
    /// Instance methods whose body is a literal `true` or `false` and whose name nothing else defines.
    constant_predicates: Option<&'a HashMap<(ClassId, Symbol), bool>>,
    predicate_bodies: Option<&'a HashMap<(ClassId, Symbol), (Vec<Symbol>, Expr)>>,
    relation_params: Option<&'a crate::analyze::relation_params::RelationParams>,
    /// Whether any body is typed for the actions that reach it (`action_names`).
    names_by_action: bool,
    /// What the app stores under each session key (`session_keys`).
    session_key_types: Option<&'a HashMap<String, Ty>>,
    /// [`crate::app::App::ractor_lowered`]: no `Ractor` call is read as written.
    ractor_lowered: bool,
    /// [`crate::app::App::native_object_extend`]: CRuby/JRuby runtime defines `Object#as_json`.
    native_object_extend: bool,
    /// True when any source class/module/model defines an explicit `def as_json`
    /// instance method (distinct from ActiveRecord's synthesized `as_json`), so
    /// dynamic `x.as_json` on an untyped receiver is not flagged as an
    /// unsupported ActiveSupport `Object#as_json` extension.
    app_defines_as_json: bool,
    /// True when any app/test class body or load-time statement defines
    /// `is_a?` / `kind_of?` dynamically or inside a test module.
    app_defines_custom_is_a: bool,
    /// Lazily checks whether any source class/module/model/controller defines
    /// `is_a?` or `kind_of?` in `source_instance_methods` / `source_class_methods`;
    /// evaluated only after the syntactic `||` `ActiveSupport::TimeWithZone` pre-check passes.
    has_custom_is_a: std::cell::OnceCell<bool>,
    /// Per-controller Pagy 43 `def pagy` wrapper signature classification.
    pagy_wrappers: Option<&'a HashMap<ClassId, super::PagyWrapperKind>>,
    /// Default Pagy 43 page size (`Pagy::OPTIONS[:limit]` or 20).
    pagy_default_limit: i64,
    /// Methods whose value is an ActiveSupport inquirer (see
    /// [`crate::analyze::inquiry`]); empty for the bare constructor,
    /// which the runtime-source typer and tests use.
    inquirers: Option<&'a crate::det::HashSet<Symbol>>,
    /// The app's translations; Rails' English when absent.
    i18n: Option<&'a crate::i18n::Catalog>,
    helper_modules: Option<&'a crate::det::HashSet<ClassId>>,
    /// The `app/helpers` module that answers each helper name in the view.
    helper_index: Option<&'a HashMap<Symbol, ClassId>>,
    open_classes: Option<&'a crate::analyze::open_classes::OpenClasses>,
    /// Parameter types for the lambda assignment currently being retyped
    /// from its `.call` sites. Empty during an ordinary walk.
    lambda_seeds: std::cell::RefCell<Option<lambda_local::Seeds>>,
    /// The block parameter `block_ctx_for` proved a class object (`klass.tap { |k| }`), for the Lambda arm that clears its parameters.
    block_class_param: std::cell::RefCell<Option<Symbol>>,
    /// What the yield supplies each optional parameter of the block about to be typed, for the Lambda arm, which types their defaults.
    block_optionals: std::cell::RefCell<Vec<(Symbol, send::OptionalSlot)>>,
    /// How many blocks the expression being typed sits in: a block's `self` may be another object (`Menu.define do
    /// scope … end` is `instance_eval`ed), so a class-body check stops at the first.
    block_depth: std::cell::Cell<usize>,
    /// The locals of the outermost expression being typed, counted once
    /// for the selector proofs of `active_storage`.
    scope_bindings: std::cell::RefCell<Option<active_storage::ScopeBindings>>,
    /// The block parameter a literal symbol list binds (`%i[a b].each { |m| }`), for the Lambda arm.
    block_selector_param: std::cell::RefCell<Option<(Symbol, Vec<Symbol>)>>,
    /// Constants dynamically brought into scope by an earlier `load ... unless defined?(Const)`
    /// statement in the enclosing `Seq` (so a subsequent read of `Const` is not stamped as
    /// `DiagnosticKind::Unsupported { construct: "constant" }`).
    dynamically_loaded_constants: std::cell::RefCell<crate::det::HashSet<String>>,
    /// [`Self::strict_descendants`] per class asked about: `classes` does not change while this typer lives.
    strict_descendants: std::cell::RefCell<HashMap<ClassId, std::sync::Arc<[ClassId]>>>,
    /// Precomputed descendants map shared across all `BodyTyper` instances in a typing pass.
    strict_descendants_index: Option<&'a HashMap<ClassId, std::sync::Arc<[ClassId]>>>,
    /// Root-level pre-scan gate for boolean predicate-alias tracking.
    /// `None` outside `analyze_expr_role`, `Some(true)` when the current root
    /// body contains at least one explicit predicate-alias assignment candidate.
    track_pred_aliases: std::cell::Cell<Option<bool>>,
}

impl<'a> BodyTyper<'a> {
    /// Submodule accessor for the dispatch table. `classes` itself
    /// stays private to this module; `send.rs` reaches it here.
    pub(super) fn classes(&self) -> &'a HashMap<ClassId, ClassInfo> {
        self.classes
    }

    fn answers_receiver(&self, ty: &Ty, method: &Symbol) -> bool {
        match ty {
            Ty::Union { variants } => variants.iter().all(|v| self.answers_receiver(v, method)),
            Ty::Class { id, .. } => {
                let mut current = Some(id);
                for _ in 0..32 {
                    let Some(cid) = current else { return true };
                    let Some(cls) = self.classes.get(cid) else { return false };
                    if cls.open || cls.instance_methods.contains_key(method) {
                        return false;
                    }
                    current = cls.parent.as_ref();
                }
                false
            }
            Ty::Relation { .. } | Ty::Array { .. } | Ty::Hash { .. } | Ty::Tuple { .. } | Ty::Str | Ty::Int => true,
            _ => false,
        }
    }

    fn has_unknown_ancestor(&self, id: &crate::ident::ClassId) -> bool {
        let mut current = Some(id);
        for step in 0..32 {
            let Some(cid) = current else { return false };
            let Some(cls) = self.classes.get(cid) else { return step > 0 };
            if cls.open {
                return true;
            }
            current = cls.parent.as_ref();
        }
        false
    }

    /// Whether `self`'s class, its includes or its ancestors register
    /// `method` — an app definition, whatever type it answered.
    /// [`Self::app_defines`] for one side: an instance body is shadowed by
    /// instance methods (own, included, inherited), a class-method body by
    /// class-side ones only, since a class object cannot dispatch an
    /// instance method.
    /// A constant that names a class the program knows, read as the class itself.
    fn names_a_class(&self, e: &Expr) -> bool {
        let ExprNode::Const { path } = &*e.node else { return false };
        let name = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
        self.classes.contains_key(&ClassId(Symbol::from(name.trim_start_matches("::"))))
    }

    /// What a class-side call answers from a module the class or an ancestor `extend`s, the last extended first.
    fn extended_return(&self, self_ty: Option<&Ty>, method: &Symbol) -> Option<Ty> {
        let Some(Ty::Class { id, .. }) = self_ty else { return None };
        let mut current = Some(id);
        let mut seen = crate::det::HashSet::default();
        while let Some(cid) = current {
            if !seen.insert(cid) {
                break;
            }
            let cls = self.classes.get(cid)?;
            if cls.class_methods.contains_key(method) {
                return None;
            }
            for module in cls.class_method_extensions.iter().rev() {
                if let Some(ty) = self.classes.get(module).and_then(|m| m.instance_methods.get(method)) {
                    return Some(match ty {
                        Ty::Fn(fn_ty) => (*fn_ty.ret).clone(),
                        other => other.clone(),
                    });
                }
            }
            current = cls.parent.as_ref();
        }
        None
    }

    fn app_defines_on_side(&self, self_ty: Option<&Ty>, method: &Symbol, instance: bool) -> bool {
        let Some(Ty::Class { id, .. }) = self_ty else { return false };
        let mut stack = vec![id];
        let mut seen = crate::det::HashSet::default();
        while let Some(cid) = stack.pop() {
            if !seen.insert(cid) {
                continue;
            }
            let Some(cls) = self.classes.get(cid) else { continue };
            let table = if instance { &cls.instance_methods } else { &cls.class_methods };
            if table.contains_key(method) {
                return true;
            }
            // A module the class `extend`s answers on the class side too, ahead of Kernel's.
            if !instance && cls.class_method_extensions.iter().any(|m| self.declares_instance_method(m, method)) {
                return true;
            }
            if instance {
                stack.extend(cls.includes.iter());
            }
            stack.extend(cls.parent.iter());
        }
        false
    }

    /// The controller scope a receiver-less translate call (or, with
    /// `translate` false, any call) here reads for a lazy key, when it is
    /// AbstractController::Translation's `t`.
    fn translate_scope(&self, ctx: &Ctx, translate: bool, bare: bool) -> Option<String> {
        match (!translate || ctx.in_view, bare && !ctx.class_side) {
            (false, true) => self.translating_controller(ctx.self_ty.as_ref()),
            _ => None,
        }
    }

    /// Whose `t` a call here is (`lower::i18n_translate::Site`), given
    /// `translate_scope`'s answer and the call's own decisions.
    fn translate_site<'s>(
        &self,
        ctx: &'s Ctx,
        scope: &'s Option<String>,
        mailer: &'s Option<(String, String)>,
        decisions: u64,
    ) -> crate::lower::i18n_translate::Site<'s> {
        // An `app/helpers` module runs in the view, so its `t` is ActionView's (with no template for a lazy key).
        let in_helper = !ctx.class_side
            && matches!(ctx.self_ty.as_ref(), Some(Ty::Class { id, .. }) if self.helper_modules.is_some_and(|h| h.contains(id)));
        let helper_copy = decisions & (crate::expr::HELPER_COPY_TRANSLATE | crate::expr::HELPER_BODY_TRANSLATE) != 0;
        match (scope, ctx.in_view) {
            (_, true) => crate::lower::i18n_translate::Site::View(ctx.view_name.as_ref().map(|v| v.as_str())),
            (None, false) if let Some((scope, action)) = mailer => crate::lower::i18n_translate::Site::Mailer(scope, action),
            _ if helper_copy => crate::lower::i18n_translate::Site::View(None),
            (None, false) if in_helper => crate::lower::i18n_translate::Site::View(None),
            (Some(scope), false) => crate::lower::i18n_translate::Site::Controller(scope),
            (None, false) => crate::lower::i18n_translate::Site::Other,
        }
    }

    /// The lazy-lookup scope of a controller whose instance methods have
    /// `AbstractController::Translation`'s `t`: one descending from
    /// `ActionController::Base` that defines no `t` / `translate` of its
    /// own (see `lower::i18n_translate`).
    /// The lazy-lookup scope and action of a public instance method of a mailer with `AbstractController::Translation`'s
    /// `t` (`lower::i18n_translate::mailer_translates`): the action is the method whose body this is.
    fn translating_mailer(&self, ctx: &Ctx) -> Option<(String, String)> {
        let Some(Ty::Class { id, .. }) = ctx.self_ty.as_ref() else { return None };
        let (owner, name, false) = ctx.super_method.as_ref()? else { return None };
        if ["t", "translate"].iter().any(|m| self.app_defines(ctx.self_ty.as_ref(), &Symbol::from(*m))) {
            return None;
        }
        let action = match name.as_str().strip_prefix(crate::ingest::mailer_callbacks::ACTION_PREFIX) {
            Some(action) => action.to_string(),
            None if self.classes.get(owner).is_some_and(|c| c.public_instance_methods.contains(name)) => name.as_str().to_string(),
            None => return None,
        };
        let mut current = id;
        for _ in 0..32 {
            let parent = self.classes.get(current)?.parent.as_ref()?;
            if parent.0.as_str().trim_start_matches("::") == "ActionMailer::Base" {
                return Some((crate::lower::i18n_translate::mailer_scope(id.0.as_str()), action));
            }
            current = parent;
        }
        None
    }

    /// A mailer with `AbstractController::Translation`'s `t` (not one it or an app ancestor defines).
    fn is_translating_mailer_class(&self, self_ty: Option<&Ty>) -> bool {
        let Some(Ty::Class { id, .. }) = self_ty else { return false };
        if ["t", "translate"].iter().any(|m| self.app_defines(self_ty, &Symbol::from(*m))) {
            return false;
        }
        let mut current = id;
        for _ in 0..32 {
            let Some(parent) = self.classes.get(current).and_then(|c| c.parent.as_ref()) else { return false };
            if parent.0.as_str().trim_start_matches("::") == "ActionMailer::Base" {
                return true;
            }
            current = parent;
        }
        false
    }

    fn translating_controller(&self, self_ty: Option<&Ty>) -> Option<String> {
        let Some(Ty::Class { id, .. }) = self_ty else { return None };
        if ["t", "translate"].iter().any(|m| self.app_defines(self_ty, &Symbol::from(*m))) {
            return None;
        }
        let mut current = id;
        for _ in 0..32 {
            let parent = self.classes.get(current)?.parent.as_ref()?;
            if parent.0.as_str() == "ActionController::Base" {
                return Some(crate::lower::i18n_translate::controller_scope(id.0.as_str()));
            }
            current = parent;
        }
        None
    }

    /// Whether `recv` is a model class, whose setter is `ActiveRecord::Base`'s.
    fn is_model_class(&self, recv: Option<&Ty>) -> bool {
        let Some(Ty::Class { id, .. }) = recv else { return false };
        let mut current = id;
        for _ in 0..32 {
            // Not `ActiveRecord::Base` alone: the registry leaves `ApplicationRecord`'s parent unset.
            if matches!(current.0.as_str(), "ActiveRecord::Base" | "ApplicationRecord") {
                return true;
            }
            let Some(parent) = self.classes.get(current).and_then(|c| c.parent.as_ref()) else { return false };
            current = parent;
        }
        false
    }

    fn app_defines(&self, self_ty: Option<&Ty>, method: &Symbol) -> bool {
        let Some(Ty::Class { id, .. }) = self_ty else { return false };
        let mut stack = vec![id];
        let mut seen = crate::det::HashSet::default();
        while let Some(cid) = stack.pop() {
            if !seen.insert(cid) {
                continue;
            }
            let Some(cls) = self.classes.get(cid) else { continue };
            if cls.instance_methods.contains_key(method) || cls.class_methods.contains_key(method) {
                return true;
            }
            stack.extend(cls.includes.iter());
            stack.extend(cls.parent.iter());
        }
        false
    }

    /// The value of `URI(arg)`, as CRuby's Kernel#URI answers it: a URI
    /// object is returned unchanged, so it keeps its own class; a String
    /// parses to a `URI::Generic` (RBS's return type, the class every URI
    /// shares). An argument still unresolved or gradual is taken as RBS
    /// takes it. A known other type (nil, an Integer) is not answered:
    /// CRuby raises ArgumentError there.
    fn kernel_uri(&self, arg: Option<&Ty>) -> Option<Ty> {
        let generic = || Ty::Class { id: ClassId(Symbol::from("URI::Generic")), args: vec![].into() };
        match arg {
            None | Some(Ty::Str | Ty::Var { .. } | Ty::Untyped) => Some(generic()),
            Some(ty @ Ty::Class { id, .. }) => {
                let mut current = Some(id);
                let mut seen = crate::det::HashSet::default();
                while let Some(cid) = current {
                    if cid.0.as_str() == "URI::Generic" {
                        return Some(ty.clone());
                    }
                    if !seen.insert(cid) {
                        break;
                    }
                    current = self.classes.get(cid).and_then(|c| c.parent.as_ref());
                }
                None
            }
            _ => None,
        }
    }

    pub fn new(classes: &'a HashMap<ClassId, ClassInfo>) -> Self {
        Self {
            classes,
            module_self_types: None,
            materialized_associations: None,
            const_resolver: None,
            typed_constants: None,
            data_factories: None,
            class_factories: None,
            class_object_readers: None,
            constant_predicates: None,
            predicate_bodies: None,
            relation_params: None,
            session_key_types: None,
            names_by_action: false,
            ractor_lowered: false,
            native_object_extend: false,
            app_defines_as_json: false,
            app_defines_custom_is_a: false,
            has_custom_is_a: std::cell::OnceCell::new(),
            pagy_wrappers: None,
            pagy_default_limit: 20,
            inquirers: None,
            i18n: None,
            helper_modules: None,
            helper_index: None,
            open_classes: None,
            lambda_seeds: std::cell::RefCell::new(None),
            block_class_param: std::cell::RefCell::new(None),
            block_optionals: Default::default(),
            block_depth: std::cell::Cell::new(0),
            scope_bindings: std::cell::RefCell::new(None),
            block_selector_param: std::cell::RefCell::new(None),
            dynamically_loaded_constants: std::cell::RefCell::new(crate::det::HashSet::default()),
            strict_descendants: std::cell::RefCell::new(HashMap::default()),
            strict_descendants_index: None,
            track_pred_aliases: std::cell::Cell::new(None),
        }
    }

    pub(super) fn with_strict_descendants(
        mut self,
        index: &'a HashMap<ClassId, std::sync::Arc<[ClassId]>>,
    ) -> Self {
        self.strict_descendants_index = Some(index);
        self
    }

    fn is_form_builder(&self, id: &ClassId) -> bool {
        let mut current = Some(id);
        let mut seen = crate::det::HashSet::default();
        while let Some(c) = current {
            if c.0.as_str().trim_start_matches("::") == "ActionView::Helpers::FormBuilder" {
                return true;
            }
            if !seen.insert(c) {
                break;
            }
            current = self.classes.get(c).and_then(|info| info.parent.as_ref());
        }
        false
    }

    pub(super) fn with_dynamically_loaded_constants(
        self,
        names: impl IntoIterator<Item = String>,
    ) -> Self {
        self.dynamically_loaded_constants.borrow_mut().extend(names);
        self
    }

    /// The classes whose parent chain reaches `of`, in `classes`' iteration order.
    pub(super) fn strict_descendants(&self, of: &ClassId) -> std::sync::Arc<[ClassId]> {
        if let Some(index) = self.strict_descendants_index {
            return index.get(of).cloned().unwrap_or_else(|| std::sync::Arc::from([]));
        }
        if let Some(found) = self.strict_descendants.borrow().get(of) {
            return found.clone();
        }
        let classes = self.classes();
        let below = |id: &ClassId| {
            let mut seen = crate::det::HashSet::default();
            let mut current = classes.get(id).and_then(|c| c.parent.clone());
            while let Some(p) = current {
                if &p == of {
                    return true;
                }
                if !seen.insert(p.clone()) {
                    break;
                }
                current = classes.get(&p).and_then(|c| c.parent.clone());
            }
            false
        };
        let found: std::sync::Arc<[ClassId]> = classes.keys().filter(|id| below(id)).cloned().collect();
        self.strict_descendants.borrow_mut().insert(of.clone(), found.clone());
        found
    }

    /// Retype lambdas stored in this sequence once a later statement has
    /// called them. Evidence is re-read from the statement and from every
    /// stored lambda after each retype, so `run = ->(x) { add.call(x) }`
    /// seeds `add` once `x` is known. The call statement is retyped once
    /// at the end so its result sees the new returns.
    fn refine_lambda_locals(
        &self,
        exprs: &mut [Expr],
        stmt: usize,
        local_ctx: &mut Ctx,
        lambdas: &mut HashMap<Symbol, lambda_local::Stored>,
        last: &mut Ty,
    ) {
        let mut stmt_dirty = false;
        // Mutual recursion can wrap a parameter in a deeper array every
        // round (`f` calls `g` calls `f`). `merge` only unions, and that
        // union does not stop the nesting, so the loop needs a fuel cap.
        let mut rounds = lambdas.len().saturating_mul(4).saturating_add(4);
        loop {
            if rounds == 0 {
                break;
            }
            rounds -= 1;
            let names: Vec<Symbol> = lambdas.keys().cloned().collect();
            let mut seeded = Vec::new();
            for name in &names {
                let evidence = lambda_call_evidence(exprs, stmt, lambdas, name);
                let Some(stored) = lambdas.get_mut(name) else { continue };
                if lambda_local::merge(stored, &evidence) {
                    seeded.push(name.clone());
                }
            }
            if seeded.is_empty() {
                break;
            }
            stmt_dirty = true;
            self.retype_seeded_lambdas(exprs, local_ctx, lambdas, seeded);
        }
        if !stmt_dirty {
            return;
        }
        // The statement is the lambda assignment itself. It was retyped
        // with its seeds above; analyzing it again would type the lambda
        // with none.
        if lambdas.values().any(|stored| stored.index == stmt) {
            *last = exprs[stmt].ty.clone().unwrap_or_else(unknown);
            return;
        }
        *last = self.analyze_expr(&mut exprs[stmt], local_ctx);
    }

    /// Retype each seeded lambda, then any lambda whose body calls one
    /// whose type just changed. `merge` only unions, and a retype is
    /// skipped once the type stops moving, so the fuel cap is a backstop.
    fn retype_seeded_lambdas(
        &self,
        exprs: &mut [Expr],
        local_ctx: &mut Ctx,
        lambdas: &HashMap<Symbol, lambda_local::Stored>,
        seeded: Vec<Symbol>,
    ) {
        let mut pending = seeded;
        let mut fuel = lambdas.len().saturating_mul(lambdas.len()).saturating_add(1);
        while let Some(name) = pending.pop() {
            if fuel == 0 {
                break;
            }
            fuel -= 1;
            if !self.retype_stored_lambda(exprs, local_ctx, lambdas, &name) {
                continue;
            }
            for (other, stored) in lambdas.iter() {
                if other == &name || pending.contains(other) {
                    continue;
                }
                if !lambda_local::calls_in(&exprs[stored.index], &name).is_empty() {
                    pending.push(other.clone());
                }
            }
        }
    }

    /// Retype one stored lambda. False when its type did not change.
    fn retype_stored_lambda(
        &self,
        exprs: &mut [Expr],
        local_ctx: &mut Ctx,
        lambdas: &HashMap<Symbol, lambda_local::Stored>,
        name: &Symbol,
    ) -> bool {
        let Some(stored) = lambdas.get(name) else { return false };
        let index = stored.index;
        let mut ctx = stored.ctx.clone();
        let seeds = lambda_local::seeds_of(stored);
        for (other, ty) in &local_ctx.local_bindings {
            if lambdas.contains_key(other) {
                ctx.local_bindings.insert(other.clone(), ty.clone());
            }
        }
        *self.lambda_seeds.borrow_mut() = Some(seeds);
        let ty = self.analyze_expr(&mut exprs[index], &ctx);
        *self.lambda_seeds.borrow_mut() = None;
        let changed = local_ctx.local_bindings.get(name) != Some(&ty);
        local_ctx.local_bindings.insert(name.clone(), ty);
        changed
    }

    pub(super) fn with_module_self_types(mut self, types: &'a HashMap<ClassId, (ClassId, Ty)>) -> Self {
        self.module_self_types = Some(types);
        self
    }

    fn self_value_ty(&self, ctx: &Ctx) -> Option<&Ty> {
        let (module, _, false) = ctx.super_method.as_ref()? else { return None };
        let (lookup, value) = self.module_self_types?.get(module)?;
        (!ctx.class_side && matches!(ctx.self_ty.as_ref(), Some(Ty::Class { id, .. }) if id == lookup)).then_some(value)
    }

    pub(crate) fn with_materialized_associations(mut self, names: &'a crate::det::HashSet<Symbol>) -> Self {
        self.materialized_associations = Some(names);
        self
    }

    pub(crate) fn with_open_classes(mut self, open: &'a crate::analyze::open_classes::OpenClasses) -> Self {
        self.open_classes = Some(open);
        self
    }

    pub(crate) fn with_i18n(mut self, catalog: &'a crate::i18n::Catalog, helper_modules: &'a crate::det::HashSet<ClassId>) -> Self {
        self.i18n = Some(catalog);
        self.helper_modules = Some(helper_modules);
        self
    }

    pub(crate) fn with_helper_index(mut self, index: &'a HashMap<Symbol, ClassId>) -> Self {
        self.helper_index = Some(index);
        self
    }

    /// Share the analyzer's immutable source index across typing passes.
    pub(crate) fn with_const_resolver(mut self, resolver: std::sync::Arc<ConstResolver>) -> Self {
        self.const_resolver = Some(resolver);
        self
    }

    /// Roundhouse infers values; Rubydex supplies their declaration IDs.
    pub(super) fn with_typed_constants(
        mut self,
        values: &'a IdentityHashMap<DeclarationId, Ty>,
    ) -> Self {
        self.typed_constants = Some(values);
        self
    }

    pub(super) fn with_data_factories(mut self, factories: &'a HashMap<crate::span::Span, Ty>) -> Self {
        self.data_factories = Some(factories);
        self
    }

    pub(super) fn with_class_factories(mut self, factories: &'a HashMap<crate::span::Span, Ty>) -> Self {
        self.class_factories = Some(factories);
        self
    }

    pub(super) fn with_class_object_readers(
        mut self,
        readers: &'a HashMap<(ClassId, crate::dialect::MethodReceiver, Symbol), super::ClassObjectReaderKind>,
    ) -> Self {
        self.class_object_readers = Some(readers);
        self
    }

    pub(super) fn with_constant_predicates(mut self, predicates: &'a HashMap<(ClassId, Symbol), bool>) -> Self {
        self.constant_predicates = Some(predicates);
        self
    }

    pub(super) fn with_relation_params(mut self, params: &'a crate::analyze::relation_params::RelationParams) -> Self {
        self.relation_params = Some(params);
        self
    }

    pub(super) fn with_session_key_types(mut self, keys: &'a HashMap<String, Ty>) -> Self {
        self.session_key_types = Some(keys);
        self
    }

    pub(super) fn with_names_by_action(mut self, on: bool) -> Self {
        self.names_by_action = on;
        self
    }

    pub(super) fn with_ractor_lowered(mut self, lowered: bool) -> Self {
        self.ractor_lowered = lowered;
        self
    }

    pub(super) fn with_native_object_extend(mut self, enabled: bool) -> Self {
        self.native_object_extend = enabled;
        self
    }

    pub(super) fn with_app_defines_as_json(mut self, defines: bool) -> Self {
        self.app_defines_as_json = defines;
        self
    }

    pub(super) fn with_app_defines_custom_is_a(mut self, defines: bool) -> Self {
        self.app_defines_custom_is_a = defines;
        self
    }

    fn has_custom_is_a(&self) -> bool {
        if self.app_defines_custom_is_a {
            return true;
        }
        *self.has_custom_is_a.get_or_init(|| {
            let is_a = Symbol::from("is_a?");
            let kind_of = Symbol::from("kind_of?");
            self.classes.values().any(|info| {
                info.source_instance_methods.contains(&is_a)
                    || info.source_instance_methods.contains(&kind_of)
                    || info.source_class_methods.contains(&is_a)
                    || info.source_class_methods.contains(&kind_of)
            })
        })
    }

    pub(super) fn with_pagy(
        mut self,
        wrappers: &'a HashMap<ClassId, super::PagyWrapperKind>,
        default_limit: i64,
    ) -> Self {
        self.pagy_wrappers = Some(wrappers);
        self.pagy_default_limit = default_limit;
        self
    }

    pub(super) fn with_predicate_bodies(mut self, bodies: &'a HashMap<(ClassId, Symbol), (Vec<Symbol>, Expr)>) -> Self {
        self.predicate_bodies = Some(bodies);
        self
    }

    /// Name the app's inquirer-returning methods, so their predicates
    /// type as Bool instead of failing dispatch on `Str`.
    pub fn with_inquirers(
        mut self,
        inquirers: &'a crate::det::HashSet<Symbol>,
    ) -> Self {
        self.inquirers = Some(inquirers);
        self
    }

    /// Analyze an expression: compute its type, populate `expr.ty`,
    /// return the computed type. Recurses into sub-expressions, which
    /// in turn get their `ty` populated. After typing, runs a
    /// diagnostic-detection pass on the node to flag sites the body-
    /// typer recognizes as user errors (Incompatible `+`, …). The
    /// annotation rides with the IR so emitters can render a runtime
    /// raise-equivalent without re-classifying.
    pub fn analyze_expr(&self, expr: &mut Expr, ctx: &Ctx) -> Ty {
        self.analyze_expr_role(expr, ctx, false)
    }

    /// [`Self::analyze_expr`] for a method's whole body. A body that is
    /// one `p ||= v` is typed as the one statement of a sequence, as any
    /// longer body's `||=` is: the call-site deferral
    /// (`Ctx::unseen_params`) and the dead default (`expr::DEAD_OR_ASSIGN`)
    /// are decided per statement, and `def pick(kind = nil) = kind ||=
    /// Class.new(Base)` is the same `||=` as one with a statement before it.
    pub fn analyze_method_body(&self, body: &mut Expr, ctx: &Ctx) -> Ty {
        if !matches!(&*body.node, ExprNode::OpAssign { target: LValue::Var { .. }, op: crate::expr::OpAssignOp::OrOr, .. }) {
            return self.analyze_expr(body, ctx);
        }
        let span = body.span;
        let stmt = std::mem::replace(body, Expr::new(span, ExprNode::Lit { value: Literal::Nil }));
        let mut seq = Expr::new(span, ExprNode::Seq { exprs: vec![stmt] });
        let ty = self.analyze_expr(&mut seq, ctx);
        if let ExprNode::Seq { exprs } = &mut *seq.node {
            if let Some(stmt) = exprs.pop() {
                *body = stmt;
            }
        }
        ty
    }

    fn analyze_receiver(&self, expr: &mut Expr, ctx: &Ctx) -> Ty {
        self.analyze_expr_role(expr, ctx, true)
    }

    fn guard_multi_subexpr_aliases(expr: &Expr, ctx: &Ctx) -> Option<Ctx> {
        match &*expr.node {
            ExprNode::Send { .. }
            | ExprNode::Array { .. }
            | ExprNode::Hash { .. }
            | ExprNode::StringInterp { .. }
            | ExprNode::Range { .. }
            | ExprNode::Apply { .. }
            | ExprNode::Yield { .. }
            | ExprNode::OpAssign { .. }
            | ExprNode::MultiAssign { .. }
            | ExprNode::Super { .. }
            | ExprNode::ForwardKeywordsWithPairs { .. }
            | ExprNode::MatchPredicate { .. }
            | ExprNode::MatchRequired { .. }
            | ExprNode::Splat { .. }
            | ExprNode::KeywordSplat { .. }
            | ExprNode::MethodRef { .. } => {
                let need_alias_check =
                    !ctx.pred_aliases.aliases_is_empty() && !ctx.pred_aliases.is_verified_clean();
                let need_deferred_merge = !ctx.pred_aliases.is_deferred_subtree_merged();
                if !need_alias_check && !need_deferred_merge {
                    return None;
                }
                let mut writes = narrowing::WriteSummary::default();
                narrowing::collect_local_writes(expr, &mut writes);
                // Only skip cloning when `deferred_subtree_merged` is already
                // true and there are neither writes nor live aliases; otherwise
                // mark `deferred_subtree_merged` once at the subtree root so
                // every nested child skips re-walking in O(1).
                if !need_deferred_merge && writes.is_empty() && ctx.pred_aliases.aliases_is_empty()
                {
                    return None;
                }
                let mut safe_ctx = ctx.clone();
                if need_deferred_merge {
                    safe_ctx.pred_aliases.merge_deferred(&writes);
                    safe_ctx.pred_aliases.set_deferred_subtree_merged(true);
                }
                if writes.dynamic
                    || (need_alias_check
                        && (writes.wildcard
                            || safe_ctx.pred_aliases.touches_any_alias(&writes.written)))
                {
                    safe_ctx.pred_aliases.after_writes(&writes);
                } else if need_alias_check {
                    safe_ctx.pred_aliases.mark_verified_clean();
                }
                debug_assert!(safe_ctx.pred_aliases.verified_clean_invariant());
                Some(safe_ctx)
            }
            ExprNode::Assign { target, .. } => {
                let mut writes = narrowing::WriteSummary::default();
                match target {
                    LValue::Attr { recv, .. } => narrowing::collect_local_writes(recv, &mut writes),
                    LValue::Index { recv, index } => {
                        narrowing::collect_local_writes(recv, &mut writes);
                        narrowing::collect_local_writes(index, &mut writes);
                    }
                    _ => return None,
                }
                if writes.is_empty() {
                    return None;
                }
                let mut safe_ctx = ctx.clone();
                safe_ctx.pred_aliases.merge_deferred(&writes);
                safe_ctx.pred_aliases.after_writes(&writes);
                Some(safe_ctx)
            }
            _ => None,
        }
    }

    fn record_pred_alias_assign(
        &self,
        stmt: &Expr,
        pre_stmt_aliases: &narrowing::PredAliases,
        pre_stmt_binding_names: &crate::det::HashSet<Symbol>,
        local_ctx: &mut Ctx,
    ) {
        let mut chained_locals: Vec<Symbol> = Vec::new();
        let mut target_exprs: Vec<&Expr> = Vec::new();
        let mut rhs: &Expr = stmt;
        while let ExprNode::Assign { target, value } = &*rhs.node {
            match target {
                LValue::Var { name, .. } => chained_locals.push(name.clone()),
                LValue::Attr { recv, .. } => target_exprs.push(recv),
                LValue::Index { recv, index } => {
                    target_exprs.push(recv);
                    target_exprs.push(index);
                }
                _ => {}
            }
            rhs = value;
        }
        let entry = if !chained_locals.is_empty() && !pre_stmt_aliases.is_dynamic() {
            let pre_stmt_is_real_local = |n: &Symbol| {
                pre_stmt_binding_names.contains(n) && !pre_stmt_aliases.is_reader_narrowed(n)
            };
            let reader = |n: &Symbol| self.self_attribute_ty(n, local_ctx);
            let member = |l: &Symbol, a: &Symbol| self.member_attribute_ty(l, a, local_ctx);
            let pred_alias = |n: &Symbol| pre_stmt_aliases.resolve(n);
            let probe = narrowing::Probe {
                reader: &reader,
                member: &member,
                is_local: &pre_stmt_is_real_local,
                pred_alias: &pred_alias,
                class_side: local_ctx.class_side,
            };
            narrowing::extract_alias_entry(
                rhs,
                &chained_locals,
                &target_exprs,
                pre_stmt_aliases,
                &pre_stmt_is_real_local,
                &probe,
            )
        } else {
            None
        };
        local_ctx.pred_aliases.after_expr(stmt);
        if let Some(entry) = entry {
            if !local_ctx.pred_aliases.is_dynamic() {
                for name in &chained_locals {
                    local_ctx.pred_aliases.insert_alias(name.clone(), entry.clone());
                }
            }
        }
    }

    fn analyze_expr_role(&self, expr: &mut Expr, ctx: &Ctx, receiver: bool) -> Ty {
        // The outermost call types a whole body: count the locals it binds.
        let root = self.inquirers.is_some() && self.scope_bindings.borrow().is_none();
        if root {
            *self.scope_bindings.borrow_mut() = Some(active_storage::ScopeBindings::of(expr));
        }
        let pred_root = self.track_pred_aliases.get().is_none();
        if pred_root {
            self.track_pred_aliases
                .set(Some(narrowing::has_predicate_alias_candidate(expr)));
        }
        if let ExprNode::If { cond, else_branch, .. } = &*expr.node
            && self.superclass_never_responds(cond, ctx)
        {
            *expr = else_branch.clone();
        }
        // `if devise_mapping.validatable?` over a predicate that answers one constant: Ruby takes one branch, and the
        // other, typed, would report what never runs.
        let mut evaluated = Vec::new();
        if let ExprNode::If { cond, .. } = &mut *expr.node
            && let Some(answer) = self.constant_predicate_parts(cond, ctx, &mut evaluated)
            && let ExprNode::If { cond, then_branch, else_branch } = &*expr.node
        {
            let (kept, dropped) = if answer { (then_branch.clone(), else_branch.clone()) } else { (else_branch.clone(), then_branch.clone()) };
            let branch = declare_dropped_locals(kept, &dropped, cond, ctx);
            // Not the branch alone where the condition runs code (`fetch_resource.respond_to?(:m)`): Ruby still runs it.
            *expr = if evaluated.is_empty() {
                branch
            } else {
                let span = expr.span;
                evaluated.push(branch);
                Expr::new(span, ExprNode::Seq { exprs: evaluated })
            };
        }
        // `a && b` whose left answers false (`resource.respond_to?(:m) && resource.m`): Ruby answers the left and never
        // evaluates the right, which, typed, would report what never runs.
        if let ExprNode::BoolOp { left, op, .. } = &mut *expr.node
            && let Some(answer) = self.constant_predicate(left, ctx)
            && answer == matches!(op, crate::expr::BoolOpKind::Or)
        {
            let left = left.clone();
            *expr = left;
        }
        if matches!(&*expr.node, ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, .. }) {
            self.fold_redundant_time_with_zone_or(expr, ctx);
        }
        // A direct self receiver keeps main's lookup type and identity evidence.
        let ty = if receiver && matches!(&*expr.node, ExprNode::SelfRef) {
            ctx.self_ty.clone().unwrap_or_else(unknown)
        } else if self.track_pred_aliases.get() == Some(true) {
            if let Some(safe_ctx) = Self::guard_multi_subexpr_aliases(expr, ctx) {
                self.compute(expr, &safe_ctx)
            } else {
                self.compute(expr, ctx)
            }
        } else {
            self.compute(expr, ctx)
        };
        if pred_root {
            self.track_pred_aliases.set(None);
        }
        if root {
            *self.scope_bindings.borrow_mut() = None;
        }
        // Not overwritten by a re-analysis that knows less: the i18n lowering stamps the `I18n` runtime calls it writes, which the app registry does not carry. Only those: elsewhere the re-analysis is the newer fact
        let ty = match (&ty, &expr.ty, &*expr.node) {
            (fresh, Some(stamped), ExprNode::Send { recv: Some(r), .. })
                if matches!(fresh, Ty::Untyped | Ty::Var { .. })
                    && !stamped.is_open()
                    && matches!(&*r.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "I18n") =>
            {
                stamped.clone()
            }
            _ => ty,
        };
        let ty = send::kept_list_find(expr, self.list_find_of_a_class(expr, ty, ctx));
        expr.ty = Some(ty.clone());
        expr.decisions &= !crate::expr::CLASS_OBJECT_VALUE;
        if self.is_class_object(expr, ctx) || self.each_branch_is_class_object(expr, ctx) {
            expr.decisions |= crate::expr::CLASS_OBJECT_VALUE;
            let runtime_class = matches!(&*expr.node, ExprNode::Send { recv, method, .. } if method.as_str() == "singleton_class"
                    && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)))
                || (matches!(&*expr.node, ExprNode::Send { method, .. } if method.as_str() == "new")
                    && !self.class_factories.is_some_and(|factories| factories.contains_key(&expr.span)));
            if runtime_class {
                expr.decisions |= crate::expr::RUNTIME_CLASS_OBJECT;
            }
        }
        diagnostic::detect_diagnostic(expr);
        ty
    }

    /// Pattern-side expressions use ordinary expression/constant resolution;
    /// recognizing pattern syntax does not grant unknown classes new support.
    fn analyze_match_pattern_constants(&self, pattern: &mut MatchPattern, ctx: &Ctx) {
        pattern.for_each_expr_mut(&mut |expr| { self.analyze_expr(expr, ctx); });
    }

    /// The locals a `MatchPattern` binds when it matches, typed against
    /// `subject_ty` — the static type of the value being tested AT
    /// THIS POSITION (the `CaseMatch` scrutinee at the top level, `None`
    /// for anything nested inside an `Array`/`Find` pattern, whose
    /// `deconstruct` return isn't modeled positionally).
    ///
    /// Only a *plain* `Hash` pattern (no `constant` narrowing) against a
    /// statically `Hash[Symbol, V]`-typed subject gets typed key
    /// bindings, and every key gets the SAME `V` — `Ty::Hash` has no
    /// per-key shape, so `{status:, data:}` against `Hash[Sym, String]`
    /// types both `status` and `data` as `String`, which is exactly
    /// right for a value-omission bind (`data:`) and merely
    /// conservative for one with an explicit sub-pattern. A
    /// `constant`-narrowed `Hash`/`Array` pattern (`Success(value:)`,
    /// `Success(page)`) always types its bindings `Untyped`: reading a
    /// narrowing class's own attribute types back out (real
    /// `deconstruct_keys` fidelity) is future work, and every one of
    /// those constants in the Procore survey is a gem class the
    /// registry doesn't know regardless, so today the two cases collapse
    /// to the same answer.
    fn match_pattern_bindings(
        &self,
        pattern: &MatchPattern,
        subject_ty: Option<&Ty>,
    ) -> Vec<(Symbol, Ty)> {
        match pattern {
            MatchPattern::Value { .. } | MatchPattern::Nil => Vec::new(),
            MatchPattern::Bind { name } => {
                vec![(name.clone(), subject_ty.cloned().unwrap_or(Ty::Untyped))]
            }
            MatchPattern::Capture { pattern, name } => {
                let mut out = self.match_pattern_bindings(pattern, subject_ty);
                out.push((name.clone(), subject_ty.cloned().unwrap_or(Ty::Untyped)));
                out
            }
            // Ruby permits `_`-prefixed bindings in alternatives. A
            // different alternative can succeed without that binding.
            MatchPattern::Alt { alternatives } => alternatives.iter()
                .flat_map(|p| self.match_pattern_bindings(p, subject_ty))
                .map(|(name, ty)| (name, union_of(ty, Ty::Nil))).collect(),
            MatchPattern::Array { pre, rest, post, .. } => {
                let mut out = Vec::new();
                for p in pre.iter().chain(post.iter()) {
                    out.extend(self.match_pattern_bindings(p, None));
                }
                if let Some(Some(name)) = rest {
                    out.push((name.clone(), Ty::Untyped));
                }
                out
            }
            MatchPattern::Find { middle, pre_rest, post_rest, .. } => {
                let mut out = Vec::new();
                for p in middle {
                    out.extend(self.match_pattern_bindings(p, None));
                }
                if let Some(name) = pre_rest {
                    out.push((name.clone(), Ty::Untyped));
                }
                if let Some(name) = post_rest {
                    out.push((name.clone(), Ty::Untyped));
                }
                out
            }
            MatchPattern::Hash { constant, pairs, rest } => {
                let value_ty = if constant.is_none() {
                    match subject_ty {
                        Some(Ty::Hash { key, value }) if matches!(**key, Ty::Sym) => {
                            Some((**value).clone())
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                let mut out = Vec::new();
                for (key, sub) in pairs {
                    match sub {
                        Some(p) => out.extend(self.match_pattern_bindings(p, value_ty.as_ref())),
                        None => out.push((key.clone(), value_ty.clone().unwrap_or(Ty::Untyped))),
                    }
                }
                if let Some(HashRest::Collect { name }) = rest {
                    // The rest is a Hash returned by deconstruct_keys,
                    // never the deconstructed object. Unmatched keys
                    // need not be symbols, even though pattern keys are.
                    let rest_ty = match subject_ty {
                        Some(ty @ Ty::Hash { .. }) if constant.is_none() => ty.clone(),
                        _ => Ty::Hash { key: std::sync::Arc::new(Ty::Untyped), value: std::sync::Arc::new(Ty::Untyped) },
                    };
                    out.push((name.clone(), rest_ty));
                }
                out
            }
        }
    }

    /// Matches nested in expressions can bind locals too. Conditional
    /// matches may keep a prior/nil value; a required-match statement
    /// definitely binds on the continuing path.
    fn propagate_match_bindings(&self, expr: &Expr, ctx: &mut Ctx, definite: bool) {
        if matches!(&*expr.node, ExprNode::Lambda { .. } | ExprNode::Let { .. }) { return; }
        let mut bind = |pattern: &MatchPattern, subject_ty: Option<&Ty>| {
            for (name, ty) in self.match_pattern_bindings(pattern, subject_ty) {
                let ty = if definite && matches!(&*expr.node, ExprNode::MatchRequired { .. }) {
                    ty
                } else {
                    union_of(ctx.local_bindings.get(&name).cloned().unwrap_or(Ty::Nil), ty)
                };
                ctx.class_objects.remove(&name);
                ctx.query_class_objects.remove(&name);
                ctx.pred_aliases.clear_reader_narrowed(&name);
                ctx.local_bindings.insert(name, ty);
            }
        };
        match &*expr.node {
            ExprNode::CaseMatch { scrutinee, arms, .. } => {
                for arm in arms { bind(&arm.pattern, scrutinee.ty.as_ref()); }
            }
            ExprNode::MatchPredicate { value, pattern } | ExprNode::MatchRequired { value, pattern } => {
                bind(pattern, value.ty.as_ref());
            }
            _ => {}
        }
        expr.node.for_each_child(&mut |child| self.propagate_match_bindings(child, ctx, false));
    }

    /// The type of `name` when it is an attribute of the class `self` is an
    /// instance of: a column or an `attr_accessor`/`attr_reader`, its own or an
    /// ancestor's. Such a read is a plain state read, which is what lets a
    /// guard on it (`expires_at.present? && expires_at > now`) speak for
    /// the reads that follow it the way a guard on a local does.
    ///
    /// The type is the reader's, not the column's: `serialize :metadata`,
    /// an enum or a money column registers a reader that answers something
    /// other than the storage type, and `return if metadata.nil?` must not
    /// narrow the reads after it back to the column's `String`.
    fn self_attribute_ty(&self, name: &Symbol, ctx: &Ctx) -> Option<Ty> {
        let Some(Ty::Class { id, .. }) = &ctx.self_ty else {
            return None;
        };
        let mut cursor = Some(id.clone());
        // Bounded: a parent link that cycles must not hang the typer.
        for _ in 0..16 {
            let Some(cur) = cursor else { break };
            let Some(info) = self.classes.get(&cur) else { break };
            if let Some(ty) = info.attributes.fields.get(name) {
                return Some(info.instance_methods.get(name).unwrap_or(ty).clone());
            }
            cursor = info.parent.clone();
        }
        None
    }

    /// The type of `local.attr` when that read is a stable attribute read:
    /// `local` is bound to a record class, and `attr` is a schema column (or
    /// `attr_accessor`) of it or of an ancestor, with no `def attr` of the
    /// app's own along the way. Such a read is a plain state read, so two
    /// reads with no write between them see the same value and a guard on
    /// one speaks for the other. A user-defined `attr` may compute anything,
    /// so it never qualifies.
    fn member_attribute_ty(&self, local: &Symbol, attr: &Symbol, ctx: &Ctx) -> Option<Ty> {
        let Some(Ty::Class { id, .. }) = ctx.local_bindings.get(local) else {
            return None;
        };
        let mut cursor = Some(id.clone());
        // Bounded: a parent link that cycles must not hang the typer.
        for _ in 0..16 {
            let cur = cursor?;
            let info = self.classes.get(&cur)?;
            if info.overridden_attributes.contains(attr) {
                return None;
            }
            if let Some(field) = info.attributes.fields.get(attr) {
                let ty = info.instance_methods.get(attr).unwrap_or(field);
                return Some(ty.clone());
            }
            cursor = info.parent.clone();
        }
        None
    }

    fn is_live_class(&self, expr: &Expr, ctx: &Ctx) -> bool {
        match &*expr.node {
            ExprNode::SelfRef => ctx.class_side && !ctx.building_self,
            ExprNode::Const { .. } => self.is_class_object(expr, ctx),
            ExprNode::Var { name, .. } => ctx.class_objects.contains(name) && ctx.live_class_locals.contains(name),
            _ => false,
        }
    }

    fn class_factory_receiver(&self, receiver: &Expr, method: &Symbol, ctx: &Ctx) -> bool {
        if method.as_str() != "new" { return false; }
        let ExprNode::Const { path } = &*receiver.node else { return false };
        let names: Vec<_> = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect();
        let [name @ ("Class" | "Module")] = names.as_slice() else { return false };
        self.is_class_object(receiver, ctx)
            && self.const_resolver.as_ref().is_none_or(|r| r.is_runtime_class(receiver.span, path, name))
            && !self.owns_operator(receiver.ty.as_ref(), method, true)
            && !self.owns_operator(receiver.ty.as_ref(), &Symbol::from("initialize"), false)
    }

    fn has_singleton_class(&self, ty: Option<&Ty>, class_object: bool, method: &Symbol) -> bool {
        let instance = matches!(ty, Some(Ty::Class { id, .. })
            if self.classes().contains_key(id)
                && !matches!(id.0.as_str(), "Integer" | "Float" | "Symbol" | "Rational" | "Complex" | "NilClass" | "TrueClass" | "FalseClass")
                && self.has_kernel(id));
        (class_object || instance) && !self.owns_operator(ty, method, class_object)
    }

    // BasicObject instances do not answer Kernel#singleton_class unless
    // their ancestry includes Kernel. An unknown parent proves neither.
    fn has_kernel(&self, id: &ClassId) -> bool {
        let mut current = Some(id);
        for _ in 0..32 {
            let Some(id) = current else { return true };
            if id.0.as_str() == "Object" { return true; }
            let Some(class) = self.classes.get(id) else { return false };
            if class.includes.iter().any(|id| id.0.as_str() == "Kernel") { return true; }
            if id.0.as_str() == "BasicObject" { return false; }
            current = class.parent.as_ref();
        }
        false
    }

    /// Identity evidence for Module protocol, independent of nominal instance type.
    fn is_class_object(&self, expr: &Expr, ctx: &Ctx) -> bool {
        if self.class_factories.is_some_and(|factories| factories.contains_key(&expr.span)) {
            return true;
        }
        match &*expr.node {
            ExprNode::SelfRef => ctx.class_side,
            ExprNode::Var { name, .. } => ctx.class_objects.contains(name),
            ExprNode::Const { path } => {
                if expr.decisions & crate::expr::RESOLVED_CLASS_REF != 0 { return true; }
                if let Some(answer) = self.const_resolver.as_ref().and_then(|r| r.reference(expr.span, path)) {
                    if let Some(resolved) = answer {
                        return matches!(resolved, ResolvedConstant::Namespace { .. });
                    }
                }
                // An exact modeled namespace is valid without a source document.
                // A typed VALUE constant, even with the same nominal type, is not.
                let id = written_class_id(path);
                let value = if let [name] = path.as_slice() {
                    ctx.constants.get_own(name).or_else(|| ctx.constants.get_global(name))
                } else { None };
                if value.is_some() {
                    return false;
                }
                // Lowerers retype with a partial registry (no stdlib seed).
                // A Const whose computed type is the written class itself is
                // still the class object — `RecordNotFound < StandardError`
                // must stay Module#<, not Incompatible value comparison.
                self.classes.contains_key(&id)
                    || matches!(
                        expr.ty.as_ref(),
                        Some(Ty::Class { id: ty_id, .. }) if *ty_id == id
                    )
            }
            // Kernel#singleton_class answers the receiver's own singleton
            // class, one class object unique to that receiver: no subclass
            // can stand in, unlike `x.class` on a nominal type. Only for a
            // proven class/module object or an instance of a known
            // non-immediate class (`1.singleton_class` raises TypeError),
            // and not where an app method overrides it.
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if method.as_str() == "singleton_class" && args.is_empty() =>
            {
                self.has_singleton_class(r.ty.as_ref(), self.is_class_object(r, ctx), method)
            }
            ExprNode::Send { recv: None, method, args, block: None, .. }
                if method.as_str() == "singleton_class" && args.is_empty() =>
            {
                self.has_singleton_class(ctx.self_ty.as_ref(), ctx.class_side, method)
            }
            // `Module.new` / `Class.new(Parent)` answer a fresh module or
            // class, unless the app overrides `new` on them.
            ExprNode::Send { recv: Some(r), method, args, block: None, .. } if method.as_str() == "const_get" => {
                self.const_get_namespace(r, method, args, ctx).is_some()
            }
            ExprNode::Send { recv: Some(r), method, .. } => self.class_factory_receiver(r, method, ctx),
            _ => false,
        }
    }

    // Every class the literals fit, not only those the interpolated value can name: no value set is tracked for it.
    fn constantized_candidates(&self, recv: &Expr, method: &Symbol) -> Option<Ty> {
        // Not unbounded: `"#{type}Serializer"` fits hundreds of classes, past where a union is worth carrying.
        const MOST: usize = 64;
        let nil = match method.as_str() {
            "constantize" => false,
            "safe_constantize" => true,
            _ => return None,
        };
        // Not only a typed entry: an early round knows the app's own definition by name alone.
        if self.lookup_string_instance(method).is_some()
            || self.classes().get(&ClassId(Symbol::from("String"))).is_some_and(|c| c.source_instance_methods.contains(method))
        {
            return None;
        }
        // An interpolation is a hole that may stand for any text, `::` and "" included, not one constant segment.
        let mut pieces: Vec<Option<String>> = Vec::new();
        fn read(name: &Expr, pieces: &mut Vec<Option<String>>) {
            let text = |value: &str, pieces: &mut Vec<Option<String>>| match pieces.last_mut() {
                Some(Some(text)) => text.push_str(value),
                _ => pieces.push(Some(value.to_string())),
            };
            match &*name.node {
                ExprNode::StringInterp { parts } => {
                    for part in parts {
                        match part {
                            crate::expr::InterpPart::Text { value } => text(value, pieces),
                            crate::expr::InterpPart::Expr { .. } => pieces.push(None),
                        }
                    }
                }
                ExprNode::Lit { value: crate::expr::Literal::Str { value } } => text(value, pieces),
                ExprNode::Send { recv: Some(left), method, args, block: None, .. } if method.as_str() == "+" && args.len() == 1 => {
                    read(left, pieces);
                    read(&args[0], pieces);
                }
                _ => pieces.push(None),
            }
        }
        // Not a lone literal: that name is one constant, which the lookup of a plain literal settles.
        if !matches!(&*recv.node, ExprNode::StringInterp { .. } | ExprNode::Send { .. }) {
            return None;
        }
        read(recv, &mut pieces);
        if !pieces.iter().any(|p| p.as_ref().is_some_and(|t| t.chars().any(|c| c.is_ascii_alphanumeric()))) {
            return None;
        }
        let fits = |name: &str| -> bool {
            let mut rest = name;
            let mut hole = false;
            for (i, piece) in pieces.iter().enumerate() {
                let Some(text) = piece else {
                    hole = true;
                    continue;
                };
                let last = i + 1 == pieces.len();
                rest = match (hole, last) {
                    (false, true) => return rest == text,
                    (false, false) => match rest.strip_prefix(text.as_str()) {
                        Some(after) => after,
                        None => return false,
                    },
                    (true, true) => return rest.ends_with(text.as_str()),
                    (true, false) => match rest.find(text.as_str()) {
                        Some(at) => &rest[at + text.len()..],
                        None => return false,
                    },
                };
                hole = false;
            }
            hole || rest.is_empty()
        };
        // Not the full name alone: each nested segment of `const_get` also finds its namespace's ancestors' constants (`Child::Note` is `Parent::Note`).
        let classes = self.classes();
        let leading_hole = matches!(pieces.first(), Some(None));
        let mut descendants: HashMap<&str, Vec<&str>> = HashMap::default();
        for (id, _) in classes.iter().filter(|_| !leading_hole) {
            let mut seen: std::collections::HashSet<&ClassId> = std::collections::HashSet::new();
            let mut stack = vec![id];
            while let Some(at) = stack.pop() {
                let Some(info) = classes.get(at) else { continue };
                for up in info.parent.iter().chain(info.includes.iter()) {
                    if up != id && seen.insert(up) {
                        descendants.entry(up.0.as_str()).or_default().push(id.0.as_str());
                        stack.push(up);
                    }
                }
            }
        }
        // Not one substitution: `Leaf::Branch::Note` reaches `Base::Note` through `Root::Branch < Base`, so a namespace's own paths compose.
        // Not every head: one the pattern's leading literal already rules out cannot start a fitting name.
        let opens = |head: &str| -> bool {
            let starts = |mut rest: &str| -> bool {
                for piece in &pieces {
                    let Some(text) = piece else { return true };
                    if rest.len() <= text.len() {
                        return text.starts_with(rest);
                    }
                    let Some(after) = rest.strip_prefix(text.as_str()) else { return false };
                    rest = after;
                }
                rest.is_empty()
            };
            starts(&format!("{head}::")) || starts(&format!("::{head}::"))
        };
        type Memo<'n> = HashMap<&'n str, Option<std::rc::Rc<Vec<String>>>>;
        fn paths<'n>(name: &'n str, descendants: &HashMap<&'n str, Vec<&'n str>>, opens: &dyn Fn(&str) -> bool, memo: &mut Memo<'n>, budget: &mut usize) -> Option<std::rc::Rc<Vec<String>>> {
            match memo.get(name) {
                Some(Some(done)) => return Some(done.clone()),
                // Not followed round a cycle (`OpenSSL::Digest::SHA1 < OpenSSL::Digest`): it only repeats a segment, `SHA1::SHA1`.
                Some(None) => return Some(Default::default()),
                None => {}
            }
            memo.insert(name, None);
            let mut out = Vec::new();
            match name.rsplit_once("::") {
                None => out.push(name.to_string()),
                Some((namespace, last)) => {
                    let below = descendants.get(namespace).map(Vec::as_slice).unwrap_or_default();
                    for owner in std::iter::once(&namespace).chain(below.iter()) {
                        let heads = paths(owner, descendants, opens, memo, budget)?;
                        for head in heads.iter().filter(|h| opens(h)) {
                            *budget = budget.checked_sub(1)?;
                            out.push(format!("{head}::{last}"));
                        }
                    }
                }
            }
            let done = std::rc::Rc::new(out);
            memo.insert(name, Some(done.clone()));
            Some(done)
        }
        // Not unbounded: past these, the call stays untyped rather than miss a path.
        let mut budget: usize = 1 << 16;
        let mut memo: Memo<'_> = HashMap::default();
        let mut variants: Vec<Ty> = Vec::new();
        // Not searched behind a leading hole: no head is ruled out there, so any nested class whose last segment the tail admits stands in.
        let tail_admits = |name: &str| -> bool {
            let Some((_, last)) = name.rsplit_once("::") else { return false };
            match pieces.last() {
                Some(Some(text)) => match text.rsplit_once("::") {
                    Some((_, tail)) => last == tail,
                    None => last.ends_with(text.as_str()),
                },
                _ => true,
            }
        };
        for id in self.classes().keys() {
            let name = id.0.as_str();
            // Not the name alone: constantize drops a leading `::`, which empty holes before a `::` leave.
            let fitting = if leading_hole {
                fits(name) || fits(&format!("::{name}")) || tail_admits(name)
            } else {
                paths(name, &descendants, &opens, &mut memo, &mut budget)?.iter().any(|n| fits(n) || fits(&format!("::{n}")))
            };
            if fitting {
                variants.push(Ty::Class { id: ClassId(Symbol::from("Class")), args: vec![Ty::Class { id: id.clone(), args: vec![].into() }].into() });
            }
        }
        if variants.is_empty() || variants.len() > MOST {
            return None;
        }
        if nil {
            variants.push(Ty::Nil);
        }
        Ty::canonicalize_variants(&mut variants);
        Some(if variants.len() == 1 { variants.pop().unwrap() } else { Ty::Union { variants: variants.into() } })
    }

    /// `Models.const_get("Auth")`: the class or module the literal name nests under a class object. Only one the
    /// registry has at that full name: a miss in it may still find an ancestor's or Object's constant at run time.
    fn const_get_namespace(&self, recv: &Expr, method: &Symbol, args: &[Expr], ctx: &Ctx) -> Option<ClassId> {
        // (not a class's own `const_get`, which answers whatever it returns)
        if method.as_str() != "const_get" || !self.is_class_object(recv, ctx) || self.owns_operator(recv.ty.as_ref(), method, true) {
            return None;
        }
        let [arg] = args else { return None };
        let name = match &*arg.node {
            ExprNode::Lit { value: crate::expr::Literal::Str { value } } => value.clone(),
            ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => value.as_str().to_string(),
            _ => return None,
        };
        let Some(Ty::Class { id, .. }) = recv.ty.as_ref() else { return None };
        if name.is_empty() || name.starts_with("::") {
            return None;
        }
        // (Object's own constants are the top level's: `Object.const_get("Plugs")` is `::Plugs`)
        let full = if id.0.as_str() == "Object" { name } else { format!("{}::{name}", id.0.as_str()) };
        let id = ClassId(Symbol::from(full));
        self.classes().contains_key(&id).then_some(id)
    }

    fn constant_predicate(&self, cond: &mut Expr, ctx: &Ctx) -> Option<bool> {
        self.constant_predicate_parts(cond, ctx, &mut Vec::new())
    }

    /// [`Self::constant_predicate`], with each operand Ruby evaluates that may run code pushed to `evaluated`, in order.
    fn constant_predicate_parts(&self, cond: &mut Expr, ctx: &Ctx, evaluated: &mut Vec<Expr>) -> Option<bool> {
        // `devise_mapping.lockable? && resource_class.unlock_strategy_enabled?(:email)`: Ruby never evaluates the right.
        if let ExprNode::BoolOp { left, op, right, .. } = &mut *cond.node {
            let short = matches!(op, crate::expr::BoolOpKind::Or);
            return match self.constant_predicate_parts(left, ctx, evaluated)? {
                answer if answer == short => Some(short),
                _ => self.constant_predicate_parts(right, ctx, evaluated),
            };
        }
        // `if unlockable?(resource)`: a predicate of the class's own whose body is a condition over what it is passed.
        self.constant_predicates?;
        let mut body_runs = false;
        let answer = match self.inlined_predicate(cond, ctx, &mut body_runs) {
            Some(answer) => answer,
            None => self.constant_predicate_leaf(cond, ctx)?,
        };
        let plain = |e: &Expr| matches!(&*e.node, ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::SelfRef | ExprNode::Lit { .. } | ExprNode::Const { .. });
        // Nor a predicate whose own body runs code (`fetch_resource.respond_to?(:missing)`): the call is what runs it.
        if body_runs || !matches!(&*cond.node, ExprNode::Send { recv, args, .. } if recv.as_ref().is_none_or(|r| plain(r)) && args.iter().all(plain)) {
            evaluated.push(cond.clone());
        }
        Some(answer)
    }

    /// Whether the program reopens a core class `ty` may be with its own `respond_to?` or `respond_to_missing?`, or
    /// its own `asked`, whose visibility it may change.
    fn builtin_reopens_respond_to(&self, ty: &Ty, asked: &Symbol) -> bool {
        let class = |t: &Ty| match t {
            Ty::Array { .. } => Some("Array"),
            Ty::Hash { .. } => Some("Hash"),
            Ty::Str => Some("String"),
            _ => None,
        };
        let variants: Vec<&Ty> = match ty {
            Ty::Union { variants } => variants.iter().collect(),
            t => vec![t],
        };
        variants.iter().filter_map(|t| class(t)).any(|name| {
            let id = ClassId(Symbol::from(name));
            self.chain_defines(&id, &Symbol::from("respond_to?")) || self.chain_defines(&id, &Symbol::from("respond_to_missing?")) || self.chain_defines(&id, asked)
        })
    }

    fn constant_predicate_leaf(&self, cond: &mut Expr, ctx: &Ctx) -> Option<bool> {
        let predicates = self.constant_predicates?;
        // `respond_to?(:disable_warnings)` in a class method (OmniAuth's `KeyStore.override_logging`): true where the
        // class side's chain defines it, which every class below answers too.
        // Not false where nothing defines it: a subclass the call runs on may.
        if let ExprNode::Send { recv: None, method, args, block: None, .. } = &*cond.node
            && method.as_str() == "respond_to?"
            && ctx.class_side
            && let [name] = args.as_slice()
            && let ExprNode::Lit { value: Literal::Sym { value: asked } } = &*name.node
            && let Some(Ty::Class { id, .. }) = ctx.self_ty.as_ref()
            && self.class_side_defines(id, asked)
            && !self.class_side_defines(id, &Symbol::from("respond_to?"))
        {
            return Some(true);
        }
        let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &mut *cond.node else { return None };
        // `resource.respond_to?(:unlock_access!)` on a model that is not `:lockable`: nothing in its chain answers it.
        if method.as_str() == "respond_to?"
            && let [name] = args.as_slice()
            && let ExprNode::Lit { value: Literal::Sym { value: asked } } = &*name.node
        {
            let asked = asked.clone();
            self.analyze_expr(r, ctx);
            return match r.ty.as_ref() {
                // Not past a `respond_to?` of the program's own, which may answer otherwise, nor a class object's, whose class side answers.
                // Also not when a subclass may define the method (open-world exception/Object subclasses in tests or libraries).
                Some(t @ Ty::Class { id, .. })
                    if self.is_instance(r, ctx)
                        && self.never_responds(t, &asked)
                        && !self.chain_defines(id, &Symbol::from("respond_to?"))
                        && !self.chain_defines(id, &Symbol::from("respond_to_missing?"))
                        && self.reaches_object(id)
                        && !matches!(
                            id.0.as_str(),
                            "Object"
                                | "BasicObject"
                                | "Exception"
                                | "StandardError"
                                | "RuntimeError"
                                | "ScriptError"
                                | "SystemCallError"
                        )
                        && self.descendants_never_answer(id, &asked) =>
                {
                    Some(false)
                }
                Some(t) if builtin_never_answers(t, &asked) => Some(false),
                // `obj.respond_to?(:to_ary)` on an Array: the branch for anything else never runs, and typed, its
                // `S.new(obj, …)` hands the serializer an Array it never sees.
                Some(t) if builtin_always_answers(t, &asked) && !self.builtin_reopens_respond_to(t, &asked) => Some(true),
                _ => None,
            };
        }
        // `x.try(:m)` on a class nothing in whose chain answers `m` is nil (Devise's mailer views'
        // `@resource.try(:unconfirmed_email?)` on a model that is not `:confirmable`).
        if method.as_str() == "try"
            && let [name] = args.as_slice()
            && let ExprNode::Lit { value: Literal::Sym { value: asked } } = &*name.node
        {
            let asked = asked.clone();
            self.analyze_expr(r, ctx);
            let try_name = Symbol::from("try");
            return match r.ty.as_ref().map(Ty::peel_nilable) {
                // Not a class with a `try` of the program's in its chain: Object's is the one that answers nil.
                Some(t @ Ty::Class { id, .. })
                    if self.never_responds(t, &asked)
                        && !self.chain_defines(id, &try_name)
                        && !self.chain_defines(id, &Symbol::from("respond_to_missing?"))
                        && self.descendants_never_answer(id, &asked) =>
                {
                    Some(false)
                }
                // Nor a union of such classes (Devise's mailer views over two mappings' models): nil's `try` answers nil too.
                // Not past a receiver that may run code (`(flag ? A.new : B.new).try(:m)`): the fold would drop it with the condition.
                Some(Ty::Union { variants })
                    if matches!(&*r.node, ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::SelfRef)
                        // Nor a union of class objects, which the flat `Ty::Class` does not tell from instances: their class side answers.
                        && self.is_instance(r, ctx)
                        && variants.iter().any(|v| !matches!(v, Ty::Nil))
                        && variants.iter().filter(|v| !matches!(v, Ty::Nil)).all(|v| {
                            // Nor where a member answers `respond_to?` itself, which `try` calls, or lacks Object's `try`.
                            matches!(v, Ty::Class { id, .. } if !self.chain_defines(id, &try_name)
                                && !self.defines_short_of_object(id, &try_name)
                                && !self.chain_defines(id, &Symbol::from("respond_to?"))
                                && !self.chain_defines(id, &Symbol::from("respond_to_missing?"))
                                && self.reaches_object(id))
                                && self.never_responds(v, &asked)
                                && matches!(v, Ty::Class { id, .. } if self.descendants_never_answer(id, &asked))
                        })
                        // Nor past a nil whose `try` the program overrides: NilClass's own answers nil.
                        && (!variants.iter().any(|v| matches!(v, Ty::Nil))
                            || !self.chain_defines(&ClassId(Symbol::from("NilClass")), &try_name)) =>
                {
                    Some(false)
                }
                _ => None,
            };
        }
        if !args.is_empty() {
            return None;
        }
        // Not a name every object answers (ActiveSupport's `blank?` / `present?`): another definition can answer it.
        if ["Object", "NilClass", "BasicObject", "Kernel"].iter().any(|c| {
            self.classes().get(&ClassId(Symbol::from(*c))).is_some_and(|info| info.instance_methods.contains_key(method))
        }) {
            return None;
        }
        self.analyze_expr(r, ctx);
        // Not peeled of nil: a nil receiver answers NilClass's.
        let (definer, answer) = match r.ty.as_ref() {
            Some(Ty::Class { id, .. }) => (id.clone(), *predicates.get(&(id.clone(), method.clone()))?),
            // A receiver of no known type (a view's `devise_mapping`, a stateful `helper_method`): the one definition of
            // the name is the only one that can answer it, as any other receiver raises NoMethodError.
            None | Some(Ty::Var { .. } | Ty::Untyped) => predicates.iter().find(|((_, m), _)| m == method).map(|((c, _), v)| (c.clone(), *v))?,
            _ => return None,
        };
        // Nor a name another class of the registry answers (a column's `admin?`, a framework method).
        self.only_answered_by(&definer, method).then_some(answer)
    }

    /// `m(a, b)`, receiverless, where `m` is the one definition of the name in the class's chain, takes exactly those
    /// positional parameters and is one condition over them: that condition, with what is passed written in.
    fn inlined_predicate(&self, cond: &Expr, ctx: &Ctx, body_runs: &mut bool) -> Option<bool> {
        thread_local! { static DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
        let ExprNode::Send { recv: None, method, args, block: None, .. } = &*cond.node else { return None };
        if args.is_empty() || ctx.class_side || DEPTH.with(|d| d.get()) > 4 {
            return None;
        }
        // Not an argument that may run code: the fold drops the call with it.
        let read = |e: &Expr| matches!(&*e.node, ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::SelfRef)
            || matches!(&*e.node, ExprNode::Send { recv: None, args, block: None, .. } if args.is_empty());
        if !args.iter().all(read) {
            return None;
        }
        let Some(Ty::Class { id, .. }) = ctx.self_ty.as_ref() else { return None };
        let ((owner, _), (params, body)) = self.predicate_bodies?.iter().find(|((_, m), _)| m == method)?;
        // Not a module's body the class or a later include overrides: the nearest definition is the one Ruby calls.
        if params.len() != args.len() || self.nearest_definer(id, method).as_ref() != Some(owner) {
            return None;
        }
        let bound: HashMap<Symbol, Expr> = params.iter().cloned().zip(args.iter().cloned()).collect();
        let mut written = crate::lower::controller_to_library::util::map_expr(body, &|e| match &*e.node {
            ExprNode::Var { name, .. } => bound.get(name).cloned(),
            _ => None,
        });
        DEPTH.with(|d| d.set(d.get() + 1));
        let mut inner = Vec::new();
        let answer = self.constant_predicate_parts(&mut written, ctx, &mut inner);
        DEPTH.with(|d| d.set(d.get() - 1));
        *body_runs = !inner.is_empty();
        answer
    }

    /// The class or module whose own `method` an instance of `class` calls: the class, its includes from the latest,
    /// then its parent's.
    fn nearest_definer(&self, class: &ClassId, method: &Symbol) -> Option<ClassId> {
        let classes = self.classes();
        fn walk(classes: &HashMap<ClassId, ClassInfo>, c: &ClassId, method: &Symbol, depth: usize) -> Option<ClassId> {
            if depth > 64 {
                return None;
            }
            let info = classes.get(c)?;
            if info.source_instance_methods.contains(method) {
                return Some(c.clone());
            }
            for m in info.includes.iter().rev() {
                if let Some(found) = walk(classes, m, method, depth + 1) {
                    return Some(found);
                }
            }
            info.parent.as_ref().and_then(|p| walk(classes, p, method, depth + 1))
        }
        walk(classes, class, method, 0)
    }

    /// Whether a class or module in `class`'s chain short of `Object` registers `method`, source or not: a gem's
    /// `try` there answers before Active Support's.
    fn defines_short_of_object(&self, class: &ClassId, method: &Symbol) -> bool {
        let classes = self.classes();
        let mut seen: Vec<ClassId> = Vec::new();
        let mut pending = vec![class.clone()];
        while let Some(c) = pending.pop() {
            if matches!(c.0.as_str().trim_start_matches("::"), "Object" | "BasicObject" | "Kernel") || seen.contains(&c) || seen.len() > 64 {
                continue;
            }
            seen.push(c.clone());
            if let Some(info) = classes.get(&c) {
                if info.instance_methods.contains_key(method) {
                    return true;
                }
                pending.extend(info.parent.iter().cloned());
                pending.extend(info.includes.iter().cloned());
            }
        }
        false
    }

    /// The core collection (`Hash`, `Array`, `String`) a source class directly subclasses, when neither it nor a
    /// module it includes registers `method` on either side or answers through `method_missing`.
    // Not through an intermediate class: a gem's (`Hashie::Mash` under OmniAuth's AuthHash) answers its readers by
    // `method_missing`, which its RBS does not show.
    fn core_ancestor(&self, class: &ClassId, method: &Symbol) -> Option<&'static str> {
        let classes = self.classes();
        let info = classes.get(class)?;
        if info.source_instance_methods.is_empty() && info.source_class_methods.is_empty() {
            return None;
        }
        let missing = Symbol::from("method_missing");
        let mut chain = std::iter::once(info).chain(info.includes.iter().filter_map(|m| classes.get(m)));
        if chain.any(|c| {
            c.instance_methods.contains_key(method) || c.class_methods.contains_key(method) || c.instance_methods.contains_key(&missing) || !c.missing_readers.is_empty()
        }) {
            return None;
        }
        let core = match info.parent.as_ref()?.0.as_str().trim_start_matches("::") {
            "Hash" => "Hash",
            "Array" => "Array",
            "String" => "String",
            _ => return None,
        };
        // A reopening of the core class that defines it (`class Hash; def label`) answers it, not the core table.
        (!self.chain_defines(&ClassId(Symbol::from(core)), method)).then_some(core)
    }

    /// Whether a source definition of `method` is in `class`'s chain: itself, its parents, the modules they include.
    fn chain_defines(&self, class: &ClassId, method: &Symbol) -> bool {
        let classes = self.classes();
        let mut seen: Vec<ClassId> = Vec::new();
        let mut pending = vec![class.clone()];
        while let Some(c) = pending.pop() {
            if seen.contains(&c) || seen.len() > 64 {
                continue;
            }
            seen.push(c.clone());
            if let Some(info) = classes.get(&c) {
                if info.source_instance_methods.contains(method) {
                    return true;
                }
                pending.extend(info.parent.iter().cloned());
                pending.extend(info.includes.iter().cloned());
            }
        }
        false
    }

    /// Whether every class that answers `method` is `definer` or takes it from `definer` (a subclass, an includer).
    fn only_answered_by(&self, definer: &ClassId, method: &Symbol) -> bool {
        let classes = self.classes();
        let reaches = |start: &ClassId| {
            let mut seen: Vec<ClassId> = Vec::new();
            let mut pending = vec![start.clone()];
            while let Some(c) = pending.pop() {
                if &c == definer {
                    return true;
                }
                if seen.contains(&c) || seen.len() > 64 {
                    continue;
                }
                seen.push(c.clone());
                if let Some(info) = classes.get(&c) {
                    pending.extend(info.parent.iter().cloned());
                    pending.extend(info.includes.iter().cloned());
                }
            }
            false
        };
        classes.iter().all(|(id, info)| !info.instance_methods.contains_key(method) || reaches(id))
    }

    /// `superclass.respond_to?(:m)` on the class side of a class nothing
    /// subclasses, whose parent's class side answers no `m`: Devise's
    /// `Models.config` readers ask it of each model before falling back
    /// to `Devise.m`. Only so, as the receiver is then that one parent.
    fn superclass_never_responds(&self, cond: &Expr, ctx: &Ctx) -> bool {
        let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*cond.node else { return false };
        let [asked] = args.as_slice() else { return false };
        let ExprNode::Lit { value: Literal::Sym { value: asked } } = &*asked.node else { return false };
        let ExprNode::Send { recv: inner, method: sup, args: sup_args, block: None, .. } = &*r.node else { return false };
        if method.as_str() != "respond_to?" || sup.as_str() != "superclass" || !sup_args.is_empty()
            || !inner.as_ref().is_none_or(|i| matches!(&*i.node, ExprNode::SelfRef)) || !ctx.class_side
        {
            return false;
        }
        let Some(Ty::Class { id, .. }) = ctx.self_ty.as_ref() else { return false };
        let classes = self.classes();
        let Some(parent) = classes.get(id).and_then(|c| c.parent.clone()) else { return false };
        if classes.values().any(|c| c.parent.as_ref() == Some(id)) {
            return false;
        }
        self.class_side_lacks(&parent, asked)
    }

    /// Whether `of`'s class side, its parents' and what they extend define no `method` nor a fallback for it.
    fn class_side_lacks(&self, of: &ClassId, method: &Symbol) -> bool {
        let fallbacks = [method.clone(), Symbol::from("method_missing"), Symbol::from("respond_to_missing?")];
        let mut current = Some(of.clone());
        for _ in 0..32 {
            let Some(id) = current else { return !crate::ruby_core::instance_methods::object_reaches_with_stdlib(method.as_str()) };
            let Some(cls) = self.classes().get(&id) else { return false };
            if fallbacks.iter().any(|m| cls.class_methods.contains_key(m) || cls.source_class_methods.contains(m))
                || cls.unknown_class_side_hook
                || fallbacks.iter().any(|m| cls.class_side_hook_methods.contains(m))
                || cls.class_method_extensions.iter().chain(&cls.hook_extensions).any(|ext| {
                    self.classes().get(ext).is_none()
                        || fallbacks.iter().any(|m| {
                            self.lookup_in_module(ext, m).is_some()
                                || self.declares_instance_method(ext, m)
                        })
                })
            {
                return false;
            }
            current = cls.parent.clone();
        }
        false
    }

    fn is_reflection_klass_send(&self, expr: &Expr) -> bool {
        matches!(
            &*expr.node,
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if args.is_empty()
                    && method.as_str() == "klass"
                    && matches!(
                        r.ty.as_ref().map(Ty::peel_nilable),
                        Some(Ty::Class { id, .. })
                            if matches!(
                                id.0.as_str(),
                                "ActiveRecord::Reflection::AssociationReflection" | "ActiveRecord::Relation"
                            )
                    )
                    && !self.owns_operator(r.ty.as_ref(), method, false)
        )
    }

    fn is_proven_class_object_reader(&self, method: &Symbol, ctx: &Ctx) -> bool {
        match self.is_class_object_reader(method, ctx) {
            Some(super::ClassObjectReaderKind::NonNil) => true,
            Some(super::ClassObjectReaderKind::NilableStable) => {
                !ctx.local_bindings.contains_key(method) && ctx.query_class_objects.contains(method)
            }
            Some(super::ClassObjectReaderKind::NilableVolatile) | None => false,
        }
    }

    fn each_branch_is_class_object(&self, expr: &Expr, ctx: &Ctx) -> bool {
        match &*expr.node {
            ExprNode::If { then_branch, else_branch, .. } => {
                self.each_branch_is_class_object(then_branch, ctx) && self.each_branch_is_class_object(else_branch, ctx)
            }
            // A local that already answers Module queries passes that on, not an identity.
            ExprNode::Var { name, .. } if ctx.query_class_objects.contains(name) => true,
            ExprNode::Send { recv: None, method, args, block: None, .. }
                if args.is_empty() && self.is_proven_class_object_reader(method, ctx) => true,
            _ if self.is_reflection_klass_send(expr) => true,
            _ => self.is_class_object(expr, ctx),
        }
    }

    fn is_class_object_reader(&self, name: &Symbol, ctx: &Ctx) -> Option<super::ClassObjectReaderKind> {
        let readers = self.class_object_readers?;
        let side = if ctx.class_side {
            crate::dialect::MethodReceiver::Class
        } else {
            crate::dialect::MethodReceiver::Instance
        };
        let Some(Ty::Class { id, .. }) = &ctx.self_ty else {
            return None;
        };
        let mut cursor = Some(id.clone());
        for _ in 0..16 {
            let Some(cur) = cursor else { break };
            if let Some(&kind) = readers.get(&(cur.clone(), side, name.clone())) {
                return Some(kind);
            }
            // Stop at the nearest class that defines `name` on this side so an
            // uncertified subclass override cannot inherit an ancestor's proof.
            if let Some(info) = self.classes.get(&cur) {
                let defines = if ctx.class_side {
                    info.class_methods.contains_key(name) || info.source_class_methods.contains(name)
                } else {
                    info.instance_methods.contains_key(name) || info.attributes.fields.contains_key(name)
                };
                if defines {
                    return None;
                }
                cursor = info.parent.clone();
            } else {
                break;
            }
        }
        None
    }

    fn narrow_class_object_readers(&self, cond: &Expr, then_branch: bool, ctx: &mut Ctx) {
        if self.class_object_readers.is_none() {
            return;
        }
        match &*cond.node {
            ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
                if then_branch
                    && self.is_class_object_reader(method, ctx) == Some(super::ClassObjectReaderKind::NilableStable)
                {
                    ctx.query_class_objects.insert(method.clone());
                }
            }
            ExprNode::Send { recv: Some(r), method, args, block: None, .. } if args.is_empty() => {
                match method.as_str() {
                    "!" => self.narrow_class_object_readers(r, !then_branch, ctx),
                    "nil?" => {
                        if !then_branch
                            && let ExprNode::Send { recv: None, method: name, args, block: None, .. } = &*r.node
                            && args.is_empty()
                            && self.is_class_object_reader(name, ctx) == Some(super::ClassObjectReaderKind::NilableStable)
                        {
                            ctx.query_class_objects.insert(name.clone());
                        }
                    }
                    "present?" => {
                        if then_branch
                            && let ExprNode::Send { recv: None, method: name, args, block: None, .. } = &*r.node
                            && args.is_empty()
                            && self.is_class_object_reader(name, ctx) == Some(super::ClassObjectReaderKind::NilableStable)
                        {
                            ctx.query_class_objects.insert(name.clone());
                        }
                    }
                    _ => {}
                }
            }
            ExprNode::Assign { target: LValue::Var { name, .. }, value }
                if name.as_str().starts_with("__safe_nav") =>
            {
                // The safe-navigation temp holds one evaluated value, so narrowing
                // the temp itself is always sound; narrowing the underlying reader
                // only applies when the reader is monotone (`NilableStable`).
                if then_branch
                    && let ExprNode::Send { recv: None, method, args, block: None, .. } = &*value.node
                    && args.is_empty()
                    && self.is_class_object_reader(method, ctx).is_some()
                {
                    ctx.query_class_objects.insert(name.clone());
                }
                self.narrow_class_object_readers(value, then_branch, ctx);
            }
            ExprNode::BoolOp { op: crate::expr::BoolOpKind::And, left, right, .. } if then_branch => {
                self.narrow_class_object_readers(left, true, ctx);
                self.narrow_class_object_readers(right, true, ctx);
            }
            ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, left, right, .. } if !then_branch => {
                self.narrow_class_object_readers(left, false, ctx);
                self.narrow_class_object_readers(right, false, ctx);
            }
            _ => {}
        }
    }

    /// Where `cond` answered `holds`, a local that said yes to `e.respond_to?(:response)` though nothing `e` can be
    /// answers it is a value the inference has not seen: untyped, not the class the call would fail on.
    fn untype_answering_locals(&self, cond: &Expr, holds: bool, ctx: &mut Ctx) {
        match &*cond.node {
            ExprNode::Send { recv: Some(r), method, args, block: None, .. } if method.as_str() == "!" && args.is_empty() => {
                self.untype_answering_locals(r, !holds, ctx);
            }
            ExprNode::BoolOp { op, left, right, .. } if holds == matches!(op, crate::expr::BoolOpKind::And) => {
                self.untype_answering_locals(left, holds, ctx);
                self.untype_answering_locals(right, holds, ctx);
            }
            ExprNode::Send { recv: Some(r), method, args, block: None, .. } if holds && method.as_str() == "respond_to?" => {
                if let ExprNode::Var { name, .. } = &*r.node
                    && let Some(ExprNode::Lit { value: Literal::Sym { value: asked } }) = args.first().map(|a| &*a.node)
                    && ctx.local_bindings.get(name).is_some_and(|ty| self.never_responds(ty, asked))
                {
                    ctx.local_bindings.insert(name.clone(), Ty::Untyped);
                }
            }
            _ => {}
        }
    }

    /// A class object of unknown identity: any class answers a Module query
    /// as Ruby runs it, but a write through it (`define_method`) would land
    /// on whichever subclass it is, which no method table here can follow.
    fn answers_module_queries(&self, expr: &Expr, ty: Option<&Ty>, ctx: &Ctx) -> bool {
        if self.is_class_object(expr, ctx) || ty.is_some_and(singleton_shaped) {
            return true;
        }
        match &*expr.node {
            ExprNode::Send { recv: Some(r), method, args, block: None, .. } if args.is_empty() => match method.as_str() {
                "class" => !self.owns_operator(r.ty.as_ref(), method, self.is_class_object(r, ctx)),
                "klass" => self.is_reflection_klass_send(expr),
                // `safe_constantize` is left out: it answers nil for a name nothing defines.
                "constantize" => matches!(r.ty.as_ref(), Some(Ty::Str))
                    && !self.owns_operator(Some(&Ty::Class { id: ClassId(Symbol::from("String")), args: vec![].into() }), method, false),
                _ => false,
            },
            ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
                self.is_proven_class_object_reader(method, ctx)
            }
            ExprNode::Var { name, .. } => ctx.query_class_objects.contains(name)
                || matches!(ty, Some(Ty::Class { id, .. }) if matches!(id.0.as_str(), "Class" | "Module")),
            _ => false,
        }
    }

    /// A bare constant Rubydex leaves unanswered where the class mixes in more than one module (`LIMIT` from
    /// `include RateConcept` beside `include PriceConcept`; one alone resolves): Ruby's ancestor lookup, the class,
    /// its modules (the last included first), then its superclass and on, among the app's declarations. Removable once Shopify/rubydex#1106 is fixed.
    /// Resolve a scoped value constant (`Owner::CONST`) that Rubydex did not
    /// index (such as `const_set(:COLUMNS, ...)` inside a `Data.define` block)
    /// against `typed_constants` using lexical nesting prefixes of `ctx`.
    fn scoped_value_constant(&self, path: &mut Vec<Symbol>, ctx: &Ctx) -> Option<Ty> {
        let values = self.typed_constants?;
        let (leaf, owner) = path.split_last()?;
        if owner.is_empty() {
            return None;
        }
        let rooted = owner.first().is_some_and(|s| s.as_str().is_empty());
        let owner_suffix = written_class_id(owner);
        let mut candidates: Vec<ClassId> = Vec::new();
        let enclosing_id = match ctx.lexical_self.as_ref().or(ctx.self_ty.as_ref()) {
            Some(Ty::Class { id, args }) if id.0.as_str() == "Class" => match args.first() {
                Some(Ty::Class { id, .. }) => Some(id.0.as_str()),
                _ => None,
            },
            Some(Ty::Class { id, .. }) => Some(id.0.as_str()),
            _ => None,
        };
        if !rooted
            && let Some(mut prefix) = enclosing_id
        {
            loop {
                candidates.push(ClassId(Symbol::from(format!("{prefix}::{}", owner_suffix.0.as_str()))));
                match prefix.rsplit_once("::") {
                    Some((parent, _)) => prefix = parent,
                    None => break,
                }
            }
        }
        candidates.push(owner_suffix);
        let classes = self.classes();
        for owner_id in candidates {
            if !classes.contains_key(&owner_id) {
                continue;
            }
            let full = format!("{}::{}", owner_id.0.as_str(), leaf.as_str());
            if let Some(ty) = values.get(&declaration_id_from_lookup_name(&full)) {
                qualify_resolved_path(path, &ClassId(Symbol::from(full)));
                return Some(ty.clone());
            }
        }
        None
    }

    fn mixed_in_constant(&self, path: &mut Vec<Symbol>, ctx: &Ctx, decisions: u64) -> Option<Ty> {
        // Not from `class << self`: Ruby looks a bare name up through the singleton class there, a NameError the
        // caller keeps.
        if decisions & crate::expr::SINGLETON_CREF_CONST_REF != 0 {
            return None;
        }
        let [name] = path.as_slice() else { return None };
        let Some(Ty::Class { id, .. }) = ctx.lexical_self.as_ref().or(ctx.self_ty.as_ref()) else { return None };
        let classes = self.classes();
        // Each module followed by its own modules, the last included first, as Ruby's ancestors list them.
        fn with_modules(m: &ClassId, classes: &HashMap<ClassId, ClassInfo>, order: &mut Vec<ClassId>) {
            if order.contains(m) {
                return;
            }
            order.push(m.clone());
            for inner in classes.get(m).map(|i| i.includes.iter().rev().cloned().collect::<Vec<_>>()).unwrap_or_default() {
                with_modules(&inner, classes, order);
            }
        }
        let mut chain: Vec<ClassId> = Vec::new();
        let mut current = Some(id.clone());
        while let Some(c) = current.filter(|c| !chain.contains(c)) {
            chain.push(c.clone());
            current = classes.get(&c).and_then(|i| i.parent.clone());
        }
        // A module a superclass also includes sits at that superclass's position, as Ruby's ancestors skip it below.
        let mut order: Vec<ClassId> = Vec::new();
        for (i, c) in chain.iter().enumerate() {
            let mut below: Vec<ClassId> = Vec::new();
            for above in &chain[i + 1..] {
                with_modules(above, classes, &mut below);
            }
            let mut own: Vec<ClassId> = Vec::new();
            with_modules(c, classes, &mut own);
            for m in own {
                if (m == *c || !below.contains(&m)) && !order.contains(&m) {
                    order.push(m);
                }
            }
        }
        for owner in order {
            let full = format!("{}::{}", owner.0.as_str(), name.as_str());
            let value = self.typed_constants
                .and_then(|values| values.get(&rubydex::model::ids::declaration_id_from_lookup_name(&full)))
                .cloned();
            // A value keeps its bare spelling, which Ruby's own lookup reads through the same ancestors.
            if let Some(ty) = value {
                return Some(ty);
            }
            if classes.get(&ClassId(Symbol::from(full.as_str()))).is_some_and(|c| c.app_declared) {
                qualify_resolved_path(path, &ClassId(Symbol::from(full.as_str())));
                return Some(Ty::Class { id: ClassId(Symbol::from(full.as_str())), args: vec![].into() });
            }
        }
        None
    }

    // `x.class` is not a class reference to `is_class_object`, yet types as the same flat `Ty::Class` as an instance.
    fn is_instance(&self, expr: &Expr, ctx: &Ctx) -> bool {
        !self.is_class_object(expr, ctx)
            // `flag ? A : B` with a class object in every branch.
            && !(matches!(&*expr.node, ExprNode::If { .. }) && self.each_branch_is_class_object(expr, ctx))
            && !matches!(&*expr.node, ExprNode::Var { name, .. } if ctx.query_class_objects.contains(name))
            && !matches!(&*expr.node, ExprNode::Send { method, args, .. } if method.as_str() == "class" && args.is_empty())
    }

    /// An instance method of a class that descends from `Module`
    /// (`class Recorder < Module`) runs with a module as self: every
    /// instance of such a class is a module, whichever subclass.
    fn self_is_module_instance(&self, ctx: &Ctx) -> bool {
        if ctx.class_side { return false; }
        let Some(Ty::Class { id, .. }) = ctx.self_ty.as_ref() else { return false };
        if self.only_extended(id) { return true; }
        let mut seen = crate::det::HashSet::default();
        let mut current = self.classes().get(id).and_then(|c| c.parent.clone());
        while let Some(id) = current {
            if matches!(id.0.as_str(), "Module" | "Class") { return true; }
            if !seen.insert(id.clone()) { break; }
            current = self.classes().get(&id).and_then(|c| c.parent.clone());
        }
        false
    }

    /// A module some class or module `extend`s and none `include`s: its instance methods run with that
    /// extender as self (version_gem's `self::VERSION`). Not one nothing extends: its self is unknown.
    fn only_extended(&self, id: &ClassId) -> bool {
        let classes = self.classes();
        if !classes.get(id).is_some_and(|c| c.is_module) {
            return false;
        }
        let extended = classes.values().any(|c| c.class_method_extensions.contains(id) || c.hook_extensions.contains(id));
        extended && !classes.values().any(|c| c.includes.contains(id))
    }

    // A value typed `A` may be an instance of a subclass of A, whose own `try`, `respond_to?` or method answers.
    fn descendants_never_answer(&self, of: &ClassId, asked: &Symbol) -> bool {
        self.strict_descendants(of).iter().all(|id| {
            self.never_responds(&Ty::Class { id: id.clone(), args: Vec::new().into() }, asked)
                && !self.chain_defines(id, &Symbol::from("try"))
                && !self.chain_defines(id, &Symbol::from("respond_to?"))
        })
    }

    // An app class over Hash/Array/String/Set answers `include?` as membership, not Module#include?.
    fn descends_from_collection(&self, id: &ClassId) -> bool {
        let mut seen = crate::det::HashSet::default();
        let mut current = self.classes().get(id).and_then(|c| c.parent.clone());
        while let Some(id) = current {
            if matches!(id.0.as_str(), "Hash" | "Array" | "String" | "Set") { return true; }
            if !seen.insert(id.clone()) { break; }
            current = self.classes().get(&id).and_then(|c| c.parent.clone());
        }
        false
    }

    fn is_module_callback(&self, recv_ty: Option<&Ty>, method: &Symbol) -> bool {
        matches!(method.as_str(), "included" | "prepended" | "append_features" | "prepend_features")
            && matches!(recv_ty, Some(Ty::Class { id, .. }) if self.classes.get(id).is_some_and(|c| c.is_module && c.class_methods.contains_key(method)))
    }

    /// `2.5 * money`: a number's operator asks an operand it does not know to `coerce`, and the operand's own
    /// operator answers (Ruby's numeric coercion protocol). The operand is marked for the operator classifiers.
    fn coerced_operator(&self, recv_ty: Option<&Ty>, method: &Symbol, args: &mut [Expr]) -> Option<Ty> {
        let [operand] = args else { return None };
        operand.decisions &= !crate::expr::COERCED_OPERAND;
        if !matches!(method.as_str(), "+" | "-" | "*" | "/" | "**" | "%")
            || !recv_ty.is_some_and(crate::emit::shared::operand::is_number)
        {
            return None;
        }
        let ty = operand.ty.clone()?;
        if !matches!(ty, Ty::Class { .. })
            || !self.owns_operator(Some(&ty), &Symbol::from("coerce"), false)
            || !self.owns_operator(Some(&ty), method, false)
        {
            return None;
        }
        operand.decisions |= crate::expr::COERCED_OPERAND;
        Some(self.dispatch_on(Some(&ty), method, None, std::slice::from_ref(operand), true))
    }

    pub(super) fn rebinds_block_self(&self, ty: Option<&Ty>, method: &Symbol, class_object: bool) -> bool {
        matches!(method.as_str(), "instance_eval" | "instance_exec" | "class_eval" | "class_exec" | "module_eval" | "module_exec")
            && !self.owns_operator(ty, method, class_object)
            && !(matches!(ty, Some(Ty::Class { id, .. }) if matches!(id.0.as_str(), "Class" | "Module"))
                && self.owns_operator(ty, method, false))
    }

    fn owns_operator(&self, ty: Option<&Ty>, method: &Symbol, class_object: bool) -> bool {
        if let Some(inner) = super::singleton_of(ty) {
            return self.owns_operator(Some(inner), method, true);
        }
        match ty {
            Some(Ty::Union { variants }) => !variants.is_empty()
                && variants.iter().all(|ty| self.owns_operator(Some(ty), method, class_object)),
            Some(class_ty @ Ty::Class { id, .. }) => {
                // Comparable's operator, over the instance's own `<=>`.
                if !class_object && self.comparable_owner(Some(class_ty), method) {
                    return true;
                }
                let mut current = Some(id);
                for _ in 0..32 {
                    let Some(id) = current else { break };
                    let Some(class) = self.classes.get(id) else { break };
                    let own = if class_object { &class.class_methods } else { &class.instance_methods };
                    if own.contains_key(method) { return true; }
                    if !class_object && class.includes.iter().any(|m| self.lookup_in_module(m, method).is_some()) { return true; }
                    current = class.parent.as_ref();
                }
                false
            }
            _ => false,
        }
    }

    /// `Ractor.make_shareable(value)` is `value`, frozen. In `define_method`'s
    /// block slot, `Ractor.shareable_proc { … }` is its block, typed as the
    /// method body the plain block is. Every other use of `Ractor` is the
    /// unsupported constant it was (docs/data/ruby-and-erb.md), as is either
    /// call `lower::ractor_shareable` left behind for a target without `Ractor`.
    fn ractor_written(&self, expr: &mut Expr, ctx: &Ctx) -> Option<Ty> {
        if self.ractor_lowered {
            return None;
        }
        let ractor = || Ty::Class { id: crate::ident::ClassId(Symbol::from("Ractor")), args: vec![].into() };
        if crate::expr::ractor_make_shareable_value(expr).is_some() {
            let ExprNode::Send { recv: Some(r), args, .. } = &mut *expr.node else { return None };
            r.ty = Some(ractor());
            return Some(self.analyze_expr(&mut args[0], ctx));
        }
        let ExprNode::Send { method, block: Some(wrapper), .. } = &mut *expr.node else { return None };
        if method.as_str() != "define_method" || crate::expr::ractor_shareable_proc_block(wrapper).is_none() {
            return None;
        }
        let ExprNode::Send { recv: Some(r), block: inner, .. } = &mut *wrapper.node else { return None };
        r.ty = Some(ractor());
        let lambda = inner.take().expect("checked above");
        let wrapper = std::mem::replace(wrapper, lambda);
        let ty = self.compute(expr, ctx);
        // Back in its wrapper. `compute` replaces a node only in its `Const` arm and never takes a call's block,
        // so the call still holds the lambda, whatever the source.
        let ExprNode::Send { block: Some(slot), .. } = &mut *expr.node else { unreachable!() };
        let lambda = std::mem::replace(slot, wrapper);
        slot.ty = lambda.ty.clone();
        let ExprNode::Send { block: inner, .. } = &mut *slot.node else { unreachable!() };
        *inner = Some(lambda);
        Some(ty)
    }

    fn compute(&self, expr: &mut Expr, ctx: &Ctx) -> Ty {
        if let Some(ty) = self.ractor_written(expr, ctx) {
            return ty;
        }
        let expr_span = expr.span;
        let upload_array_fields = if matches!(&*expr.node, ExprNode::Send { method, .. } if method.as_str() == "expect") {
            ctx.self_ty.as_ref().and_then(|ty| match ty {
                Ty::Class { id, .. } => self.classes.get(id),
                _ => None,
            }).and_then(|info| {
                crate::lower::controller_to_library::params::first_permit_in(expr)
                    .and_then(|key| info.upload_array_fields.get(&key))
            })
        } else { None };
        match &mut *expr.node {
            ExprNode::Lit { value } => lit_ty(value),

            ExprNode::Const { path } => {
                // A later typing pass may resolve a value constant whose
                // owner was unknown in an earlier constant fixpoint round.
                crate::expr::ExprCold::set_diagnostic(&mut expr.cold, None);
                let platform_guarded = expr.decisions & crate::expr::PLATFORM_GUARDED_CONST != 0;
                let generated = expr_span.file.0 == 0
                    || expr.decisions & crate::expr::GENERATED_CONST_REF != 0;
                // A real FileId outside the snapshot is an indexing
                // defect, not a generated expression or an ERB fallback.
                if !generated && self.const_resolver.as_ref()
                    .is_some_and(|resolver| !resolver.has_registered_source(expr_span.file))
                {
                    crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                        target: None,
                        construct: Symbol::from("constant"),
                        detail: format!("{}: missing source document for FileId({})",
                            written_class_id(path).0, expr_span.file.0),
                    }));
                    return unknown();
                }
                // Never search by suffix or borrow another scope's
                // same-named declaration: only the exact written class.
                let exact_modeled_class = |path: &[Symbol]| {
                    let id = match path {
                        [name] | [_, name] if name.as_str() == "HashWithIndifferentAccess" && (path.len() == 1 || path[0].as_str().is_empty()) => {
                            crate::ident::ClassId(Symbol::from(crate::analyze::indifferent::CLASS))
                        }
                        _ => written_class_id(path),
                    };
                    if let Some((name, owner)) = path.split_last() {
                        if !owner.is_empty() {
                            if let Some(info) = self.classes().get(&written_class_id(owner)) {
                                if info.gem_boundary {
                                    if let Some(ty) = info.constants.get(name) { return ty.clone(); }
                                }
                            }
                        }
                    }
                    if self.classes().contains_key(&id) {
                        Ty::Class { id, args: vec![].into() }
                    } else {
                        unknown()
                    }
                };
                let indexed_source = !expr_span.is_synthetic()
                    && self
                        .const_resolver
                        .as_ref()
                        .is_some_and(|resolver| resolver.has_source_file(expr_span.file));
                let source_reference = self
                    .const_resolver
                    .as_ref()
                    .filter(|_| !generated)
                    .and_then(|resolver| resolver.reference(expr_span, path));
                let ty = match source_reference {
                    Some(Some(ResolvedConstant::Namespace { class, runtime })) => {
                        let id = class.as_ref().clone();
                        if self.classes().contains_key(&id) || *runtime {
                            expr.decisions |= crate::expr::RESOLVED_CLASS_REF;
                            let rooted = self.const_resolver.as_ref().is_some_and(|resolver| resolver.rooted(expr_span, path));
                            if rooted || (*runtime && crate::gems::preloaded_constant(id.0.as_str())) {
                                // Object:: and Object aliases name this same preloaded
                                // namespace. Its resolved name lets BUNDLED load the package.
                                *path = std::iter::once(Symbol::from(""))
                                    .chain(id.0.as_str().split("::").map(Symbol::from)).collect();
                            } else {
                                qualify_resolved_path(path, &id);
                            }
                            Ty::Class { id, args: vec![].into() }
                        } else {
                            unknown()
                        }
                    }
                    Some(Some(ResolvedConstant::Value { declaration, name, runtime, runtime_decl, singleton })) => {
                        // Concern splices retain the resolved value owner.
                        // Test-helper splice lifts a foreign module's
                        // constant onto the test class as a bare name
                        // (`DnsTestHelper::WEB_PUSH_PUBLIC_TEST_IP` →
                        // `WEB_PUSH_PUBLIC_TEST_IP`) and never emits the
                        // helper module — re-qualifying that bare path is a
                        // NameError at load. Leave bare paths bare when the
                        // class owns the leaf and the declaration's owner
                        // is foreign. Do not strip an already-qualified
                        // path (`FactoryModel::Result`) just because the
                        // leaf name also exists locally — that collision
                        // is a different constant (`data_factory_constants`).
                        let leaf = path.last().cloned();
                        let locally_owned = leaf
                            .as_ref()
                            .is_some_and(|n| ctx.constants.get_own(n).is_some());
                        let enclosing = match &ctx.self_ty {
                            Some(Ty::Class { id, .. }) => Some(id.0.as_str()),
                            _ => None,
                        };
                        let decl_owner = name.0.as_str().rsplit_once("::").map(|(o, _)| o);
                        let keep_bare_splice = path.len() == 1
                            && locally_owned
                            && enclosing
                                .zip(decl_owner)
                                .is_some_and(|(enc, owner)| enc != owner);
                        if !keep_bare_splice {
                            qualify_resolved_path(path, name);
                            if *singleton {
                                expr.decisions |= crate::expr::SINGLETON_CONSTANT_REF;
                            }
                        }
                        let value = self.typed_constants
                            .and_then(|values| values.get(declaration))
                            .cloned()
                            .or_else(|| {
                                // Constants declared earlier on the enclosing class or test module
                                // (such as `Struct.new(...)` aliases lowered to inner classes) live
                                // in `ctx.constants` own scope rather than `self.typed_constants`.
                                if path.len() == 1
                                    || enclosing
                                        .zip(decl_owner)
                                        .is_some_and(|(enc, owner)| enc == owner)
                                {
                                    leaf.as_ref()
                                        .and_then(|l| ctx.constants.get_own(l).cloned())
                                        .filter(|t| !matches!(t, Ty::Var { .. }))
                                } else {
                                    None
                                }
                            })
                            .or_else(|| runtime.as_ref().map(|ty| (**ty).clone()));
                        let id: crate::ident::ClassId = (**name).clone();
                        match value {
                            Some(ty) => ty,
                            // Not left unknown: ingest turned `Result = Struct.new(…)` into the class it defines.
                            None if self.classes().get(&id).is_some_and(|c| c.app_declared || c.test_declared) => {
                                expr.decisions |= crate::expr::RESOLVED_CLASS_REF;
                                Ty::Class { id, args: vec![].into() }
                            }
                            // A runtime façade's alias (`OpenSSL::Random =
                            // RandomSource`) of a class the registry models
                            // by that exact name: the registry's answer.
                            None if *runtime_decl && self.classes().contains_key(&id) => {
                                Ty::Class { id, args: vec![].into() }
                            }
                            None => unknown(),
                        }
                    }
                    // An unresolved source reference may still name an
                    // exact modeled external class (for example Time), or a
                    // constant defined via `const_set` on a class (e.g. inside
                    // a `Data.define` block) that Rubydex did not index.
                    Some(None) => self
                        .mixed_in_constant(path, ctx, expr.decisions)
                        .or_else(|| self.scoped_value_constant(path, ctx))
                        .unwrap_or_else(|| exact_modeled_class(path)),
                    // A borrowed span is not evidence of a written constant
                    // only when the producer marked its generated origin.
                    None if indexed_source
                        && (generated || expr.decisions & crate::expr::UNINDEXED_SCOPE_CONST_REF != 0) =>
                    {
                        let ty = exact_modeled_class(path);
                        if !matches!(ty, Ty::Var { .. }) {
                            ty
                        } else {
                            let name = written_class_id(path);
                            self.typed_constants
                                .and_then(|values| {
                                    values.get(&declaration_id_from_lookup_name(name.0.as_str()))
                                })
                                .cloned()
                                .or_else(|| const_resolution::core_value_constant_type(name.0.as_str()))
                                .or_else(|| const_resolution::runtime_value_constant_type(name.0.as_str()))
                                .or_else(|| {
                                    const_resolution::is_core_runtime_namespace(name.0.as_str())
                                        .then(|| Ty::Class { id: name, args: vec![].into() })
                                })
                                .unwrap_or(ty)
                        }
                    }
                    None if indexed_source => self.mixed_in_constant(path, ctx, expr.decisions).unwrap_or_else(unknown),
                    // Views and generated IR have no Rubydex answer. A
                    // bare name can use the app's bare-name values. A
                    // qualified name `A::B` names its owner, so only the
                    // value declared at that full name answers it.
                    None => {
                        let value = if let [name] = path.as_slice() {
                            ctx.constants.get_own(name).cloned()
                                .or_else(|| {
                                    let ty = exact_modeled_class(path);
                                    (!matches!(ty, Ty::Var { .. })).then_some(ty)
                                })
                                .or_else(|| ctx.constants.get_global(name).cloned())
                        } else {
                            let name = written_class_id(path);
                            self.typed_constants
                                .and_then(|values| {
                                    values.get(&declaration_id_from_lookup_name(name.0.as_str()))
                                })
                                .cloned()
                                // `Widget::WEIGHTS` read inside `Widget` (a
                                // body the analyzer already qualified, re-typed
                                // after lowering): the class's own constant.
                                .or_else(|| {
                                    let (leaf, owner) = path.split_last()?;
                                    let Some(Ty::Class { id, .. }) = ctx.lexical_self.as_ref().or(ctx.self_ty.as_ref()) else {
                                        return None;
                                    };
                                    if written_class_id(owner) != *id {
                                        return None;
                                    }
                                    ctx.constants.get_own(leaf).cloned()
                                })
                                // A core value (`Math::PI` in a view), which no app or runtime document declares.
                                .or_else(|| const_resolution::core_value_constant_type(name.0.as_str()))
                        };
                        // A typer without the app's constants (a view's second pass, once lowered) keeps the type the
                        // first one gave: `Story::DAYS` is still the Integer it holds, not a class of that name.
                        let value = value.or_else(|| match (&self.typed_constants, &expr.ty) {
                            (None, Some(ty)) if !matches!(ty, Ty::Var { .. }) => Some(ty.clone()),
                            _ => None,
                        });
                        // A runtime value (`Mime::ALL` in a view), after the first pass's answer so an app's own constant keeps shadowing it once lowered.
                        let value = value.or_else(|| {
                            (path.len() > 1)
                                .then(|| const_resolution::runtime_value_constant_type(written_class_id(path).0.as_str()))
                                .flatten()
                        });
                        // Otherwise retain the written class path, but
                        // never guess another class by its suffix.
                        value.unwrap_or_else(|| Ty::Class { id: written_class_id(path), args: vec![].into() })
                    }
                };
                // Not a class the emitted program has: the indifferent hash is a plain Hash there, so only its `new` is supported.
                if matches!(&ty, Ty::Class { id, args } if args.is_empty() && id.0.as_str() == crate::analyze::indifferent::CLASS) {
                    crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                        target: None,
                        construct: Symbol::from("constant"),
                        detail: written_class_id(path).0.as_str().to_string(),
                    }));
                }
                // Ruby's own NameError, not a gap: from `class << self` it looks a bare name up through the singleton class,
                // which never reaches the class's ancestors' constants, so `UndiscardableError` defined on a superclass is not found.
                if indexed_source && matches!(ty, Ty::Var { .. }) && expr.decisions & crate::expr::SINGLETON_CREF_CONST_REF != 0 && path.len() == 1 {
                    let name = path[0].as_str().to_string();
                    let owner = match ctx.self_ty.as_ref().or(ctx.lexical_self.as_ref()) {
                        Some(Ty::Class { id, .. }) => Some(id.clone()),
                        _ => None,
                    };
                    let inherited = owner.as_ref().is_some_and(|owner| {
                        let mut at = self.classes().get(owner).and_then(|c| c.parent.clone());
                        let mut found = false;
                        for _ in 0..32 {
                            let Some(class) = at else { break };
                            if self.classes().contains_key(&ClassId(Symbol::from(format!("{}::{name}", class.0.as_str())))) {
                                found = true;
                                break;
                            }
                            at = self.classes().get(&class).and_then(|c| c.parent.clone());
                        }
                        found
                    });
                    if let (true, Some(owner)) = (inherited, owner) {
                        let span = expr.span;
                        let message = format!("uninitialized constant #<Class:{}>::{name}", owner.0.as_str());
                        let mut name_error = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("NameError")] });
                        name_error.decisions |= crate::expr::GENERATED_CONST_REF;
                        let text = Expr::new(span, ExprNode::Lit { value: crate::expr::Literal::Str { value: message } });
                        let error = Expr::new(
                            span,
                            ExprNode::Send { recv: Some(name_error), method: Symbol::from("new"), args: vec![text], block: None, parenthesized: true },
                        );
                        *expr.node = ExprNode::Raise { value: error };
                        expr.decisions |= crate::expr::SINGLETON_NAME_ERROR;
                        return self.compute(expr, ctx);
                    }
                }
                // Ruby's own NameError, where the code rescues it or tests for the constant first (et-orbi's `Chronic::VERSION rescue nil`).
                if indexed_source && matches!(ty, Ty::Var { .. }) && expr.decisions & crate::expr::ABSENCE_GUARDED != 0
                {
                    let span = expr.span;
                    // Not the whole path: Ruby names the first segment it could not find, in the lexical scope it looked from.
                    let segments: Vec<&str> = path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect();
                    let root = segments.first().copied().unwrap_or_default().to_string();
                    let scope = match ctx.lexical_self.as_ref().or(ctx.self_ty.as_ref()) {
                        _ if path.first().is_some_and(|p| p.as_str().is_empty()) => None,
                        Some(Ty::Class { id, args }) if id.0.as_str() == "Class" => match args.first() {
                            Some(Ty::Class { id, .. }) => Some(id.0.as_str().to_string()),
                            _ => None,
                        },
                        Some(Ty::Class { id, .. }) => Some(id.0.as_str().to_string()),
                        _ => None,
                    };
                    let written = match scope {
                        Some(scope) => format!("{scope}::{root}"),
                        None => root,
                    };
                    let mut name_error = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("NameError")] });
                    name_error.decisions |= crate::expr::GENERATED_CONST_REF;
                    let text = Expr::new(span, ExprNode::Lit { value: crate::expr::Literal::Str { value: format!("uninitialized constant {written}") } });
                    let error = Expr::new(
                        span,
                        ExprNode::Send { recv: Some(name_error), method: Symbol::from("new"), args: vec![text], block: None, parenthesized: true },
                    );
                    *expr.node = ExprNode::Raise { value: error };
                    expr.decisions |= crate::expr::GUARDED_NAME_ERROR;
                    return self.compute(expr, ctx);
                }
                let ty = match ty {
                    Ty::Var { .. } if platform_guarded => const_resolution::platform_constant_type(written_class_id(path).0.as_str()).unwrap_or(ty),
                    Ty::Var { .. }
                        if {
                            let dyn_consts = self.dynamically_loaded_constants.borrow();
                            dyn_consts.contains(written_class_id(path).0.as_str())
                                || path
                                    .iter()
                                    .find(|seg| !seg.as_str().is_empty())
                                    .is_some_and(|head| dyn_consts.contains(head.as_str()))
                        } =>
                    {
                        Ty::Untyped
                    }
                    ty => ty,
                };
                if indexed_source && matches!(ty, Ty::Var { .. }) {
                    crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                        target: None,
                        construct: Symbol::from("constant"),
                        detail: written_class_id(path).0.as_str().to_string(),
                    }));
                }
                ty
            }

            ExprNode::Var { name, .. } => ctx
                .local_bindings
                .get(name)
                .cloned()
                .or_else(|| {
                    let cvar = name.as_str().strip_prefix("@@")?;
                    let id = match ctx.self_ty.as_ref()? {
                        Ty::Class { id, args } if id.0.as_str() == "Class" && args.len() == 1 => match &args[0] {
                            Ty::Class { id, .. } => id,
                            _ => return None,
                        },
                        Ty::Class { id, .. } => id,
                        _ => return None,
                    };

                    self.classes().get(id)?.class_vars.get(&Symbol::from(cvar)).cloned()
                })
                .unwrap_or_else(unknown),

            ExprNode::Ivar { name } => {
                ctx.ivar_bindings.get(name).cloned().unwrap_or_else(unknown)
            }

            ExprNode::SelfRef => self.self_value_ty(ctx).cloned().or_else(|| ctx.self_ty.clone()).unwrap_or_else(unknown),

            ExprNode::Return { value } => {
                self.analyze_expr(value, ctx);
                // `return x` diverges at the source position — control
                // jumps out of the method, so the expression itself
                // produces no value here. Type as `Bottom` so it drops
                // out of joins (`if cond then return x else y end`
                // types as `typeof(y)`, not `typeof(x) | typeof(y)`).
                // The value's own type was already captured via
                // analyze_expr above and contributes to the method's
                // declared return-type reconciliation elsewhere.
                Ty::Bottom
            }

            ExprNode::Super { args, block } => {
                if let Some(args) = args {
                    for a in args.iter_mut() {
                        self.analyze_expr(a, ctx);
                    }
                }
                if let Some(b) = block {
                    self.analyze_expr(b, ctx);
                }
                // Not resolved where the next method is not a known one: an untyped `super` stays the gradual escape it was.
                ctx.super_method
                    .as_ref()
                    .and_then(|(owner, name, class_side)| self.super_return(owner, name, *class_side))
                    // Not the entry as stored: a declared method's is its whole signature, `^(Integer) -> Integer`.
                    .map(|ty| {
                        let ret = send::unwrap_fn_ret(&ty);
                        ctx.self_ty.as_ref().map_or(ret.clone(), |own| ret.subst_self(own))
                    })
                    .filter(|ty| !ty.is_open())
                    .unwrap_or(Ty::Untyped)
            }

            ExprNode::BeginRescue { body, rescues, else_branch, ensure, .. } => {
                // Not a load-time failure under a rescue that catches the `NameError` (`block_depth`); `rescue ArgumentError` does not.
                let guarded = rescues.iter().any(|rc| {
                    rc.classes.is_empty()
                        || rc.classes.iter().any(|c| matches!(&*c.node, ExprNode::Const { path }
                            if path.last().is_some_and(|n| matches!(n.as_str(), "NameError" | "StandardError" | "Exception"))))
                });
                let track_aliases = self.track_pred_aliases.get() == Some(true);
                let (body_writes, rescues_writes, else_writes, ensure_writes, all_writes, has_retry) =
                    if track_aliases {
                        let mut bw = narrowing::WriteSummary::default();
                        narrowing::collect_local_writes(body, &mut bw);
                        let mut rw = narrowing::WriteSummary::default();
                        for rc in rescues.iter() {
                            for c in &rc.classes {
                                narrowing::collect_local_writes(c, &mut rw);
                            }
                            if let Some(b) = &rc.binding {
                                rw.written.insert(b.clone());
                            }
                            narrowing::collect_local_writes(&rc.body, &mut rw);
                        }
                        let mut elw = narrowing::WriteSummary::default();
                        if let Some(e) = else_branch {
                            narrowing::collect_local_writes(e, &mut elw);
                        }
                        let mut enw = narrowing::WriteSummary::default();
                        if let Some(e) = ensure {
                            narrowing::collect_local_writes(e, &mut enw);
                        }
                        let hr = rescues.iter().any(|rc| narrowing::contains_retry(&rc.body));
                        let mut all = bw.clone();
                        all.merge(&rw);
                        all.merge(&elw);
                        all.merge(&enw);
                        (bw, rw, elw, enw, all, hr)
                    } else {
                        Default::default()
                    };
                let apply_retry_or =
                    |pa: &mut narrowing::PredAliases, f: &dyn Fn(&mut narrowing::PredAliases)| {
                        if has_retry {
                            pa.after_writes(&all_writes);
                            pa.merge_deferred(&all_writes);
                        } else {
                            f(pa);
                        }
                    };
                let body_ctx_owned = with_aliases(ctx, track_aliases, |pa| {
                    apply_retry_or(pa, &|pa| {
                        pa.merge_deferred(&rescues_writes);
                        pa.merge_deferred(&else_writes);
                        pa.merge_deferred(&ensure_writes);
                    });
                });
                if guarded {
                    self.block_depth.set(self.block_depth.get() + 1);
                }
                self.analyze_expr(body, body_ctx_owned.as_ref().unwrap_or(ctx));
                if guarded {
                    self.block_depth.set(self.block_depth.get() - 1);
                }
                let mut prior_rescue_class_writes = narrowing::WriteSummary::default();
                for rc in rescues.iter_mut() {
                    let classes_ctx_owned = with_aliases(ctx, track_aliases, |pa| {
                        apply_retry_or(pa, &|pa| {
                            pa.after_writes(&body_writes);
                            pa.after_writes(&prior_rescue_class_writes);
                            pa.merge_deferred(&rescues_writes);
                            pa.merge_deferred(&ensure_writes);
                        });
                    });
                    for c in rc.classes.iter_mut() {
                        self.analyze_expr(c, classes_ctx_owned.as_ref().unwrap_or(ctx));
                        if track_aliases {
                            narrowing::collect_local_writes(c, &mut prior_rescue_class_writes);
                        }
                    }
                    let apply_rescue_body = |pa: &mut narrowing::PredAliases| {
                        apply_retry_or(pa, &|pa| {
                            pa.after_writes(&body_writes);
                            pa.after_writes(&prior_rescue_class_writes);
                            pa.merge_deferred(&ensure_writes);
                        });
                    };
                    if let Some(name) = &rc.binding {
                        // `rescue A, B => e` binds the union: `e` is one of them. A class
                        // that failed constant resolution has already produced a
                        // blocking diagnostic. Its binding is unknown, rather than
                        // StandardError: inventing that class causes unrelated method
                        // errors and hides the original resolution failure in cascades.
                        let mut rescued: Option<Ty> = None;
                        for c in rc.classes.iter() {
                            match &c.ty {
                                Some(ty @ Ty::Class { .. }) => {
                                    rescued = Some(match rescued.take() {
                                        Some(prev) => union_of(prev, ty.clone()),
                                        None => ty.clone(),
                                    });
                                }
                                _ => {
                                    rescued = Some(Ty::Untyped);
                                    break;
                                }
                            }
                        }
                        let mut inner = ctx.clone();
                        if track_aliases {
                            apply_rescue_body(&mut inner.pred_aliases);
                            inner.pred_aliases.invalidate_local(name);
                        }
                        inner.class_objects.remove(name);
                        inner.query_class_objects.remove(name);
                        inner.pred_aliases.clear_reader_narrowed(name);
                        inner.local_bindings.insert(
                            name.clone(),
                            rescued.unwrap_or_else(|| Ty::Class {
                                id: crate::ident::ClassId(Symbol::from("StandardError")),
                                args: vec![].into(),
                            }),
                        );
                        self.analyze_expr(&mut rc.body, &inner);
                        continue;
                    }
                    let rc_ctx_owned = with_aliases(ctx, track_aliases, apply_rescue_body);
                    self.analyze_expr(&mut rc.body, rc_ctx_owned.as_ref().unwrap_or(ctx));
                }
                if let Some(e) = else_branch {
                    let else_ctx_owned = with_aliases(ctx, track_aliases, |pa| {
                        apply_retry_or(pa, &|pa| {
                            pa.after_writes(&body_writes);
                            pa.merge_deferred(&ensure_writes);
                        });
                    });
                    self.analyze_expr(e, else_ctx_owned.as_ref().unwrap_or(ctx));
                }
                if let Some(e) = ensure {
                    let ensure_ctx_owned = with_aliases(ctx, track_aliases, |pa| {
                        pa.after_writes(&body_writes);
                        pa.after_writes(&rescues_writes);
                        pa.after_writes(&else_writes);
                    });
                    self.analyze_expr(e, ensure_ctx_owned.as_ref().unwrap_or(ctx));
                }
                // Ruby's value here is the ELSE branch when there is
                // one (it runs on the no-exception path and its value
                // wins over the begin body's), otherwise the begin
                // body's — unioned with every rescue body, which is the
                // value on the handled path. `ensure` never contributes
                // a value.
                //
                // Dropping the rescue arms — what this did before —
                // makes `uri.to_s … rescue nil` infer `String` where it
                // answers `String?`, and the emitted RBS then
                // OVER-CLAIMS. campfire's
                // `Metadata.replace_twitter_domain_for_opengraph_support`
                // is exactly that shape: signed `-> String`, returning
                // nil from `rescue URI::InvalidURIError`, and the C
                // build stopped on `returning 'sp_RbVal' from a
                // function with incompatible result type 'const char *'`.
                //
                // `Bottom` arms are SKIPPED rather than unioned: a
                // `rescue` that only re-raises diverges and must not
                // drag the whole expression to Bottom. Same rule
                // `effective_return_ty` applies to a diverging tail.
                let mut arms: Vec<Ty> = Vec::new();
                let primary = else_branch
                    .as_ref()
                    .and_then(|e| e.ty.clone())
                    .or_else(|| body.ty.clone());
                if let Some(t) = primary {
                    if !matches!(t, Ty::Bottom) {
                        arms.push(t);
                    }
                }
                // Not the handlers of a lookup that finds its class in every run typed here.
                let handled = !self.names_by_action || else_branch.is_some() || !crate::analyze::action_names::always_found(body, &ctx.ivar_bindings);
                for rc in rescues.iter().filter(|_| handled) {
                    if let Some(t) = &rc.body.ty {
                        if !matches!(t, Ty::Bottom) {
                            arms.push(t.clone());
                        }
                    }
                }
                if arms.is_empty() { unknown() } else { union_many(arms) }
            }

            ExprNode::Hash { entries, .. } => {
                // Empty literals can carry a pre-stamped expected type
                // (set by `Assign`'s `propagate_expected_to_empty_container`
                // when the LHS is an Ivar/Var with a declared Hash type).
                // Honor it instead of falling back to `Hash<Var, Var>`
                // — strict targets need the concrete shape, and the
                // surrounding declaration already constrains the type.
                if entries.is_empty() {
                    if let Some(t @ Ty::Hash { .. }) = expr.ty.as_ref() {
                        return t.clone();
                    }
                }
                let mut key_ty: Option<Ty> = None;
                let mut value_ty: Option<Ty> = None;
                for (k, v) in entries.iter_mut() {
                    let kt = self.analyze_expr(k, ctx);
                    let vt = self.analyze_expr(v, ctx);
                    let kt = super::Analyzer::class_object_expr_ty(k).unwrap_or(kt);
                    let vt = super::Analyzer::class_object_expr_ty(v).unwrap_or(vt);
                    key_ty = Some(match key_ty.take() {
                        Some(prev) => union_of(prev, kt),
                        None => kt,
                    });
                    value_ty = Some(match value_ty.take() {
                        Some(prev) => union_of(prev, vt),
                        None => vt,
                    });
                }
                Ty::Hash {
                    key: std::sync::Arc::new(key_ty.unwrap_or_else(unknown)),
                    value: std::sync::Arc::new(value_ty.unwrap_or_else(unknown)),
                }
            }

            ExprNode::Array { elements, .. } => {
                // Mirror the empty-Hash branch above: a pre-stamped
                // `Ty::Array<T>` from `with_ty` (or from
                // `propagate_expected_to_empty_container`) takes
                // precedence over the `Var`-defaulted inference.
                if elements.is_empty() {
                    if let Some(t @ Ty::Array { .. }) = expr.ty.as_ref() {
                        return t.clone();
                    }
                }
                let mut elem_ty: Option<Ty> = None;
                for e in elements.iter_mut() {
                    let et = self.analyze_expr(e, ctx);
                    // A stored value keeps its class-object alternatives;
                    // the flat nominal type is only for receiver lookup.
                    let et = super::Analyzer::class_object_expr_ty(e).unwrap_or(et);
                    // `[*a, b]` holds `a`'s elements, not `a`.
                    let et = if matches!(&*e.node, ExprNode::Splat { .. }) {
                        match splat_elements(et) {
                            Some(et) => et,
                            None => continue,
                        }
                    } else {
                        et
                    };
                    elem_ty = Some(match elem_ty.take() {
                        Some(prev) => union_of(prev, et),
                        None => et,
                    });
                }
                Ty::Array { elem: std::sync::Arc::new(elem_ty.unwrap_or_else(unknown)) }
            }

            ExprNode::StringInterp { parts } => {
                for p in parts.iter_mut() {
                    if let crate::expr::InterpPart::Expr { expr } = p {
                        self.analyze_expr(expr, ctx);
                    }
                }
                Ty::Str
            }

            ExprNode::BoolOp { left, op, right, surface } => {
                let track_aliases = self.track_pred_aliases.get() == Some(true);
                let left_ctx_owned = track_aliases
                    .then(|| {
                        let mut right_writes = narrowing::WriteSummary::default();
                        narrowing::collect_local_writes(right, &mut right_writes);
                        with_deferred_writes(ctx, true, &right_writes)
                    })
                    .flatten();
                let lt = self.analyze_expr(left, left_ctx_owned.as_ref().unwrap_or(ctx));
                // Short-circuit narrowing: when the right arm runs,
                // the left arm has already produced a value that
                // determined the short-circuit. For `&&` the right
                // arm runs only if left was truthy; for `||` only if
                // left was falsy. If the left arm was a recognized
                // narrowing predicate (`x.is_a?(T)`, `x.nil?`, etc.),
                // type the right arm under the corresponding
                // narrowed Ctx so subsequent reads of the same var
                // see the refined type. Mirrors how the `If` arm
                // threads narrowing into its then/else branches.
                // Var assignments inside `left` (the canonical case is
                // `(x = find_by(...)) && x.foo`) need to flow into
                // `right`'s scope. Without this, `x` reads as Var
                // because the Seq-level Assign-to-Var handler only
                // catches statement-position assignments, not nested
                // ones inside expressions. For `&&` the assignment
                // executed (left was truthy); for `||` it executed
                // because left was falsy — in either case the binding
                // is observable on the right side. Seeded BEFORE the
                // narrowing so that a left that is itself the
                // assignment narrows what it just bound (`x` is `T`
                // on the right of `(x = find_by(…)) &&`, `T?` after
                // `||`).
                let mut seeded = ctx.clone();
                let mut left_assigns: HashMap<Symbol, Ty> = HashMap::default();
                collect_var_assignments_into(left, &mut left_assigns);
                for (k, v) in left_assigns {
                    seeded.pred_aliases.clear_reader_narrowed(&k);
                    seeded.local_bindings.insert(k, v);
                }
                self.propagate_match_bindings(left, &mut seeded, true);
                if track_aliases {
                    seeded.pred_aliases.after_expr(left);
                }
                let reader = |n: &Symbol| self.self_attribute_ty(n, ctx);
                let member = |l: &Symbol, a: &Symbol| self.member_attribute_ty(l, a, &seeded);
                let is_local = |n: &Symbol| seeded.is_real_local(n);
                let pred_alias = |n: &Symbol| seeded.pred_aliases.resolve(n);
                let pred = narrowing::extract_narrowing_with(
                    left,
                    &narrowing::Probe {
                        reader: &reader,
                        member: &member,
                        is_local: &is_local,
                        pred_alias: &pred_alias,
                        class_side: ctx.class_side,
                    },
                );
                let mut right_ctx = match (&pred, &*op) {
                    (Some(p), crate::expr::BoolOpKind::And) => {
                        narrowing::apply_narrowing(&seeded, p, true, self.classes())
                    }
                    (Some(p), crate::expr::BoolOpKind::Or) => {
                        narrowing::apply_narrowing(&seeded, p, false, self.classes())
                    }
                    _ => seeded.clone(),
                };
                self.untype_answering_locals(left, matches!(op, crate::expr::BoolOpKind::And), &mut right_ctx);
                // A narrowed `x.attr` stays valid only while `x` is not
                // rebound or written through between the guard and the use.
                narrowing::drop_unstable_members(&mut right_ctx, &[&*left, &*right]);
                let rt = self.analyze_expr(right, &right_ctx);
                // Short-circuit: the result is either left (if it
                // determined the short-circuit) or right — a union
                // of the two operand types. For `||`, Nil never wins
                // — if left was Nil/false, control moves to right —
                // so peel Nil from the left side before unioning.
                // Closes the common `Option<T> || default_T` shape
                // (BoolOp::Or in `content_for_get(:title) || "Real
                // Blog"`) where the result type should be `T`, not
                // `Union<Option<T>, T>`. The lt-narrowed form lets
                // the rust emit's Family 4 (String → &str) fire.
                let lt_peeled = if matches!(op, crate::expr::BoolOpKind::Or) {
                    // Two `||` shapes are not unions at all, and saying
                    // union anyway is what cost campfire's spinel BINARY
                    // a link. `ActionText::ContentHelper.allowed_attributes
                    // || (…).to_a` has a left arm that can only be one
                    // thing; the union dragged the right arm's
                    // `Array[untyped]` into a list declared
                    // `Array[String]` further down.
                    //
                    //   * a left that can NEVER be falsy short-circuits
                    //     every time, so the result is exactly its type.
                    //     Ruby's falsy set is `nil` and `false` and
                    //     nothing else, so this reads off the type.
                    //   * a left that is exactly `Nil` never wins, so the
                    //     result is exactly the RIGHT arm's type —
                    //     `remove_nil` leaves a bare `Nil` alone (it peels
                    //     from a union), and the union then re-added the
                    //     nil the operator had just ruled out.
                    if never_falsy(&lt) {
                        return lt;
                    }
                    if matches!(lt, Ty::Nil) {
                        return rt;
                    }
                    let peeled = narrowing::remove_nil(&lt);
                    // Not a union with the empty literal's open element: `list || []` answers list's type
                    let adopts = match (&*right.node, &peeled) {
                        (ExprNode::Array { elements, .. }, Ty::Array { .. }) => elements.is_empty() && !peeled.mentions_unknown(),
                        (ExprNode::Hash { entries, .. }, Ty::Hash { .. }) => entries.is_empty() && !peeled.mentions_unknown(),
                        _ => false,
                    };
                    if adopts {
                        right.ty = Some(peeled.clone());
                        return peeled;
                    }
                    peeled
                } else {
                    // `a && b` answers `a` only when `a` was falsy, so only
                    // the arms of `a` that CAN be falsy belong to the result:
                    // `params[:id] && params[:id].to_i` (which is how `&.`
                    // reads) is `Integer | nil`, not `String | Integer | nil`
                    // -- a String is never the falsy value that stopped it.
                    let stopped = if crate::expr::is_safe_navigation(*op, *surface, left) {
                        // Not `falsy_part` of the whole: `a&.b` calls `b` on `false` (#620).
                        without_false(&lt)
                    } else {
                        Some(lt)
                    };
                    match stopped.as_ref().and_then(falsy_part) {
                        Some(f) => f,
                        None => return rt,
                    }
                };
                union_of(lt_peeled, rt)
            }

            ExprNode::RescueModifier { expr, fallback } => {
                let track_aliases = self.track_pred_aliases.get() == Some(true);
                let expr_ctx_owned = track_aliases
                    .then(|| {
                        let mut fb_writes = narrowing::WriteSummary::default();
                        narrowing::collect_local_writes(fallback, &mut fb_writes);
                        with_deferred_writes(ctx, true, &fb_writes)
                    })
                    .flatten();
                // A rescue catches the class body's `NameError` too: not a load-time failure (`block_depth`).
                self.block_depth.set(self.block_depth.get() + 1);
                let et = self.analyze_expr(expr, expr_ctx_owned.as_ref().unwrap_or(ctx));
                self.block_depth.set(self.block_depth.get() - 1);
                let fb_ctx_owned = track_aliases
                    .then(|| {
                        let mut expr_writes = narrowing::WriteSummary::default();
                        narrowing::collect_local_writes(expr, &mut expr_writes);
                        with_aliases(ctx, !expr_writes.is_empty(), |pa| pa.after_writes(&expr_writes))
                    })
                    .flatten();
                let ft = self.analyze_expr(fallback, fb_ctx_owned.as_ref().unwrap_or(ctx));
                if self.names_by_action && crate::analyze::action_names::always_found(expr, &ctx.ivar_bindings) {
                    return et;
                }
                union_of(et, ft)
            }

            ExprNode::Let { name, value, body, .. } => {
                let track_aliases = self.track_pred_aliases.get() == Some(true);
                let val_ctx_owned = with_aliases(ctx, track_aliases, |pa| pa.add_deferred_write(name));
                let v_ty = self.analyze_expr(value, val_ctx_owned.as_ref().unwrap_or(ctx));
                let mut inner = ctx.clone();
                inner.tuple_flow.bind(&(false, name.clone()), None);
                inner.pred_aliases.clear_reader_narrowed(name);
                if track_aliases {
                    inner.pred_aliases.after_expr(value);
                    inner.pred_aliases.invalidate_local(name);
                }
                inner.local_bindings.insert(name.clone(), v_ty);
                inner.class_objects.remove(name);
                inner.query_class_objects.remove(name);
                inner.live_class_locals.remove(name);
                if self.is_class_object(value, ctx) { inner.class_objects.insert(name.clone()); }
                if self.is_live_class(value, ctx) { inner.live_class_locals.insert(name.clone()); }
                self.analyze_expr(body, &inner)
            }

            ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, body, .. } => {
                let mut inner = ctx.clone();
                let mut own_locals: crate::det::HashSet<Symbol> = Default::default();
                for name in params
                    .iter()
                    .chain(rest_param.iter())
                    .chain(block_param.iter())
                    .chain(block_locals.iter())
                    .chain(extra_params.iter().filter(|p| !p.name.as_str().is_empty()).map(|p| &p.name))
                {
                    own_locals.insert(name.clone());
                    inner.pred_aliases.clear_reader_narrowed(name);
                }
                if self.track_pred_aliases.get() == Some(true) {
                    inner.pred_aliases.enter_lambda(&own_locals, extra_params, body);
                }
                for name in params.iter().chain(rest_param.iter()).chain(block_param.iter()) {
                    inner.class_objects.remove(name);
                    inner.query_class_objects.remove(name);
                    inner.live_class_locals.remove(name);
                }
                if let Some(name) = self.block_class_param.borrow_mut().take().filter(|n| params.first() == Some(n)) {
                    inner.class_objects.insert(name);
                }
                for name in params.iter().chain(rest_param.iter()).chain(block_param.iter())
                    .chain(extra_params.iter().map(|param| &param.name))
                {
                    active_storage::forget_selector_proof(&mut inner, name);
                }
                if let Some((name, names)) = self.block_selector_param.borrow_mut().take().filter(|(n, _)| params.first() == Some(n)) {
                    active_storage::insert_selector_proof(&mut inner, &name, &names);
                }
                // Call-site evidence for a lambda stored in a local. Taken
                // here so a nested lambda does not consume it. Block
                // parameters still arrive through `ctx` from `block_ctx_for`.
                let seeds = self.lambda_seeds.borrow_mut().take();
                if let Some(seeds) = &seeds {
                    seeds.bind_positionals(&mut inner, params);
                }
                // Optional, keyword and keyword-rest parameters bind in the
                // body like any local: an optional as its default's type,
                // `**opts` as a Symbol-keyed Hash, a required keyword as
                // untyped until a `.call` site names it. A default is typed
                // in the lambda's own scope as filled so far, so it reads an
                // earlier extra parameter (`c = b`) rather than an outer local.
                // A default runs when the block is called, not where it is written.
                self.block_depth.set(self.block_depth.get() + 1);
                let supplied = self.block_optionals.take();
                for param in extra_params.iter_mut() {
                    let mut ty = match (&mut param.default, param.keyword && param.rest) {
                        (_, true) => Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Untyped) },
                        (Some(default), false) => self.analyze_expr(default, &inner),
                        (None, false) => Ty::Untyped,
                    };
                    if !param.keyword && let Some((_, slot)) = supplied.iter().find(|(name, _)| *name == param.name) {
                        ty = slot.bind(ty);
                    }
                    if param.name.as_str().is_empty() {
                        continue;
                    }
                    inner.class_objects.remove(&param.name);
                    inner.query_class_objects.remove(&param.name);
                    inner.local_bindings.insert(param.name.clone(), ty);
                }
                if let Some(seeds) = &seeds {
                    seeds.bind_keywords(&mut inner, extra_params);
                }
                // Captures can change on an earlier invocation. Parameters
                // are fresh each time, so preserve their slots until a write.
                let mut fresh: Vec<Symbol> = params.iter().chain(rest_param.iter()).chain(block_param.iter())
                    .chain(block_locals.iter()).chain(extra_params.iter().map(|p| &p.name))
                    .cloned().collect();
                for name in &fresh { inner.tuple_flow.bind(&(false, name.clone()), None); }
                widen_mutated_tuples(body, &mut inner, &mut fresh);
                let body_ty = self.analyze_expr(body, &inner);
                self.block_depth.set(self.block_depth.get() - 1);
                // A block's parameter types were seeded into `ctx` and are
                // not repeated here. A stored lambda records the types its
                // `.call` sites supplied, so the value's type is
                // `^(Integer) -> Integer` rather than `^() -> untyped`.
                let fn_params = match &seeds {
                    Some(seeds) => seeds.fn_params(params),
                    None => Vec::new(),
                };
                Ty::Fn(Box::new(crate::ty::FnTy {
                    params: fn_params.into(),
                    block: None,
                    ret: std::sync::Arc::new(body_ty),
                    effects: crate::effect::EffectSet::pure(),
                }))
            }

            // `method(:name)` / `recv.method(:name)`. Unlike `&:sym`
            // (desugared to a real `Lambda` calling through
            // `block_ctx_for`'s elem-type binding), there is no body
            // here to give per-block-arg types to — the callee's arity
            // is a fact about `name`'s *definition*, not this call
            // site. So type it the same way ordinary dispatch types
            // any other call: resolve `name` on the receiver (explicit,
            // or `self` when elided) through the SAME registry lookup
            // `Send` uses, with no argument evidence (`&[]`) since none
            // is available yet — the block's yielded values become
            // ARGUMENTS to `name` at runtime, not evidence about ITS
            // return type. `block_ret` in the `Send` arm below reads
            // this node's type as the element type for map/select/etc.
            //
            // Known gap: `name`'s OWN param types come from its
            // inferred/declared signature (call sites elsewhere,
            // an RBS sig, …) — never from THIS site, since
            // `collect_send_sites`'s evidence-gathering walk only
            // reads `Send` nodes, and `&method(:name)` isn't one. A
            // helper referenced ONLY via `&method(:name)` therefore
            // types its params `Untyped` rather than the block's
            // element type — a gradual fallback (not an unresolved
            // `Var`, so invariant 1's zero-unresolved-type gate still
            // holds), just a weaker inference than `&:sym` gets. See
            // `tests/analyze.rs`'s `method_ref_block_arg_types_map_
            // result_by_referenced_method_return_ty` for the case this
            // does resolve (the common one — a helper also called
            // directly somewhere feeds its own param types).
            ExprNode::MethodRef { recv, name } => {
                let recv_ty = match recv {
                    Some(r) => Some(self.analyze_receiver(r, ctx)),
                    None => ctx.self_ty.clone(),
                };
                let receiver_is_instance = recv.as_ref().map_or(ctx.instance_body, |r| self.is_instance(r, ctx));
                let instance_receiver = receiver_is_instance
                    && recv_ty.as_ref().is_some_and(instance_shaped);
                if self.inquirers.is_some() && matches!(crate::expr::ExprCold::diagnostic(&expr.cold), Some(crate::diagnostic::DiagnosticKind::Unsupported { construct, .. }) if construct.as_str() == "buffered zlib result") {
                    crate::expr::ExprCold::set_diagnostic(&mut expr.cold, None);
                }
                if self.inquirers.is_some() && let Some(detail) = recv_ty.as_ref().and_then(|ty| self.unsupported_zlib_stream_result(ty, name, &[], true)) {
                    crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                        target: None, construct: Symbol::from("buffered zlib result"), detail: detail.to_string(),
                    }));
                }
                let dispatched = self.dispatch_on(recv_ty.as_ref(), name, None, &[], instance_receiver
                    || (receiver_is_instance && matches!(recv_ty.as_ref(), Some(Ty::Union { .. }))));
                if matches!(dispatched, Ty::Var { .. })
                    && let Some(Ty::Class { id, .. }) = recv_ty.as_ref()
                    && self.open_classes.is_some_and(|o| o.open(id, !instance_receiver).is_some())
                {
                    Ty::Untyped
                } else {
                    dispatched
                }
            }

            ExprNode::Apply { fun, args, block } => {
                self.analyze_expr(fun, ctx);
                for a in args.iter_mut() { self.analyze_expr(a, ctx); }
                if let Some(b) = block { self.analyze_expr(b, ctx); }
                unknown()
            }

            ExprNode::Defined { .. } => union_of(Ty::Str, Ty::Nil),

            ExprNode::Send { recv, method, args, block, parenthesized } => {
                // Recompute this writer-result warning as parameter evidence
                // settles; it is not a permanent missing-method refusal.
                if method.as_str() == "content_type="
                    && matches!(crate::expr::ExprCold::diagnostic(&expr.cold),
                        Some(crate::diagnostic::DiagnosticKind::UnresolvedType { expr_kind, .. })
                            if expr_kind.as_str() == "assignment result")
                {
                    crate::expr::ExprCold::set_diagnostic(&mut expr.cold, None);
                }
                // Not an unknown Kernel call: `lambda { |x| … }` is the stabby `->(x) { … }`, whose value is the block (svg-graph's `DataPoint::DEFAULT_SHAPE`).
                // So is `proc { |x| … }`, whose value calls the same way.
                if recv.is_none()
                    && matches!(method.as_str(), "lambda" | "proc")
                    && args.is_empty()
                    && !self.owns_operator(ctx.self_ty.as_ref(), method, ctx.class_side)
                    && let Some(b) = block.as_mut().filter(|b| matches!(&*b.node, ExprNode::Lambda { .. }))
                {
                    return self.analyze_expr(b, ctx);
                }
                if let Some(ty) = self.class_factories.and_then(|factories| factories.get(&expr_span)) {
                    crate::expr::ExprCold::set_diagnostic(&mut expr.cold, None);
                    if let Some(recv) = recv { self.analyze_receiver(recv, ctx); }
                    // A literal superclass is declaration metadata, just as
                    // in an ordinary class header. An external parent need
                    // not resolve as a supported value expression in main.
                    if let Ty::Class { id, .. } = ty
                        && let Some(parent) = self.classes.get(id).and_then(|info| info.parent.as_ref())
                    {
                        for arg in args.iter_mut() {
                            arg.ty = Some(Ty::Class { id: parent.clone(), args: vec![].into() });
                            arg.set_diagnostic(None);
                        }
                    }
                    return ty.clone();
                }
                if matches!(&crate::expr::ExprCold::diagnostic(&expr.cold), Some(crate::diagnostic::DiagnosticKind::Unsupported { construct, .. })
                    if crate::gems::is_runtime_class(construct.as_str()) || matches!(construct.as_str(), "Module protocol" | "ActiveModel::Errors" | "ActiveModel::Error" | "Rails" | "ActiveRecord::Base" | "String extension" | "Hash extension" | "not_nil!" | "Object extension" | "Module callback argument" | RUNTIME_MIXIN))
                    || matches!(&crate::expr::ExprCold::diagnostic(&expr.cold), Some(crate::diagnostic::DiagnosticKind::SendDispatchFailed { .. }))
                { crate::expr::ExprCold::set_diagnostic(&mut expr.cold, None); }
                if self.inquirers.is_some()
                    && matches!(crate::expr::ExprCold::diagnostic(&expr.cold), Some(crate::diagnostic::DiagnosticKind::Unsupported { construct, .. })
                        if construct.as_str() == "ActiveStorage constructor")
                {
                    crate::expr::ExprCold::set_diagnostic(&mut expr.cold, None);
                }
                expr.decisions &= !crate::expr::RESOLVED_DATA_FACTORY;
                // Not on a receiver's call: lowering's `Pathname.new(x)` keeps the mark analysis gave `Pathname(x)`.
                if recv.is_none() {
                    expr.decisions &= !crate::expr::KERNEL_CONVERSION;
                }
                if let Some(ty) = self.data_factories.and_then(|factories| factories.get(&expr_span)) {
                    // Only admitted declarations establish a Data class identity.
                    expr.decisions |= crate::expr::RESOLVED_DATA_FACTORY;
                    crate::expr::ExprCold::set_diagnostic(&mut expr.cold, None);
                    if let Some(recv) = recv { self.analyze_receiver(recv, ctx); }
                    for arg in args.iter_mut() { self.analyze_expr(arg, ctx); }
                    return ty.clone();
                }
                // Bare-name implicit-self Send (no receiver, no args, no
                // block) resolves to a local binding when one exists. Ruby
                // parses `x` as `self.x()` when `x` wasn't assigned earlier
                // in scope; partials receive locals at render time (not via
                // syntactic assignment), so we disambiguate here instead of
                // at ingest. Block params and let-bindings end up on the
                // same code path.
                if recv.is_none() && args.is_empty() && block.is_none() {
                    if let Some(ty) = ctx.local_bindings.get(method) {
                        return ty.clone();
                    }
                }
                // `x.attr` under a guard that proved it non-nil (see
                // `narrowing::VarKey::Member`): the same read, typed from the guard.
                if args.is_empty() && block.is_none() {
                    if let Some(r) = recv.as_mut() {
                        if let ExprNode::Var { name, .. } = &*r.node {
                            if let Some(ty) = ctx.local_bindings.get(&narrowing::member_key(name, method)).cloned() {
                                self.analyze_receiver(r, ctx);
                                return ty;
                            }
                        }
                    }
                }
                // Bare Kernel calls are fallbacks: own, included and inherited
                // methods on the receiver's dispatch side take precedence.
                let kernel_named = recv.is_none()
                    && matches!(method.as_str(), "require" | "require_relative" | "load" | "autoload"
                        | "puts" | "print" | "warn" | "format" | "sprintf" | "`");
                let shadowed = kernel_named && self.app_defines_on_side(ctx.self_ty.as_ref(), method, ctx.instance_body);
                expr.decisions = (expr.decisions & !crate::expr::APP_KERNEL_NAME) | if shadowed { crate::expr::APP_KERNEL_NAME } else { 0 };
                if kernel_named && !shadowed {
                    if matches!(
                        method.as_str(),
                        "require" | "require_relative" | "load" | "autoload"
                    ) {
                        for a in args.iter_mut() { self.analyze_expr(a, ctx); }
                        return Ty::Bool;
                    }
                    // Kernel IO — `puts`/`print`/`warn` return nil.
                    if matches!(method.as_str(), "puts" | "print" | "warn") {
                        for a in args.iter_mut() { self.analyze_expr(a, ctx); }
                        return Ty::Nil;
                    }
                    // Kernel#format / #sprintf — a String, whatever the
                    // args (the runtime's number_with_precision builds
                    // its format string dynamically).
                    if matches!(method.as_str(), "format" | "sprintf") {
                        for a in args.iter_mut() { self.analyze_expr(a, ctx); }
                        return Ty::Str;
                    }
                    // Kernel#` - a backtick / `%x{}` shell-out (ingest
                    // spells the literal as this call): the command's
                    // standard output, a String, with `$?` set. An app class
                    // that defines its own ` is dispatched to it instead.
                    if method.as_str() == "`" && args.len() == 1 {
                        for a in args.iter_mut() { self.analyze_expr(a, ctx); }
                        return Ty::Str;
                    }
                }

                // Self-dispatch annotation. When `recv == None` and the
                // typer's dispatch through `self_ty` finds the method on
                // the enclosing class (instance or class methods), write
                // back `recv = Some(SelfRef)` so emitters consume already-
                // explicit self-receivers without a per-emitter rewrite
                // pass. Bare calls that don't resolve (Kernel methods,
                // undefined names, names not in the class registry) stay
                // `recv = None` — those route through each target's
                // free-function code path. Targets that don't model self
                // as an instance (e.g., Crystal's module-shape controller
                // emit) render `SelfRef` as appropriate for their shape;
                // see the per-target SelfRef arms in each emit_expr.
                let resolves_through_self = ctx.annotate_self_dispatch
                    && recv.is_none()
                    && matches!(
                        ctx.self_ty.as_ref(),
                        Some(Ty::Class { id, .. })
                            if self.classes().get(id).is_some_and(|cls|
                                // Not a class method from an instance body: `dom_id(self)` beside a `self.dom_id` is the instance's own.
                                (!ctx.instance_body && cls.class_methods.contains_key(method))
                                    || cls.instance_methods.contains_key(method))
                    );
                if resolves_through_self {
                    *recv = Some(crate::expr::Expr {
                        span: expr_span,
                        node: Box::new(ExprNode::SelfRef),
                        ty: ctx.self_ty.clone(),
                        effects: crate::effect::EffectSet::default(),
                        leading_blank_line: false,
                        cold: None,
                        decisions: 0,
                    });
                }

                let recv_ty = match recv.as_mut() {
                    Some(r) => Some(self.analyze_receiver(r, ctx)),
                    None => ctx.self_ty.clone(),
                };
                // An untyped `object.errors` whose block imports what it yields (see `imported_errors`).
                let recv_ty = match recv.as_mut() {
                    Some(r) => match self.imported_errors_ty(r, recv_ty.as_ref(), method, block.as_ref(), ctx) {
                        Some(errors) => {
                            r.ty = Some(errors.clone());
                            Some(errors)
                        }
                        None => recv_ty,
                    },
                    None => recv_ty,
                };
                // `Time.find_zone("UTC").iso8601(…)`: a lookup by a literal Rails zone name, called on
                // directly with a method only a zone answers, dispatches on the zone. Where no zone
                // file resolves, the call is on nil and raises the NoMethodError Rails raises, after
                // its arguments, as CRuby and Spinel both dispatch it. A method nil answers too
                // (`to_s`, `nil?`, `presence`), and the lookup anywhere else, stays zone-or-nil.
                let recv_ty = match recv.as_mut() {
                    Some(r) if crate::lower::time_calendar::zone_only_method(method.as_str())
                        && crate::lower::time_calendar::literal_zone_lookup(r) => {
                        let zone = Ty::Class { id: ClassId(Symbol::from("ActiveSupport::TimeZone")), args: vec![].into() };
                        r.ty = Some(zone.clone());
                        Some(zone)
                    }
                    _ => recv_ty,
                };
                let recv_ty = match recv.as_mut() {
                    Some(r) => match self.found_by_a_sent_list(r, method, ctx) {
                        Some(list) => {
                            r.ty = Some(list.clone());
                            crate::expr::ExprCold::update(&mut r.cold, |c| c.finds_a_list = true);
                            Some(list)
                        }
                        None => recv_ty,
                    },
                    None => recv_ty,
                };
                // `t("term.js").to_json`: the Hash a key naming a node of Strings answers, written as JSON, which `lower::i18n_translate` folds to its text.
                if method.as_str() == "to_json" && args.is_empty() && block.is_none()
                    && let Some(r) = recv.as_mut()
                    && let ExprNode::Send { recv: inner_recv, method: inner_method, .. } = &*r.node
                    && matches!(inner_method.as_str(), "t" | "translate")
                    && matches!(crate::expr::ExprCold::diagnostic(&r.cold), Some(crate::diagnostic::DiagnosticKind::Unsupported { construct, .. }) if construct.as_str() == "I18n")
                {
                    let catalog = self.i18n.map_or(crate::i18n::Catalog::rails_default(), |c| c.or_rails_default());
                    let scope = self.translate_scope(ctx, true, inner_recv.is_none());
                    let mailer = match (!ctx.in_view && inner_recv.is_none() && !ctx.class_side, &scope) {
                        (true, None) => self.translating_mailer(ctx),
                        _ => None,
                    };
                    let site = self.translate_site(ctx, &scope, &mailer, r.decisions);
                    if crate::lower::i18n_translate::subtree_json(catalog, r, site).is_some() {
                        r.set_diagnostic(None);
                        return Ty::Str;
                    }
                }
                // Not by name alone: an application `tap`/`each` may answer its block's value.
                if matches!(method.as_str(), "tap" | "each")
                    && let Some(b) = block.as_mut()
                    && let ExprNode::Lambda { body, .. } = &mut *b.node
                {
                    // Not left set once marked: an early round sees the receiver's class before its methods are known.
                    set_discarded(body, recv_ty.as_ref().is_some_and(|t| self.answers_receiver(t, method)));
                }
                if method.as_str() == "new"
                    && block.is_none()
                    && crate::analyze::indifferent::constructor_args(args)
                    && let Some(r) = recv.as_mut()
                    && matches!(&*r.node, ExprNode::Const { .. })
                    && matches!(&r.ty, Some(Ty::Class { id, args }) if args.is_empty() && id.0.as_str() == crate::analyze::indifferent::CLASS)
                {
                    r.set_diagnostic(None);
                }
                // Not a value: Rails' `call` answers the loaders, which `preload_associations` does not.
                if method.as_str() == "call" && args.is_empty() && block.is_none()
                    && expr.decisions & crate::expr::DISCARDED_VALUE != 0
                    && let Some(r) = recv.as_mut()
                    && crate::lower::preloader::preloader_new(r, |id| self.classes().get(id).is_some_and(|c| c.table.is_some())).is_some()
                {
                    crate::lower::preloader::clear_refusals(r);
                    expr.decisions |= crate::expr::ADMITTED_PRELOADER_CALL;
                    return Ty::Nil;
                }
                // Inside the class-side method, the instance a class-side
                // `new` built (`Ty::SelfInstance`, see below) answers the
                // methods of the class the `def` sits in: the receiving
                // subclass is only known at the call site, and what the
                // body can call on it is the base's surface. The value
                // itself stays `SelfInstance`, so the method still answers
                // the receiving class.
                let recv_ty = match (recv_ty, &ctx.self_ty) {
                    // In new(...).foo, the constructor is an intermediate
                    // receiver even in an untyped method. Bind its arguments
                    // here without changing a factory returning new directly.
                    (Some(Ty::SelfInstance), Some(Ty::Class { id, .. }))
                        if ctx.class_side
                            && let Some(r) = recv.as_mut()
                            && let ExprNode::Send { recv: target, method, args, .. } = &*r.node
                            && method.as_str() == "new"
                            && target.as_ref().is_none_or(|t| matches!(&*t.node, ExprNode::SelfRef))
                            && let Some(applied) = self.generic_instance_type(id, args) =>
                    {
                        r.ty = Some(applied.clone());
                        Some(applied)
                    }
                    (Some(t), Some(self_ty @ Ty::Class { .. })) if ctx.class_side => {
                        Some(t.subst_self(self_ty))
                    }
                    (other, _) => other,
                };
                // `Parameters` is a Hash-shaped bag: what its own class does
                // not answer (`fetch`, `each`, `map`, `count`, ...) is the
                // Hash reading, over Symbol -> param value. `tap` hands the
                // receiver back, so it stays the Parameters (a helper ending
                // in `.tap { }` keeps the class its `as_json` is read on).
                let mut recv_ty = match recv_ty {
                    Some(Ty::Class { id, .. })
                        if id.0.as_str() == "ActionController::Parameters"
                            && !matches!(method.as_str(), "new" | "tap")
                            && !self.classes().get(&id).is_some_and(|c|
                                c.instance_methods.contains_key(method)
                                    || c.class_methods.contains_key(method)) =>
                    {
                        Some(send::params_as_hash())
                    }
                    other => other,
                };
                // Namespace owners exist so exception constants and class values work;
                // their empty runtime definitions do not implement Rails constructors.
                if self.inquirers.is_some()
                    && let Some(owner) = self.unsupported_active_storage_constructor(recv_ty.as_ref(), method, args, ctx)
                {
                    crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                        target: None,
                        construct: Symbol::from("ActiveStorage constructor"),
                        detail: format!("{owner}.new lacks a shared runtime constructor implementation"),
                    }));
                }
                for a in args.iter_mut() {
                    self.analyze_expr(a, ctx);
                }
                // Rails' Set, typed only as `presence_in`'s list, which `lower::presence_in` answers whole
                // (`I18n.available_presence`): read anywhere else, the Set has no runtime and stays a failed dispatch.
                if method.as_str() == "presence_in" && block.is_none() && recv.is_some()
                    && let [set] = args.as_mut_slice()
                    && crate::lower::presence_in::is_available_locales_set(set)
                {
                    set.ty = Some(Ty::Class { id: ClassId(Symbol::from("Set")), args: vec![].into() });
                }
                if let Some(params) = self.relation_params {
                    for (i, a) in args.iter_mut().enumerate() {
                        a.decisions &= !crate::expr::RELATION_ARGUMENT;
                        if !params.chains(method, i) {
                            continue;
                        }
                        match self.mark_relation_argument(a, ctx) {
                            Some(Ok(rel)) => a.ty = Some(rel),
                            Some(Err(())) => a.set_diagnostic(Some(crate::diagnostic::DiagnosticKind::Unsupported {
                                target: None,
                                construct: Symbol::from("records passed as a relation"),
                                detail: "the method calls a query method on this parameter, and the argument is not an association read the lowering can seed".to_string(),
                            })),
                            None => {}
                        }
                    }
                }
                // The pagy gem's `pagy(scope)`: `[Pagy, <the scope's type>]`.
                if matches!(method.as_str(), "pagy" | "pagy_array")
                    && block.is_none()
                    && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                {
                    let mut refusal = None;
                    if let Some(ty) = self.pagy_call_ty(method, args, ctx, &mut refusal) {
                        if refusal.is_some() {
                            expr.set_diagnostic(refusal);
                        }
                        return ty;
                    }
                }
                // Recomputed on each pass: a lambda analyzed again with a value the stand-in writes drops the earlier refusal.
                let classes = &self.classes;
                // Not one under a core collection or scalar: the stand-in writes a Hash's or an Array's entries first.
                let own_to_json = |id: &ClassId| {
                    let mut at = Some(id.clone());
                    for _ in 0..32 {
                        let Some(current) = at.take() else { break };
                        if matches!(current.0.as_str().trim_start_matches("::"), "Hash" | "Array" | "String" | "Symbol" | "Integer" | "Float" | "Time") {
                            return false;
                        }
                        at = classes.get(&current).and_then(|c| c.parent.clone());
                    }
                    classes.get(id).is_some_and(|c| c.public_instance_methods.contains(&Symbol::from("to_json")))
                };
                let refusal = multi_json_dump_refusal(recv.as_ref(), method, args, &own_to_json);
                if refusal.is_some() || crate::expr::ExprCold::diagnostic(&expr.cold).as_ref().is_some_and(|d| matches!(d, crate::diagnostic::DiagnosticKind::Unsupported { construct, .. } if construct.as_str() == "MultiJson.dump")) {
                    crate::expr::ExprCold::set_diagnostic(&mut expr.cold, refusal);
                }
                if let Some(refusal) = self.pagy_object_refusal(recv_ty.as_ref(), method, args) {
                    crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(refusal));
                }
                if let Some(r) = recv.as_mut()
                    && Self::pagy9_vars_read(r, method, args)
                {
                    crate::expr::ExprCold::set_diagnostic(&mut r.cold, None);
                }
                if let Some(r) = recv.as_mut() {
                    if promotes_to_param_value(r, recv_ty.as_ref(), method, args, &ctx.local_bindings) {
                        r.ty = Some(send::param_value_ty());
                        recv_ty = r.ty.clone();
                    }
                }
                // Ruby's Module callback ABI supplies a class/module object. Direct
                // source calls must satisfy the same identity contract.
                if self.is_module_callback(recv_ty.as_ref(), method) {
                    if let Some(arg) = args.first() {
                        if !self.is_class_object(arg, ctx) {
                            crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                                target: None, construct: Symbol::from("Module callback argument"),
                                detail: format!("{} requires a proven class/module object argument", method),
                            }));
                        }
                    }
                }
                let class_object_receiver =
                    recv.as_ref().map_or(ctx.class_side, |r| self.is_class_object(r, ctx));
                let block_ret = if let Some(b) = block {
                    let mut block_ctx = self.block_ctx_for(
                        ctx,
                        recv.as_ref(),
                        recv_ty.as_ref(),
                        method,
                        args,
                        class_object_receiver,
                        b,
                    );
                    if self.rebinds_block_self(recv_ty.as_ref(), method, class_object_receiver) {
                        if let Some(receiver) = recv.as_ref() {
                            block_ctx.self_ty = recv_ty.clone();
                            block_ctx.class_side = self.is_class_object(receiver, ctx);
                            block_ctx.instance_body = matches!(method.as_str(), "instance_eval" | "instance_exec")
                                && self.is_instance(receiver, ctx);
                        }
                    }
                    *self.block_selector_param.borrow_mut() = self.iterated_selectors(recv.as_ref(), method, b);
                    // Not any `new` with a block: only `Class.new`/`Module.new` makes the block's self a class it is building
                    if recv.as_ref().is_some_and(|r| self.class_factory_receiver(r, method, ctx))
                    {
                        expr.decisions |= crate::expr::RUNTIME_CLASS_OBJECT;
                        block_ctx.self_ty = recv_ty.clone();
                        block_ctx.class_side = true;
                        block_ctx.instance_body = false;
                        block_ctx.building_self = true;
                    }
                    // A method installed on that fresh class runs on its
                    // instances, not on the class that evaluated the factory.
                    if ctx.building_self && class_object_receiver && method.as_str() == "define_method"
                        && matches!(ctx.self_ty.as_ref(), Some(Ty::Class { id, .. }) if matches!(id.0.as_str(), "Class" | "Module"))
                        && !self.owns_operator(recv_ty.as_ref(), method, true)
                    {
                        block_ctx.self_ty = Some(Ty::Untyped);
                        block_ctx.class_side = false;
                        block_ctx.instance_body = true;
                        block_ctx.building_self = false;
                    }
                    let method_ref_ty = self.analyze_expr(b, &block_ctx);
                    self.block_selector_param.borrow_mut().take();
                    // The Lambda walker stores the analyzed body's type
                    // on the body expr itself. `map`/`collect`/similar
                    // use that to determine the output element type.
                    // `MethodRef` (`&method(:name)`) has no body to
                    // read from — its own computed type already IS
                    // the referenced method's return type.
                    match &*b.node {
                        ExprNode::Lambda { body, .. } => {
                            let mut yielded = Vec::new();
                            if block_exits(body, &mut yielded, false) {
                                yielded.extend(super::Analyzer::class_object_return_ty(body));
                                Some(union_many(yielded))
                            } else {
                                body.ty.clone()
                            }
                        }
                        ExprNode::MethodRef { .. } => Some(method_ref_ty),
                        // Forwarded proc (`&callback`): Var in the block
                        // slot, no body to type. Presence must still reach
                        // dispatch — `PTY.spawn` with a block answers nil.
                        // A nil local (`callback = nil; …(&callback)`) is
                        // Ruby's no-block path, as is a literal `&nil`.
                        // A nilable local is refined for `PTY.spawn` after
                        // dispatch (Tuple | Nil); leave presence absent
                        // here so `String#bytes(&maybe)` stays the array.
                        ExprNode::Var { name, .. } => match ctx.local_bindings.get(name) {
                            Some(Ty::Nil) => None,
                            Some(ty) if forwarded_block_may_be_nil(ty) => None,
                            _ => Some(Ty::Untyped),
                        },
                        _ => None,
                    }
                } else {
                    None
                };
                // Resolve class-side factories after typing their arguments and attached block.
                // A self known only as some class or module (a `Class.new`
                // block, a singleton class): what its `new` builds has no name.
                if ctx.class_side
                    && matches!(method.as_str(), "new" | "allocate")
                    && recv.as_ref().map_or(true, |r| matches!(&*r.node, ExprNode::SelfRef))
                    && matches!(&recv_ty, Some(Ty::Class { id, args: targs }) if targs.is_empty() && matches!(id.0.as_str(), "Class" | "Module"))
                {
                    return Ty::Untyped;
                }
                // `new` on the implicit or explicit `self` of a class-side
                // method builds an instance of the class that RECEIVED the
                // call: `CurrencyDb.load` runs `YamlDb.load` with `self ==
                // CurrencyDb`. Typing it as the class the `def` sits in made
                // every subclass factory answer the base class.
                // (`allocate` skips the declared-constructor check: it never runs `initialize`)
                if ctx.class_side
                    && ((method.as_str() == "new" && !self.has_declared_constructor(recv_ty.as_ref()))
                        || (method.as_str() == "allocate" && args.is_empty() && !self.defines_class_method(recv_ty.as_ref(), "allocate")))
                    && recv.as_ref().map_or(true, |r| matches!(&*r.node, ExprNode::SelfRef))
                    && matches!(&recv_ty, Some(Ty::Class { id, args }) if !(id.0.as_str() == "Class" && args.len() == 1))
                {
                    // A concrete method can use new(...) as an intermediate
                    // receiver too (new(42).value). Keep inferred factories
                    // and RBS `instance` late-bound for subclass dispatch.
                    if method.as_str() == "new"
                        && let Some((owner, name, true)) = &ctx.super_method
                        && let Some(Ty::Class { id, args: params }) = &recv_ty
                        && id == owner && params.is_empty()
                        && let Some(Ty::Fn(sig)) = self.classes().get(id).and_then(|c| c.class_methods.get(name))
                        && !matches!(sig.ret.as_ref(), Ty::SelfInstance | Ty::Untyped | Ty::Var { .. })
                        && let Some(applied) = self.generic_instance_type(id, args)
                    {
                        return applied;
                    }
                    return Ty::SelfInstance;
                }
                // `Current.set(attr: val) { |ctx| ... }` is lowered by
                // `lower::current_set` after analysis, so type the exact
                // lowered shape here (const receiver, literal keyword hash,
                // inline block, known attribute writers) rather than reporting
                // `no known method 'set'` during `check`.
                if class_object_receiver
                    && method.as_str() == "set"
                    && recv.as_ref().is_some_and(|r| matches!(&*r.node, ExprNode::Const { .. }))
                    && let Some(block_expr) = block.as_ref()
                    && let ExprNode::Lambda { body, .. } = &*block_expr.node
                    && let Some(Ty::Class { id, .. }) = recv_ty.as_ref()
                    && self.current_set_attrs_valid(id, args)
                {
                    return current_set_block_ret(body);
                }
                // The runtime's TimeZoneInfo answers only `name`/`identifier` of Rails'
                // TZInfo::Timezone; any other method (its `to_s` is "Asia - Tokyo") is refused.
                if matches!(&recv_ty, Some(Ty::Class { id, .. }) if id.0.as_str() == "ActiveSupport::TimeZoneInfo")
                    && !matches!(method.as_str(), "name" | "identifier")
                {
                    crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                        target: None,
                        construct: Symbol::from("TZInfo::Timezone method"),
                        detail: format!("`tzinfo.{method}`: only `name` and `identifier` (the IANA identifier) are modeled"),
                    }));
                }
                // `filter_map` drops the false an `l && r` block answers, so
                // the result holds only `r`'s values, not the Bool of `l`.
                // Not an app's own `filter_map`, which may answer the false.
                let owner_ty = if recv.is_some() { recv_ty.as_ref() } else { ctx.self_ty.as_ref() };
                let block_ret = match block.as_ref().map(|b| &*b.node) {
                    Some(ExprNode::Lambda { body, .. })
                        if method.as_str() == "filter_map"
                            && !self.owns_operator(owner_ty, method, class_object_receiver) =>
                    {
                        filter_map_and_value(body).or(block_ret)
                    }
                    Some(ExprNode::Lambda { body, .. })
                        if method.as_str() == "with_lock"
                            && !class_object_receiver
                            && self.is_model_class(owner_ty) =>
                    {
                        let mut exits = Vec::new();
                        collect_escaping_block_exit_types(body, &mut exits);
                        // Not the block's value alone: `transaction` swallows a raised Rollback and answers nil.
                        if raises_rollback(body) {
                            exits.push(Ty::Nil);
                        }
                        if exits.is_empty() {
                            block_ret
                        } else if exits.iter().any(|t| matches!(t, Ty::Var { .. } | Ty::Untyped)) {
                            Some(Ty::Untyped)
                        } else {
                            let base = block_ret.unwrap_or(Ty::Bottom);
                            Some(exits.into_iter().fold(base, union_of))
                        }
                    }
                    _ => block_ret,
                };
                // `each_with_object` answers its seed, filled by the block: `{}` takes the `[]=` writes to the memo, `[]` its pushes.
                // Not an app class's own `each_with_object`: a builtin Enumerable's answers its seed (Set's registry entry is no override).
                let builtin_enumerable = matches!(owner_ty.map(narrowing::remove_nil), Some(Ty::Array { .. } | Ty::Hash { .. } | Ty::Relation { .. } | Ty::Untyped))
                    || matches!(owner_ty.map(narrowing::remove_nil), Some(Ty::Class { ref id, .. }) if matches!(id.0.as_str(), "Set" | "Range" | "Enumerator"));
                if matches!(method.as_str(), "each_with_object" | "with_object")
                    && (builtin_enumerable || !self.owns_operator(owner_ty, method, class_object_receiver))
                    && let ([seed], Some(b)) = (args.as_slice(), block.as_ref())
                    && let ExprNode::Lambda { params, body, .. } = &*b.node
                    && let [_, memo] = params.as_slice()
                    && let Some(seed_ty) = seed.ty.clone()
                {
                    let mut writes = Vec::new();
                    collect_hash_index_writes(body, &mut writes);
                    let mut pushes = Vec::new();
                    collect_array_pushes(body, &mut pushes);
                    // Not filled from a write still pending: its known half alone (a lone nil) would be a type the value never has.
                    let pending = writes.iter().chain(pushes.iter()).any(|(is_ivar, name, ty)| !is_ivar && name == memo && (mentions_var(ty) || *ty == Ty::Nil));
                    let filled = match seed_ty {
                        Ty::Hash { key, value } => {
                            let mut key = (*key).clone();
                            let mut value = (*value).clone();
                            for (is_ivar, name, ty) in writes {
                                if !is_ivar && name == *memo {
                                    value = if matches!(value, Ty::Var { .. }) { ty } else { union_of(value, ty) };
                                }
                            }
                            let mut keys = Vec::new();
                            memo_keys(body, memo, &mut keys);
                            for ty in keys {
                                key = if matches!(key, Ty::Var { .. }) { ty } else { union_of(key, ty) };
                            }
                            Ty::Hash { key: std::sync::Arc::new(key), value: std::sync::Arc::new(value) }
                        }
                        Ty::Array { elem } => {
                            let mut elem = (*elem).clone();
                            for (is_ivar, name, ty) in pushes {
                                if !is_ivar && name == *memo {
                                    elem = if matches!(elem, Ty::Var { .. }) { ty } else { union_of(elem, ty) };
                                }
                            }
                            Ty::Array { elem: std::sync::Arc::new(elem) }
                        }
                        other => other,
                    };
                    if !pending && !filled.is_open() {
                        return filled;
                    }
                }
                if recv_ty.as_ref() == Some(&Ty::Str) && method.as_str() == "bytes"
                    && let Some(b) = block.as_ref()
                    && let ExprNode::Lambda { body, .. } = &*b.node
                    && bytes_block_has_escaping_break(body)
                {
                    crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                        target: None,
                        construct: Symbol::from("String#bytes block break"),
                        detail: "an escaping break can replace the receiver result; its return type is not modeled".into(),
                    }));
                }
                if method.as_str() == "new"
                    && matches!(&recv_ty, Some(Ty::Class { id, .. }) if id.0.as_str() == "Data")
                    && self.const_resolver.as_ref().is_some_and(|resolver| !resolver.has_source_namespace("Data"))
                {
                    expr.set_diagnostic(Some(crate::diagnostic::DiagnosticKind::Unsupported {
                        target: None,
                        construct: Symbol::from("Data.new"),
                        detail: "Data is abstract; construct a class returned by Data.define".into(),
                    }));
                    return unknown();
                }
                // The receiver's type can become known in a later fixpoint round (an ivar a class-side reader fills): an
                // earlier round's refusal is recomputed, not kept.
                if matches!(crate::expr::ExprCold::diagnostic(&expr.cold), Some(crate::diagnostic::DiagnosticKind::Unsupported { construct, .. }) if construct.as_str().starts_with("Hash#deep_merge")) {
                    crate::expr::ExprCold::set_diagnostic(&mut expr.cold, None);
                }
                let unsupported_deep_merge = match method.as_str() {
                    "deep_merge" if block.is_some() => Some((
                        "Hash#deep_merge conflict block",
                        "only the no-block Rails deep_merge form is supported",
                    )),
                    "deep_merge!" if block.is_some() || args.len() != 1 => Some((
                        "Hash#deep_merge!",
                        "only the one-argument, no-block deep_merge! form is supported",
                    )),
                    "deep_merge!"
                        if !matches!((&recv_ty, args.first().and_then(|arg| arg.ty.as_ref())), (Some(Ty::Hash { key, value }), Some(Ty::Hash { key: ok, value: ov }))
                            if union_of((**key).clone(), (**ok).clone()) == **key && union_of((**value).clone(), (**ov).clone()) == **value) =>
                    {
                        Some((
                            "Hash#deep_merge!",
                            "the mutating form writes into its receiver, whose type must already hold the argument's keys and values",
                        ))
                    }
                    "deep_merge" if args.len() != 1 => Some((
                        "Hash#deep_merge arity",
                        "exactly one Hash argument is supported",
                    )),
                    "deep_merge"
                        if !matches!(args.first().and_then(|arg| arg.ty.as_ref()), Some(Ty::Hash { .. })) =>
                    {
                        Some((
                            "Hash#deep_merge argument",
                            "the supported no-block form requires a statically typed Hash argument",
                        ))
                    }
                    _ => None,
                };
                if let Some((construct, detail)) = unsupported_deep_merge
                    && matches!(recv_ty, Some(Ty::Hash { .. }))
                {
                    expr.set_diagnostic(Some(crate::diagnostic::DiagnosticKind::Unsupported {
                        target: None,
                        construct: Symbol::from(construct),
                        detail: detail.into(),
                    }));
                    return unknown();
                }
                // Force `parenthesized: true` when dispatch resolves
                // to a `Method`-kind on a registered class. The TS
                // emitter's bare-recv-Send fallback omits parens when
                // `parenthesized` is false (matching Ruby's reader
                // idiom); for real methods we want `obj.save()` not
                // `obj.save`. AttributeReader/Writer dispatches keep
                // the ingested value (already false for source-style
                // reads, true if source had parens). Unresolved
                // dispatches (recv unknown, method not in registry)
                // also keep the ingested value to preserve source
                // form for round-trip-through-emit.
                if !*parenthesized {
                    if let Some(Ty::Class { id, .. }) = &recv_ty {
                        use crate::dialect::AccessorKind;
                        // Walk the parent chain so methods inherited
                        // from a base class (e.g. `save` on
                        // `ActiveRecord::Base` reached via Article →
                        // ApplicationRecord → Base) resolve. The
                        // first kind found wins; cycles are
                        // impossible by construction (Ruby class
                        // hierarchy is a DAG).
                        let mut current_id: Option<&crate::ident::ClassId> = Some(id);
                        let mut seen = 0usize;
                        let mut resolved: Option<AccessorKind> = None;
                        while let Some(cid) = current_id {
                            seen += 1;
                            if seen > 32 {
                                break; // defensive cycle break
                            }
                            let Some(cls) = self.classes().get(cid) else {
                                break;
                            };
                            if let Some(k) = cls
                                .instance_method_kinds
                                .get(method)
                                .or_else(|| cls.class_method_kinds.get(method))
                            {
                                resolved = Some(*k);
                                break;
                            }
                            current_id = cls.parent.as_ref();
                        }
                        if matches!(resolved, Some(AccessorKind::Method)) {
                            *parenthesized = true;
                        }
                    }
                }
                // Source-level kwargs (`f(a: 1, b: 2)`) parse as a
                // trailing `KeywordHash` (`kwargs: true`). Ruby
                // implicitly forwards them to either an `**opts`/named
                // parameter OR an `opts = {}` positional Hash. Strict-
                // typed targets need to commit. Resolve the method's
                // declared signature: when the last param is positional
                // (`Required`/`Optional`) with Hash type, flip the
                // kwargs Hash to `kwargs: false` so emit renders as an
                // explicit `{ ... }` literal at the positional slot.
                // Methods whose last param is `Keyword`/`KeywordRest`
                // keep `kwargs: true` so emit renders bare named args
                // (Crystal NamedTuple-friendly, TS object-spread-
                // friendly via the named-param shape).
                self.normalize_trailing_kwargs(recv_ty.as_ref(), method, args);
                if let Some(t) = self.assoc_extension_ty(recv.as_ref(), method, ctx.self_ty.as_ref().filter(|_| ctx.instance_body)) {
                    return t;
                }
                if let Some(t) = self.assoc_loaded_ty(recv.as_ref(), method, ctx.self_ty.as_ref()) {
                    return t;
                }
                // `owner.items.update(attrs)` on a has_many the owner HOLDS:
                // the proxy's bulk update, which the scope-chain lowering
                // rewrites to `__<name>_update`.
                if let Some(t) = self.assoc_bulk_update_ty(
                    recv.as_ref(),
                    recv_ty.as_ref(),
                    method,
                    args,
                    block.as_ref(),
                    ctx.instance_body.then_some(ctx.self_ty.as_ref()).flatten(),
                ) {
                    return t;
                }
                // `x.attr = v` evaluates to `v` — Ruby's rule for an
                // attribute assignment, whatever the writer's body
                // returns. Same fact the harvest declares for a setter's
                // return; typed here too so a body that ends in one
                // (`Current.instance.session = value`) agrees with it.
                // An argument the typer could not resolve (Var) or only
                // resolved gradually (Untyped) says nothing the writer's
                // registered answer does not say better — campfire's
                // `self.join_code = generate_join_code` keeps the
                // column's String rather than the generator's untyped.
                let controller_writer = method.as_str() == "content_type="
                    && recv_ty.as_ref().is_some_and(|ty| self.controller_writer_receiver(ty));
                if recv.is_some()
                    && args.len() == 1
                    && crate::analyze::is_setter_name(method)
                    && !controller_writer
                {
                    if let Some(t) = args[0]
                        .ty
                        .clone()
                        .filter(|t| !matches!(t, Ty::Var { .. } | Ty::Untyped))
                    {
                        // A writer nothing defines still raises; the value stays the argument's type.
                        if self.inquirers.is_some() && crate::expr::ExprCold::diagnostic(&expr.cold).is_none() {
                            if let Some(kind) = self.class_side_miss(recv.as_ref(), recv_ty.as_ref(), method, ctx) {
                                crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(kind));
                            }
                        }
                        return t;
                    }
                    // Not the writer's own return for a gradual value through a writer the app wrote: that return need not be
                    // the value (campfire's `Current#session=` answers the user it sets), and nothing else says what was
                    // assigned, so the value stays untyped.
                    if matches!(args[0].ty, None | Some(Ty::Untyped | Ty::Var { .. })) && self.defines_writer_body(recv_ty.as_ref(), method) {
                        return Ty::Untyped;
                    }
                }
                // `authenticated_by.bot_key?` / `content_type.attachment?`
                // — an inquirer predicate, decided on the receiver
                // EXPRESSION (the value types as the Str it is).
                if let Some(recv) = recv.as_ref() {
                    if let Some(inquirers) = self.inquirers {
                        if crate::analyze::inquiry::is_inquiry_predicate(
                            recv, method, args, inquirers,
                        ) {
                            return Ty::Bool;
                        }
                    }
                }
                // `group(:col).count` answers a Hash, not an Int. Resolved
                // here rather than in `dispatch` because the discriminator
                // is the receiver EXPRESSION (`Ty::Relation` carries no
                // grouped state) and `dispatch` sees only its type.
                if let Some(t) = self.grouped_count_ty(
                    recv.as_ref(),
                    recv_ty.as_ref(),
                    method,
                    args,
                    block.as_ref(),
                ) {
                    return t;
                }
                // `ApplicationController.render(…)`, the class's own renderer, answers the text: the table's `render` is an
                // action's, which writes the response and answers nothing.
                if method.as_str() == "render"
                    && !args.is_empty()
                    && matches!(recv.as_ref().map(|r| &*r.node), Some(ExprNode::Const { path }) if path.last().is_some_and(|s| s.as_str().ends_with("Controller")))
                    && !self.defines_class_method(recv_ty.as_ref(), "render")
                {
                    return Ty::Str;
                }
                // `async_count` answers a Promise of that same count.
                if let Some(t) = self.async_count_ty(
                    recv.as_ref(),
                    recv_ty.as_ref(),
                    method,
                    args,
                    block.as_ref(),
                    ctx.instance_body.then_some(ctx.self_ty.as_ref()).flatten(),
                ) {
                    return t;
                }
                if block.is_some() && let Some(walk) = send::HashEnumerator::walked_by(recv.as_ref(), method) {
                    return walk.answer(block_ret.unwrap_or_else(unknown));
                }
                // Not after `select`: Rails' Parameters raise there, where the Hash emitted for them answers.
                if block.is_some()
                    && method.as_str() == "with_index"
                    && let Some(ExprNode::Send { recv: Some(list), method: each, args: none, block: None, .. }) = recv.as_ref().map(|r| &*r.node)
                    && each.as_str() == "each"
                    && none.is_empty()
                    && let Some(ty) = list.ty.as_ref().filter(|ty| send::is_param_value(ty))
                {
                    return ty.clone();
                }
                if let Some(t) = recv.as_ref().and_then(|recv| send::literal_array_extreme_ty(recv, method, args, block.is_some())) {
                    return t;
                }
                if let Some(t) = send::uri_extract_block_ty(recv_ty.as_ref(), method, block.as_ref()) {
                    return t;
                }
                if let Some(t) = self.relation_extreme_ty(
                    recv.as_ref(),
                    recv_ty.as_ref(),
                    method,
                    args,
                    ctx.instance_body.then_some(ctx.self_ty.as_ref()).flatten(),
                ) {
                    return t;
                }
                if let Some(t) = self.relation_sum_ty(
                    recv.as_ref(),
                    recv_ty.as_ref(),
                    method,
                    args,
                    block.as_ref(),
                    ctx.instance_body.then_some(ctx.self_ty.as_ref()).flatten(),
                ) {
                    return t;
                }
                if let Some(t) =
                    self.column_attribute_access_ty(recv_ty.as_ref(), method, args)
                {
                    return t;
                }
                if let Some(t) = recv.as_ref().and_then(|r| time_parse_ty(r, method, args)) {
                    return t;
                }
                if let Some(t) = expect_hash_arg_ty(recv.as_ref(), recv_ty.as_ref(), method.as_str(), args, upload_array_fields) {
                    return t;
                }
                if recv_ty.as_ref().and_then(crate::lower::number_to_fs::number_of).is_some()
                    && block.is_none()
                    && crate::lower::number_to_fs::is_number_to_fs(method, args)
                {
                    return Ty::Str;
                }
                if let Some(t) = recv_ty
                    .as_ref()
                    .and_then(|t| literal_extremum_ty(recv.as_ref(), t, method, args))
                {
                    return t;
                }
                if expr.decisions & crate::expr::REVERSE_MERGE != 0
                    && let (Some(defaults), [hash]) = (recv_ty.as_ref(), args.as_slice())
                    && let Some(ty) = hash.ty.as_ref().and_then(|h| crate::analyze::indifferent::reverse_merged(defaults, h))
                {
                    return ty;
                }
                // `<x>.reverse_merge(defaults)`, which ingest swapped to
                // `defaults.merge(<x>)`, answers `<x>`'s class: a strong-params
                // chain (`params.require(:r).permit(...)`, gradual here) or a
                // Parameters stays one, not the Hash a core `Hash#merge` on
                // the defaults literal makes. Typed as that Hash, `as_json` on
                // the helper became `ActiveSupport::JSON.jsonable(helper)`
                // before the params lowering could read it.
                if expr.decisions & crate::expr::REVERSE_MERGE != 0
                    && let [hash] = args.as_slice()
                    && let Some(ty) = hash.ty.as_ref()
                    && match ty {
                        Ty::Untyped => matches!(&*hash.node, crate::expr::ExprNode::Send { method, .. }
                            if matches!(method.as_str(), "permit" | "permit!" | "expect")),
                        Ty::Class { id, .. } => id.0.as_str() == "ActionController::Parameters",
                        _ => false,
                    }
                {
                    return ty.clone();
                }
                // Not the plain "unknown method", which another arm may answer: the rows' updates are lowered to attribute writes, past the model's own.
                if self.inquirers.is_some()
                    && block.is_none()
                    && let Some(Ty::Relation { of }) = recv_ty.as_ref()
                    && matches!(method.as_str(), "update" | "update!")
                {
                    const OWN: &str = "update on a relation";
                    if matches!(crate::expr::ExprCold::diagnostic(&expr.cold), Some(crate::diagnostic::DiagnosticKind::Unsupported { construct, .. }) if construct.as_str() == OWN) {
                        crate::expr::ExprCold::set_diagnostic(&mut expr.cold, None);
                    }
                    let why = if self.defines_update(of, 0) {
                        Some("which defines its own")
                    } else if crate::lower::relation_update::attributes(method, args).is_none() {
                        Some("given something else than attributes written out under Symbol keys")
                    } else {
                        None
                    };
                    if let Some(why) = why {
                        crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                            target: None,
                            construct: Symbol::from(OWN),
                            detail: format!("`{}` on a relation of `{}`, {why}", method.as_str(), of.0.as_str()),
                        }));
                    }
                }
                if let (Some(receiver), Some(materialized)) = (recv.as_ref(), self.materialized_associations)
                    && let Some(columns) = super::assoc_pluck::reader_columns(receiver, method, args, block.as_ref(), materialized)
                {
                    const MADE: &str = "pluck from an Array";
                    let made = super::assoc_pluck::makes_array(receiver);
                    let projected = receiver.ty.as_ref().and_then(|ty| match made {
                        true => self.plain_column_projection(ty, &columns),
                        false => self.reader_projection(ty, &columns),
                    });
                    if self.inquirers.is_some() && made {
                        if matches!(crate::expr::ExprCold::diagnostic(&expr.cold), Some(crate::diagnostic::DiagnosticKind::Unsupported { construct, .. }) if construct.as_str() == MADE) {
                            crate::expr::ExprCold::set_diagnostic(&mut expr.cold, None);
                        }
                        // Not left to the relation surface below: it types the call, and the reader the lowerer calls answers something else.
                        if projected.is_none() {
                            crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                                target: None,
                                construct: Symbol::from(MADE),
                                detail: "`pluck` reads `row[:name]`; only a model's column that no method of the app replaces is supported".to_string(),
                            }));
                        }
                    }
                    if let Some(projected) = projected {
                        return projected;
                    }
                }
                // Only the constant `Class` builds a class with `new`. A class object
                // of unknown identity (`x.class`, campfire's `sanitizer_class`) builds
                // an instance of whichever class it is; answering `Class` handed
                // spinel a Class receiver for the instance's own calls.
                if method.as_str() == "new"
                    && matches!(recv_ty.as_ref(), Some(Ty::Class { id, args: targs }) if id.0.as_str() == "Class" && targs.is_empty())
                    && recv.as_ref().is_some_and(|r| !matches!(&*r.node, ExprNode::Const { .. }))
                {
                    return Ty::Untyped;
                }
                // Not the env's untyped value: a middleware on the stack writes this key on every request (`env["warden"] = Proxy.new`).
                if method.as_str() == "[]"
                    && let (Some(receiver), [key]) = (recv.as_ref(), args.as_slice())
                    && let ExprNode::Lit { value: crate::expr::Literal::Str { value: key } } = &*key.node
                    && let ExprNode::Send { recv: Some(request), method: env, args: env_args, .. } = &*receiver.node
                    && env.as_str() == "env"
                    && env_args.is_empty()
                    && let Some(Ty::Class { id, .. }) = request.ty.as_ref()
                    && let Some(ty) = self.classes().get(id).and_then(|c| c.env_keys.get(key.as_str()))
                {
                    return ty.clone();
                }
                let receiver_is_instance = recv.as_ref().map_or(ctx.instance_body, |r| self.is_instance(r, ctx));
                let instance_receiver = receiver_is_instance
                    && recv_ty.as_ref().is_some_and(instance_shaped);
                if self.inquirers.is_some() {
                    if matches!(crate::expr::ExprCold::diagnostic(&expr.cold), Some(crate::diagnostic::DiagnosticKind::Unsupported { construct, .. }) if construct.as_str() == "buffered zlib result") {
                        crate::expr::ExprCold::set_diagnostic(&mut expr.cold, None);
                    }
                    if instance_receiver && let Some(detail) = recv_ty.as_ref().and_then(|ty| self.unsupported_zlib_stream_result(ty, method, args, block.is_some())) {
                        crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                            target: None, construct: Symbol::from("buffered zlib result"), detail: detail.to_string(),
                        }));
                    }
                }
                let on_self = recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef));
                if self.names_by_action && on_self && let Some(ty) = crate::analyze::action_names::call_value(&ctx.ivar_bindings, method) {
                    return ty;
                }
                let mut dispatched = send::implicit_self_dispatch(on_self, || {
                    self.dispatch_on(recv_ty.as_ref(), method, block_ret.as_ref(), args, instance_receiver
                        || (receiver_is_instance && matches!(recv_ty.as_ref(), Some(Ty::Union { .. }))))
                });
                // Cleared too: an earlier round may not have held the class that defines it.
                expr.decisions &= !crate::expr::SUBCLASS_CLASS_METHOD;
                if send::answered_below() {
                    expr.decisions |= crate::expr::SUBCLASS_CLASS_METHOD;
                }
                if matches!(dispatched, Ty::Var { .. })
                    && let Some(r) = recv.as_ref()
                    && let Some(answer) = crate::lower::core_ext_calls::array_answer(r, method, args, block.is_some())
                {
                    dispatched = answer;
                }
                // Not `Class`, as `Class.new` answers: a value known only to be a class makes an instance of whichever it is.
                let any_class = |ty: &Ty| matches!(ty, Ty::Class { id, args } if id.0.as_str() == "Class" && args.is_empty());
                if method.as_str() == "new"
                    && recv.as_ref().is_some_and(|r| !matches!(&*r.node, ExprNode::Const { .. } | ExprNode::SelfRef))
                    && recv_ty.as_ref().is_some_and(|ty| any_class(ty.peel_nilable()))
                    && any_class(dispatched.peel_nilable())
                {
                    dispatched = Ty::Untyped;
                }
                if let Some(rel) = self.coerced_operator(recv_ty.as_ref(), method, args) {
                    dispatched = rel;
                }
                if let Some(stored) = self.session_read(recv_ty.as_ref(), method, args) {
                    dispatched = stored;
                }
                if block.is_none()
                    && let Some(r) = recv.as_ref()
                    && let Some(rel) = self.association_scope_relation(r, method, &dispatched, ctx)
                {
                    dispatched = rel;
                }
                if block.is_none() && let Some(rel) = self.returned_relation_argument(method, args) {
                    dispatched = rel;
                }
                // One controller arm cannot supply a missing writer on a
                // different concrete receiver in the same union.
                if controller_writer
                    && recv_ty.as_ref().is_some_and(|ty|
                        self.writer_has_missing_arm(ty, method, block_ret.as_ref(), args, receiver_is_instance))
                {
                    return unknown();
                }
                // This writer has a registered controller surface, but the
                // assignment still answers its argument, even when gradual
                // or unresolved, and even if an app override returns another
                // value. Dispatch first so an unrelated receiver cannot gain
                // the writer merely by assigning a known literal.
                if recv.is_some()
                    && controller_writer
                    && args.len() == 1
                    && (!matches!(dispatched, Ty::Var { .. })
                        || recv_ty.as_ref().is_some_and(|ty|
                            self.defines_writer_surface(ty, method, instance_receiver)))
                {
                    let assigned = args[0].ty.clone().unwrap_or_else(unknown);
                    if matches!(assigned, Ty::Var { .. }) {
                        crate::expr::ExprCold::set_diagnostic(&mut expr.cold,
                            Some(crate::diagnostic::DiagnosticKind::UnresolvedType {
                                expr_kind: Symbol::from("assignment result"), name: None,
                            }));
                    }
                    return assigned;
                }
                // An `app/helpers` method runs in the view, so a bare call that finds nothing on the module is the
                // view's: the helper module that answers the name (`helpers :all`; the module itself while its own
                // definition is untyped), else ActionView's `link_to`/`tag`/`image_tag`.
                if recv.is_none()
                    && !ctx.class_side
                    && matches!(dispatched, Ty::Var { .. })
                    && let Some(Ty::Class { id: helper, .. }) = ctx.self_ty.as_ref()
                    && self.helper_modules.is_some_and(|h| h.contains(helper))
                {
                    let owner = self.helper_index.and_then(|index| index.get(method)).cloned();
                    let view = owner.unwrap_or_else(|| ClassId(Symbol::from("ActionView::Base")));
                    let alt = self.dispatch_on(Some(&Ty::Class { id: view, args: vec![].into() }), method, block_ret.as_ref(), args, true);
                    if !matches!(alt, Ty::Var { .. }) {
                        dispatched = alt;
                    }
                }
                // Not a dispatch miss: a class that defines methods under computed names answers what its own code defines when it runs.
                if matches!(dispatched, Ty::Var { .. })
                    && let Some(Ty::Class { id, .. }) = recv_ty.as_ref()
                    && self.open_classes.is_some_and(|o| o.open(id, !instance_receiver).is_some())
                {
                    dispatched = Ty::Untyped;
                }
                // Not left to the positional constructor: since Ruby 3.2 a Struct takes keywords too (bound by member name), which the emitted positional constructor would bind to its first member.
                if method.as_str() == "new"
                    && crate::expr::ExprCold::diagnostic(&expr.cold).is_none()
                    && matches!(args.last().map(|a| &*a.node), Some(ExprNode::Hash { kwargs: true, .. }))
                    && matches!(recv_ty.as_ref(), Some(Ty::Class { id, .. }) if self.classes.get(id).is_some_and(|c| c.positional_struct))
                {
                    crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                        target: None,
                        construct: Symbol::from("Struct keyword construction"),
                        detail: "keyword construction of a `Struct.new(...)` without `keyword_init:` is not modeled: the emitted constructor is positional and would bind the keywords to its first member".to_string(),
                    }));
                }
                // Ruby's native `Struct.new(..., keyword_init: true)` accepts String keys and a single positional Hash,
                // whereas the emitted named-keyword `initialize(a: nil, ...)` only accepts Symbol keyword arguments.
                if method.as_str() == "new"
                    && matches!(recv_ty.as_ref(), Some(Ty::Class { id, .. }) if self.classes.get(id).is_some_and(|c| c.keyword_struct))
                {
                    let is_own_diag = matches!(
                        crate::expr::ExprCold::diagnostic(&expr.cold),
                        Some(crate::diagnostic::DiagnosticKind::Unsupported { construct, .. })
                            if construct.as_str() == "Struct keyword construction"
                    );
                    if is_own_diag {
                        crate::expr::ExprCold::set_diagnostic(&mut expr.cold, None);
                    }
                    if crate::expr::ExprCold::diagnostic(&expr.cold).is_none() {
                        let is_symbol_splat = |value: &Expr| -> bool {
                            matches!(&*value.node, ExprNode::Hash { entries, .. } if entries.is_empty())
                                || matches!(&value.ty, Some(Ty::Hash { key, .. }) if matches!(key.as_ref(), Ty::Sym))
                        };
                        let non_symbol_keyword_arg = args.iter().any(|arg| match &*arg.node {
                            ExprNode::Hash { kwargs: true, entries } => entries.iter().any(|(k, _)| match &*k.node {
                                ExprNode::Lit { value: crate::expr::Literal::Sym { .. } } => false,
                                ExprNode::KeywordSplat { value } => !is_symbol_splat(value),
                                _ => true,
                            }),
                            ExprNode::Hash { kwargs: false, .. } => true,
                            ExprNode::KeywordSplat { value } => !is_symbol_splat(value),
                            _ => matches!(&arg.ty, Some(Ty::Hash { .. })),
                        });
                        if non_symbol_keyword_arg {
                            crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                                target: None,
                                construct: Symbol::from("Struct keyword construction"),
                                detail: "`Struct.new(..., keyword_init: true)` construction with String keys or a positional Hash is not modeled: the emitted initializer takes Symbol keyword arguments".to_string(),
                            }));
                        }
                    }
                }
                // `PTY.spawn(..., &maybe)` when `maybe` is nilable: Ruby
                // may take the block (nil) or not (tuple). Presence was
                // left absent above so other methods keep their no-block
                // answer; widen the spawn result here.
                if method.as_str() == "spawn"
                    && matches!(&recv_ty, Some(Ty::Class { id, .. }) if id.0.as_str() == "PTY")
                    && let Some(b) = block.as_ref()
                    && let ExprNode::Var { name, .. } = &*b.node
                    && ctx
                        .local_bindings
                        .get(name)
                        .is_some_and(forwarded_block_may_be_nil)
                {
                    let file = Ty::Class { id: ClassId(Symbol::from("File")), args: vec![].into() };
                    return union_of(
                        Ty::Tuple { elems: vec![file.clone(), file, Ty::Int].into() },
                        Ty::Nil,
                    );
                }
                if let Some(receiver) = recv.as_mut() {
                    receiver.decisions &= !(crate::expr::RESOLVED_OPERATOR_RECEIVER | crate::expr::NILABLE_OPERATOR_RECEIVER);
                    if matches!(method.as_str(), "class" | "+" | "-" | "*" | "/" | "**" | "%" | "<" | "<=" | ">" | ">=") {
                        let class_object = self.is_class_object(receiver, ctx);
                        if self.owns_operator(recv_ty.as_ref(), method, class_object) {
                            receiver.decisions |= crate::expr::RESOLVED_OPERATOR_RECEIVER;
                        } else if let Some(ty) = recv_ty.as_ref().filter(|t| t.peel_nilable() != *t)
                            && self.owns_operator(Some(ty.peel_nilable()), method, class_object)
                        {
                            receiver.decisions |= crate::expr::NILABLE_OPERATOR_RECEIVER;
                        }
                    }
                }
                // `include ActionView::RecordIdentifier` is a marker include
                // (dropped at ingest); emit qualifies only the BARE
                // `dom_id` / `dom_class` to `ViewHelpers`, so only the bare
                // call types String. An explicit receiver (`x.dom_id(a)`)
                // has nothing to run and stays unresolved.
                if recv.is_none()
                    && matches!(method.as_str(), "dom_id" | "dom_class")
                    && (1..=2).contains(&args.len())
                    && block.is_none()
                    && matches!(dispatched, Ty::Var { .. })
                    && !self.app_defines_on_side(ctx.self_ty.as_ref(), method, ctx.instance_body)
                {
                    return Ty::Str;
                }
                if recv.is_none()
                    && matches!(method.as_str(), "render" | "render_to_string")
                    && ctx.helper_body
                    && !ctx.class_side
                    && !self.app_defines_on_side(ctx.self_ty.as_ref(), method, ctx.instance_body)
                {
                    return Ty::Str;
                }
                // Kernel.Array is a container even for scalar params.
                // App methods (including inherited/included overrides)
                // have already dispatched above and must win.
                // RBS declares it `(untyped) -> Array[untyped]`; the
                // argument says more.
                // Not left to dispatch: its ordinary lookup does not search a class's `extend`ed modules, which answer
                // a class-side Kernel conversion ahead of Kernel's.
                if recv.is_none()
                    && !ctx.instance_body
                    && matches!(method.as_str(), "URI" | "Pathname" | "Rational" | "Integer" | "Float" | "BigDecimal" | "Array")
                    && matches!(dispatched, Ty::Var { .. } | Ty::Untyped)
                    && let Some(ty) = self.extended_return(ctx.self_ty.as_ref(), method)
                {
                    return ty;
                }
                // Not a Float argument: CRuby's `BigDecimal(Float)` needs a precision, and raises. Any other answers a
                // BigDecimal or raises, whatever it is, but for `exception: false`.
                if recv.is_none() && method.as_str() == "BigDecimal" && args.len() == 1 && block.is_none()
                    && matches!(dispatched, Ty::Var { .. } | Ty::Untyped)
                    && !matches!(args[0].ty.as_ref(), Some(Ty::Float)) && !matches!(&*args[0].node, ExprNode::Hash { .. })
                    && !self.app_defines(ctx.self_ty.as_ref(), method)
                {
                    return send::bigdecimal();
                }
                // Not with a Hash argument: `exception: false` answers nil where the conversion fails.
                if recv.is_none() && block.is_none()
                    && ((method.as_str() == "Integer" && matches!(args.len(), 1 | 2)) || (method.as_str() == "Float" && args.len() == 1))
                    && !args.iter().any(|a| matches!(&*a.node, ExprNode::Hash { .. }))
                    && matches!(dispatched, Ty::Var { .. } | Ty::Untyped)
                    && !self.app_defines(ctx.self_ty.as_ref(), method)
                {
                    return if method.as_str() == "Integer" { Ty::Int } else { Ty::Float };
                }
                // `URI(x)`: Kernel#URI from the uri library, which the ruby family bundles and spinel's
                // `packages/uri` defines: a String gives URI::Generic, a URI its own class, unchanged.
                if recv.is_none() && block.is_none() && method.as_str() == "URI" && args.len() == 1
                    && !matches!(&*args[0].node, ExprNode::Hash { .. })
                    // Not a class itself (`URI(URI::HTTPS)`): it types as its instances, and uri raises ArgumentError for it.
                    && !self.names_a_class(&args[0])
                    && !self.app_defines_on_side(ctx.self_ty.as_ref(), method, ctx.instance_body)
                    && (matches!(dispatched, Ty::Var { .. } | Ty::Untyped)
                        || self.app_defines_on_side(ctx.self_ty.as_ref(), method, !ctx.instance_body))
                    && let Some(ty) = self.kernel_uri(args[0].ty.as_ref())
                {
                    expr.decisions |= crate::expr::KERNEL_CONVERSION;
                    return ty;
                }
                // Kernel's other conversions, never nil under the same rule. `Rational(...)` and
                // `URI(str)` stay gradual, like `to_r` and `URI.parse`: the registry models neither
                // result. Only a String makes `Pathname(path)` the `Pathname.new(path)` lowering
                // writes: given a Pathname, Kernel's answers that same object, frozen or not.
                // Only a method on the side the call dispatches to shadows Kernel's: a class
                // body's call does not reach an included module's instance method.
                if recv.is_none() && block.is_none()
                    && matches!((method.as_str(), args.len()), ("Pathname" | "URI", 1) | ("Rational", 1 | 2))
                    && !args.iter().any(|a| matches!(&*a.node, ExprNode::Hash { .. }))
                    && (method.as_str() != "Pathname" || matches!(args[0].ty, Some(Ty::Str)))
                    && !self.app_defines_on_side(ctx.self_ty.as_ref(), method, ctx.instance_body)
                    && (matches!(dispatched, Ty::Var { .. } | Ty::Untyped)
                        || self.app_defines_on_side(ctx.self_ty.as_ref(), method, !ctx.instance_body))
                {
                    expr.decisions |= crate::expr::KERNEL_CONVERSION;
                    return match method.as_str() {
                        "Pathname" => Ty::Class { id: ClassId(Symbol::from("Pathname")), args: vec![].into() },
                        _ => Ty::Untyped,
                    };
                }
                if recv.is_none() && method.as_str() == "Array" && args.len() == 1
                    && block.is_none()
                    && (matches!(dispatched, Ty::Var { .. })
                        || (matches!(dispatched, Ty::Untyped)
                            && !self.app_defines(ctx.self_ty.as_ref(), method)))
                {
                    let elem = args[0].ty.as_ref().and_then(kernel_array_elem);
                    return Ty::Array { elem: std::sync::Arc::new(elem.unwrap_or_else(unknown)) };
                }
                // Not typed from the argument's class alone: `rand(0)` is a Float, `rand(1.5)` an Integer and
                // `rand(1...1)` nil, so only a literal whose value settles it is typed (`rand(0..9999)`, `rand(10)`).
                if recv.is_none() && method.as_str() == "rand" && args.len() <= 1
                    && block.is_none()
                    && matches!(dispatched, Ty::Var { .. } | Ty::Untyped)
                    && !self.app_defines(ctx.self_ty.as_ref(), method)
                {
                    let int = |e: &Option<Expr>| match e.as_ref().map(|e| &*e.node) {
                        Some(ExprNode::Lit { value: crate::expr::Literal::Int { value } }) => Some(*value),
                        _ => None,
                    };
                    let answer = match args.first().map(|a| &*a.node) {
                        None => Some(Ty::Float),
                        Some(ExprNode::Lit { value: crate::expr::Literal::Int { value } }) if *value != 0 => Some(Ty::Int),
                        Some(ExprNode::Range { begin, end, exclusive }) => match (int(begin), int(end)) {
                            (Some(b), Some(e)) if if *exclusive { b < e } else { b <= e } => Some(Ty::Int),
                            _ => None,
                        },
                        _ => None,
                    };
                    if let Some(answer) = answer {
                        return answer;
                    }
                }
                let translate = matches!(method.as_str(), "t" | "translate");
                let catalog = self.i18n.map_or(crate::i18n::Catalog::rails_default(), |c| c.or_rails_default());
                let scope = self.translate_scope(ctx, translate, recv.is_none());
                let mailer = match (translate && !ctx.in_view && recv.is_none() && !ctx.class_side, &scope) {
                    (true, None) => self.translating_mailer(ctx),
                    _ => None,
                };
                // A mailer's bare `t` outside an action reads the action that called it, which this site does not know.
                if translate && mailer.is_none() && scope.is_none() && recv.is_none() && !ctx.in_view
                    && self.is_translating_mailer_class(ctx.self_ty.as_ref())
                    && crate::expr::ExprCold::diagnostic(&expr.cold).is_none()
                {
                    crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                        target: None,
                        construct: Symbol::from("mailer translation outside an action"),
                        detail: "a mailer's `t` reads its lazy key under the action being processed, which a method other than an action does not know".to_string(),
                    }));
                }
                let site = self.translate_site(ctx, &scope, &mailer, expr.decisions);
                if translate
                    && crate::lower::i18n_translate::tree_answer(catalog, recv.as_ref(), method.as_str(), args, block.as_ref(), site).is_some()
                {
                    return Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Untyped) };
                }
                if translate
                    && let Some((_, _, ty)) = crate::lower::i18n_translate::value_answer(catalog, recv.as_ref(), method.as_str(), args, block.as_ref(), site)
                {
                    return ty;
                }
                if translate && let Some(resolved) = crate::lower::i18n_translate::resolves(
                    catalog, recv.as_ref(), method.as_str(), args, block.as_ref(), site,
                ) {
                    if let Err(reason) = &resolved {
                        if crate::expr::ExprCold::diagnostic(&expr.cold).is_none() {
                            crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                                target: None,
                                construct: Symbol::from("I18n"),
                                detail: format!("`{method}` cannot be resolved from the app's locale: {reason}"),
                            }));
                        }
                    }
                    // Not a String where the lowering answers the catalog's value (`I18n.translate_any`).
                    if crate::lower::i18n_translate::lowers_to_translate_any(catalog, recv.as_ref(), method.as_str(), args, block.as_ref(), site) {
                        return Ty::Untyped;
                    }
                    return Ty::Str;
                }
                if matches!(recv_ty.as_ref(), Some(Ty::Class { id, args: model }) if !model.is_empty() && self.is_form_builder(id))
                    && (crate::lower::view::wraps_field_errors(method.as_str()) || method.as_str() == "collection_check_boxes")
                    && crate::expr::ExprCold::diagnostic(&expr.cold).is_none()
                {
                    let catalog = self.i18n.map_or(crate::i18n::Catalog::rails_default(), |c| c);
                    if let Some(file) = &catalog.field_error_proc
                        && !(catalog.field_error_proc_compiled && crate::ingest::field_error_proc::handles(method.as_str(), args, block.is_some()))
                    {
                        crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                            target: None,
                            construct: Symbol::from("field_with_errors"),
                            detail: format!("`{method}` renders through the `field_error_proc` {file} sets, which is not modeled"),
                        }));
                    }
                }
                if method.as_str() == "human_attribute_name"
                    && matches!(dispatched, Ty::Var { .. } | Ty::Untyped)
                    && (crate::lower::human_attribute_name::literal_attribute(args).is_some() || crate::lower::human_attribute_name::computed_attribute(args))
                    && match recv.as_ref() {
                        Some(r) => crate::lower::human_attribute_name::receiver_model(r),
                        None if ctx.class_side => match ctx.self_ty.as_ref() {
                            Some(Ty::Class { id, .. }) => Some(id.clone()),
                            _ => None,
                        },
                        None => None,
                    }
                    .is_some_and(|id| self.classes.get(&id).is_some_and(|c| c.active_record_model || crate::lower::human_attribute_name::literal_attribute(args).is_some() && (c.table.is_some() || c.includes.iter().any(|m| m.0.as_str().starts_with("ActiveModel::")))))
                {
                    return Ty::Str;
                }
                if method.as_str() == "where"
                    && matches!(dispatched, Ty::Var { .. } | Ty::Untyped)
                    && matches!(recv_ty.as_ref(), Some(Ty::Class { id, .. }) if id.0.as_str() == "ActiveModel::Errors")
                    && block.is_none()
                    && crate::lower::errors_index::where_args(args).is_some()
                {
                    return crate::lower::errors_index::error_array_ty();
                }
                if matches!(method.as_str(), "to_a" | "objects")
                    && matches!(dispatched, Ty::Var { .. } | Ty::Untyped)
                    && matches!(recv_ty.as_ref(), Some(Ty::Class { id, .. }) if id.0.as_str() == "ActiveModel::Errors")
                    && crate::lower::errors_index::collection_read_grounds(recv.as_ref(), args, block.as_ref())
                {
                    return if method.as_str() == "objects" {
                        crate::lower::errors_index::error_array_ty()
                    } else {
                        Ty::Array { elem: std::sync::Arc::new(Ty::Str) }
                    };
                }
                if method.as_str() == "group_by_attribute"
                    && matches!(dispatched, Ty::Var { .. } | Ty::Untyped)
                    && matches!(recv_ty.as_ref(), Some(Ty::Class { id, .. }) if id.0.as_str() == "ActiveModel::Errors")
                    && crate::lower::errors_index::collection_read_grounds(recv.as_ref(), args, block.as_ref())
                {
                    return crate::lower::errors_index::grouped_ty();
                }
                if method.as_str() == "delete"
                    && matches!(dispatched, Ty::Var { .. } | Ty::Untyped)
                    && matches!(recv_ty.as_ref(), Some(Ty::Class { id, .. }) if id.0.as_str() == "ActiveModel::Errors")
                    && block.is_none()
                    && crate::lower::errors_index::where_args(args).is_some()
                {
                    return Ty::Union { variants: vec![Ty::Array { elem: std::sync::Arc::new(Ty::Str) }, Ty::Nil].into() };
                }
                if matches!(method.as_str(), "messages_for" | "full_messages_for")
                    && matches!(dispatched, Ty::Var { .. } | Ty::Untyped)
                    && matches!(recv_ty.as_ref(), Some(Ty::Class { id, .. }) if id.0.as_str() == "ActiveModel::Errors")
                    && block.is_none()
                    && crate::lower::errors_index::messages_for_grounds(recv.as_ref(), args)
                {
                    return Ty::Array { elem: std::sync::Arc::new(Ty::Str) };
                }
                if matches!(method.as_str(), "import" | "merge!" | "copy!")
                    && matches!(dispatched, Ty::Var { .. } | Ty::Untyped)
                    && matches!(recv_ty.as_ref(), Some(Ty::Class { id, .. }) if id.0.as_str() == "ActiveModel::Errors")
                    && block.is_none()
                {
                    if crate::lower::errors_add::import_grounds(method.as_str(), args, &|id| self.classes.get(id).is_some_and(|c| c.table.is_some())) {
                        return crate::lower::errors_index::error_array_ty();
                    }
                    if crate::lower::errors_add::is_standalone_errors_arg(method.as_str(), args) {
                        return if method.as_str() == "merge!" {
                            Ty::Class { id: ClassId(Symbol::from("ActiveModel::Errors")), args: vec![].into() }
                        } else {
                            crate::lower::errors_index::error_array_ty()
                        };
                    }
                }
                if method.as_str() == "[]"
                    && matches!(dispatched, Ty::Var { .. } | Ty::Untyped)
                    && matches!(recv_ty.as_ref().map(Ty::peel_nilable), Some(Ty::Class { id, .. }) if id.0.as_str() == crate::lower::errors_index::DETAILS_ENTRY)
                    && crate::lower::errors_index::reads_detail_type(args)
                {
                    return Ty::Union { variants: vec![Ty::Sym, Ty::Str].into() };
                }
                if matches!(method.as_str(), "of_kind?" | "added?")
                    && matches!(dispatched, Ty::Var { .. } | Ty::Untyped)
                    && matches!(recv_ty.as_ref(), Some(Ty::Class { id, .. }) if id.0.as_str() == "ActiveModel::Errors")
                    && block.is_none()
                    && crate::lower::errors_index::of_kind_grounds(args)
                {
                    return Ty::Bool;
                }
                if method.as_str() == "match?"
                    && block.is_none()
                    && matches!(recv_ty.as_ref().map(Ty::peel_nilable), Some(Ty::Class { id, .. }) if id.0.as_str() == "ActiveModel::Error")
                    && recv.as_ref().is_some_and(|r| crate::lower::errors_index::match_grounds(r, args))
                {
                    return Ty::Bool;
                }
                if method.as_str() == "full_message"
                    && matches!(dispatched, Ty::Var { .. } | Ty::Untyped)
                    && matches!(recv_ty.as_ref(), Some(Ty::Class { id, .. }) if id.0.as_str() == "ActiveModel::Errors")
                    && crate::lower::errors_add::full_message_bakes(recv.as_ref(), args, block.as_ref())
                {
                    return Ty::Str;
                }
                // Not the classes the literals fit, where the runs that reach this body say which it is.
                if self.names_by_action
                    && matches!(dispatched, Ty::Var { .. } | Ty::Untyped)
                    && matches!(method.as_str(), "constantize" | "safe_constantize")
                    && let Some(ty) = ctx.ivar_bindings.get(&crate::analyze::action_names::site_key(expr_span))
                {
                    return crate::analyze::action_names::lookup_value(ty);
                }
                if matches!(dispatched, Ty::Var { .. } | Ty::Untyped) && self.inquirers.is_some() && args.is_empty() && block.is_none()
                    && let Some(r) = recv.as_ref()
                    && let Some(ty) = self.constantized_candidates(r, method)
                {
                    return ty;
                }
                if matches!(dispatched, Ty::Var { .. } | Ty::Untyped)
                    && self.inquirers.is_some()
                    && block.is_none()
                    && recv.is_some()
                    && matches!(method.as_str(), "reflect_on_all_associations" | "reflect_on_association")
                    && !self.classes.iter().any(|(id, c)| {
                        id.0.as_str() != "ActiveRecord::Base"
                            && (c.class_methods.contains_key(method) || c.instance_methods.contains_key(method))
                    })
                {
                    let assoc_refl = Ty::Class {
                        id: ClassId(Symbol::from("ActiveRecord::Reflection::AssociationReflection")),
                        args: vec![].into(),
                    };
                    if method.as_str() == "reflect_on_all_associations" {
                        return Ty::Array { elem: std::sync::Arc::new(assoc_refl) };
                    }
                    if method.as_str() == "reflect_on_association" {
                        return Ty::Union { variants: vec![assoc_refl, Ty::Nil].into() };
                    }
                }
                if matches!(dispatched, Ty::Var { .. } | Ty::Untyped)
                    && self.inquirers.is_some()
                    && block.is_none()
                    && recv.is_some()
                    && matches!(method.as_str(), "reflect_on_all_attachments" | "reflect_on_attachment")
                    && !self.classes.iter().any(|(id, c)| {
                        id.0.as_str() != "ActiveRecord::Base"
                            && (c.source_class_methods.contains(method) || c.source_instance_methods.contains(method))
                    })
                {
                    let att_refl = Ty::Class {
                        id: ClassId(Symbol::from("ActiveStorage::Reflection::HasAttachedReflection")),
                        args: vec![].into(),
                    };
                    if method.as_str() == "reflect_on_all_attachments" {
                        return Ty::Array { elem: std::sync::Arc::new(att_refl) };
                    }
                    if method.as_str() == "reflect_on_attachment" {
                        return Ty::Union { variants: vec![att_refl, Ty::Nil].into() };
                    }
                }
                // Kernel#proc / Kernel#lambda with a literal block answer
                // the Proc that block becomes: the value `->(x) { … }` is,
                // typed the same way, by the block (core `kernel.rbs`:
                // `proc: () { (?) -> untyped } -> Proc`). A module-body
                // `Formatter = proc do |upload| … end` was a constant with
                // no inferred value, so every read of it (app_profiler's
                // `mattr_reader :profile_url_formatter, default:
                // DefaultProfileFormatter`) was "constant not supported".
                // As for `Array`, an app method of the name has already
                // dispatched and wins.
                if recv.is_none() && args.is_empty() && matches!(method.as_str(), "proc" | "lambda")
                    && (matches!(dispatched, Ty::Var { .. })
                        || (matches!(dispatched, Ty::Untyped) && !self.app_defines(ctx.self_ty.as_ref(), method)))
                {
                    if let Some(block_ty @ Ty::Fn(_)) = block
                        .as_ref()
                        .filter(|b| matches!(&*b.node, ExprNode::Lambda { .. }))
                        .and_then(|b| b.ty.clone())
                    {
                        return block_ty;
                    }
                }
                // What every object and every module answers, when the
                // receiver's own table did not. App analyzer only.
                // `class_object_receiver` was resolved above for block binding
                // so it matches the same class/instance table preference. A
                // `Module` subclass's own implicit-self Module protocol is a
                // class-object receiver too.
                let class_object_receiver = class_object_receiver
                    || (recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                        && send::is_module_protocol(method) && self.self_is_module_instance(ctx));
                let live_class = recv.as_ref().map_or(ctx.class_side && !ctx.building_self, |r| self.is_live_class(r, ctx));
                if ctx.method_body && live_class && self.inquirers.is_some() && !ctx.claimed_macro_template
                    && matches!(method.as_str(), "include" | "prepend" | "extend")
                    && !self.owns_operator(recv_ty.as_ref(), method, true)
                {
                    crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                        target: None,
                        construct: Symbol::from(RUNTIME_MIXIN),
                        detail: format!("`{}` in a method mixes a module into a live class, which needs a method table \
                                         that changes while the program runs; no compiled target has one", method.as_str()),
                    }));
                    return dispatched;
                }
                // Not a refusal: a receiver that always raises never reaches the call.
                if matches!(recv_ty, Some(Ty::Bottom)) {
                    return Ty::Bottom;
                }
                if matches!(dispatched, Ty::Var { .. } | Ty::Untyped) && self.inquirers.is_some()
                    && (recv.is_some() || (ctx.self_ty.is_some() && (send::is_module_protocol(method)
                        || (method.as_str() == "singleton_class"
                            && self.has_singleton_class(ctx.self_ty.as_ref(), ctx.class_side, method)))))
                    && !self.owns_operator(recv_ty.as_ref(), method, class_object_receiver) {
                    let class_object = class_object_receiver
                        || (send::is_module_query(method) && recv.as_ref().is_some_and(|r| self.answers_module_queries(r, recv_ty.as_ref(), ctx)));
                    if class_object && send::is_module_query(method) {
                        expr.decisions |= crate::expr::MODULE_QUERY;
                    }
                    // `include?` is Module's ancestor check AND String/Enumerable
                    // membership. Refuse Module protocol only for true Module-only
                    // names, or for `include?` on a nominal class *instance* (where
                    // Module#include? would be the wrong answer). Untyped /
                    // String / Array receivers fall through to membership → Bool, and
                    // so does a value typed `Class` or `Module`, which is a module
                    // object and answers Module#include? itself.
                    let module_only = send::is_module_protocol(method)
                        && (method.as_str() != "include?"
                            || matches!(&recv_ty, Some(Ty::Class { id, .. })
                                if !matches!(id.0.as_str(), "Class" | "Module") && !self.descends_from_collection(id)));
                    if module_only && !class_object
                        && !self.owns_operator(recv_ty.as_ref(), method, false) {
                        crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                            target: None,
                            construct: Symbol::from("Module protocol"),
                            detail: format!("{} requires a proven class/module object receiver", method),
                        }));
                        return dispatched;
                    }
                    if class_object && let Some(r) = recv.as_ref() && let Some(id) = self.const_get_namespace(r, method, args, ctx) {
                        return Ty::Class { id, args: vec![].into() };
                    }
                    if let Some(t) = send::object_protocol_method(recv_ty.as_ref(), method, block_ret.as_ref(), class_object) {
                        return t;
                    }
                }
                // type_toolkit's `x.not_nil!` (a `T.must` spelling): Kernel's
                // answers the receiver, NilClass's raises
                // `TypeToolkit::UnexpectedNilError`, so the value is the
                // receiver with nil removed. The CRuby overlay carries the
                // gem's definition (`ruby_overlay/runtime/type_toolkit.rb`);
                // `project` refuses it where no tree does. The assertion
                // ingest synthesizes for `#: as !nil` keeps its own refusal.
                if matches!(dispatched, Ty::Var { .. } | Ty::Untyped) && self.inquirers.is_some()
                    && method.as_str() == "not_nil!" && args.is_empty() && block.is_none()
                    && crate::expr::ExprCold::diagnostic(&expr.cold).is_none()
                {
                    if let Some(ty) = recv_ty.as_ref().filter(|_| recv.is_some()) {
                        // An un-inferred arm stays gradual, as union
                        // dispatch treats it, rather than a second error.
                        return match ty.clone().strip_nil() {
                            Ty::Var { .. } => Ty::Untyped,
                            other => other,
                        };
                    }
                }
                // A class body's receiverless call no ancestor answers (`class_attribute :x, default: field_helpers` under
                // a FormBuilder that has none): it runs as the class loads and raises `NameError` there. Not under an
                // ancestor this analysis cannot see, which may define it.
                if recv.is_none() && block.is_none() && ctx.class_side && !ctx.method_body && self.block_depth.get() == 0
                    && let Some(Ty::Class { id, .. }) = ctx.self_ty.as_ref()
                {
                    let unknown = matches!(dispatched, Ty::Var { .. })
                        && self.inquirers.is_some()
                        && !self.has_unknown_ancestor(id)
                        // Only a class under a known superclass, whose class methods all come from there: not a
                        // module (a concern's `def self.`, a gem module the app reopens) or a parentless class
                        // (`class << self` definitions), and not a name any class here defines, which a lookup
                        // this check skips may reach.
                        && self.classes().get(id).is_some_and(|c| !c.is_module && c.parent.is_some())
                        && !self.classes().values().any(|c| c.class_methods.contains_key(method) || c.instance_methods.contains_key(method));
                    let ours = |d: Option<&crate::diagnostic::DiagnosticKind>| {
                        matches!(d, Some(crate::diagnostic::DiagnosticKind::SendDispatchFailed { method: m, recv_ty: Ty::Class { id: r, .. } }) if m == method && r == id)
                    };
                    if unknown && crate::expr::ExprCold::diagnostic(&expr.cold).is_none() {
                        crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::SendDispatchFailed {
                            method: method.clone(),
                            recv_ty: Ty::Class { id: id.clone(), args: vec![].into() },
                        }));
                    } else if !unknown && ours(crate::expr::ExprCold::diagnostic(&expr.cold).as_ref()) {
                        // A round that ran before the registry held every class may have set it.
                        crate::expr::ExprCold::set_diagnostic(&mut expr.cold, None);
                    }
                }
                if matches!(dispatched, Ty::Var { .. } | Ty::Untyped) && self.inquirers.is_some()
                    && !self.owns_operator(recv_ty.as_ref(), method, class_object_receiver)
                    && !(matches!(dispatched, Ty::Untyped)
                        && !class_object_receiver
                        && self.owns_operator(recv_ty.as_ref(), method, true))
                {
                    let universal_object_method = matches!(method.as_str(), "send" | "public_send" | "__send__")
                        || (method.as_str() != "dig" && send::universal_method(method).is_some())
                        || send::object_protocol_method(recv_ty.as_ref(), method, block_ret.as_ref(), class_object_receiver).is_some();
                    let gap = match super::singleton_of(recv_ty.as_ref()).or(recv_ty.as_ref()) {
                        Some(Ty::Class { id, .. }) if matches!(id.0.as_str(), "ActiveModel::Errors" | "ActiveModel::Error") || crate::gems::is_runtime_class(id.0.as_str()) => Some(id.0.as_str()),
                        Some(Ty::Class { id, .. })
                            if matches!(id.0.as_str(), "Rails" | "ActiveRecord::Base")
                                && !ctx.claimed_macro_template
                                && !(id.0.as_str() == "ActiveRecord::Base" && universal_object_method) =>
                        {
                            Some(id.0.as_str())
                        }
                        Some(Ty::Str)
                            if matches!(method.as_str(), "to_date" | "to_time" | "to_datetime" | "in_time_zone")
                                || (method.as_str() == "as_json" && !self.native_object_extend) =>
                        {
                            Some("String extension")
                        }
                        Some(Ty::Hash { .. }) if method.as_str() == "to_sentence" => Some("Hash extension"),
                        _ if method.as_str() == "not_nil!" => Some("not_nil!"),
                        // `to_param` on Untyped goes through ActiveSupport.to_param
                        // (residue lowering + runtime). Refuse only on a nominal
                        // class with no modeled/synthesized reader (e.g. a plain
                        // PORO). Untyped helper params (campfire AvatarsHelper)
                        // must not hard-fail.
                        _ if method.as_str() == "to_param"
                            && matches!(recv_ty, Some(Ty::Class { .. })) =>
                        {
                            Some("Object extension")
                        }
                        // Not refused again on a receiver the constant refusal already accounts for.
                        _ if matches!(recv_ty, None | Some(Ty::Var { .. } | Ty::Untyped))
                            && recv.as_ref().is_some_and(|r| rooted_in_refused_constant(r)) => None,
                        // Grounded, so not a gap: `presence_in(<Array[String]>)` is
                        // `ActiveSupport.presence_in` (lower::presence_in), as
                        // `presence_in(I18n.config.available_locales_set)` is
                        // `I18n.available_presence`, and a
                        // zero-arg `to_query` on a Hash, or on a receiver inference
                        // could not type, is `ActiveSupport.to_query` (lower::symbolize_keys).
                        // A list inference cannot prove is an Array[String], an
                        // implicit-self `presence_in(list)` the rewrite has no value
                        // for, or a `to_query(key)` (the Object/Array/nil form), still refuse.
                        _ if method.as_str() == "presence_in" && recv.is_some() && args.len() == 1 && block.is_none()
                            && crate::lower::presence_in::grounded_list(&args[0]) => None,
                        _ if method.as_str() == "to_query" && args.is_empty() && block.is_none()
                            && matches!(recv_ty, None | Some(Ty::Var { .. } | Ty::Untyped | Ty::Hash { .. })) => None,
                        // Do not stamp ActiveSupport's `Object#as_json` gap on an
                        // untyped receiver when the app itself defines an explicit
                        // `def as_json` (e.g. `Data.define(...) { def as_json(*); ...; end }`
                        // mapped via `items.map(&:as_json)`). Known classes lacking
                        // `as_json` and apps without any custom `def as_json` still
                        // report `Object extension`.
                        _ if method.as_str() == "as_json"
                            && (self.native_object_extend
                                || (self.app_defines_as_json
                                    && matches!(recv_ty, None | Some(Ty::Var { .. } | Ty::Untyped)))) => None,
                        // When a polymorphic helper (e.g. `page_slice`) returns a union
                        // whose members include classes/models defining their own `def as_json`,
                        // do not stamp ActiveSupport's `Object#as_json` gap on the union call.
                        _ if method.as_str() == "as_json"
                            && matches!(
                                recv_ty.as_ref(),
                                Some(Ty::Union { variants })
                                    if !variants.is_empty()
                                        && variants.iter().any(|v| self.owns_operator(Some(v), method, false))
                                        && variants.iter().all(|v| matches!(v, Ty::Nil) || self.owns_operator(Some(v), method, false))
                            ) =>
                        {
                            None
                        }
                        _ if matches!(method.as_str(), "to_query" | "instance_values" | "acts_like?" | "presence_in" | "as_json" | "with_options" | "pretty_inspect") => Some("Object extension"),
                        _ => None,
                    };
                    // Not an Object extension under an unseen ancestor: a gem likely defines it, and only a dispatch miss keeps the receiver attribution needs.
                    let gem_ancestry = recv_ty
                        .clone()
                        .filter(|ty| gap == Some("Object extension") && matches!(ty, Ty::Class { id, .. } if self.has_unknown_ancestor(id)));
                    if let Some(recv_ty) = gem_ancestry.filter(|_| crate::expr::ExprCold::diagnostic(&expr.cold).is_none()) {
                        crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::SendDispatchFailed {
                            method: method.clone(),
                            recv_ty,
                        }));
                    } else if let Some(owner) = gap.filter(|_| crate::expr::ExprCold::diagnostic(&expr.cold).is_none()) {
                        crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                            target: None,
                            construct: Symbol::from(owner),
                            detail: format!("{} lacks a shared runtime/lowering implementation", method),
                        }));
                    }
                }
                // `sanitize_sql_for_order` is modeled on a String only: the
                // fragment unchanged. Any other argument may be Rails' Array
                // form, which raises for a `?` fragment there; refuse it, on
                // Base and on every model, implicit self included.
                if method.as_str() == "sanitize_sql_for_order"
                    && self.is_model_class(recv_ty.as_ref())
                    && !(args.len() == 1 && block.is_none() && matches!(args[0].ty, Some(Ty::Str)))
                    && crate::expr::ExprCold::diagnostic(&expr.cold).is_none()
                {
                    crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                        target: None,
                        construct: Symbol::from("ActiveRecord::Base"),
                        detail: "sanitize_sql_for_order is modeled on a String only; the Array form is not".to_string(),
                    }));
                }
                // The runtime jar's `each` yields unconditionally; Rails'
                // blockless form answers an Enumerator, which it does not.
                if method.as_str() == "each"
                    && block.is_none()
                    && matches!(recv_ty.as_ref(), Some(Ty::Class { id, .. }) if id.0.as_str() == "ActionDispatch::Cookies::CookieJar")
                    && crate::expr::ExprCold::diagnostic(&expr.cold).is_none()
                {
                    crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(crate::diagnostic::DiagnosticKind::Unsupported {
                        target: None,
                        construct: Symbol::from("ActionDispatch::Cookies::CookieJar"),
                        detail: "cookies.each is modeled with a block only; the blockless Enumerator is not".to_string(),
                    }));
                }
                if matches!(dispatched, Ty::Var { .. }) && self.inquirers.is_some() && crate::expr::ExprCold::diagnostic(&expr.cold).is_none() {
                    if let Some(kind) = self.class_side_miss(recv.as_ref(), recv_ty.as_ref(), method, ctx) {
                        crate::expr::ExprCold::set_diagnostic(&mut expr.cold, Some(kind));
                    }
                }
                dispatched
            }

            ExprNode::If { cond, then_branch, else_branch } => {
                let track_aliases = self.track_pred_aliases.get() == Some(true);
                let cond_ctx_owned = track_aliases
                    .then(|| {
                        let mut branch_writes = narrowing::WriteSummary::default();
                        narrowing::collect_local_writes(then_branch, &mut branch_writes);
                        narrowing::collect_local_writes(else_branch, &mut branch_writes);
                        with_deferred_writes(ctx, true, &branch_writes)
                    })
                    .flatten();
                self.analyze_expr(cond, cond_ctx_owned.as_ref().unwrap_or(ctx));
                // Var assignments inside `cond` (e.g.
                // `if (user = User.find_by(...)) && user.is_active?`)
                // must flow into both branches: the assignment
                // executed during cond evaluation regardless of
                // branch taken. Then-branch may further narrow via
                // truthiness; else-branch sees the raw assigned type.
                // The assignment binds first and the predicate narrows
                // what it bound: `if user = User.authenticate_by(…)`
                // reads `user` as `User` in the then-branch, `User?`
                // in the else-branch. (Narrowing before seeding would
                // find no binding to narrow and leave the nil arm.)
                let mut cond_assigns: HashMap<Symbol, Ty> = HashMap::default();
                collect_var_assignments_into(cond, &mut cond_assigns);
                let mut base = ctx.clone();
                for (k, v) in &cond_assigns {
                    base.pred_aliases.clear_reader_narrowed(k);
                    base.local_bindings.insert(k.clone(), v.clone());
                }
                self.propagate_match_bindings(cond, &mut base, true);
                if track_aliases {
                    base.pred_aliases.after_expr(cond);
                }
                let reader = |n: &Symbol| self.self_attribute_ty(n, ctx);
                let member = |l: &Symbol, a: &Symbol| self.member_attribute_ty(l, a, &base);
                let is_local = |n: &Symbol| base.is_real_local(n);
                let pred_alias = |n: &Symbol| base.pred_aliases.resolve(n);
                let pred = narrowing::extract_narrowing_with(
                    cond,
                    &narrowing::Probe {
                        reader: &reader,
                        member: &member,
                        is_local: &is_local,
                        pred_alias: &pred_alias,
                        class_side: ctx.class_side,
                    },
                );
                let mut then_ctx = match &pred {
                    Some(p) => narrowing::apply_narrowing(&base, p, true, self.classes()),
                    None => base.clone(),
                };
                self.narrow_class_object_readers(cond, true, &mut then_ctx);
                self.untype_answering_locals(cond, true, &mut then_ctx);
                narrowing::drop_unstable_members(&mut then_ctx, &[&*cond, &*then_branch]);
                let t = self.analyze_expr(then_branch, &then_ctx);
                let mut else_ctx = match &pred {
                    Some(p) => narrowing::apply_narrowing(&base, p, false, self.classes()),
                    None => base.clone(),
                };
                self.narrow_class_object_readers(cond, false, &mut else_ctx);
                self.untype_answering_locals(cond, false, &mut else_ctx);
                narrowing::drop_unstable_members(&mut else_ctx, &[&*cond, &*else_branch]);
                let e = self.analyze_expr(else_branch, &else_ctx);
                // Not joined with the else branch: no value reaches it.
                if pred.as_ref().is_some_and(|p| narrowing::is_a_settled(p, &base)) { t } else { union_of(t, e) }
            }

            ExprNode::Case { scrutinee, arms } => {
                let track_aliases = self.track_pred_aliases.get() == Some(true);
                let scrut_ctx_owned = track_aliases
                    .then(|| {
                        let mut arm_writes = narrowing::WriteSummary::default();
                        for arm in arms.iter() {
                            narrowing::collect_pattern_writes(&arm.pattern, &mut arm_writes);
                            if let Some(g) = &arm.guard {
                                narrowing::collect_local_writes(g, &mut arm_writes);
                            }
                            narrowing::collect_local_writes(&arm.body, &mut arm_writes);
                        }
                        with_deferred_writes(ctx, true, &arm_writes)
                    })
                    .flatten();
                self.analyze_expr(scrutinee, scrut_ctx_owned.as_ref().unwrap_or(ctx));
                let mut fallthrough = ctx.clone();
                if track_aliases {
                    fallthrough.pred_aliases.after_expr(scrutinee);
                }
                for arm in arms.iter_mut() {
                    if let crate::expr::Pattern::Expr { expr: class } = &mut arm.pattern
                        && matches!(&*class.node, ExprNode::Const { .. })
                    {
                        self.analyze_expr(class, &fallthrough);
                    }
                }
                self.drop_redundant_time_with_zone_arms(arms);
                let arm_suffix_writes: Vec<narrowing::WriteSummary> = if track_aliases {
                    let mut suffix = vec![narrowing::WriteSummary::default(); arms.len()];
                    let mut acc = narrowing::WriteSummary::default();
                    for idx in (0..arms.len()).rev() {
                        suffix[idx] = acc.clone();
                        narrowing::collect_pattern_writes(&arms[idx].pattern, &mut acc);
                        if let Some(g) = &arms[idx].guard {
                            narrowing::collect_local_writes(g, &mut acc);
                        }
                        narrowing::collect_local_writes(&arms[idx].body, &mut acc);
                    }
                    suffix
                } else {
                    Vec::new()
                };
                let mut branch_tys = Vec::new();
                for (k, arm) in arms.iter_mut().enumerate() {
                    if track_aliases {
                        let mut pat_writes = narrowing::WriteSummary::default();
                        narrowing::collect_pattern_writes(&arm.pattern, &mut pat_writes);
                        fallthrough.pred_aliases.after_writes(&pat_writes);
                    }
                    let pred = if let crate::expr::Pattern::Expr { expr: class } = &arm.pattern
                        && matches!(&*class.node, ExprNode::Const { .. })
                    {
                        let reader = |name: &Symbol| self.self_attribute_ty(name, ctx);
                        (self.is_class_object(class, ctx)
                            && !self.owns_operator(class.ty.as_ref(), &Symbol::from("==="), true)).then(|| {
                            narrowing::extract_case_hash_narrowing(
                                scrutinee, class, &narrowing::Probe::without_members(&reader),
                            )
                        }).flatten()
                    } else {
                        None
                    };
                    let mut inner = pred.as_ref()
                        .map(|pred| narrowing::apply_narrowing(&fallthrough, pred, true, self.classes()))
                        .unwrap_or_else(|| fallthrough.clone());
                    narrowing::drop_unstable_members(&mut inner, &[&arm.body]);
                    if let Some(g) = &mut arm.guard {
                        if track_aliases {
                            let mut guard_ctx = inner.clone();
                            let mut body_writes = narrowing::WriteSummary::default();
                            narrowing::collect_local_writes(&arm.body, &mut body_writes);
                            guard_ctx.pred_aliases.merge_deferred(&body_writes);
                            guard_ctx.pred_aliases.merge_deferred(&arm_suffix_writes[k]);
                            self.analyze_expr(g, &guard_ctx);
                            let mut gw = narrowing::WriteSummary::default();
                            narrowing::collect_local_writes(g, &mut gw);
                            inner.pred_aliases.after_writes(&gw);
                            fallthrough.pred_aliases.after_writes(&gw);
                        } else {
                            self.analyze_expr(g, &inner);
                        }
                    }
                    branch_tys.push(self.analyze_expr(&mut arm.body, &inner));
                }
                union_many(branch_tys)
            }

            // Pattern bindings are lexical locals. Failed guards do not
            // roll them back, and failed patterns can bind a prefix.
            // Sibling arms see possible earlier bindings joined with
            // their old value (nil for a newly introduced local).
            ExprNode::CaseMatch { scrutinee, arms, else_body } => {
                let track_aliases = self.track_pred_aliases.get() == Some(true);
                let (scrut_ctx_owned, arm_suffix_writes) = if track_aliases {
                    let mut acc = narrowing::WriteSummary::default();
                    if let Some(eb) = else_body {
                        narrowing::collect_local_writes(eb, &mut acc);
                    }
                    let mut suffix = vec![narrowing::WriteSummary::default(); arms.len()];
                    for idx in (0..arms.len()).rev() {
                        suffix[idx] = acc.clone();
                        narrowing::collect_match_pattern_writes(&arms[idx].pattern, &mut acc);
                        if let Some((_, g)) = &arms[idx].guard {
                            narrowing::collect_local_writes(g, &mut acc);
                        }
                        narrowing::collect_local_writes(&arms[idx].body, &mut acc);
                    }
                    (with_deferred_writes(ctx, true, &acc), suffix)
                } else {
                    (None, Vec::new())
                };
                let scrutinee_ty = self.analyze_expr(scrutinee, scrut_ctx_owned.as_ref().unwrap_or(ctx));
                let mut branch_tys = Vec::new();
                let mut fallthrough = ctx.clone();
                if track_aliases {
                    fallthrough.pred_aliases.after_expr(scrutinee);
                }
                for (k, arm) in arms.iter_mut().enumerate() {
                    let bindings =
                        self.match_pattern_bindings(&arm.pattern, Some(&scrutinee_ty));
                    let mut inner = fallthrough.clone();
                    for (name, ty) in &bindings {
                        inner.pred_aliases.clear_reader_narrowed(name);
                        inner.local_bindings.insert(name.clone(), ty.clone());
                    }
                    if track_aliases {
                        let mut pat_writes = narrowing::WriteSummary::default();
                        narrowing::collect_match_pattern_writes(&arm.pattern, &mut pat_writes);
                        inner.pred_aliases.after_writes(&pat_writes);

                        let mut pin_ctx = inner.clone();
                        if let Some((_, g)) = &arm.guard {
                            let mut gw = narrowing::WriteSummary::default();
                            narrowing::collect_local_writes(g, &mut gw);
                            pin_ctx.pred_aliases.merge_deferred(&gw);
                        }
                        let mut bw = narrowing::WriteSummary::default();
                        narrowing::collect_local_writes(&arm.body, &mut bw);
                        pin_ctx.pred_aliases.merge_deferred(&bw);
                        pin_ctx.pred_aliases.merge_deferred(&arm_suffix_writes[k]);
                        self.analyze_match_pattern_constants(&mut arm.pattern, &pin_ctx);

                        let mut guard_writes = narrowing::WriteSummary::default();
                        if let Some((_, g)) = &mut arm.guard {
                            let mut guard_ctx = inner.clone();
                            guard_ctx.pred_aliases.merge_deferred(&bw);
                            guard_ctx.pred_aliases.merge_deferred(&arm_suffix_writes[k]);
                            self.analyze_expr(g, &guard_ctx);
                            narrowing::collect_local_writes(g, &mut guard_writes);
                            inner.pred_aliases.after_writes(&guard_writes);
                        }
                        branch_tys.push(self.analyze_expr(&mut arm.body, &inner));
                        fallthrough.pred_aliases.after_writes(&pat_writes);
                        if !guard_writes.is_empty() {
                            fallthrough.pred_aliases.after_writes(&guard_writes);
                        }
                    } else {
                        self.analyze_match_pattern_constants(&mut arm.pattern, &inner);
                        if let Some((_, g)) = &mut arm.guard {
                            self.analyze_expr(g, &inner);
                        }
                        branch_tys.push(self.analyze_expr(&mut arm.body, &inner));
                    }
                    for (name, ty) in bindings {
                        let old = fallthrough.local_bindings.get(&name).cloned().unwrap_or(Ty::Nil);
                        fallthrough.pred_aliases.clear_reader_narrowed(&name);
                        fallthrough.local_bindings.insert(name, union_of(old, ty));
                    }
                }
                if let Some(eb) = else_body {
                    branch_tys.push(self.analyze_expr(eb, &fallthrough));
                }
                union_many(branch_tys)
            }

            // The predicate returns Bool; user deconstruction/pin methods
            // can still raise. Bindings escape, including partial matches.
            ExprNode::MatchPredicate { value, pattern } => {
                self.analyze_expr(value, ctx);
                self.analyze_match_pattern_constants(pattern, ctx);
                Ty::Bool
            }

            // `value => pattern` — binds on match, raises
            // `NoMatchingPatternError` otherwise; evaluates to `nil`.
            // Statement-position bindings ARE propagated forward — see
            // the `Seq` walk below, which special-cases this the same
            // way it special-cases `Assign`.
            ExprNode::MatchRequired { value, pattern } => {
                self.analyze_expr(value, ctx);
                self.analyze_match_pattern_constants(pattern, ctx);
                Ty::Nil
            }

            ExprNode::Seq { exprs } => {
                // Within a Seq, walk statements in order and thread
                // bindings forward: `@post = Post.find(...)` in stmt i
                // lets stmt i+1 resolve `@post`. Same for local vars —
                // `x = post.title` binds `x` for subsequent statements.
                let mut local_ctx = ctx.clone();
                local_ctx.pred_aliases.clear_verified_clean();
                let track_aliases = self.track_pred_aliases.get() == Some(true);
                let suffix_writes: Vec<Option<narrowing::WriteSummary>> =
                    if track_aliases && exprs.iter().any(narrowing::contains_lambda) {
                        let mut suffix = vec![None; exprs.len()];
                        let mut acc = narrowing::WriteSummary::default();
                        for idx in (0..exprs.len()).rev() {
                            if !acc.is_empty() {
                                suffix[idx] = Some(acc.clone());
                            }
                            narrowing::collect_local_writes(&exprs[idx], &mut acc);
                        }
                        suffix
                    } else {
                        Vec::new()
                    };
                let mut last = Ty::Nil;
                // Statement index of each live empty-array accumulator
                // seed (`parts = []`), keyed by (is_ivar, name). The push
                // refinement below updates the BINDING when the element
                // type is revealed, but emitters that must commit a decl
                // type at the seed (Go's `parts := []string{}`, Crystal's
                // `[] of String`) read the literal's stamped ty — leaving
                // it at the `Var` placeholder makes the decl and the
                // refined uses disagree (`[]interface{}` handed to
                // `strings.Join`). Recording the index lets the
                // refinement retro-stamp the seed. A later reassignment
                // of the name retires its entry.
                let mut array_seed_idx: HashMap<(bool, Symbol), usize> = HashMap::default();
                // Statement index + accumulated type of each live
                // nil-seeded LOCAL (`size = nil`). The scalar analog of
                // `array_seed_idx`, and the same decl-site hazard: a
                // later `size = v` (typically nested in a block, so the
                // Seq walk never sees it as a statement) refines the
                // binding, but the seed keeps `Ty::Nil` — and a stale
                // `Ty::Nil` is worse here than a stale element type,
                // because `nil?` const-folds on it. Go's `nil?` arm
                // maps `Some(Ty::Nil) => "true"`, so `if !size.nil?`
                // emitted `if !(true)` and the guarded branch became
                // DEAD CODE — a silent miscompile, not a type error.
                // Accumulating the union here keeps the seed, the decl
                // and every `.nil?` read in agreement.
                //
                // Locals only: the hazard is Go's `var x T = nil` decl
                // path (`emit/go/expr.rs`, LValue::Var), and ivars emit
                // through package vars / struct fields that never take a
                // seed-derived decl type.
                let mut nil_seed: HashMap<Symbol, (usize, Ty)> = HashMap::default();
                // Statement index of each live empty-hash seed (`attrs =
                // {}`) — the Hash counterpart of `array_seed_idx`.
                let mut hash_seed_idx: HashMap<(bool, Symbol), usize> = HashMap::default();
                // Lambdas assigned to locals in this sequence. Later
                // `.call` sites refine their parameter types and the
                // assignment is retyped. A reassignment drops the entry.
                let mut lambda_locals: HashMap<Symbol, lambda_local::Stored> = HashMap::default();
                let mut added_dynamic_consts: Vec<String> = Vec::new();
                for i in 0..exprs.len() {
                    let pre_stmt_aliases = local_ctx.pred_aliases.clone();
                    let pre_stmt_binding_names: Option<crate::det::HashSet<Symbol>> =
                        (track_aliases && matches!(&*exprs[i].node, ExprNode::Assign { .. }))
                            .then(|| local_ctx.local_bindings.keys().cloned().collect());
                    let saved_deferred = suffix_writes
                        .get(i)
                        .and_then(Option::as_ref)
                        .map(|sw| {
                            let saved = local_ctx.pred_aliases.snapshot_deferred();
                            local_ctx.pred_aliases.merge_deferred(sw);
                            saved
                        });
                    collect_dynamically_loaded_consts(
                        &exprs[i],
                        &self.dynamically_loaded_constants,
                        &mut added_dynamic_consts,
                    );
                    let outer_var_target = match &*exprs[i].node {
                        ExprNode::Assign { target: LValue::Var { name, .. }, .. } => Some(name.clone()),
                        _ => None,
                    };
                    let tail = i + 1 == exprs.len();
                    // What the statement was typed against, for the retype below.
                    let entry_ctx = (!nil_seed.is_empty()).then(|| local_ctx.clone());
                    // `Ctx::unseen_params`: the statement's type stays
                    // unknown after each typing of it below, the retypes
                    // included, so `p` is never bound and never returned.
                    let unseen_or_assign = matches!(&*exprs[i].node, ExprNode::OpAssign { target: LValue::Var { name, .. }, op: crate::expr::OpAssignOp::OrOr, .. }
                        if local_ctx.unseen_params.contains(name) && !local_ctx.local_bindings.contains_key(name));
                    {
                        let e = &mut exprs[i];
                        if !tail {
                            mark_discarded(e);
                        }
                        if !matches!(&*e.node, ExprNode::Assign { target: LValue::Var { .. }, .. }) {
                            forget_class_object_writes(e, &mut local_ctx);
                        }
                        let dead_or_assign = matches!(&*e.node, ExprNode::OpAssign { target: LValue::Var { name, .. }, op: crate::expr::OpAssignOp::OrOr, .. }
                            if local_ctx.call_site_params.contains(name) && local_ctx.local_bindings.get(name).is_some_and(never_falsy));
                        if dead_or_assign { e.decisions |= crate::expr::DEAD_OR_ASSIGN } else { e.decisions &= !crate::expr::DEAD_OR_ASSIGN }
                        last = self.analyze_expr(e, &local_ctx);
                        if unseen_or_assign {
                            e.ty = Some(unknown());
                            last = unknown();
                        }
                        if let (true, ExprNode::OpAssign { target: LValue::Var { name, .. }, .. }) = (dead_or_assign, &*e.node)
                            && let Some(kept) = local_ctx.local_bindings.get(name)
                        {
                            e.ty = Some(kept.clone());
                            last = kept.clone();
                        }
                        // A self binding gives `self` its declared type from
                        // the next statement to the end of this body, blocks
                        // inside included. It changes only how `self` types:
                        // which class a method defined below belongs to is
                        // settled at ingest, lexically. A class-object binding
                        // puts `self` on the class side, as in a `def self.x`,
                        // and an instance binding puts it back on the instance
                        // side, as on entry to a method body.
                        if crate::expr::is_self_binding(e) {
                            if local_ctx.lexical_self.is_none() {
                                local_ctx.lexical_self = local_ctx.self_ty.clone();
                            }
                            local_ctx.self_ty = e.ty.clone();
                            local_ctx.class_side = e.decisions & crate::expr::SELF_BINDING_CLASS_OBJECT != 0
                                || matches!(&e.ty, Some(Ty::Class { id, args }) if id.0.as_str() == "Class" && args.len() == 1);
                            local_ctx.instance_body = !local_ctx.class_side;
                        }
                        if let ExprNode::Assign { .. } = &*e.node {
                            let mut chained_locals: Vec<Symbol> = Vec::new();
                            let mut target_exprs: Vec<&Expr> = Vec::new();
                            let mut rhs: &Expr = e;
                            while let ExprNode::Assign { target, value } = &*rhs.node {
                                match target {
                                    LValue::Var { name, .. } => chained_locals.push(name.clone()),
                                    LValue::Attr { recv, .. } => target_exprs.push(recv),
                                    LValue::Index { recv, index } => {
                                        target_exprs.push(recv);
                                        target_exprs.push(index);
                                    }
                                    _ => {}
                                }
                                rhs = value;
                            }
                            if !chained_locals.is_empty() {
                                let proven = self.is_class_object(rhs, &local_ctx);
                                let query = !proven && self.each_branch_is_class_object(rhs, &local_ctx);
                                let live = self.is_live_class(rhs, &local_ctx);
                                let seeded_has_many = self.seeded_has_many_read(
                                    rhs,
                                    if local_ctx.class_side { None } else { local_ctx.self_ty.as_ref() },
                                );
                                let has_many_owners = if seeded_has_many { locals_read(rhs) } else { Vec::new() };
                                for te in target_exprs {
                                    forget_class_object_writes(te, &mut local_ctx);
                                }
                                forget_class_object_writes(rhs, &mut local_ctx);
                                for name in &chained_locals {
                                    local_ctx.class_objects.remove(name);
                                    local_ctx.query_class_objects.remove(name);
                                    local_ctx.live_class_locals.remove(name);
                                    local_ctx.has_many_locals.remove(name);
                                    // A parked read is seeded from its owner when used, so rebinding the owner drops it.
                                    local_ctx.has_many_locals.retain(|_, owners| !owners.contains(name));
                                    if seeded_has_many {
                                        local_ctx.has_many_locals.insert(name.clone(), has_many_owners.clone());
                                    }
                                    if proven { local_ctx.class_objects.insert(name.clone()); }
                                    // `flag ? A : B` has no single identity to write
                                    // through, but either class answers a Module query.
                                    else if query {
                                        local_ctx.query_class_objects.insert(name.clone());
                                    }
                                    self.prove_selector(name, rhs, &mut local_ctx);
                                    if live { local_ctx.live_class_locals.insert(name.clone()); }
                                }
                                // Before the binding insert below: the lambda body
                                // was typed in this `local_ctx`, without its own name.
                                if matches!(&*e.node, ExprNode::Assign { target: LValue::Var { .. }, .. }) {
                                    lambda_local::remember(&mut lambda_locals, i, e, &local_ctx);
                                }
                            }
                        }
                        match &*e.node {
                            ExprNode::MultiAssign { targets, .. } => {
                                for t in targets {
                                    if let LValue::Var { name, .. } = t {
                                        local_ctx.has_many_locals.remove(name);
                                        local_ctx.has_many_locals.retain(|_, owners| !owners.contains(name));
                                    }
                                }
                            }
                            ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => {
                                local_ctx.has_many_locals.remove(name);
                                local_ctx.has_many_locals.retain(|_, owners| !owners.contains(name));
                            }
                            _ => {}
                        }
                        // Warden's `strategy ||= Class.new(Base)` over a `strategy = nil` parameter: a class either way, of no one identity.
                        if let ExprNode::OpAssign { target: LValue::Var { name, .. }, op: crate::expr::OpAssignOp::OrOr, value } = &*e.node
                            && !local_ctx.class_objects.contains(name)
                            && !local_ctx.query_class_objects.contains(name)
                            && matches!(local_ctx.local_bindings.get(name).map(Ty::peel_nilable), Some(Ty::Class { id, .. }) if matches!(id.0.as_str(), "Class" | "Module"))
                            && self.each_branch_is_class_object(value, &local_ctx)
                        {
                            local_ctx.query_class_objects.insert(name.clone());
                        }
                    }
                    // Before the binding insert and the seed/narrowing
                    // epilogue. Those read this statement's types, and a
                    // `.call` in it may have just given the lambda its
                    // parameter types.
                    let retired = lambda_local::forget_nested_writes(&mut lambda_locals, exprs, i);
                    // A join reads the binding it was given for the side
                    // that does not write the name. Dropping a write
                    // `flow_locals` can see makes that side nil. A write it
                    // cannot see (a block) leaves the old proc in place, and
                    // a later `.call` returns the proc's result.
                    let joins = matches!(
                        &*exprs[i].node,
                        ExprNode::If { .. }
                            | ExprNode::Case { .. }
                            | ExprNode::While { .. }
                            | ExprNode::BeginRescue { .. }
                            | ExprNode::BoolOp { .. }
                    );
                    let mut unknown_join = crate::det::HashSet::default();
                    if joins {
                        let mut flowed = HashMap::default();
                        let _ = flow_locals(&exprs[i], &local_ctx.local_bindings, self.classes(), &pre_stmt_aliases, &mut flowed, &mut unknown_join);
                    }
                    for name in retired {
                        if !joins || unknown_join.contains(&name) {
                            local_ctx.local_bindings.remove(&name);
                        }
                    }
                    self.refine_lambda_locals(exprs, i, &mut local_ctx, &mut lambda_locals, &mut last);
                    if unseen_or_assign {
                        exprs[i].ty = Some(unknown());
                        last = unknown();
                    }
                    // Not restarted from the bare seed: the writes in a block refine it only after the reads this pass makes.
                    let is_refined_empty_seed = seed_literal(&exprs[i]).is_some_and(|value| {
                        value.decisions & crate::expr::REFINED_EMPTY_SEED != 0
                            && (matches!(&*value.node, ExprNode::Hash { entries, .. } if entries.is_empty())
                                || matches!(&*value.node, ExprNode::Array { elements, .. } if elements.is_empty()))
                    }) && exprs[i].ty.is_some();
                    if is_refined_empty_seed {
                        // Not stripped where a loop reads and writes it: a read there sees an earlier iteration's `Untyped` write.
                        // Every target of a chain (`a = b = []`), not the outer one alone.
                        let mut looped_read = false;
                        let mut link = &exprs[i];
                        while let ExprNode::Assign { target, value } = &*link.node {
                            if let LValue::Ivar { name } | LValue::Var { name, .. } = target
                                && exprs[i + 1..].iter().any(|later| read_in_repeated(later, name))
                            {
                                looped_read = true;
                                break;
                            }
                            link = value;
                        }
                        let e = &mut exprs[i];
                        if let Some(t) = &e.ty {
                            let t = without_unknown_arms(t, !looped_read);
                            restamp_seed_links(e, &t, false);
                        }
                    }
                    let (head_exprs, tail_exprs) = exprs.split_at_mut(i + 1);
                    let e = &mut head_exprs[i];
                    // Assignment effects precede rebinding (u = u.shift).
                    // Branch effects must instead follow the join below.
                    let assigning = matches!(&*e.node, ExprNode::Assign { .. } | ExprNode::MultiAssign { .. });
                    if assigning {
                        widen_mutated_tuples(e, &mut local_ctx, &mut Vec::new());
                    }
                    if let ExprNode::Assign { .. } = &*e.node {
                        let mut targets: Vec<(bool, Symbol)> = Vec::new();
                        let mut rhs: &Expr = e;
                        while let ExprNode::Assign { target, value } = &*rhs.node {
                            match target {
                                LValue::Ivar { name } => targets.push((true, name.clone())),
                                LValue::Var { name, .. } => targets.push((false, name.clone())),
                                _ => {}
                            }
                            rhs = value;
                        }
                        let source = local_ctx.tuple_flow.source(rhs);
                        for slot in &targets {
                            local_ctx.tuple_flow.bind(slot, source.as_ref());
                        }
                        let mut read_structurally_later: Option<bool> = None;
                        for (is_ivar, name) in targets {
                            if !is_ivar {
                                local_ctx.pred_aliases.clear_reader_narrowed(&name);
                            }
                            if let Some(ty) = e.ty.clone() {
                                if is_ivar {
                                    local_ctx.ivar_bindings.insert(name.clone(), ty);
                                } else {
                                    local_ctx.local_bindings.insert(name.clone(), ty);
                                }
                            }
                            if !is_ivar {
                                let mark = param_local_mark(&name);
                                if is_params_rooted(rhs, &local_ctx.local_bindings)
                                    || is_ivar_params_rooted(rhs, &local_ctx.local_bindings)
                                {
                                    local_ctx.local_bindings.insert(mark, Ty::Nil);
                                    // Not per use: a local the rest of the body reads as a hash or an array is one from its assignment on, so its `present?` grounds for that too.
                                    let read_structurally = *read_structurally_later.get_or_insert_with(|| {
                                        outer_var_target.as_ref().is_some_and(|outer| {
                                            tail_exprs.iter().any(|later| reads_structurally(later, outer))
                                        })
                                    });
                                    if read_structurally {
                                        local_ctx.local_bindings.insert(name.clone(), send::param_value_ty());
                                    }
                                } else {
                                    local_ctx.local_bindings.remove(&mark);
                                }
                            }
                            // A refined seed too, restarted from its stamp: this pass's writes stamp it again.
                            let refined_seed = rhs.decisions & crate::expr::REFINED_EMPTY_SEED != 0;
                            let empty_seed = matches!(&*rhs.node,
                                    ExprNode::Array { elements, .. } if elements.is_empty())
                                && matches!(e.ty.as_ref(),
                                    Some(Ty::Array { elem }) if refined_seed || matches!(&**elem, Ty::Var { .. }));
                            if empty_seed {
                                array_seed_idx.insert((is_ivar, name.clone()), i);
                            } else {
                                array_seed_idx.remove(&(is_ivar, name.clone()));
                            }
                            // Same bookkeeping for the `h = {}` seed.
                            let empty_hash_seed = matches!(&*rhs.node,
                                    ExprNode::Hash { entries, .. } if entries.is_empty())
                                && matches!(e.ty.as_ref(),
                                    Some(Ty::Hash { value, .. })
                                        if refined_seed || matches!(&**value, Ty::Var { .. }));
                            if empty_hash_seed {
                                hash_seed_idx.insert((is_ivar, name.clone()), i);
                            } else {
                                hash_seed_idx.remove(&(is_ivar, name.clone()));
                            }
                            // `x = nil` opens a scalar accumulator.
                            // Unlike the array seed, a later top-level
                            // reassignment does NOT retire it: `x = nil;
                            // x = "s"` still needs a decl type spanning
                            // both, and the refinement below unions the
                            // reassignment in (it walks this statement's
                            // subtree, which includes the statement
                            // itself). Only locals participate.
                            if !is_ivar
                                && matches!(&*rhs.node,
                                    ExprNode::Lit { value: Literal::Nil })
                                && matches!(e.ty.as_ref(), Some(Ty::Nil))
                                && !nil_seed.contains_key(&name)
                            {
                                nil_seed.insert(name, (i, Ty::Nil));
                            }
                        }
                    }
                    // A branching STATEMENT (`if`/`unless`/ternary,
                    // `case`, `while`, `begin … rescue`, `a && (x = …)`)
                    // exports the locals it assigns: Ruby's control flow
                    // opens no scope, so a local assigned on one path is
                    // bound after the join on every path, holding nil
                    // where it was never assigned. [`flow_locals`] walks
                    // the paths and joins them. Without this, `if c; x =
                    // 1; end; x` read `x` as unresolved, and `w = 0; if
                    // c; w = "s"; end; w` read `w` as Int, which is wrong.
                    // The `begin` case was found by the model scenario
                    // scripts/campfire-db-differential runs statement by
                    // statement (`user = User.find(id)` in a begin,
                    // `user.messages.create!` below).
                    let mut flow_exported = crate::det::HashSet::default();
                    if matches!(&*e.node,
                        ExprNode::If { .. } | ExprNode::Case { .. } | ExprNode::While { .. }
                            | ExprNode::BeginRescue { .. } | ExprNode::BoolOp { .. })
                    {
                        let mut flowed = HashMap::default();
                        let mut unknown = crate::det::HashSet::default();
                        if flow_locals(e, &local_ctx.local_bindings, self.classes(), &pre_stmt_aliases, &mut flowed, &mut unknown) {
                            for (name, ty) in flowed {
                                if !unknown.contains(&name) {
                                    flow_exported.insert(name.clone());
                                    local_ctx.pred_aliases.clear_reader_narrowed(&name);
                                    local_ctx.local_bindings.insert(name, ty);
                                }
                            }
                        }
                    }
                    // Short-circuit compound assignment (`@x ||= y`,
                    // `@x &&= y`) threads its binding forward too — the
                    // memoization idiom `@story ||= Story.find(...)` is
                    // pervasive in controllers, and without this the
                    // following `@story.title` reads `@story` as unknown.
                    // `OpAssign`'s node type is the value-expression's
                    // type (the naive desugar), so reuse it — but union
                    // with any prior binding and skip an unknown RHS so a
                    // before_action-seeded type isn't clobbered.
                    // `instance_variable_set(:@article, record)` is Kernel,
                    // not `Assign`, so the arm above misses it. Fold a
                    // statically resolvable name so a later statement in
                    // the same method can read the ivar.
                    if let Some((name, ty)) =
                        super::ivar_set::binding_from_send(e, local_ctx.self_ty.as_ref())
                    {
                        local_ctx.ivar_bindings.insert(name, ty);
                    }
                    if let ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } = &*e.node {
                        local_ctx.pred_aliases.clear_reader_narrowed(name);
                    }
                    if let ExprNode::OpAssign { target, value, .. } = &*e.node
                        && e.decisions & crate::expr::DEAD_OR_ASSIGN == 0
                    {
                        if let Some(ty) = e.ty.clone() {
                            if !matches!(ty, Ty::Var { .. }) {
                                match target {
                                    LValue::Ivar { name } => {
                                        // `@x &&= Klass` stores the class, as `walk_ivar_assignments` records it.
                                        let ty = super::class_object_arg_ty(value, ty);
                                        let merged = match local_ctx
                                            .ivar_bindings
                                            .remove(name)
                                        {
                                            Some(prev) => union_of(prev, ty),
                                            None => ty,
                                        };
                                        local_ctx.ivar_bindings.insert(name.clone(), merged);
                                    }
                                    LValue::Var { name, .. } => {
                                        let merged = match local_ctx
                                            .local_bindings
                                            .remove(name)
                                        {
                                            Some(prev) => union_of(prev, ty),
                                            None => ty,
                                        };
                                        local_ctx.local_bindings.insert(name.clone(), merged);
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    // Destructuring assignment threads each target
                    // forward: `@stories, @show_more = paginate(...)`
                    // in stmt i lets `render json: @stories` in stmt
                    // i+1 (or a nested `respond_to` block) resolve.
                    // Per-position typing via `multiassign_target_ty`;
                    // a target with no usable RHS signal is unknown, not
                    // what it held before.
                    if let ExprNode::MultiAssign { targets, value } = &*e.node {
                        // Parallel assignment reads all sources before overwriting
                        // any binding. In t, u = pair, t the old t survives as u.
                        let sources: Vec<_> = match &*value.node {
                            ExprNode::Array { elements, .. } => elements.iter()
                                .map(|rhs| local_ctx.tuple_flow.source(rhs)).collect(),
                            _ => Vec::new(),
                        };
                        for (i, target) in targets.iter().enumerate() {
                            let ty = multiassign_target_ty(value, i).unwrap_or_else(unknown);
                            let slot = match target {
                                LValue::Ivar { name } => (true, name.clone()),
                                LValue::Var { name, .. } => (false, name.clone()),
                                _ => continue,
                            };
                            local_ctx.tuple_flow.bind(&slot, sources.get(i).and_then(Option::as_ref));
                            if !slot.0 {
                                local_ctx.pred_aliases.clear_reader_narrowed(&slot.1);
                            }
                            let bindings = if slot.0 { &mut local_ctx.ivar_bindings } else { &mut local_ctx.local_bindings };
                            bindings.insert(slot.1, ty);
                        }
                    }
                    self.propagate_match_bindings(e, &mut local_ctx, true);
                    if !assigning {
                        widen_mutated_tuples(e, &mut local_ctx, &mut Vec::new());
                    }
                    // Container element write — `hash[k] ||= []` /
                    // `hash[k] = v`. Widen the container's value type so
                    // a following `hash[k].push x` / `.join` in the same
                    // scope reads `Array|Nil` (resolvable via union
                    // dispatch) instead of `Var|Nil`. An empty `{}` seeds
                    // the value as Var; the accumulator idiom only
                    // reveals the element type at the write. The `{}` is
                    // bound on the recv ivar/local; a computed recv
                    // (`a.b[k]`) has no binding to refine, so skip it.
                    //
                    // Subtree-wide, for the reason spelled out on the
                    // array block below: the accumulator's writes live
                    // in a nested block (`opts.each { |k, v| attrs[k] =
                    // v }`) while its `{}` seed sits at statement level.
                    // A same-level match saw only the top-level writes,
                    // which is worse than seeing none — the visible
                    // `attrs[:src] = <Str>` monomorphized the hash while
                    // the invisible `attrs[k] = <Untyped>` still emitted
                    // against it (`interface{}` into `map[string]string`).
                    // Partial write visibility is unsound; whole-subtree
                    // visibility is what makes the refinement a fact.
                    let mut hash_writes: Vec<(bool, Symbol, Ty)> = Vec::new();
                    collect_hash_index_writes(e, &mut hash_writes);
                    // Array accumulator writes anywhere in this statement —
                    // `arr << x` / `arr.push(x)`, including nested in a loop,
                    // branch, or block (`while { acc << x }`, `items.each {
                    // acc << x }`). The Array analog of the Hash `h[k]=v`
                    // block above, but subtree-wide: the accumulator idiom
                    // fills a nested loop/block while the `arr = []` seed sits
                    // at the top level, so a same-level-only match (like the
                    // Hash one) would miss it — `analyze_expr(e)` above has
                    // already stamped every pushed arg's `.ty`, so a subtree
                    // scan can read them. Widen the outer-bound array's
                    // element from its empty-literal `Var` placeholder (or
                    // union the observed element into an existing one). Only
                    // bindings that already exist as `Array[_]` are touched.
                    let mut pushes: Vec<(bool, Symbol, Ty)> = Vec::new();
                    collect_array_pushes(e, &mut pushes);
                    // Apply the hash writes collected above. Deferred to
                    // here so both collections finish while the `&mut
                    // exprs[i]` borrow is live, leaving it dead before
                    // the seed retro-stamps reach back into `exprs`.
                    for (is_ivar, name, rhs) in hash_writes {
                        let bindings = if is_ivar {
                            &mut local_ctx.ivar_bindings
                        } else {
                            &mut local_ctx.local_bindings
                        };
                        if let Some(Ty::Hash { key, value }) = bindings.get(&name) {
                            // A Var value is the empty-literal
                            // placeholder — replace it; otherwise
                            // union the observed element in.
                            let new_value = if matches!(**value, Ty::Var { .. }) {
                                rhs
                            } else {
                                union_of((**value).clone(), rhs)
                            };
                            // Key stays as-is: the observed index
                            // expressions mix `:src` (Sym) with a block
                            // param (Untyped), and unioning those buys
                            // nothing — every target renders Ruby hash
                            // keys as strings regardless.
                            let refined = Ty::Hash {
                                key: key.clone(),
                                value: std::sync::Arc::new(new_value),
                            };
                            bindings.insert(name.clone(), refined.clone());
                            // Retro-stamp the `{}` seed, same as the
                            // array case below. This is the gap the
                            // array fix (b79e7fd5) called out as still
                            // latent for hashes: without it the seed
                            // keeps `Hash[Var, Var]`, and Go's empty-
                            // literal fallback guesses `map[string]
                            // string` — a guess that silently disagrees
                            // with every non-string write.
                            //
                            // …but only for a NON-nilable observation.
                            // `params[name] = path_parts[i]` observes
                            // `Str | Nil` because Ruby's `Array#[]` can
                            // return nil — a fact the emitted code does
                            // not share (Crystal's `Array(String)#[]`
                            // raises rather than returning nil, and the
                            // other targets index the same way). Stamping
                            // that onto the seed contradicts the emit
                            // instead of describing it, and outranks the
                            // author's declared `Hash[String, String]`
                            // return: Crystal rejected `match_parts` for
                            // returning `Hash(String, String | Nil)`.
                            // The placeholder is the better answer there
                            // — it lets each target's own declaration or
                            // default stand.
                            let nilable = match &refined {
                                Ty::Hash { value, .. } => match &**value {
                                    Ty::Nil => true,
                                    Ty::Union { variants } => {
                                        variants.iter().any(|t| matches!(t, Ty::Nil))
                                    }
                                    _ => false,
                                },
                                _ => false,
                            };
                            if let Some(&si) = hash_seed_idx.get(&(is_ivar, name)) {
                                if !nilable {
                                    restamp_seed_links(&mut exprs[si], &refined, true);
                                }
                            }
                        }
                    }
                    for (is_ivar, name, elem) in pushes {
                        let bindings = if is_ivar {
                            &mut local_ctx.ivar_bindings
                        } else {
                            &mut local_ctx.local_bindings
                        };
                        if let Some(Ty::Array { elem: cur }) = bindings.get(&name) {
                            let new_elem = if matches!(**cur, Ty::Var { .. }) {
                                elem
                            } else {
                                union_of((**cur).clone(), elem)
                            };
                            let refined = Ty::Array { elem: std::sync::Arc::new(new_elem) };
                            bindings.insert(name.clone(), refined.clone());
                            // Retro-stamp the seed literal so decl-site
                            // emitters agree with the refined uses: the
                            // binding refinement alone left Go declaring
                            // `[]interface{}{}` while a later `.join`
                            // (typed off the refined binding) emitted
                            // `strings.Join` over it. Each subsequent
                            // push re-stamps with the widened union.
                            if let Some(&si) = array_seed_idx.get(&(is_ivar, name)) {
                                restamp_seed_links(&mut exprs[si], &refined, true);
                            }
                        }
                    }
                    // `xs.flatten!` replaces the array's contents, so a
                    // later read of `xs` sees the flattened element, not
                    // the one it was bound with. A statement that is the
                    // call itself certainly ran it, and the binding is
                    // replaced: widening it instead would keep the nested
                    // element, and a parameter fed back its own flattened
                    // value would gain an Array level every round. A call
                    // nested in a branch, loop or block may run never or
                    // many times, so there the flattened element only
                    // joins the old one.
                    for (is_ivar, name, depth, certain) in collect_flatten_bangs(&exprs[i]) {
                        let bindings = if is_ivar {
                            &mut local_ctx.ivar_bindings
                        } else {
                            &mut local_ctx.local_bindings
                        };
                        if let Some(Ty::Array { elem }) = bindings.get(&name) {
                            let new_elem = if certain {
                                send::flatten_to(elem, depth)
                            } else {
                                union_of((**elem).clone(), send::flatten_to(elem, depth.repeated()))
                            };
                            bindings.insert(name, Ty::Array { elem: std::sync::Arc::new(new_elem) });
                        }
                    }
                    for (is_ivar, name, mapped, certain) in collect_map_bangs(&exprs[i]) {
                        let bindings = if is_ivar {
                            &mut local_ctx.ivar_bindings
                        } else {
                            &mut local_ctx.local_bindings
                        };
                        if let Some(Ty::Array { elem }) = bindings.get(&name) {
                            // Not replaced for a call in a branch, loop or block: it may never run.
                            let new_elem = if certain { mapped } else { union_of((**elem).clone(), mapped) };
                            bindings.insert(name, Ty::Array { elem: std::sync::Arc::new(new_elem) });
                        }
                    }
                    // Nil-seeded scalar refinement — the `size = nil` …
                    // `size = v` pair, where the write is usually nested
                    // in a block and so invisible to this statement walk.
                    // Subtree-wide for the same reason `collect_array_
                    // pushes` is. Each observed write unions into the
                    // seed's running type and retro-stamps the seed
                    // (Assign + literal), so the decl, the binding and
                    // every later `.nil?` read all resolve to the same
                    // `Union[Nil, T]` instead of the seed's bare `Nil`.
                    if !nil_seed.is_empty() {
                        let mut writes: Vec<(Symbol, Ty)> = Vec::new();
                        collect_local_assignment_tys(&exprs[i], &mut writes);
                        let mut widened: Vec<(Symbol, Ty)> = Vec::new();
                        for (name, ty) in writes {
                            let Some((si, acc)) = nil_seed.get(&name) else {
                                continue;
                            };
                            let (si, merged) = (*si, union_of(acc.clone(), ty));
                            if &merged == acc {
                                continue;
                            }
                            nil_seed.insert(name.clone(), (si, merged.clone()));
                            local_ctx
                                .local_bindings
                                .insert(name.clone(), merged.clone());
                            let seed = &mut exprs[si];
                            if let ExprNode::Assign { value, .. } = &mut *seed.node {
                                value.ty = Some(merged.clone());
                            }
                            seed.ty = Some(merged.clone());
                            widened.push((name.clone(), merged));
                        }
                        // Not left as first typed: a read earlier in the same loop body (`if prev … prev = x`) saw the bare nil seed, and a body typed only once (a view) keeps that.
                        // Not against the context after the statement either: its other writes would reach reads that precede them.
                        if !widened.is_empty() && si_is_not(i, &nil_seed) {
                            if let Some(mut retype) = entry_ctx {
                                for (name, ty) in widened {
                                    retype.pred_aliases.clear_reader_narrowed(&name);
                                    if track_aliases {
                                        retype.pred_aliases.invalidate_local(&name);
                                    }
                                    retype.local_bindings.insert(name, ty);
                                }
                                let first = match &*exprs[i].node {
                                    ExprNode::Assign { target: LValue::Var { .. }, value } => value.ty.clone(),
                                    _ => None,
                                };
                                last = self.analyze_expr(&mut exprs[i], &retype);
                                if unseen_or_assign {
                                    exprs[i].ty = Some(unknown());
                                    last = unknown();
                                }
                                // Not the binding the first typing exported: `values = xs.map { … prev … }` now answers the widened element.
                                // Not over a refinement either: an accumulator scan may already have narrowed the binding past the first typing.
                                if let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &*exprs[i].node {
                                    if let Some(ty) = value.ty.clone().filter(|t| !t.is_open()) {
                                        if !nil_seed.contains_key(name) && local_ctx.local_bindings.get(name) == first.as_ref() {
                                            local_ctx.local_bindings.insert(name.clone(), ty);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    let e = &exprs[i];
                    // A conditional/loop whose CONDITION assigns a local
                    // (`if !(story = find) || story.gone?`, `while (line =
                    // gets)`) binds that local for the statements that
                    // FOLLOW the construct: the condition always
                    // evaluates, so the assignment ran regardless of which
                    // branch/iteration executed. The If/While handlers
                    // thread these into their own branches only — without
                    // this the pervasive find-or-return guard idiom leaves
                    // the local `Var` for every later read (and its
                    // `.build`/attribute cascade). Threaded BEFORE the
                    // diverging-then narrowing below so that block can
                    // further tighten the now-bound local to non-nil on
                    // the fall-through path. A Var/Bottom RHS is skipped so
                    // a good prior binding isn't clobbered, and so is a name
                    // [`flow_locals`] already joined: its answer includes the
                    // branches' own writes and what the condition proved.
                    if let ExprNode::If { cond, .. } | ExprNode::While { cond, .. } =
                        &*e.node
                    {
                        let mut cond_assigns: HashMap<Symbol, Ty> = HashMap::default();
                        collect_var_assignments_into(cond, &mut cond_assigns);
                        for (name, ty) in cond_assigns {
                            if ty.is_open() || flow_exported.contains(&name) {
                                continue;
                            }
                            local_ctx.pred_aliases.clear_reader_narrowed(&name);
                            local_ctx.local_bindings.insert(name, ty);
                        }
                    }
                    if let Some(saved) = saved_deferred {
                        local_ctx.pred_aliases.restore_deferred(saved);
                    }
                    // Diverging-then narrowing: `raise X if m.nil?` —
                    // when the then-branch always diverges (Bottom),
                    // control proceeds only via the else, so the
                    // negated narrowing applies to subsequent stmts.
                    // The TypeScript flow-narrowing analog Crystal
                    // gets natively; this gives the body-typer the
                    // same per-statement type tightening so the
                    // emitter can dispatch on the narrowed type.
                    if let ExprNode::If { cond, then_branch, else_branch } = &*e.node {
                        let then_diverges = matches!(then_branch.ty.as_ref(), Some(Ty::Bottom));
                        let else_empty = match &*else_branch.node {
                            ExprNode::Lit { value: crate::expr::Literal::Nil } => true,
                            ExprNode::Seq { exprs } => exprs.is_empty(),
                            _ => false,
                        };
                        let then_empty = match &*then_branch.node {
                            ExprNode::Lit { value: crate::expr::Literal::Nil } => true,
                            ExprNode::Seq { exprs } => exprs.is_empty(),
                            _ => false,
                        };
                        let else_diverges = matches!(else_branch.ty.as_ref(), Some(Ty::Bottom));
                        if (then_diverges && else_empty) || (else_diverges && then_empty) {
                            let guard_aliases = if track_aliases && !pre_stmt_aliases.aliases_is_empty() {
                                let mut ga = pre_stmt_aliases.clone();
                                ga.after_expr(cond);
                                Some(ga)
                            } else {
                                None
                            };
                            let pred = {
                                let reader = |n: &Symbol| self.self_attribute_ty(n, &local_ctx);
                                let is_local = |n: &Symbol| local_ctx.is_real_local(n);
                                let pred_alias = |n: &Symbol| {
                                    guard_aliases.as_ref().and_then(|ga| ga.resolve(n))
                                };
                                let probe = narrowing::Probe {
                                    reader: &reader,
                                    member: &|_, _| None,
                                    is_local: &is_local,
                                    pred_alias: &pred_alias,
                                    class_side: local_ctx.class_side,
                                };
                                narrowing::extract_narrowing_with(cond, &probe)
                            };
                            if then_diverges && else_empty {
                                if let Some(pred) = &pred {
                                    local_ctx = narrowing::apply_narrowing(&local_ctx, pred, false, self.classes());
                                }
                                self.narrow_class_object_readers(cond, false, &mut local_ctx);
                                self.untype_answering_locals(cond, false, &mut local_ctx);
                            }
                            if else_diverges && then_empty {
                                if let Some(pred) = &pred {
                                    local_ctx = narrowing::apply_narrowing(&local_ctx, pred, true, self.classes());
                                }
                                self.narrow_class_object_readers(cond, true, &mut local_ctx);
                                self.untype_answering_locals(cond, true, &mut local_ctx);
                            }
                        }
                    }
                    if track_aliases {
                        if let (ExprNode::Assign { .. }, Some(before_names)) =
                            (&*exprs[i].node, pre_stmt_binding_names.as_ref())
                        {
                            self.record_pred_alias_assign(
                                &exprs[i],
                                &pre_stmt_aliases,
                                before_names,
                                &mut local_ctx,
                            );
                        } else {
                            local_ctx.pred_aliases.after_expr(&exprs[i]);
                        }
                    }
                }
                if !added_dynamic_consts.is_empty() {
                    let mut set = self.dynamically_loaded_constants.borrow_mut();
                    for name in added_dynamic_consts {
                        set.remove(&name);
                    }
                }
                last
            }

            ExprNode::Assign { target, value } => {
                // Pre-propagate expected type into empty-container
                // literals: `@params = {}` where `@params : Hash[K, V]`
                // should type the empty Hash as `Hash<K, V>` rather
                // than `Hash<Var, Var>`. Without this, the strict
                // Crystal emit's `{} of K => V` default falls back to
                // `String => String` and trips against the declared
                // property type. Only fires for empty literals — non-
                // empty container literals already infer from their
                // contents.
                if let LValue::Ivar { name } = target {
                    if let Some(expected) = ctx.ivar_bindings.get(name).cloned() {
                        propagate_expected_to_empty_container(value, &expected);
                    }
                }
                let track_aliases = self.track_pred_aliases.get() == Some(true);
                let value_ctx_owned = match target {
                    LValue::Var { name, .. } => {
                        with_aliases(ctx, track_aliases, |pa| pa.add_deferred_write(name))
                    }
                    _ => None,
                };
                let value_ty = self.analyze_expr(value, value_ctx_owned.as_ref().unwrap_or(ctx));
                if matches!(target, LValue::Attr { .. } | LValue::Index { .. }) {
                    let target_ctx_owned = track_aliases
                        .then(|| {
                            let mut vw = narrowing::WriteSummary::default();
                            narrowing::collect_local_writes(value, &mut vw);
                            with_deferred_writes(ctx, true, &vw)
                        })
                        .flatten();
                    let target_ctx = target_ctx_owned.as_ref().unwrap_or(ctx);
                    if let LValue::Attr { recv, .. } = target {
                        self.analyze_receiver(recv, target_ctx);
                    }
                    if let LValue::Index { recv, index } = target {
                        self.analyze_receiver(recv, target_ctx);
                        self.analyze_expr(index, target_ctx);
                    }
                }
                value_ty
            }

            ExprNode::OpAssign { target, op, value } => {
                // Same recursion shape as Assign: walk target's child
                // Exprs + walk value. Short-circuit-aware type
                // narrowing (suppressing the union-widen on `||=` when
                // the target is already non-Option) is a follow-on;
                // most operators still use the right operand as a fallback.
                let child_ctx_owned = match target {
                    LValue::Var { name, .. } => with_aliases(
                        ctx,
                        self.track_pred_aliases.get() == Some(true),
                        |pa| pa.add_deferred_write(name),
                    ),
                    _ => None,
                };
                let child_ctx = child_ctx_owned.as_ref().unwrap_or(ctx);
                let value_ty = self.analyze_expr(value, child_ctx);
                // A Float counter remains Float after e.g. n -= 1. Its
                // binding must survive the loop even with an Integer step.
                if let LValue::Var { name, .. } = &*target
                    && matches!(value_ty, Ty::Int)
                    && matches!(op.binary_op(), Some("+" | "-" | "*" | "/"))
                    && matches!(ctx.local_bindings.get(name), Some(Ty::Float))
                {
                    return Ty::Float;
                }
                // `@x ||= {}` answers `@x` whenever it is set, so it is the
                // slot's container, as `x || {}` is (the BoolOp arm): a
                // memoizing reader `def _kinds = @kinds ||= {}` reads the
                // hash its `[]=` writes typed. The literal keeps its own
                // pending type: stamped with the slot's, the ivar harvest
                // would read last round's slot back as a write to it.
                if let (LValue::Ivar { name }, crate::expr::OpAssignOp::OrOr) = (&*target, &*op)
                    && let Some(slot) = ctx.ivar_bindings.get(name)
                {
                    let peeled = narrowing::remove_nil(slot);
                    let adopts = match (&*value.node, &peeled) {
                        (ExprNode::Array { elements, .. }, Ty::Array { .. }) => elements.is_empty(),
                        (ExprNode::Hash { entries, .. }, Ty::Hash { .. }) => entries.is_empty(),
                        _ => false,
                    };
                    if adopts && !peeled.mentions_unknown() {
                        return peeled;
                    }
                }
                if let LValue::Attr { recv, .. } = target {
                    self.analyze_receiver(recv, child_ctx);
                }
                if let LValue::Index { recv, index } = target {
                    self.analyze_receiver(recv, child_ctx);
                    self.analyze_expr(index, child_ctx);
                }
                value_ty
            }

            ExprNode::Yield { args } => {
                for a in args.iter_mut() { self.analyze_expr(a, ctx); }
                // In a view/layout, `yield` renders content → a String (the
                // lowering turns it into the `body` String param / a
                // `ViewHelpers.get_slot` String call). Elsewhere the block's
                // return type isn't tracked through the method's signature
                // today (would require generics — `def f<T> { () -> T } -> ...`),
                // so type as Untyped: the call site signed for an opaque block
                // return, and propagating Untyped lets downstream dispatch
                // resolve cleanly instead of bottoming out at Var.
                if ctx.in_view { Ty::Str } else { Ty::Untyped }
            }

            ExprNode::Raise { value } => {
                self.analyze_expr(value, ctx);
                // `raise` diverges — control transfers up the stack,
                // the expression produces no value. `Ty::Bottom`
                // drops out of unions so `if cond then raise else x
                // end` types as `typeof(x)`.
                Ty::Bottom
            }

            ExprNode::Next { value } | ExprNode::Break { value } => {
                if let Some(v) = value { self.analyze_expr(v, ctx); }
                // `next` / `break` are divergent at the source position
                // — `next` skips to the next iteration, `break` exits
                // the enclosing iterator. `Bottom` drops out of joins
                // so `if cond then next else x end` types cleanly as
                // `typeof(x)`.
                Ty::Bottom
            }

            ExprNode::Retry | ExprNode::Redo => {
                // `retry` re-runs the enclosing begin/rescue; `redo`
                // re-runs the current loop/block iteration. Both carry no
                // value and divert control, so they type as `Bottom` and
                // drop out of joins just like `next` / `break`.
                Ty::Bottom
            }

            ExprNode::ForwardArgs | ExprNode::ForwardKeywords => Ty::Untyped,
            ExprNode::ForwardKeywordsWithPairs { entries } => {
                for (key, value) in entries.iter_mut() {
                    self.analyze_expr(key, ctx);
                    self.analyze_expr(value, ctx);
                }
                Ty::Untyped
            }

            ExprNode::Splat { value } | ExprNode::KeywordSplat { value } => {
                // Splat propagates the inner expression's type
                // unchanged; the splat itself is a structural marker
                // for the surrounding Send/Array, not a transform.
                // The Send's argument-typing logic decides whether
                // the splatted Array's element type satisfies the
                // formal parameter's variadic/rest signature.
                self.analyze_expr(value, ctx)
            }

            ExprNode::MultiAssign { targets, value } => {
                let has_var_target = targets.iter().any(|t| matches!(t, LValue::Var { .. }));
                let child_ctx_owned = with_aliases(
                    ctx,
                    self.track_pred_aliases.get() == Some(true) && has_var_target,
                    |pa| {
                        for t in targets.iter() {
                            if let LValue::Var { name, .. } = t {
                                pa.add_deferred_write(name);
                            }
                        }
                    },
                );
                let child_ctx = child_ctx_owned.as_ref().unwrap_or(ctx);
                self.analyze_expr(value, child_ctx);
                for target in targets.iter_mut() {
                    if let LValue::Attr { recv, .. } = target {
                        self.analyze_receiver(recv, child_ctx);
                    }
                    if let LValue::Index { recv, index } = target {
                        self.analyze_receiver(recv, child_ctx);
                        self.analyze_expr(index, child_ctx);
                    }
                }
                value.ty.clone().unwrap_or_else(unknown)
            }

            ExprNode::While { cond, body, .. } => {
                // Both the test and the body may observe an earlier iteration's writes.
                let mut repeated = ctx.clone();
                widen_mutated_tuples(cond, &mut repeated, &mut Vec::new());
                widen_mutated_tuples(body, &mut repeated, &mut Vec::new());
                if self.track_pred_aliases.get() == Some(true) {
                    let mut loop_writes = narrowing::WriteSummary::default();
                    narrowing::collect_local_writes(cond, &mut loop_writes);
                    narrowing::collect_local_writes(body, &mut loop_writes);
                    repeated.pred_aliases.after_writes(&loop_writes);
                    repeated.pred_aliases.merge_deferred(&loop_writes);
                }
                self.analyze_expr(cond, &repeated);
                self.analyze_expr(body, &repeated);
                Ty::Nil
            }

            ExprNode::Range { begin, end, .. } => {
                let begin_ty = begin.as_mut().map(|b| self.analyze_expr(b, ctx));
                let end_ty = end.as_mut().map(|e| self.analyze_expr(e, ctx));
                // Type as Class { Range } parameterized by the
                // bound's element type. Both endpoints share a type
                // in well-formed Ruby (`1..10`, `"a".."z"`); when
                // either endpoint is missing (`1..` / `..10`), use
                // the available one. Falls back to Untyped if neither
                // endpoint is known — a beginless+endless range has
                // no element-type signal.
                let elem = begin_ty
                    .or(end_ty)
                    .unwrap_or(Ty::Untyped);
                Ty::Class {
                    id: ClassId(Symbol::from("Range")),
                    args: vec![elem].into(),
                }
            }
            ExprNode::Cast { value, target_ty } => {
                // Visit the value so its inner sub-exprs get typed,
                // then return the explicit cast target — that's the
                // whole point of Cast: assert this expression has
                // `target_ty` regardless of what the value's flow
                // type computed to.
                let _ = self.analyze_expr(value, ctx);
                // A class named inside a namespace means the lexically
                // nearest one (`Capabilities::Charge` in
                // `Billing::Capability` is
                // `Billing::Capabilities::Charge`). Also lower Tapioca's
                // per-model relation types (`Model::PrivateRelation`, …)
                // into `Ty::Relation { of: Model }` and flattened concern
                // `Concern::ClassMethods` into `Class[Concern]`.
                let scope = match ctx.lexical_self.as_ref().or(ctx.self_ty.as_ref()) {
                    Some(Ty::Class { id, args }) if id.0.as_str() == "Class" && args.len() == 1 => match &args[0] {
                        Ty::Class { id, .. } => Some(id.0.as_str()),
                        _ => None,
                    },
                    Some(Ty::Class { id, .. }) => Some(id.0.as_str()),
                    _ => None,
                };
                let resolved = resolve_declared_type(target_ty, scope, self.classes);
                let missing = std::cell::RefCell::new(Vec::new());
                // Lowerers also synthesize casts whose identities were proven
                // against the full app before a reduced view/runtime registry
                // retypes them. Resolve source declarations at their boundary.
                if expr.decisions & crate::expr::SOURCE_TYPE_ASCRIPTION != 0 {
                    resolved.map_class_ids(&|id| {
                        let trimmed = id.0.as_str().trim_start_matches("::");
                        if !self.classes.contains_key(id)
                            && !RUBY_TOP_LEVEL.contains(&trimmed)
                            && !RUBY_CORE_DECLARED_TYPES.contains(&trimmed)
                            && !self.const_resolver.as_ref().is_some_and(|r| r.has_source_namespace(trimmed))
                        {
                            missing.borrow_mut().push(id.0.as_str().to_owned());
                        }
                        id.clone()
                    });
                }
                let missing = missing.into_inner();
                if !missing.is_empty() {
                    expr.set_diagnostic(Some(crate::diagnostic::DiagnosticKind::Unsupported {
                        target: None,
                        construct: Symbol::from("declared type"),
                        detail: format!("{} has no indexed declaration or modeled dependency", missing.join(", ")),
                    }));
                } else if matches!(&expr.diagnostic(), Some(crate::diagnostic::DiagnosticKind::Unsupported { construct, .. }) if construct.as_str() == "declared type") {
                    expr.set_diagnostic(None);
                }
                resolved
            }
        }
    }

}

/// Conditional writes, block writes and parameter rebinding invalidate identity.
fn forget_class_object_writes(expr: &Expr, ctx: &mut Ctx) {
    let mut names = Vec::new();
    rebound_names(expr, &mut names);
    for name in names { ctx.class_objects.remove(&name); ctx.query_class_objects.remove(&name); }
    expr.node.for_each_child(&mut |child| forget_class_object_writes(child, ctx));
}

/// The locals one node binds: assignments, parameters, `let`, pattern
/// and rescue bindings.
pub(crate) fn rebound_names(expr: &Expr, names: &mut Vec<Symbol>) {
    match &*expr.node {
        ExprNode::Assign { target: LValue::Var { name, .. }, .. }
        | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => names.push(name.clone()),
        ExprNode::MultiAssign { targets, .. } => {
            for target in targets {
                if let LValue::Var { name, .. } = target { names.push(name.clone()); }
            }
        }
        ExprNode::Lambda { params, rest_param, extra_params, block_param, .. } => {
            names.extend(params.iter().cloned());
            names.extend(rest_param.iter().cloned());
            names.extend(extra_params.iter().map(|p| p.name.clone()));
            names.extend(block_param.iter().cloned());
        }
        ExprNode::Let { name, .. } => names.push(name.clone()),
        ExprNode::CaseMatch { arms, .. } => {
            for arm in arms { arm.pattern.bound_names(names); }
        }
        ExprNode::MatchRequired { pattern, .. } | ExprNode::MatchPredicate { pattern, .. } => pattern.bound_names(names),
        ExprNode::BeginRescue { rescues, .. } => {
            for rescue in rescues { names.extend(rescue.binding.iter().cloned()); }
        }
        _ => {}
    }
}

// Literal / primitive types ---------------------------------------------

pub(super) fn lit_ty(lit: &Literal) -> Ty {
    match lit {
        Literal::Nil => Ty::Nil,
        Literal::Bool { .. } => Ty::Bool,
        Literal::Int { .. } => Ty::Int,
        Literal::Float { .. } => Ty::Float,
        Literal::Str { .. } => Ty::Str,
        Literal::Sym { .. } => Ty::Sym,
        // A regex literal is a `Regexp`, and saying so is not a
        // refinement — it is the difference between `/Android/` being a
        // known object and being a gradual hole. Every `match?(/x/)` in
        // `runtime/ruby/` passed an untyped argument until now, and
        // `runtime/ruby/` prices every target.
        //
        // `Regexp` is the same kind of name `Time` is: the class exists
        // in the registry (`stdlib`), so a call ON the literal resolves
        // through the ordinary class walk rather than through a
        // per-literal table.
        Literal::Regex { .. } => {
            Ty::Class { id: ClassId(Symbol::from("Regexp")), args: vec![].into() }
        }
    }
}

/// The class path as written, joined with `::`.
fn collect_dynamically_loaded_consts(
    stmt: &Expr,
    active: &std::cell::RefCell<crate::det::HashSet<String>>,
    added: &mut Vec<String>,
) {
    fn has_load(e: &Expr) -> bool {
        match &*e.node {
            ExprNode::Send { recv: None, method, args, .. }
                if method.as_str() == "load" && !args.is_empty() =>
            {
                return true;
            }
            ExprNode::Send { recv: Some(r), method, args, .. }
                if method.as_str() == "load"
                    && !args.is_empty()
                    && matches!(&*r.node, ExprNode::Const { path } if path.iter().filter(|s| !s.as_str().is_empty()).map(|s| s.as_str()).eq(["Kernel"])) =>
            {
                return true;
            }
            _ => {}
        }
        let mut found = false;
        e.node.for_each_child(&mut |c| found |= has_load(c));
        found
    }
    fn collect_defined_consts(e: &Expr, out: &mut Vec<String>) {
        if let ExprNode::Defined { operand } = &*e.node
            && let ExprNode::Const { path } = &*operand.node
        {
            out.push(written_class_id(path).0.as_str().to_string());
            return;
        }
        e.node.for_each_child(&mut |c| collect_defined_consts(c, out));
    }
    if let ExprNode::If { cond, then_branch, else_branch } = &*stmt.node
        && (has_load(then_branch) || has_load(else_branch))
    {
        let mut names = Vec::new();
        collect_defined_consts(cond, &mut names);
        if !names.is_empty() {
            let mut set = active.borrow_mut();
            for name in names {
                if set.insert(name.clone()) {
                    added.push(name);
                }
            }
        }
    }
}

fn written_class_id(path: &[Symbol]) -> ClassId {
    if let [name] = path {
        return ClassId(name.clone());
    }
    let mut name = String::new();
    for part in path {
        if !name.is_empty() {
            name.push_str("::");
        }
        name.push_str(part.as_str());
    }
    ClassId(Symbol::from(name))
}

/// What `*value` adds to an array literal's elements: an array's or a
/// tuple's elements, a hash's pairs, nothing for `nil`. Ruby `to_a`s any
/// other value; one with no modeled element is kept as the one element
/// `[*object]` gives for an object that is not a collection.
fn splat_elements(ty: Ty) -> Option<Ty> {
    match ty {
        Ty::Nil => None,
        Ty::Tuple { elems } => elems.into_iter().reduce(union_of),
        Ty::Hash { key, value } => Some(Ty::Tuple {
            elems: vec![
                std::sync::Arc::unwrap_or_clone(key),
                std::sync::Arc::unwrap_or_clone(value),
            ]
            .into(),
        }),
        Ty::Union { variants } => variants.into_iter().filter_map(splat_elements).reduce(union_of),
        Ty::Class { ref id, ref args } if id.0.as_str() == "Range" && !args.is_empty() => Some(args[0].clone()),
        other => Some(other.collection_elem().unwrap_or(other)),
    }
}

/// Rubydex can resolve a relative path to a name with a lexical prefix:
/// `RateCalculator` inside `module PriceSupport` is
/// `PriceSupport::RateCalculator`. Ingest copies a concern's methods
/// into each class that includes it, and an emitter can nest a
/// declaration in another way. Thus the IR keeps the qualified path,
/// which names the same class from every lexical scope. A rooted path
/// (`::A`) already names its class. A path that the resolved name does
/// not end with (a constant alias) stays as written.
fn qualify_resolved_path(path: &mut Vec<Symbol>, resolved: &ClassId) {
    if path.first().is_none_or(|head| head.as_str().starts_with("::")) {
        return;
    }
    let mut prefix = resolved.0.as_str();
    for segment in path.iter().rev() {
        let Some(rest) = prefix
            .strip_suffix(segment.as_str())
            .and_then(|rest| rest.strip_suffix("::"))
        else {
            return;
        };
        prefix = rest;
    }
    if !prefix.is_empty() {
        *path = resolved.0.as_str().split("::").map(Symbol::from).collect();
    }
}

/// The element type of `Kernel#Array(arg)`: an Array stays itself, nil
/// is empty, anything else is wrapped. None when the argument is not
/// known well enough to say (a Hash becomes pairs; not modeled).
fn kernel_array_elem(arg: &Ty) -> Option<Ty> {
    match arg {
        Ty::Array { elem } => Some((**elem).clone()),
        Ty::Tuple { elems } => Some(elems.iter().cloned().reduce(union_of).unwrap_or(Ty::Bottom)),
        // `to_a` of a relation is its records; of a range, its elements.
        Ty::Relation { of } => Some(Ty::Class { id: of.clone(), args: vec![].into() }),
        Ty::Class { id, args } if id.0.as_str() == "Range" => args.first().cloned(),
        Ty::Nil => Some(Ty::Bottom),
        Ty::Union { variants } => variants
            .iter()
            .map(kernel_array_elem)
            .collect::<Option<Vec<_>>>()
            .map(|elems| elems.into_iter().reduce(union_of).unwrap_or(Ty::Bottom)),
        // Any other class may answer `to_ary`/`to_a` (a Struct, a Set,
        // anything Enumerable), which `Array()` then unpacks.
        Ty::Var { .. } | Ty::Untyped | Ty::Hash { .. } | Ty::Record { .. } | Ty::Class { .. } => None,
        scalar => Some(scalar.clone()),
    }
}

/// A refined seed's stamp with the unresolved (`Var`) arms of its unions dropped: what an earlier round's
/// not-yet-typed ivar contributed, which this pass's writes join back if they still hold it.
/// With `untyped` too, the `Untyped` arms: an ivar a parameter writes reads untyped before its call sites are read,
/// and the write that took it joins again this pass.
fn without_unknown_arms(t: &Ty, untyped: bool) -> Ty {
    let drop = |v: &Ty| matches!(v, Ty::Var { .. }) || (untyped && matches!(v, Ty::Untyped));
    match t {
        Ty::Hash { key, value } => Ty::Hash { key: std::sync::Arc::new(without_unknown_arms(key, untyped)), value: std::sync::Arc::new(without_unknown_arms(value, untyped)) },
        Ty::Array { elem } => Ty::Array { elem: std::sync::Arc::new(without_unknown_arms(elem, untyped)) },
        t if untyped && matches!(t, Ty::Untyped) => unknown(),
        Ty::Union { variants } => {
            let mut kept: Vec<Ty> = variants.iter().filter(|v| !drop(v)).map(|v| without_unknown_arms(v, untyped)).collect();
            match kept.len() {
                0 => unknown(),
                1 => kept.pop().expect("one"),
                _ => Ty::Union { variants: kept.into() },
            }
        }
        _ => t.clone(),
    }
}

/// Whether a block or loop in `e` both writes into `name` and reads it: a read there may see a write an earlier
/// iteration made after it.
fn read_in_repeated(e: &Expr, name: &Symbol) -> bool {
    fn is_name(e: &Expr, name: &Symbol) -> bool {
        matches!(&*e.node, ExprNode::Var { name: n, .. } | ExprNode::Ivar { name: n } if n == name)
    }
    fn writes(e: &Expr, name: &Symbol) -> bool {
        let here = match &*e.node {
            ExprNode::Assign { target: LValue::Index { recv, .. }, .. } | ExprNode::OpAssign { target: LValue::Index { recv, .. }, .. } => is_name(recv, name),
            ExprNode::Send { recv: Some(r), method, .. } => {
                is_name(r, name) && matches!(method.as_str(), "<<" | crate::emit::shared::core_calls::APPEND_VALUE | "push" | "append" | "unshift" | "prepend" | "concat" | "[]=" | "store" | "merge!" | "update" | "insert")
            }
            _ => false,
        };
        if here {
            return true;
        }
        let mut found = false;
        e.node.for_each_child(&mut |c| {
            if !found && writes(c, name) {
                found = true;
            }
        });
        found
    }
    // Not a mutating call's receiver (`items << x`): pushing does not observe what an earlier iteration pushed.
    fn reads(e: &Expr, name: &Symbol) -> bool {
        if let ExprNode::Send { recv: Some(r), method, args, block, .. } = &*e.node
            && is_name(r, name)
            && matches!(method.as_str(), "<<" | crate::emit::shared::core_calls::APPEND_VALUE | "push" | "append" | "unshift" | "prepend" | "concat" | "[]=" | "store" | "merge!" | "update" | "insert")
        {
            return args.iter().any(|a| reads(a, name)) || block.as_ref().is_some_and(|b| reads(b, name));
        }
        if let ExprNode::Assign { target: LValue::Index { recv, index }, value } = &*e.node
            && is_name(recv, name)
        {
            return reads(index, name) || reads(value, name);
        }
        if is_name(e, name) {
            return true;
        }
        let mut found = false;
        e.node.for_each_child(&mut |c| {
            if !found && reads(c, name) {
                found = true;
            }
        });
        found
    }
    if matches!(&*e.node, ExprNode::Lambda { .. } | ExprNode::While { .. }) && writes(e, name) && reads(e, name) {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| {
        if !found && read_in_repeated(c, name) {
            found = true;
        }
    });
    found
}

pub(super) fn unknown() -> Ty {
    Ty::Var { var: TyVar(0) }
}

fn lambda_call_evidence(
    exprs: &[Expr],
    stmt: usize,
    lambdas: &HashMap<Symbol, lambda_local::Stored>,
    name: &Symbol,
) -> Vec<lambda_local::Evidence> {
    let mut evidence = lambda_local::calls_in(&exprs[stmt], name);
    for (other, stored) in lambdas {
        if other == name || stored.index == stmt {
            continue;
        }
        evidence.extend(lambda_local::calls_in(&exprs[stored.index], name));
    }
    evidence
}

/// Stamp the expected type onto an empty Hash/Array literal so the
/// body-typer's normal inference (which would otherwise leave the
/// inner type as `Var`) carries the surrounding context. Used by
/// `Assign` to forward an ivar/var's declared type into a bare `{}`
/// or `[]` RHS — strict targets need the concrete shape (Crystal's
/// `{} of K => V`, TS's `Record<string, V>`) and `Var` doesn't
/// render. Non-empty literals are left alone; their inferred element
/// types already drive the result.
///
/// `expected` may arrive as `T | Nil` because pass-B reseeded ivars
/// union the assignment type with Nil to model first-read-before-
/// initialize; peel that wrapper before matching the container shape.
fn propagate_expected_to_empty_container(value: &mut Expr, expected: &Ty) {
    let peeled = expected.peel_nilable();
    match &mut *value.node {
        ExprNode::Hash { entries, .. } if entries.is_empty() => {
            if matches!(peeled, Ty::Hash { .. }) {
                value.ty = Some(peeled.clone());
            }
        }
        ExprNode::Array { elements, .. } if elements.is_empty() => {
            if matches!(peeled, Ty::Array { .. }) {
                value.ty = Some(peeled.clone());
            }
        }
        _ => {}
    }
}

/// Stamp a method's declared `Hash[K, V]` / `Array[E]` return onto
/// bare empty `{}` / `[]` literals on every value-producing return
/// path (sequence tail, `If`/`Case` arms, `return {}`) whose typer-set
/// type is still uninformative (`Var`/`Untyped`).
///
/// Mirrors the Assign-side [`propagate_expected_to_empty_container`]:
/// without this, `def default_url_options; {}; end` typed
/// `-> Hash[Symbol, String]` keeps `Hash<Var, Var>` on the literal,
/// and Crystal emit's empty-hash default (`{} of String => String`)
/// clashes with the annotated return. Call before body-typing when
/// the RBS/`signature` return is known (see `runtime_src`).
pub fn stamp_expected_on_empty_return_tail(body: &mut Expr, expected: &Ty) {
    let peeled = expected.peel_nilable();
    if !matches!(peeled, Ty::Hash { .. } | Ty::Array { .. }) {
        return;
    }
    stamp_empty_return_tail(body, peeled);
}

/// Value-position walk: stamp empty containers that are themselves
/// the method result, and recurse into control-flow that yields a
/// value. Non-tail statements only contribute via explicit `return`.
fn stamp_empty_return_tail(expr: &mut Expr, expected: &Ty) {
    match &mut *expr.node {
        ExprNode::Seq { exprs } if !exprs.is_empty() => {
            let last = exprs.len() - 1;
            for (i, e) in exprs.iter_mut().enumerate() {
                if i == last {
                    stamp_empty_return_tail(e, expected);
                } else {
                    stamp_returns_in_stmts(e, expected);
                }
            }
        }
        ExprNode::Return { value } => stamp_empty_return_tail(value, expected),
        ExprNode::If {
            then_branch,
            else_branch,
            ..
        } => {
            stamp_empty_return_tail(then_branch, expected);
            stamp_empty_return_tail(else_branch, expected);
        }
        ExprNode::Case { arms, .. } => {
            for arm in arms.iter_mut() {
                stamp_empty_return_tail(&mut arm.body, expected);
            }
        }
        ExprNode::CaseMatch {
            arms, else_body, ..
        } => {
            for arm in arms.iter_mut() {
                stamp_empty_return_tail(&mut arm.body, expected);
            }
            if let Some(eb) = else_body {
                stamp_empty_return_tail(eb, expected);
            }
        }
        ExprNode::BeginRescue {
            body,
            rescues,
            else_branch,
            ensure,
            ..
        } => {
            stamp_empty_return_tail(body, expected);
            for clause in rescues.iter_mut() {
                stamp_empty_return_tail(&mut clause.body, expected);
            }
            if let Some(eb) = else_branch {
                stamp_empty_return_tail(eb, expected);
            }
            if let Some(ens) = ensure {
                stamp_returns_in_stmts(ens, expected);
            }
        }
        ExprNode::RescueModifier { expr, fallback } => {
            stamp_empty_return_tail(expr, expected);
            stamp_empty_return_tail(fallback, expected);
        }
        // Loops / attached blocks are not value tails, but `return {}`
        // inside them exits the enclosing method (Ruby) — except
        // `lambda` / `define_method` blocks (same carve-out as
        // `collect_return_types`).
        ExprNode::While { body, .. } => stamp_returns_in_stmts(body, expected),
        ExprNode::Send {
            method,
            block: Some(block),
            ..
        } if !matches!(method.as_str(), "lambda" | "define_method") => {
            stamp_returns_in_attached_block(block, expected)
        }
        ExprNode::Hash { entries, .. } if entries.is_empty() => {
            if empty_container_ty_uninformative(expr) {
                expr.ty = Some(expected.clone());
            }
        }
        ExprNode::Array { elements, .. } if elements.is_empty() => {
            if empty_container_ty_uninformative(expr) {
                expr.ty = Some(expected.clone());
            }
        }
        _ => {}
    }
}

/// Statement-position walk: only chase explicit `return` (and nested
/// control flow that may contain one). A bare `{}` mid-sequence is not
/// a return value and must not be stamped.
fn stamp_returns_in_stmts(expr: &mut Expr, expected: &Ty) {
    match &mut *expr.node {
        ExprNode::Seq { exprs } => {
            for e in exprs.iter_mut() {
                stamp_returns_in_stmts(e, expected);
            }
        }
        ExprNode::Return { value } => stamp_empty_return_tail(value, expected),
        ExprNode::If {
            then_branch,
            else_branch,
            ..
        } => {
            stamp_returns_in_stmts(then_branch, expected);
            stamp_returns_in_stmts(else_branch, expected);
        }
        ExprNode::Case { arms, .. } => {
            for arm in arms.iter_mut() {
                stamp_returns_in_stmts(&mut arm.body, expected);
            }
        }
        ExprNode::CaseMatch {
            arms, else_body, ..
        } => {
            for arm in arms.iter_mut() {
                stamp_returns_in_stmts(&mut arm.body, expected);
            }
            if let Some(eb) = else_body {
                stamp_returns_in_stmts(eb, expected);
            }
        }
        ExprNode::BeginRescue {
            body,
            rescues,
            else_branch,
            ensure,
            ..
        } => {
            stamp_returns_in_stmts(body, expected);
            for clause in rescues.iter_mut() {
                stamp_returns_in_stmts(&mut clause.body, expected);
            }
            if let Some(eb) = else_branch {
                stamp_returns_in_stmts(eb, expected);
            }
            if let Some(ens) = ensure {
                stamp_returns_in_stmts(ens, expected);
            }
        }
        ExprNode::RescueModifier { expr, fallback } => {
            stamp_returns_in_stmts(expr, expected);
            stamp_returns_in_stmts(fallback, expected);
        }
        ExprNode::While { body, .. } => stamp_returns_in_stmts(body, expected),
        ExprNode::Send {
            method,
            block: Some(block),
            ..
        } if !matches!(method.as_str(), "lambda" | "define_method") => {
            stamp_returns_in_attached_block(block, expected)
        }
        _ => {}
    }
}

/// Chase `return` inside a method-attached block (`Send.block` holding
/// a `Lambda`). Caller must already skip `lambda` / `define_method`.
/// Do not walk lambda literals passed as ordinary args — their `return`
/// exits the lambda, not the enclosing method.
fn stamp_returns_in_attached_block(block: &mut Expr, expected: &Ty) {
    if let ExprNode::Lambda { body, .. } = &mut *block.node {
        stamp_returns_in_stmts(body, expected);
    }
}

/// True when an empty container's `e.ty` carries no emit-usable shape
/// (absent, `Untyped`, `Var`, or `Hash`/`Array` whose params are open).
fn empty_container_ty_uninformative(e: &Expr) -> bool {
    match e.ty.as_ref() {
        None => true,
        Some(Ty::Untyped) | Some(Ty::Var { .. }) => true,
        Some(Ty::Hash { key, value }) => key.is_unknown() && value.is_unknown(),
        Some(Ty::Array { elem }) => elem.is_unknown(),
        _ => false,
    }
}

/// Type a single destructuring target of `a, b, ... = rhs` at
/// position `index`. Three RHS shapes carry a per-position type:
///   - `Array<T>` — every scalar target gets the element type `T`
///     (`@a, @b = list` where `list : Array<Story>`).
///   - `Tuple` — each target takes its positional element type.
///   - `Untyped` — the gradual escape flows to every target (the
///     pervasive `@x, @y = get_from_cache { ... }` /
///     `yield`-returning idiom, whose return type the analyzer can't
///     pin). Untyped reads surface as a gradual warning, not a hard
///     `ivar_unresolved` error.
/// Anything else yields `None` (no usable signal — leave the target
/// unbound rather than guess).
pub(crate) fn multiassign_target_ty(rhs: &Expr, index: usize) -> Option<Ty> {
    // Not past an element that assigns, which rebinds a later read, or a splat, which moves the slots.
    if let ExprNode::Array { elements, .. } = &*rhs.node {
        if !elements.iter().any(|e| matches!(&*e.node, ExprNode::Splat { .. }) || assigns_within(e)) {
            return Some(elements.get(index).map(|e| {
                // `flag ? Kit : Kit.new` keeps both, as the Array's own element type does.
                if let Some(ty) = matches!(&*e.node, ExprNode::If { .. } | ExprNode::BoolOp { .. } | ExprNode::Case { .. })
                    .then(|| super::Analyzer::class_object_expr_ty(e)).flatten()
                {
                    return ty;
                }
                let ty = e.ty.clone().unwrap_or_else(unknown);
                // A runtime class has a kind, but no proven named singleton.
                if matches!(&ty, Ty::Class { id, .. } if matches!(id.0.as_str(), "Class" | "Module"))
                    && !matches!(&*e.node, ExprNode::Const { .. })
                { ty } else { super::class_object_arg_ty(e, ty) }
            }).unwrap_or(Ty::Nil));
        }
    }
    multiassign_type_target_ty(&rhs.ty, index)
}

fn assigns_within(e: &Expr) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Assign { .. } | ExprNode::OpAssign { .. } | ExprNode::MultiAssign { .. });
    e.node.for_each_child(&mut |c| found = found || assigns_within(c));
    found
}

fn multiassign_type_target_ty(rhs: &Option<Ty>, index: usize) -> Option<Ty> {
    match rhs {
        Some(Ty::Array { elem }) => Some((**elem).clone()),
        // Destructuring a relation materializes it — each scalar
        // target gets the element model, same as `Array<of>`.
        Some(Ty::Relation { of }) => Some(Ty::Class { id: of.clone(), args: vec![].into() }),
        Some(Ty::Tuple { elems }) => Some(elems.get(index).cloned().unwrap_or(Ty::Nil)),
        Some(Ty::Untyped) => Some(Ty::Untyped),
        // Not splatted: a value with no `to_ary` goes whole to the first target, and the rest read nil.
        Some(ty @ (Ty::Str | Ty::Sym | Ty::Int | Ty::Float | Ty::Bool | Ty::Nil | Ty::Hash { .. })) => {
            Some(if index == 0 { ty.clone() } else { Ty::Nil })
        }
        Some(ty @ Ty::Class { id, .. }) if !splats(id.0.as_str()) => Some(if index == 0 { ty.clone() } else { Ty::Nil }),
        Some(ty @ Ty::Union { variants })
            if variants.iter().all(|v| multiassign_type_target_ty(&Some(v.clone()), 1) == Some(Ty::Nil)) =>
        {
            Some(if index == 0 { ty.clone() } else { Ty::Nil })
        }
        _ => None,
    }
}

/// The classes whose instances answer `to_ary`, which a multiple assignment splats.
fn splats(class: &str) -> bool {
    matches!(class, "Array" | "ActiveRecord::Relation" | "ActiveRecord::Result")
        || class.ends_with("::CollectionProxy")
}

/// Walk an Expr collecting every `Assign { target: LValue::Var, .. }`
/// it contains, recording `name → expr.ty`. Used to thread local
/// bindings produced by an embedded assignment (`(x = find_by(...))`)
/// from a `BoolOp::And` left-arm or `If::cond` into the subsequent
/// arm's Ctx. The Seq-statement-level handler covers the common case
/// of top-level `x = ...` statements; this covers the nested form.
///
/// Descent stops at scope-introducing nodes (`Lambda`, `Let`) so a
/// block parameter assignment doesn't leak out.
/// Collect array-accumulator pushes (`arr << x`, `arr.push/append/
/// unshift/prepend(x, …)`) anywhere in `expr`, as `(is_ivar, name,
/// element_ty)` per push whose receiver is a plain local or ivar.
/// Recurses through loop/branch bodies and blocks (via `for_each_child`)
/// so the accumulator idiom — seed `arr = []` at the top, fill it inside
/// a nested `while`/`each` — is caught. `concat` is excluded: it flattens
/// its argument, so the pushed element type isn't the argument's type.
/// A pushed arg typed `Var`/`Bottom` contributes nothing. Callers refine
/// only bindings that already exist as `Array[_]`, so an inner shadowing
/// local of the same name at worst adds imprecision, never a wrong write.
fn collect_array_pushes(expr: &Expr, out: &mut Vec<(bool, Symbol, Ty)>) {
    if let ExprNode::Send { recv: Some(recv), method, args, .. } = &*expr.node {
        if matches!(method.as_str(), "<<" | crate::emit::shared::core_calls::APPEND_VALUE | "push" | "append" | "unshift" | "prepend") {
            let slot = match &*recv.node {
                ExprNode::Ivar { name } => Some((true, name.clone())),
                ExprNode::Var { name, .. } => Some((false, name.clone())),
                _ => None,
            };
            if let Some((is_ivar, name)) = slot {
                let mut pushed: Option<Ty> = None;
                for a in args {
                    let Some(t) = super::Analyzer::class_object_return_ty(a) else { continue };
                    if t.is_open() {
                        continue;
                    }
                    pushed = Some(match pushed.take() {
                        Some(p) => union_of(p, t),
                        None => t,
                    });
                }
                if let Some(t) = pushed {
                    out.push((is_ivar, name, t));
                }
            }
        }
    }
    expr.node.for_each_child(&mut |child| collect_array_pushes(child, out));
}

// (is_ivar, name), as in the sequence's assignment targets.
type TupleSlot = (bool, Symbol);

fn tuple_slot(expr: &Expr) -> Option<TupleSlot> {
    match &*expr.node {
        ExprNode::Var { name, .. } => Some((false, name.clone())),
        ExprNode::Ivar { name } => Some((true, name.clone())),
        _ => None,
    }
}

/// A copied array shares its identity. A copied closure instead writes to
/// the captured names, even if those names have since been rebound.
enum TupleSource {
    Array,
    Closure(Vec<TupleSlot>),
}

#[derive(Clone, Default)]
pub struct TupleFlow {
    bindings: Vec<(TupleSlot, std::sync::Arc<TupleSource>)>,
}

impl TupleFlow {
    fn get(&self, slot: &TupleSlot) -> Option<&std::sync::Arc<TupleSource>> {
        self.bindings.iter().find(|(s, _)| s == slot).map(|(_, value)| value)
    }

    fn bind(&mut self, slot: &TupleSlot, source: Option<&std::sync::Arc<TupleSource>>) {
        self.bindings.retain(|(s, _)| s != slot);
        if let Some(value) = source {
            self.bindings.push((slot.clone(), value.clone()));
        }
    }

    fn source(&mut self, rhs: &Expr) -> Option<std::sync::Arc<TupleSource>> {
        if let Some(slot) = tuple_slot(rhs) {
            if let Some(value) = self.get(&slot) { return Some(value.clone()); }
            // A parameter may be read before any assignment in this scope.
            if matches!(rhs.ty.as_ref().map(Ty::peel_nilable), Some(Ty::Tuple { .. })) {
                let value = std::sync::Arc::new(TupleSource::Array);
                self.bind(&slot, Some(&value));
                return Some(value);
            }
        } else if matches!(&*rhs.node, ExprNode::Lambda { .. }) {
            let mut writes = Vec::new();
            collect_tuple_writes(rhs, self, &mut Vec::new(), &mut writes);
            if !writes.is_empty() { return Some(std::sync::Arc::new(TupleSource::Closure(writes))); }
        } else if matches!(rhs.ty.as_ref().map(Ty::peel_nilable), Some(Ty::Tuple { .. })) {
            return Some(std::sync::Arc::new(TupleSource::Array));
        }
        None
    }
}

/// Ruby tuples are arrays. A write, removal or reorder can invalidate
/// even a literal index through any name for the same array.
fn widen_mutated_tuples(expr: &Expr, ctx: &mut Ctx, shadowed: &mut Vec<Symbol>) {
    let mut writes = Vec::new();
    collect_tuple_writes(expr, &ctx.tuple_flow, shadowed, &mut writes);
    for slot in writes {
        let source = ctx.tuple_flow.get(&slot);
        let aliases = ctx.tuple_flow.bindings.iter().filter_map(|(other, value)| {
            (other != &slot && source.is_some_and(|s| std::sync::Arc::ptr_eq(s, value))).then_some(other)
        });
        for (is_ivar, name) in std::iter::once(&slot).chain(aliases) {
            let bindings = if *is_ivar { &mut ctx.ivar_bindings } else { &mut ctx.local_bindings };
            if let Some(ty) = bindings.get_mut(name) && let Ty::Tuple { elems } = ty.peel_nilable() {
                let array = send::tuple_as_array(elems);
                *ty = if matches!(ty, Ty::Union { .. }) { union_of(array, Ty::Nil) } else { array };
            }
        }
    }
}

fn collect_tuple_writes(expr: &Expr, flow: &TupleFlow, shadowed: &mut Vec<Symbol>, writes: &mut Vec<TupleSlot>) {
    let outer = shadowed.len();
    match &*expr.node {
        ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. } => {
            shadowed.extend(params.iter().chain(rest_param).chain(block_param).chain(block_locals).cloned());
            shadowed.extend(extra_params.iter().map(|p| p.name.clone()));
        }
        ExprNode::Let { name, value, body, .. } => {
            collect_tuple_writes(value, flow, shadowed, writes);
            shadowed.push(name.clone());
            collect_tuple_writes(body, flow, shadowed, writes);
            shadowed.truncate(outer);
            return;
        }
        _ => {}
    }
    let visible = |(ivar, name): &TupleSlot| *ivar || !shadowed.contains(name);
    let mut widen = |recv: &Expr| {
        if let Some(slot) = tuple_slot(recv).filter(visible) { writes.push(slot); }
    };
    match &*expr.node {
        ExprNode::MultiAssign { targets, .. } => {
            for target in targets {
                if let LValue::Index { recv, .. } = target { widen(recv); }
            }
        }
        ExprNode::Assign { target: LValue::Index { recv, .. }, .. }
        | ExprNode::OpAssign { target: LValue::Index { recv, .. }, .. } => widen(recv),
        ExprNode::Send { recv: Some(recv), method, .. }
            if matches!(method.as_str(), "call" | "[]" | "yield" | "===") && !flow.bindings.is_empty() => {
                if let Some(slot) = tuple_slot(recv).filter(visible)
                    && let Some(TupleSource::Closure(captured)) = flow.get(&slot).map(AsRef::as_ref)
                {
                    writes.extend(captured.iter().cloned());
                }
            }
        ExprNode::Send { recv: Some(recv), method, .. }
            if matches!(method.as_str(),
                "reverse!" | "rotate!" | "shuffle!" | "sort!" | "sort_by!" | "slice!"
                | "map!" | "collect!" | "compact!" | "flatten!" | "uniq!" | "select!" | "reject!" | "filter!"
                | "[]=" | "store" | "<<" | crate::emit::shared::core_calls::APPEND_VALUE
                | "push" | "append" | "concat" | "unshift" | "prepend" | "insert"
                | "replace" | "fill" | "clear" | "pop" | "shift" | "delete"
                | "delete_at" | "delete_if" | "keep_if") => widen(recv),
        _ => {}
    };
    expr.node.for_each_child(&mut |child| collect_tuple_writes(child, flow, shadowed, writes));
    shadowed.truncate(outer);
}

/// Every `flatten!` in statement `stmt` whose receiver is a plain local or
/// ivar, as `(is_ivar, name, depth, certain)`, in the order they apply.
/// `certain` only for the statement itself: a call nested in its subtree
/// may sit in a branch, loop or block. Like [`collect_array_pushes`], a
/// block parameter shadowing the name at worst widens the outer binding.
fn collect_flatten_bangs(stmt: &Expr) -> Vec<(bool, Symbol, send::FlattenDepth, bool)> {
    fn flatten_bang(expr: &Expr) -> Option<(bool, Symbol, send::FlattenDepth)> {
        let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*expr.node else {
            return None;
        };
        if method.as_str() != "flatten!" {
            return None;
        }
        let depth = send::FlattenDepth::of(args);
        match &*recv.node {
            ExprNode::Ivar { name } => Some((true, name.clone(), depth)),
            ExprNode::Var { name, .. } => Some((false, name.clone(), depth)),
            _ => None,
        }
    }
    fn nested(expr: &Expr, out: &mut Vec<(bool, Symbol, send::FlattenDepth, bool)>) {
        if let Some((is_ivar, name, depth)) = flatten_bang(expr) {
            out.push((is_ivar, name, depth, false));
        }
        expr.node.for_each_child(&mut |child| nested(child, out));
    }
    let mut out = Vec::new();
    stmt.node.for_each_child(&mut |child| nested(child, &mut out));
    if let Some((is_ivar, name, depth)) = flatten_bang(stmt) {
        out.push((is_ivar, name, depth, true));
    }
    out
}

/// Every `map!` / `collect!` in `stmt` on a plain local or ivar, as `(is_ivar, name, element_ty, certain)`.
fn collect_map_bangs(stmt: &Expr) -> Vec<(bool, Symbol, Ty, bool)> {
    fn map_bang(expr: &Expr) -> Option<(bool, Symbol, Ty)> {
        let ExprNode::Send { recv: Some(recv), method, block: Some(_), .. } = &*expr.node else { return None };
        if !matches!(method.as_str(), "map!" | "collect!") {
            return None;
        }
        let Some(Ty::Array { elem }) = &expr.ty else { return None };
        if elem.is_open() {
            return None;
        }
        match &*recv.node {
            ExprNode::Ivar { name } => Some((true, name.clone(), (**elem).clone())),
            ExprNode::Var { name, .. } => Some((false, name.clone(), (**elem).clone())),
            _ => None,
        }
    }
    fn nested(expr: &Expr, out: &mut Vec<(bool, Symbol, Ty, bool)>) {
        if let Some((is_ivar, name, elem)) = map_bang(expr) {
            out.push((is_ivar, name, elem, false));
        }
        expr.node.for_each_child(&mut |child| nested(child, out));
    }
    let mut out = Vec::new();
    stmt.node.for_each_child(&mut |child| nested(child, &mut out));
    if let Some((is_ivar, name, elem)) = map_bang(stmt) {
        // Not certain past a `break`, which leaves the elements after it as they were.
        let breaks = matches!(&*stmt.node, ExprNode::Send { block: Some(b), .. }
            if matches!(&*b.node, ExprNode::Lambda { body, .. } if bytes_block_has_escaping_break(body)));
        out.push((is_ivar, name, elem, !breaks));
    }
    out
}

/// Every container index-write in `expr`'s subtree whose receiver is a
/// plain ivar/local binding, as `(is_ivar, name, written_ty)`. Covers
/// both `h[k] = v` and `h[k] ||= v`.
///
/// A computed receiver (`a.b[k] = v`) has no binding to refine and is
/// skipped. Open written types are skipped for the same reason as in
/// [`collect_array_pushes`] — they carry nothing to union in.
impl BodyTyper<'_> {
    /// What the method `super` reaches answers: past the owner, its
    /// extended modules then its parent's class side, or its included
    /// modules (the last included first) then its parent's instances.
    fn super_return(&self, owner: &ClassId, name: &Symbol, class_side: bool) -> Option<Ty> {
        let classes = self.classes();
        let info = classes.get(owner)?;
        // `ActiveRecord::Base#reload` and `#lock!` answer `self` in Rails.
        // When a model overrides `def reload(*); ...; super; end`, keep the
        // overriding model's own class instead of widening to `ActiveRecord::Base`
        // (seeded onto included model concerns from `AR_CATALOG`) or a parent
        // model's seeded self-type.
        let preserve_model_self = |ancestor: &ClassId, ty: &Ty| -> Option<Ty> {
            let ancestor_is_catalog_seed = classes
                .get(ancestor)
                .is_none_or(|c| !c.source_instance_methods.contains(name));
            if !class_side
                && ancestor_is_catalog_seed
                && matches!(name.as_str(), "reload" | "lock!")
                && matches!(ty, Ty::Class { id, .. } if id == ancestor || id.0.as_str() == "ActiveRecord::Base")
                && self.is_model_class(Some(&Ty::Class { id: owner.clone(), args: vec![].into() }))
            {
                Some(Ty::Class { id: owner.clone(), args: vec![].into() })
            } else {
                None
            }
        };
        let modules = if class_side { &info.class_method_extensions } else { &info.includes };
        for module in modules.iter().rev() {
            if let Some(ty) = classes.get(module).and_then(|m| m.instance_methods.get(name)) {
                if let Some(self_ty) = preserve_model_self(module, ty) {
                    return Some(self_ty);
                }
                return Some(ty.clone()).filter(|t| !t.is_open());
            }
        }
        // Past its own includes, a module's `super` is the next method of the class that mixes it in: one that
        // `prepend`s it (not among its includes) answers with its own (redis's `Redis::LibIdentity#connection_prelude`).
        if info.is_module
            && !class_side
            && info.parent.is_none()
            && let Some((_, Ty::Class { id: host, .. })) = self.module_self_types.and_then(|m| m.get(owner))
            && host != owner
            && let Some(host_info) = classes.get(host)
            && !host_info.includes.contains(owner)
            && let Some(ty) = host_info.instance_methods.get(name)
        {
            return Some(ty.clone()).filter(|t| !t.is_open());
        }
        let mut parent = info.parent.clone();
        let mut seen = 0;
        while let Some(p) = parent {
            seen += 1;
            if seen > 32 {
                return None;
            }
            let pinfo = classes.get(&p)?;
            let table = if class_side { &pinfo.class_methods } else { &pinfo.instance_methods };
            if let Some(ty) = table.get(name) {
                if let Some(self_ty) = preserve_model_self(&p, ty) {
                    return Some(self_ty);
                }
                return Some(ty.clone()).filter(|t| !t.is_open());
            }
            parent = pinfo.parent.clone();
        }
        None
    }
}

fn mentions_var(ty: &Ty) -> bool {
    match ty {
        Ty::Var { .. } => true,
        Ty::Union { variants } => variants.iter().any(mentions_var),
        Ty::Array { elem } => mentions_var(elem),
        Ty::Hash { key, value } => mentions_var(key) || mentions_var(value),
        Ty::Class { args, .. } => args.iter().any(mentions_var),
        _ => false,
    }
}

/// The key types of the `memo[k] = v` writes to a block's local `memo`.
fn memo_keys(expr: &Expr, memo: &Symbol, out: &mut Vec<Ty>) {
    if let ExprNode::Send { recv: Some(r), method, args, .. } = &*expr.node
        && matches!(method.as_str(), "[]=" | "store")
        && args.len() == 2
        && matches!(&*r.node, ExprNode::Var { name, .. } if name == memo)
        && let Some(ty) = super::Analyzer::class_object_return_ty(&args[0]).filter(|t| !t.is_open())
    {
        out.push(ty);
    }
    expr.node.for_each_child(&mut |child| memo_keys(child, memo, out));
}

fn collect_hash_index_writes(expr: &Expr, out: &mut Vec<(bool, Symbol, Ty)>) {
    let write = match &*expr.node {
        ExprNode::Assign { target: LValue::Index { recv, .. }, value }
        | ExprNode::OpAssign { target: LValue::Index { recv, .. }, value, .. } => {
            super::Analyzer::class_object_return_ty(value).map(|t| (recv, t))
        }
        // `h[k] = v` reaches the analyzer as a two-arg `[]=` send, NOT
        // as an `LValue::Index` assign — the LValue shape only survives
        // for the compound `h[k] ||= v`. Matching just the LValue (as
        // this refinement originally did) therefore missed the plain
        // write, which is the form the accumulator idiom actually uses.
        ExprNode::Send { recv: Some(r), method, args, .. }
            if matches!(method.as_str(), "[]=" | "store") && args.len() == 2 =>
        {
            super::Analyzer::class_object_return_ty(&args[1]).map(|t| (r, t))
        }
        _ => None,
    };
    if let Some((recv, rhs)) = write {
        if !rhs.is_open() {
            let slot = match &*recv.node {
                ExprNode::Ivar { name } => Some((true, name.clone())),
                ExprNode::Var { name, .. } => Some((false, name.clone())),
                _ => None,
            };
            if let Some((is_ivar, name)) = slot {
                out.push((is_ivar, name, rhs));
            }
        }
    }
    expr.node.for_each_child(&mut |child| collect_hash_index_writes(child, out));
}

/// Every local-variable assignment in `expr`'s subtree that carries a
/// usable stamped type, as `(name, assigned_ty)`. The scalar counterpart
/// of [`collect_array_pushes`]: the nil-accumulator idiom writes from
/// inside a block (`opts.each { |k, v| size = v }`) while the `size =
/// nil` seed sits at the enclosing statement level, so a same-level
/// match would never see the write.
///
/// Distinct from [`collect_var_assignments_into`], which walks only the
/// condition-expression node shapes and keeps the LAST write per name;
/// this one is a full subtree walk and reports EVERY write, because the
/// caller unions them rather than overwriting.
///
/// Open types (`Var` / `Bottom`) are skipped — an unresolved write
/// carries no information to union in, and folding it would erase a
/// good type. `Untyped` is deliberately NOT skipped: it is an
/// author-signed "no constraint here", and a hash value flowing into
/// the accumulator must widen the seed rather than leave it narrow.
/// Whether statement `i` is not itself one of the nil seeds (only a later
/// statement's writes can have been typed against the seed).
fn si_is_not(i: usize, nil_seed: &HashMap<Symbol, (usize, Ty)>) -> bool {
    nil_seed.values().all(|(si, _)| *si != i)
}

fn collect_local_assignment_tys(expr: &Expr, out: &mut Vec<(Symbol, Ty)>) {
    if let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &*expr.node {
        if let Some(t) = value.ty.clone() {
            if !t.is_open() {
                out.push((name.clone(), t));
            }
        }
    }
    // `x ||= v` writes v where x was nil, the seed's own case (lobsters' `top_comment_depth ||= comment.depth`).
    if let ExprNode::OpAssign { target: LValue::Var { name, .. }, op: crate::expr::OpAssignOp::OrOr, value } = &*expr.node {
        if let Some(t) = value.ty.clone() {
            if !t.is_open() {
                out.push((name.clone(), t));
            }
        }
    }
    expr.node.for_each_child(&mut |child| collect_local_assignment_tys(child, out));
}

/// Walk one statement's control flow forward, recording in `flowed` the
/// type each local holds where the statement completes. `bound` is what
/// the locals held before it; `flowed` carries only the names written
/// since. Where paths join (`if`/`case` arms, a loop that may not run, the
/// right side of `&&`/`||`, a `rescue` that may fire before the body's
/// assignments), a name takes the union of every arriving path, with nil
/// for a path on which it was never bound. Returns false when no path
/// completes (`return`, `raise`, `next`, …); such a path joins nothing.
///
/// A write this walk does not model (inside a block, a pattern, a
/// destructuring, or with a still-open type) puts the name in `unknown`,
/// and the caller exports nothing for it: a join that missed one write
/// would be a confident wrong type, worse than none.
fn with_aliases(
    ctx: &Ctx,
    enabled: bool,
    f: impl FnOnce(&mut narrowing::PredAliases),
) -> Option<Ctx> {
    if !enabled {
        return None;
    }
    let mut child = ctx.clone();
    f(&mut child.pred_aliases);
    Some(child)
}

fn with_deferred_writes(
    ctx: &Ctx,
    enabled: bool,
    writes: &narrowing::WriteSummary,
) -> Option<Ctx> {
    with_aliases(ctx, enabled && !writes.is_empty(), |pa| pa.merge_deferred(writes))
}

fn flow_locals(
    expr: &Expr,
    bound: &HashMap<Symbol, Ty>,
    classes: &HashMap<ClassId, ClassInfo>,
    pred_aliases: &narrowing::PredAliases,
    flowed: &mut HashMap<Symbol, Ty>,
    unknown: &mut crate::det::HashSet<Symbol>,
) -> bool {
    let aliases_enabled = !pred_aliases.aliases_is_empty()
        && !pred_aliases.is_dynamic()
        && !narrowing::has_dynamic_local_write(expr);
    flow_locals_inner(expr, bound, classes, pred_aliases, aliases_enabled, flowed, unknown)
}

fn flow_locals_inner(
    expr: &Expr,
    bound: &HashMap<Symbol, Ty>,
    classes: &HashMap<ClassId, ClassInfo>,
    pred_aliases: &narrowing::PredAliases,
    aliases_enabled: bool,
    flowed: &mut HashMap<Symbol, Ty>,
    unknown: &mut crate::det::HashSet<Symbol>,
) -> bool {
    // Each path is its writes plus what its condition narrowed. A
    // narrowing stands in for the entry type on a path that does not
    // write the name (`child = {} unless child.is_a?(Hash)` leaves a
    // Hash either way), but only the writes decide which names join.
    type Path = (HashMap<Symbol, Ty>, HashMap<Symbol, Ty>);
    fn join(paths: Vec<Path>, bound: &HashMap<Symbol, Ty>) -> Option<HashMap<Symbol, Ty>> {
        let mut names: Vec<&Symbol> = paths.iter().flat_map(|(w, _)| w.keys()).collect();
        names.sort();
        names.dedup();
        let mut out = HashMap::default();
        for name in names {
            let mut tys = paths.iter().map(|(writes, narrowed)| {
                writes.get(name).or_else(|| narrowed.get(name)).or_else(|| bound.get(name))
                    .cloned().unwrap_or(Ty::Nil)
            });
            let first = tys.next()?;
            out.insert(name.clone(), tys.fold(first, union_of));
        }
        (!paths.is_empty()).then_some(out)
    }
    fn unmodeled(expr: &Expr, unknown: &mut crate::det::HashSet<Symbol>) {
        let mut names = Vec::new();
        match &*expr.node {
            ExprNode::Assign { target: LValue::Var { name, .. }, .. }
            | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => names.push(name.clone()),
            ExprNode::MultiAssign { targets, .. } => {
                for target in targets {
                    if let LValue::Var { name, .. } = target { names.push(name.clone()); }
                }
            }
            ExprNode::CaseMatch { arms, .. } => {
                for arm in arms { arm.pattern.bound_names(&mut names); }
            }
            ExprNode::MatchRequired { pattern, .. } | ExprNode::MatchPredicate { pattern, .. } => {
                pattern.bound_names(&mut names)
            }
            ExprNode::BeginRescue { rescues, .. } => {
                for rescue in rescues { names.extend(rescue.binding.iter().cloned()); }
            }
            _ => {}
        }
        unknown.extend(names);
        expr.node.for_each_child(&mut |child| unmodeled(child, unknown));
    }
    let flow = |e: &Expr, flowed: &mut HashMap<Symbol, Ty>, unknown: &mut _| {
        flow_locals_inner(e, bound, classes, pred_aliases, aliases_enabled, flowed, unknown)
    };
    match &*expr.node {
        ExprNode::Assign { target: LValue::Var { name, .. }, value } => {
            if !flow(value, flowed, unknown) { return false; }
            match value.ty.clone() {
                Some(t) if !t.is_open() => { flowed.insert(name.clone(), t); }
                _ => { unknown.insert(name.clone()); }
            }
            true
        }
        ExprNode::Assign { target: LValue::Ivar { .. } | LValue::Const { .. }, value } => {
            flow(value, flowed, unknown)
        }
        ExprNode::Assign { target: LValue::Attr { recv, .. }, value } => {
            flow(recv, flowed, unknown) && flow(value, flowed, unknown)
        }
        ExprNode::Assign { target: LValue::Index { recv, index }, value } => {
            flow(recv, flowed, unknown)
                && flow(index, flowed, unknown)
                && flow(value, flowed, unknown)
        }
        // The Seq arm's `||=` threading: union with what the name held.
        ExprNode::OpAssign { target: LValue::Var { name, .. }, value, .. } => {
            if !flow(value, flowed, unknown) { return false; }
            match expr.ty.clone() {
                Some(t) if !t.is_open() => {
                    let merged = match flowed.get(name).or_else(|| bound.get(name)) {
                        Some(prev) => union_of(prev.clone(), t),
                        None => t,
                    };
                    flowed.insert(name.clone(), merged);
                }
                _ => { unknown.insert(name.clone()); }
            }
            true
        }
        ExprNode::Seq { exprs } => exprs.iter().all(|e| flow(e, flowed, unknown)),
        ExprNode::If { cond, then_branch, else_branch } => {
            if !flow(cond, flowed, unknown) { return false; }
            let is_local = |n: &Symbol| {
                flowed.contains_key(n)
                    || (bound.contains_key(n) && !pred_aliases.is_reader_narrowed(n))
            };
            let pred_alias = |name: &Symbol| {
                if !aliases_enabled || flowed.contains_key(name) || unknown.contains(name) {
                    return None;
                }
                let pred = pred_aliases.resolve(name)?;
                if narrowing::pred_touches_any(&pred, &|t| {
                    flowed.contains_key(t) || unknown.contains(t)
                }) {
                    return None;
                }
                Some(pred)
            };
            let pred = narrowing::extract_narrowing_with(
                cond,
                &narrowing::Probe {
                    reader: &|_| None,
                    member: &|_, _| None,
                    is_local: &is_local,
                    pred_alias: &pred_alias,
                    class_side: false,
                },
            );
            let mut paths = Vec::new();
            for (branch, then_side) in [(then_branch, true), (else_branch, false)] {
                let mut narrowed = match &pred {
                    Some(p) => narrowing::narrow_locals(p, then_side, classes, &|name| {
                        flowed.get(name).or_else(|| bound.get(name)).cloned()
                    }),
                    None => HashMap::default(),
                };
                // A name written before the branch (in the condition
                // itself: `return if !(story = find_story)`) holds what
                // the condition proved about that write on this side.
                let mut path = flowed.clone();
                narrowed.retain(|name, ty| match path.get_mut(name) {
                    Some(written) => { *written = ty.clone(); false }
                    None => true,
                });
                if flow(branch, &mut path, unknown) { paths.push((path, narrowed)); }
            }
            match join(paths, bound) {
                Some(joined) => { *flowed = joined; true }
                None => false,
            }
        }
        ExprNode::Case { scrutinee, arms } => {
            if !flow(scrutinee, flowed, unknown) { return false; }
            let mut paths = Vec::new();
            for arm in arms {
                let mut path = flowed.clone();
                let completes = arm.guard.as_ref().is_none_or(|g| flow(g, &mut path, unknown))
                    && flow(&arm.body, &mut path, unknown);
                if completes { paths.push((path, HashMap::default())); }
            }
            // No catch-all arm: no arm may match, and the value is nil.
            let exhaustive = arms.iter().any(|a| {
                matches!(a.pattern, crate::expr::Pattern::Wildcard) && a.guard.is_none()
            });
            if !exhaustive { paths.push((flowed.clone(), HashMap::default())); }
            match join(paths, bound) {
                Some(joined) => { *flowed = joined; true }
                None => false,
            }
        }
        // The body may run zero times; `break`/`next` leave it with the
        // writes made so far, so its end state joins whether or not it
        // completes.
        ExprNode::While { cond, body, .. } => {
            if !flow(cond, flowed, unknown) { return false; }
            let mut path = flowed.clone();
            flow(body, &mut path, unknown);
            *flowed = join(vec![(flowed.clone(), HashMap::default()), (path, HashMap::default())], bound).unwrap_or_default();
            true
        }
        ExprNode::BoolOp { left, right, .. } => {
            if !flow(left, flowed, unknown) { return false; }
            let mut path = flowed.clone();
            let mut paths = vec![(flowed.clone(), HashMap::default())];
            if flow(right, &mut path, unknown) { paths.push((path, HashMap::default())); }
            *flowed = join(paths, bound).unwrap_or_default();
            true
        }
        // A rescue can fire before or after any of the body's writes, so
        // it starts from the join of the entry and the body's end state.
        ExprNode::BeginRescue { body, rescues, else_branch, ensure, .. } => {
            let mut body_path = flowed.clone();
            let mut completes = flow(body, &mut body_path, unknown);
            if completes {
                if let Some(eb) = else_branch {
                    completes = flow(eb, &mut body_path, unknown);
                }
            }
            let entry = join(vec![(flowed.clone(), HashMap::default()), (body_path.clone(), HashMap::default())], bound)
                .unwrap_or_default();
            let mut paths = Vec::new();
            if completes { paths.push((body_path, HashMap::default())); }
            for rescue in rescues {
                unknown.extend(rescue.binding.iter().cloned());
                let mut path = entry.clone();
                if flow(&rescue.body, &mut path, unknown) { paths.push((path, HashMap::default())); }
            }
            let joined = join(paths, bound);
            if let Some(ensure) = ensure {
                let mut path = joined.clone().unwrap_or_else(|| entry.clone());
                if !flow(ensure, &mut path, unknown) { return false; }
                if joined.is_some() { *flowed = path; return true; }
                return false;
            }
            match joined {
                Some(joined) => { *flowed = joined; true }
                None => false,
            }
        }
        ExprNode::Send { recv, args, block, .. } => {
            if let Some(r) = recv {
                if !flow(r, flowed, unknown) { return false; }
            }
            for a in args {
                if !flow(a, flowed, unknown) { return false; }
            }
            if let Some(b) = block { unmodeled(b, unknown); }
            true
        }
        ExprNode::Return { value } | ExprNode::Raise { value } => {
            flow(value, flowed, unknown);
            false
        }
        ExprNode::Next { value } | ExprNode::Break { value } => {
            if let Some(v) = value { flow(v, flowed, unknown); }
            false
        }
        ExprNode::Retry | ExprNode::Redo => false,
        _ => {
            unmodeled(expr, unknown);
            true
        }
    }
}

fn collect_var_assignments_into(expr: &Expr, out: &mut HashMap<Symbol, Ty>) {
    match &*expr.node {
        ExprNode::Assign { target: LValue::Var { name, .. }, value } => {
            if let Some(ty) = value.ty.clone() {
                out.insert(name.clone(), ty);
            }
            collect_var_assignments_into(value, out);
        }
        ExprNode::BoolOp { left, right, .. } => {
            collect_var_assignments_into(left, out);
            collect_var_assignments_into(right, out);
        }
        ExprNode::Send { recv, args, .. } => {
            if let Some(r) = recv {
                collect_var_assignments_into(r, out);
            }
            for a in args {
                collect_var_assignments_into(a, out);
            }
        }
        ExprNode::Seq { exprs } => {
            for e in exprs {
                collect_var_assignments_into(e, out);
            }
        }
        // Scope-introducing forms: Lambda's body and Let's binding
        // belong to inner scopes; their assignments don't escape.
        ExprNode::Lambda { .. } | ExprNode::Let { .. } => {}
        _ => {}
    }
}

pub(crate) fn union_of(a: Ty, b: Ty) -> Ty {
    // Bottom is the divergent-expression type — the branch carrying
    // it doesn't contribute a value, so it drops out of joins.
    // Mirrors Crystal's `Type.merge` filter on `NoReturnType`.
    // `if cond then raise else x end` types as `typeof(x)` instead
    // of `typeof(x) | Nil`.
    if matches!(a, Ty::Bottom) {
        return b;
    }
    if matches!(b, Ty::Bottom) {
        return a;
    }
    if a == b {
        // `==` ignores record field order; keep the canonical one.
        return Ty::canonical_min(a, b);
    }
    // Structural join for same-shape generic containers — `Hash<A,B>
    // | Hash<C,D>` is more usefully expressed as `Hash<A|C, B|D>`
    // than as a flat Union, because dispatch on `.fetch` / `.[]` /
    // etc. operates on the Hash spine regardless of inner types.
    // The flat Union form would push every consumer to fan out per
    // variant. The if-narrowing case (`raw.is_a?(Hash) ? raw : {}`)
    // is the canonical producer — narrowed branch types `Hash<K,V>`,
    // empty-literal else branch types `Hash<Var,Var>`; the join
    // should be `Hash<K|Var, V|Var>`, which collapses to `Hash<K,V>`
    // once inference resolves the Vars.
    match (&a, &b) {
        (Ty::Hash { key: k1, value: v1 }, Ty::Hash { key: k2, value: v2 }) => {
            return Ty::Hash {
                key: std::sync::Arc::new(union_of((**k1).clone(), (**k2).clone())),
                value: std::sync::Arc::new(union_of((**v1).clone(), (**v2).clone())),
            };
        }
        (Ty::Array { elem: e1 }, Ty::Array { elem: e2 }) => {
            return Ty::Array {
                elem: std::sync::Arc::new(union_of((**e1).clone(), (**e2).clone())),
            };
        }
        _ => {}
    }
    // Flatten nested unions and drop duplicate variants. Without this,
    // joining `Int` into an existing `Int` (or `Union[Int]`) produced
    // `Int | Int` / `Union[Union[Int], Int]` — a degenerate union that
    // breaks binop classification (`Int > (Int | Int)`) and, when an
    // ivar like `@page` accumulates across many actions into the
    // layout-ivar union, nests dozens of levels deep.
    //
    // The result is CANONICAL: at most one Hash and one Array spine
    // (merged pointwise, so the structural join above also fires when
    // a container arrives wrapped in a Union), variants in a fixed
    // sort order. Canonical form is what makes `union_of` commutative
    // and associative under derived `==` — fixpoint convergence checks
    // and iteration order both depend on that; the lattice-law tests
    // in this file's test module enforce it.
    // Joining a large canonical union with variants it already holds is
    // the fixpoint's common case (a parameter's stored union met by each
    // further call site); the rebuild below would be quadratic in its
    // size for no change. Variant order is untouched: the result is `a`.
    if union_contains_all(&a, &b) {
        return a;
    }
    let mut acc = UnionAcc::default();
    push_union_variants(a, &mut acc);
    push_union_variants(b, &mut acc);
    acc.finish()
}

/// Unions at or above this many variants find an equal variant through a
/// fingerprint index instead of scanning with `==`.
const UNION_INDEX_MIN: usize = 24;

/// True when `a` is a large union already in canonical form and every
/// variant of `b` is one it holds, so joining them returns `a` unchanged
/// (`union_of`'s flatten/dedup/sort would rebuild the same list).
fn union_contains_all(a: &Ty, b: &Ty) -> bool {
    let Ty::Union { variants: av } = a else { return false };
    if av.len() < UNION_INDEX_MIN {
        return false;
    }
    let bs = match b {
        Ty::Union { variants } => &variants[..],
        other => std::slice::from_ref(other),
    };
    bs.iter().all(|v| {
        !matches!(v, Ty::Union { .. }) && !v.holds_record() && Ty::find_in_sorted_variants(av, v).is_some()
    }) && Ty::is_canonical_union_without_records(av)
}

/// The variant list `push_union_variants` builds, with a lazily built
/// fingerprint index over the non-container variants once it is large.
#[derive(Default)]
struct UnionAcc {
    out: Vec<Ty>,
    /// Fingerprint → positions in `out`, covering `out[..indexed]`.
    index: HashMap<u64, Vec<usize>>,
    indexed: usize,
    /// Where `out` holds its one `Hash` and its one `Array` spine.
    hash_at: Option<usize>,
    array_at: Option<usize>,
}

impl UnionAcc {
    /// The canonical type of the variants pushed.
    fn finish(self) -> Ty {
        let mut variants = self.out;
        Ty::canonicalize_variants(&mut variants);
        match variants.len() {
            0 => Ty::Bottom,
            1 => variants.into_iter().next().unwrap(),
            _ => Ty::Union { variants: variants.into() },
        }
    }

    /// The first position holding a variant `==` to `other`. `other` is
    /// neither `Hash` nor `Array`, so those entries (mutated in place by
    /// the merge arms) never match and are left out of the index.
    fn position_of(&mut self, other: &Ty) -> Option<usize> {
        if self.out.len() < UNION_INDEX_MIN {
            return self.out.iter().position(|v| v == other);
        }
        while self.indexed < self.out.len() {
            let v = &self.out[self.indexed];
            if !matches!(v, Ty::Hash { .. } | Ty::Array { .. }) {
                self.index.entry(v.eq_fingerprint()).or_default().push(self.indexed);
            }
            self.indexed += 1;
        }
        self.index.get(&other.eq_fingerprint())?.iter().copied().find(|&i| self.out[i] == *other)
    }
}

/// Append `t`'s constituent variants to `acc`, flattening nested
/// `Union`s and skipping any variant already present (structural
/// equality) so the result carries each distinct type once. A `Hash`
/// or `Array` merges pointwise into an existing same-spine variant
/// instead of appending, keeping the union to one spine per container
/// kind regardless of the order joins arrive in.
fn push_union_variants(t: Ty, acc: &mut UnionAcc) {
    match t {
        Ty::Union { variants } => {
            for v in variants {
                push_union_variants(v, acc);
            }
        }
        Ty::Hash { key, value } => match acc.hash_at {
            Some(i) => {
                let Ty::Hash { key: k0, value: v0 } = &mut acc.out[i] else { unreachable!("hash_at holds the Hash") };
                *k0 = std::sync::Arc::new(union_of((**k0).clone(), std::sync::Arc::unwrap_or_clone(key)));
                *v0 = std::sync::Arc::new(union_of((**v0).clone(), std::sync::Arc::unwrap_or_clone(value)));
            }
            None => {
                acc.hash_at = Some(acc.out.len());
                acc.out.push(Ty::Hash { key, value });
            }
        },
        Ty::Array { elem } => match acc.array_at {
            Some(i) => {
                let Ty::Array { elem: e0 } = &mut acc.out[i] else { unreachable!("array_at holds the Array") };
                *e0 = std::sync::Arc::new(union_of((**e0).clone(), std::sync::Arc::unwrap_or_clone(elem)));
            }
            None => {
                acc.array_at = Some(acc.out.len());
                acc.out.push(Ty::Array { elem });
            }
        },
        other => match acc.position_of(&other) {
            // An equal variant can differ in record field order; keep
            // the canonical one so the result doesn't depend on which
            // arrived first.
            Some(i) => {
                let existing = &mut acc.out[i];
                *existing = Ty::canonical_min(existing.clone(), other);
            }
            None => acc.out.push(other),
        },
    }
}

/// The join for an ivar slot the fixpoint carries between rounds
/// (`extract_ivar_assignments`' repeated writes and `[]=` widening).
///
/// [`union_of`] with a pending `Var` as the identity: a `Var` arm
/// drops out wherever another arm sits beside it, at the top and
/// inside Hash and Array spines, so `{}` (`Hash[Var, Var]`) joined
/// with a `[]=` write gives the same Hash whichever arrived first, as
/// `widen_hash_ivar_value` always meant (it replaced a `Var` value
/// side). `Untyped` stays an arm: gradual absorption is unchanged
/// (#617).
pub(crate) fn join_ivar_slot(a: Ty, b: Ty) -> Ty {
    drop_pending_arms(union_of(a, b))
}

/// Remove `Var` arms that sit beside a non-`Var` arm, in a union and
/// inside Hash and Array spines. A union of `Var`s alone keeps the one
/// with the smallest id (canonical order sorts them first), so every
/// pending value is one element of the lattice. Expects `union_of`'s
/// canonical form and returns it.
pub(crate) fn drop_pending_arms(t: Ty) -> Ty {
    match t {
        Ty::Hash { key, value } => Ty::Hash {
            key: std::sync::Arc::new(drop_pending_arms(std::sync::Arc::unwrap_or_clone(key))),
            value: std::sync::Arc::new(drop_pending_arms(std::sync::Arc::unwrap_or_clone(value))),
        },
        Ty::Array { elem } => Ty::Array { elem: std::sync::Arc::new(drop_pending_arms(std::sync::Arc::unwrap_or_clone(elem))) },
        Ty::Union { variants } if variants.len() >= UNION_INDEX_MIN && is_settled_arm_list(&variants) => {
            Ty::Union { variants }
        }
        Ty::Union { variants } => {
            let mut variants: Vec<Ty> = variants.into_iter().map(drop_pending_arms).collect();
            if variants.iter().any(|v| !matches!(v, Ty::Var { .. })) {
                variants.retain(|v| !matches!(v, Ty::Var { .. }));
            } else {
                variants.truncate(1);
            }
            Ty::canonicalize_variants(&mut variants);
            match variants.len() {
                1 => variants.pop().unwrap(),
                _ => Ty::Union { variants: variants.into() },
            }
        }
        other => other,
    }
}

/// Whether `drop_pending_arms` would return this arm list as it stands:
/// no `Var` or nested container to rewrite, and already in sorted order
/// (so its re-sort is a no-op).
fn is_settled_arm_list(variants: &[Ty]) -> bool {
    variants.iter().all(|v| !matches!(v, Ty::Var { .. } | Ty::Union { .. } | Ty::Hash { .. } | Ty::Array { .. }))
        && variants.windows(2).all(|w| Ty::cmp_nil_last(&w[0], &w[1]) != std::cmp::Ordering::Greater)
}

/// The join of `tys`, as folding them through [`union_of`] gives.
///
/// Three or more arms, none of them a union (a union's arms, as
/// `fixpoint_bound::cut` re-joins them), go into one accumulator
/// instead: a fold built a fresh one per step and indexed the whole
/// result so far each time, which made a wide union (a parameter met by
/// a call per class of an app with thousands) quadratic in its arms.
/// Each step of the fold flattens, dedups and merges spines into a
/// sorted list as `push_union_variants` does, so the result is the
/// same. A union among the inputs keeps the fold: `union_of` returns an
/// input equal to the other as it stands, nested arms included.
pub(super) fn union_many(tys: Vec<Ty>) -> Ty {
    let tys: Vec<Ty> = tys.into_iter().filter(|t| !matches!(t, Ty::Bottom)).collect();
    if tys.len() < 3 || tys.iter().any(|t| matches!(t, Ty::Union { .. })) {
        return tys.into_iter().reduce(union_of).unwrap_or(Ty::Bottom);
    }
    let mut acc = UnionAcc::default();
    for t in tys {
        push_union_variants(t, &mut acc);
    }
    acc.finish()
}



#[cfg(test)]
mod tests {
    use super::*;
    use super::narrowing::{apply_narrowing, extract_narrowing};
    use crate::expr::ExprNode;
    use crate::ident::VarId;
    use crate::span::Span;

    fn synth(node: ExprNode) -> Expr {
        Expr::new(Span::synthetic(), node)
    }

    fn var(name: &str) -> Expr {
        synth(ExprNode::Var {
            id: VarId(0),
            name: Symbol::from(name),
        })
    }

    fn nil_lit() -> Expr {
        synth(ExprNode::Lit { value: Literal::Nil })
    }

    fn send(recv: Option<Expr>, method: &str, args: Vec<Expr>) -> Expr {
        synth(ExprNode::Send {
            recv,
            method: Symbol::from(method),
            args,
            block: None,
            parenthesized: true,
        })
    }

    fn empty_classes() -> HashMap<ClassId, ClassInfo> {
        HashMap::default()
    }

    fn ctx_with_local(name: &str, ty: Ty) -> Ctx {
        let mut ctx = Ctx::default();
        ctx.local_bindings.insert(Symbol::from(name), ty);
        ctx
    }

    #[test]
    fn const_class_ref_keeps_class_object_without_registry_entry() {
        // Lower retypes with a partial registry that omits stdlib. A Const
        // whose type is the written class must still stamp CLASS_OBJECT_VALUE
        // so `RecordNotFound < StandardError` classifies as Module#<.
        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        let ctx = Ctx::default();
        let mut expr = synth(ExprNode::Const {
            path: vec![Symbol::from("StandardError")],
        });
        let ty = typer.analyze_expr(&mut expr, &ctx);
        assert_eq!(
            ty,
            Ty::Class {
                id: ClassId(Symbol::from("StandardError")),
                args: vec![].into(),
            }
        );
        assert_ne!(
            expr.decisions & crate::expr::CLASS_OBJECT_VALUE,
            0,
            "Const class ref must remain a class object without a registry entry"
        );
    }

    fn optional_str() -> Ty {
        Ty::Union {
            variants: vec![Ty::Str, Ty::Nil].into(),
        }
    }


    #[test]
    fn kernel_array_does_not_capture_inherited_or_included_app_methods() {
        let owner = ClassId(Symbol::from("Owner"));
        let child = ClassId(Symbol::from("Child"));
        for (included, ret) in [(false, Ty::Str), (true, Ty::Str), (false, Ty::Untyped)] {
            let mut classes = empty_classes();
            let mut info = ClassInfo::default();
            info.instance_methods.insert(Symbol::from("Array"), ret.clone());
            classes.insert(owner.clone(), info);
            let mut info = ClassInfo::default();
            if included {
                info.includes.push(owner.clone());
            } else {
                info.parent = Some(owner.clone());
            }
            classes.insert(child.clone(), info);
            let mut ctx = Ctx::default();
            ctx.self_ty = Some(Ty::Class { id: child.clone(), args: vec![].into() });
            let mut expr = send(None, "Array", vec![nil_lit()]);
            assert_eq!(BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx), ret);
        }
    }

    #[test]
    fn ractor_make_shareable_is_its_value_unless_the_target_lowered_it() {
        // A call `lower::ractor_shareable` left behind reads as written: its `Ractor` is reported.
        let call = || synth(ExprNode::Send {
            recv: Some(synth(ExprNode::Const { path: vec![Symbol::from("Ractor")] })),
            method: Symbol::from("make_shareable"),
            args: vec![synth(ExprNode::Lit { value: Literal::Int { value: 1 } })],
            block: None,
            parenthesized: true,
        });
        let mut expr = call();
        assert_eq!(BodyTyper::new(&empty_classes()).analyze_expr(&mut expr, &Ctx::default()), Ty::Int);
        let mut expr = call();
        assert_ne!(BodyTyper::new(&empty_classes()).with_ractor_lowered(true).analyze_expr(&mut expr, &Ctx::default()), Ty::Int);
    }

    #[test]
    fn kernel_proc_and_lambda_answer_their_block_unless_the_app_defines_them() {
        // `Fmt = proc { |x| x }` / `lambda { … }`: the Proc the block
        // becomes, typed as `->(x) { … }` is (app_profiler's
        // `DefaultProfileFormatter = proc do |upload| … end`).
        let block_of = |body: Expr| {
            synth(ExprNode::Send {
                recv: None,
                method: Symbol::from("proc"),
                args: vec![],
                block: Some(lambda(vec!["x"], body)),
                parenthesized: false,
            })
        };
        let str_lit = || synth(ExprNode::Lit { value: Literal::Str { value: "p".into() } });
        for method in ["proc", "lambda"] {
            let mut expr = block_of(str_lit());
            if let ExprNode::Send { method: m, .. } = &mut *expr.node {
                *m = Symbol::from(method);
            }
            let ty = BodyTyper::new(&empty_classes()).analyze_expr(&mut expr, &Ctx::default());
            assert!(matches!(&ty, Ty::Fn(fn_ty) if *fn_ty.ret == Ty::Str), "{method}: {ty:?}");
        }
        // An app method of the name (inherited here) answers instead.
        let owner = ClassId(Symbol::from("Owner"));
        let child = ClassId(Symbol::from("Child"));
        let mut classes = empty_classes();
        let mut info = ClassInfo::default();
        info.instance_methods.insert(Symbol::from("proc"), Ty::Int);
        classes.insert(owner.clone(), info);
        let mut info = ClassInfo::default();
        info.parent = Some(owner);
        classes.insert(child.clone(), info);
        let mut ctx = Ctx::default();
        ctx.self_ty = Some(Ty::Class { id: child, args: vec![].into() });
        let mut expr = block_of(str_lit());
        assert_eq!(BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx), Ty::Int);
        // `proc(&blk)` and `proc(arg)` are not the literal-block form.
        let mut expr = send(None, "proc", vec![nil_lit()]);
        assert!(!matches!(BodyTyper::new(&empty_classes()).analyze_expr(&mut expr, &Ctx::default()), Ty::Fn(_)));
    }

    #[test]
    fn kernel_array_keeps_the_argument_element_type() {
        let array_of = |elem: Ty| Ty::Array { elem: std::sync::Arc::new(elem) };
        for (arg, elem) in [
            (array_of(Ty::Str), Ty::Str),
            (Ty::Tuple { elems: vec![Ty::Str, Ty::Int].into() }, union_of(Ty::Str, Ty::Int)),
            (Ty::Relation { of: ClassId(Symbol::from("Story")) }, Ty::Class { id: ClassId(Symbol::from("Story")), args: vec![].into() }),
            (Ty::Class { id: ClassId(Symbol::from("Range")), args: vec![Ty::Int].into() }, Ty::Int),
            // Unknown elements: the class may unpack through `to_a`.
            (Ty::Class { id: ClassId(Symbol::from("Story")), args: vec![].into() }, Ty::Var { var: TyVar(0) }),
            (Ty::Sym, Ty::Sym),
            (Ty::Union { variants: vec![array_of(Ty::Sym), Ty::Sym, Ty::Nil].into() }, Ty::Sym),
        ] {
            let ctx = ctx_with_local("x", arg);
            let mut expr = send(None, "Array", vec![var("x")]);
            assert_eq!(BodyTyper::new(&empty_classes()).analyze_expr(&mut expr, &ctx), array_of(elem));
        }
    }

    fn stdlib_classes() -> HashMap<ClassId, ClassInfo> {
        let mut classes = empty_classes();
        crate::analyze::registry::stdlib::register(&mut classes);
        classes
    }

    /// CRuby's Kernel#URI: a String parses to a URI (RBS: `URI::Generic`),
    /// a URI comes back unchanged, and nil or an Integer raises
    /// ArgumentError, so those stay unanswered.
    #[test]
    fn kernel_uri_answers_a_uri_or_the_uri_it_was_given() {
        let classes = stdlib_classes();
        for (arg, want) in [
            (Ty::Str, Some(class_ty("URI::Generic"))),
            (Ty::Untyped, Some(class_ty("URI::Generic"))),
            (class_ty("URI::Generic"), Some(class_ty("URI::Generic"))),
            (class_ty("URI::HTTP"), Some(class_ty("URI::HTTP"))),
            (class_ty("URI::HTTPS"), Some(class_ty("URI::HTTPS"))),
            (Ty::Nil, None),
            (Ty::Int, None),
            (optional_str(), None),
            (class_ty("Article"), None),
        ] {
            let ctx = ctx_with_local("x", arg.clone());
            let mut expr = send(None, "URI", vec![var("x")]);
            let got = BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
            match want {
                Some(want) => assert_eq!(got, want, "URI({arg:?})"),
                None => assert!(
                    !matches!(&got, Ty::Class { id, .. } if id.0.as_str().starts_with("URI::")),
                    "URI({arg:?}) answered {got:?}"
                ),
            }
        }
    }

    /// `URI(URI::HTTPS)` passes the class, not a URI: uri raises ArgumentError, so the call stays gradual.
    #[test]
    fn kernel_uri_does_not_take_a_uri_class_for_an_instance() {
        let classes = stdlib_classes();
        let ctx = ctx_with_local("x", Ty::Str);
        let mut class = Expr::new(crate::span::Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("URI"), Symbol::from("HTTPS")] });
        class.ty = Some(class_ty("URI::HTTPS"));
        let mut expr = send(None, "URI", vec![class]);
        let got = BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert!(!matches!(&got, Ty::Class { id, .. } if id.0.as_str() == "URI::HTTPS"), "{got:?}");
    }

    /// A class-side `URI` a module the class `extend`s defines is the app's own.
    #[test]
    fn kernel_uri_does_not_capture_an_extended_module_method() {
        let owner = ClassId(Symbol::from("Owner"));
        let helpers = ClassId(Symbol::from("Helpers"));
        let mut classes = stdlib_classes();
        let mut module = ClassInfo::default();
        module.instance_methods.insert(Symbol::from("URI"), Ty::Int);
        module.source_instance_methods.insert(Symbol::from("URI"));
        classes.insert(helpers.clone(), module);
        let mut info = ClassInfo::default();
        info.class_method_extensions.push(helpers);
        classes.insert(owner.clone(), info);
        let mut ctx = ctx_with_local("x", Ty::Str);
        ctx.self_ty = Some(Ty::Class { id: owner, args: vec![].into() });
        ctx.instance_body = false;
        let mut expr = send(None, "URI", vec![var("x")]);
        let got = BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx);
        assert_eq!(got, Ty::Int);
        // An RBS sidecar's entry is the method's signature: the call answers its return.
        let sig = Ty::Fn(Box::new(crate::ty::FnTy {
            params: vec![].into(),
            block: None,
            ret: std::sync::Arc::new(Ty::Int),
            effects: crate::effect::EffectSet::pure(),
        }));
        classes.get_mut(&ClassId(Symbol::from("Helpers"))).unwrap().instance_methods.insert(Symbol::from("URI"), sig);
        let mut expr = send(None, "URI", vec![var("x")]);
        assert_eq!(BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx), Ty::Int);
    }

    /// An app method named `URI` is the app's own, as for `Array`.
    #[test]
    fn kernel_uri_does_not_capture_an_app_method() {
        let owner = ClassId(Symbol::from("Owner"));
        let mut classes = stdlib_classes();
        let mut info = ClassInfo::default();
        info.instance_methods.insert(Symbol::from("URI"), Ty::Int);
        classes.insert(owner.clone(), info);
        let mut ctx = ctx_with_local("x", Ty::Str);
        ctx.self_ty = Some(Ty::Class { id: owner, args: vec![].into() });
        // In an instance method, where the call dispatches to the app's instance method.
        ctx.instance_body = true;
        let mut expr = send(None, "URI", vec![var("x")]);
        assert_eq!(BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx), Ty::Int);
    }

    /// The readers carry the uri library's signatures, and URI::HTTPS
    /// reaches them through URI::HTTP and URI::Generic as in CRuby.
    #[test]
    fn a_uri_answers_its_component_readers() {
        let classes = stdlib_classes();
        let optional_int = Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() };
        for recv in ["URI::Generic", "URI::HTTP", "URI::HTTPS"] {
            for (method, want) in [
                ("scheme", optional_str()),
                ("host", optional_str()),
                ("hostname", optional_str()),
                ("port", optional_int.clone()),
                ("path", optional_str()),
                ("query", optional_str()),
                ("fragment", optional_str()),
                ("to_s", Ty::Str),
            ] {
                let ctx = ctx_with_local("u", class_ty(recv));
                let mut expr = send(Some(var("u")), method, vec![]);
                assert_eq!(BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx), want, "{recv}#{method}");
            }
        }
        let ctx = ctx_with_local("u", class_ty("URI::HTTPS"));
        let mut expr = send(Some(var("u")), "request_uri", vec![]);
        // nil for a URI whose path was cleared, as CRuby's `return unless @path`.
        assert_eq!(BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx), optional_str());
    }

    #[test]
    fn array_plus_onto_an_unknown_element_takes_the_argument_element() {
        let array_of = |elem: Ty| Ty::Array { elem: std::sync::Arc::new(elem) };
        let mut ctx = ctx_with_local("empty", array_of(Ty::Var { var: TyVar(0) }));
        ctx.local_bindings.insert(Symbol::from("strs"), array_of(Ty::Str));
        ctx.local_bindings.insert(Symbol::from("syms"), array_of(Ty::Sym));
        let mut expr = send(Some(var("empty")), "+", vec![var("strs")]);
        assert_eq!(BodyTyper::new(&empty_classes()).analyze_expr(&mut expr, &ctx), array_of(Ty::Str));
        // A known receiver element still answers for the result.
        let mut expr = send(Some(var("strs")), "+", vec![var("syms")]);
        assert_eq!(BodyTyper::new(&empty_classes()).analyze_expr(&mut expr, &ctx), array_of(Ty::Str));
    }

    #[test]
    fn if_nil_narrows_variable_to_nil_in_then_branch() {
        let cond = send(Some(var("x")), "nil?", vec![]);
        let pred = extract_narrowing(&cond).expect("narrowing detected");
        let ctx = ctx_with_local("x", optional_str());
        let then_ctx = apply_narrowing(&ctx, &pred, true, &empty_classes());
        assert_eq!(then_ctx.local_bindings[&Symbol::from("x")], Ty::Nil);
    }

    #[test]
    fn if_nil_narrows_variable_removing_nil_in_else_branch() {
        let cond = send(Some(var("x")), "nil?", vec![]);
        let pred = extract_narrowing(&cond).unwrap();
        let ctx = ctx_with_local("x", optional_str());
        let else_ctx = apply_narrowing(&ctx, &pred, false, &empty_classes());
        assert_eq!(else_ctx.local_bindings[&Symbol::from("x")], Ty::Str);
    }

    #[test]
    fn not_nil_is_inverse() {
        let inner = send(Some(var("x")), "nil?", vec![]);
        let cond = send(Some(inner), "!", vec![]);
        let pred = extract_narrowing(&cond).expect("negation recognized");
        let ctx = ctx_with_local("x", optional_str());
        let then_ctx = apply_narrowing(&ctx, &pred, true, &empty_classes());
        let else_ctx = apply_narrowing(&ctx, &pred, false, &empty_classes());
        assert_eq!(then_ctx.local_bindings[&Symbol::from("x")], Ty::Str);
        assert_eq!(else_ctx.local_bindings[&Symbol::from("x")], Ty::Nil);
    }

    #[test]
    fn explicit_equality_to_nil_narrows() {
        let cond = send(Some(var("x")), "==", vec![nil_lit()]);
        let pred = extract_narrowing(&cond).expect("== nil recognized");
        let ctx = ctx_with_local("x", optional_str());
        let then_ctx = apply_narrowing(&ctx, &pred, true, &empty_classes());
        assert_eq!(then_ctx.local_bindings[&Symbol::from("x")], Ty::Nil);
    }

    #[test]
    fn explicit_inequality_to_nil_narrows_inversely() {
        let cond = send(Some(var("x")), "!=", vec![nil_lit()]);
        let pred = extract_narrowing(&cond).expect("!= nil recognized");
        let ctx = ctx_with_local("x", optional_str());
        let then_ctx = apply_narrowing(&ctx, &pred, true, &empty_classes());
        let else_ctx = apply_narrowing(&ctx, &pred, false, &empty_classes());
        assert_eq!(then_ctx.local_bindings[&Symbol::from("x")], Ty::Str);
        assert_eq!(else_ctx.local_bindings[&Symbol::from("x")], Ty::Nil);
    }

    #[test]
    fn ivar_narrowing() {
        let ivar = synth(ExprNode::Ivar {
            name: Symbol::from("post"),
        });
        let cond = send(Some(ivar), "nil?", vec![]);
        let pred = extract_narrowing(&cond).unwrap();
        let mut ctx = Ctx::default();
        ctx.ivar_bindings
            .insert(Symbol::from("post"), optional_str());
        let then_ctx = apply_narrowing(&ctx, &pred, true, &empty_classes());
        let else_ctx = apply_narrowing(&ctx, &pred, false, &empty_classes());
        assert_eq!(then_ctx.ivar_bindings[&Symbol::from("post")], Ty::Nil);
        assert_eq!(else_ctx.ivar_bindings[&Symbol::from("post")], Ty::Str);
    }

    #[test]
    fn missing_binding_is_a_noop() {
        let cond = send(Some(var("x")), "nil?", vec![]);
        let pred = extract_narrowing(&cond).unwrap();
        let ctx = Ctx::default();
        let then_ctx = apply_narrowing(&ctx, &pred, true, &empty_classes());
        assert!(then_ctx.local_bindings.is_empty());
    }

    #[test]
    fn non_narrowing_condition_returns_none() {
        let cond = send(Some(var("x")), "length", vec![]);
        assert!(extract_narrowing(&cond).is_none());
    }

    #[test]
    fn is_a_string_narrows_to_str() {
        let class_ref = synth(ExprNode::Const {
            path: vec![Symbol::from("String")],
        });
        let cond = send(Some(var("x")), "is_a?", vec![class_ref]);
        let pred = extract_narrowing(&cond).expect("is_a? recognized");
        let mixed = Ty::Union {
            variants: vec![Ty::Str, Ty::Int, Ty::Nil].into(),
        };
        let ctx = ctx_with_local("x", mixed);
        let then_ctx = apply_narrowing(&ctx, &pred, true, &empty_classes());
        let else_ctx = apply_narrowing(&ctx, &pred, false, &empty_classes());
        assert_eq!(then_ctx.local_bindings[&Symbol::from("x")], Ty::Str);
        assert_eq!(
            else_ctx.local_bindings[&Symbol::from("x")],
            Ty::Union {
                variants: vec![Ty::Int, Ty::Nil].into(),
            }
        );
    }

    #[test]
    fn is_a_user_class_narrows_to_class_ty() {
        let class_ref = synth(ExprNode::Const {
            path: vec![Symbol::from("Post")],
        });
        let cond = send(Some(var("x")), "is_a?", vec![class_ref]);
        let pred = extract_narrowing(&cond).unwrap();
        let ctx = ctx_with_local(
            "x",
            Ty::Class {
                id: ClassId(Symbol::from("Post")),
                args: vec![].into(),
            },
        );
        let then_ctx = apply_narrowing(&ctx, &pred, true, &empty_classes());
        assert_eq!(
            then_ctx.local_bindings[&Symbol::from("x")],
            Ty::Class {
                id: ClassId(Symbol::from("Post")),
                args: vec![].into()
            }
        );
    }

    #[test]
    fn user_agent_version_and_app_null_object_nil_narrowing() {
        let version_ty = Ty::Class {
            id: ClassId(Symbol::from("UserAgent::Version")),
            args: vec![].into(),
        };
        let optional_version = union_of(version_ty.clone(), Ty::Nil);

        let mut classes = empty_classes();
        // App null object defining `nil?`.
        let null_obj_id = ClassId(Symbol::from("AppNullObject"));
        let mut null_obj = ClassInfo::default();
        null_obj.app_declared = true;
        null_obj.source_instance_methods.insert(Symbol::from("nil?"));
        classes.insert(null_obj_id.clone(), null_obj);
        let null_obj_ty = Ty::Class { id: null_obj_id, args: vec![].into() };

        // App class overriding `==` only (not `nil?`).
        let eq_only_id = ClassId(Symbol::from("AppEqOnly"));
        let mut eq_only = ClassInfo::default();
        eq_only.app_declared = true;
        eq_only.source_instance_methods.insert(Symbol::from("=="));
        classes.insert(eq_only_id.clone(), eq_only);
        let eq_only_ty = Ty::Class { id: eq_only_id, args: vec![].into() };

        // Stdlib / framework class defining `==` and `nil?` (not `app_declared`).
        let params_id = ClassId(Symbol::from("ActionController::Parameters"));
        let mut params_info = ClassInfo::default();
        params_info.instance_methods.insert(Symbol::from("nil?"), Ty::Bool);
        params_info.instance_methods.insert(Symbol::from("=="), Ty::Bool);
        classes.insert(params_id.clone(), params_info);
        let params_ty = Ty::Class { id: params_id, args: vec![].into() };

        let nil_q = extract_narrowing(&send(Some(var("v")), "nil?", vec![])).unwrap();
        let eq_nil = extract_narrowing(&send(Some(var("v")), "==", vec![nil_lit()])).unwrap();

        for pred in [&nil_q, &eq_nil] {
            // Concrete `UserAgent::Version` stays `UserAgent::Version` in both branches.
            let ctx = ctx_with_local("v", version_ty.clone());
            assert_eq!(apply_narrowing(&ctx, pred, true, &classes).local_bindings[&Symbol::from("v")], version_ty);
            assert_eq!(apply_narrowing(&ctx, pred, false, &classes).local_bindings[&Symbol::from("v")], version_ty);

            // Nilable `UserAgent::Version | nil` stays `UserAgent::Version | nil` in then,
            // narrows to `UserAgent::Version` in else.
            let ctx = ctx_with_local("v", optional_version.clone());
            assert_eq!(apply_narrowing(&ctx, pred, true, &classes).local_bindings[&Symbol::from("v")], optional_version);
            assert_eq!(apply_narrowing(&ctx, pred, false, &classes).local_bindings[&Symbol::from("v")], version_ty);

            // `String | nil` still narrows to `Nil` in then, `String` in else.
            let ctx = ctx_with_local("v", optional_str());
            assert_eq!(apply_narrowing(&ctx, pred, true, &classes).local_bindings[&Symbol::from("v")], Ty::Nil);
            assert_eq!(apply_narrowing(&ctx, pred, false, &classes).local_bindings[&Symbol::from("v")], Ty::Str);

            // App null object defining `nil?` is kept in then for both `.nil?` and `== nil`.
            let ctx = ctx_with_local("v", union_of(null_obj_ty.clone(), Ty::Nil));
            assert_eq!(
                apply_narrowing(&ctx, pred, true, &classes).local_bindings[&Symbol::from("v")],
                union_of(null_obj_ty.clone(), Ty::Nil),
            );
            assert_eq!(apply_narrowing(&ctx, pred, false, &classes).local_bindings[&Symbol::from("v")], null_obj_ty);

            // Non-app-declared registry classes (e.g. `ActionController::Parameters`) still narrow to `Nil`.
            let ctx = ctx_with_local("v", union_of(params_ty.clone(), Ty::Nil));
            assert_eq!(apply_narrowing(&ctx, pred, true, &classes).local_bindings[&Symbol::from("v")], Ty::Nil);
            assert_eq!(apply_narrowing(&ctx, pred, false, &classes).local_bindings[&Symbol::from("v")], params_ty);
        }

        // `AppEqOnly` (defines `==` only): `.nil?` narrows to `Nil`, while `== nil` keeps `AppEqOnly | Nil`.
        let ctx = ctx_with_local("v", union_of(eq_only_ty.clone(), Ty::Nil));
        assert_eq!(apply_narrowing(&ctx, &nil_q, true, &classes).local_bindings[&Symbol::from("v")], Ty::Nil);
        assert_eq!(
            apply_narrowing(&ctx, &eq_nil, true, &classes).local_bindings[&Symbol::from("v")],
            union_of(eq_only_ty.clone(), Ty::Nil),
        );
    }

    #[test]
    fn flow_locals_preserves_user_agent_version_across_nil_branch_join() {
        let version_ty = Ty::Class {
            id: ClassId(Symbol::from("UserAgent::Version")),
            args: vec![].into(),
        };
        let classes = empty_classes();

        // `if v.nil?; nil; else; v = <UserAgent::Version>; end; v`
        // Because `v` starts as concrete `UserAgent::Version` and `then` keeps
        // `UserAgent::Version` rather than narrowing to `Nil`, the post-`if`
        // join of `v` must stay `UserAgent::Version` (not `UserAgent::Version | Nil`).
        for cond in [
            send(Some(var("v")), "nil?", vec![]),
            send(Some(var("v")), "==", vec![nil_lit()]),
        ] {
            let mut rhs = var("fallback");
            rhs.ty = Some(version_ty.clone());
            let assign = synth(ExprNode::Assign {
                target: LValue::Var { id: VarId(0), name: Symbol::from("v") },
                value: rhs,
            });
            let mut seq = synth(ExprNode::Seq {
                exprs: vec![
                    synth(ExprNode::If {
                        cond,
                        then_branch: nil_lit(),
                        else_branch: assign,
                    }),
                    var("v"),
                ],
            });
            let mut ctx = ctx_with_local("v", version_ty.clone());
            ctx.local_bindings.insert(Symbol::from("fallback"), version_ty.clone());
            assert_eq!(BodyTyper::new(&classes).analyze_expr(&mut seq, &ctx), version_ty);
        }
    }

    #[test]
    fn end_to_end_if_nil_narrows_through_analyzer() {
        // Build: `if x.nil?; x; else; x.length; end` — with x: String | Nil,
        // the If's type should be Nil | Int (then is Nil, else is Int
        // because x narrows to String and String#length → Int).
        let then_branch = var("x");
        let else_branch = send(Some(var("x")), "length", vec![]);
        let if_expr = synth(ExprNode::If {
            cond: send(Some(var("x")), "nil?", vec![]),
            then_branch,
            else_branch,
        });
        let mut expr = if_expr;

        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        let ctx = ctx_with_local("x", optional_str());
        let t = typer.analyze_expr(&mut expr, &ctx);

        // Result should be the union of (Nil) | (Int) — i.e., { Nil, Int }.
        let variants = match t {
            Ty::Union { variants } => variants,
            other => panic!("expected Union, got {other:?}"),
        };
        assert!(variants.contains(&Ty::Nil), "variants: {variants:?}");
        assert!(variants.contains(&Ty::Int), "variants: {variants:?}");
    }

    #[test]
    fn assignment_in_condition_binds_then_narrows() {
        // `if x = y then x else x end` with `y: String?` and `x`
        // unbound — the authentication generator's
        // `if user = User.authenticate_by(…)`. The then-branch reads
        // `x` as String (assigned, then truthy), the else-branch as
        // String? (assigned, not narrowed: the falsy side is left
        // alone, see `apply_narrowing`). The same for `(x = y) && x`.
        let assign = || {
            synth(ExprNode::Assign {
                target: LValue::Var { id: VarId(0), name: Symbol::from("x") },
                value: var("y"),
            })
        };
        let mut if_expr = synth(ExprNode::If {
            cond: assign(),
            then_branch: var("x"),
            else_branch: var("x"),
        });
        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        let ctx = ctx_with_local("y", optional_str());
        typer.analyze_expr(&mut if_expr, &ctx);
        let ExprNode::If { then_branch, else_branch, .. } = &*if_expr.node else {
            panic!("expected If");
        };
        assert_eq!(then_branch.ty, Some(Ty::Str), "then-branch: assigned, then narrowed");
        assert_eq!(else_branch.ty, Some(optional_str()), "else-branch: assigned, not narrowed");

        let mut and_expr = synth(ExprNode::BoolOp {
            op: crate::expr::BoolOpKind::And,
            surface: Default::default(),
            left: assign(),
            right: var("x"),
        });
        typer.analyze_expr(&mut and_expr, &ctx);
        let ExprNode::BoolOp { right, .. } = &*and_expr.node else {
            panic!("expected BoolOp");
        };
        assert_eq!(right.ty, Some(Ty::Str), "right of `&&`: assigned, then narrowed");
    }

    #[test]
    fn narrowing_writes_back_to_var_ty_inside_assign_in_else_branch() {
        // `if x.nil? then nil else @y = x end` — same shape as the
        // postfix `@y = x unless x.nil?` form. The Var{x} sits inside
        // an Assign, which is inside the else-branch. The Var's .ty
        // should still narrow to String — i.e. write-back has to
        // propagate through every nested node the body-typer walks.
        let then_branch = nil_lit();
        let assign = synth(ExprNode::Assign {
            target: LValue::Ivar { name: Symbol::from("y") },
            value: var("x"),
        });
        let if_expr = synth(ExprNode::If {
            cond: send(Some(var("x")), "nil?", vec![]),
            then_branch,
            else_branch: assign,
        });
        let mut expr = if_expr;

        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        let ctx = ctx_with_local("x", optional_str());
        typer.analyze_expr(&mut expr, &ctx);

        let ExprNode::If { else_branch, .. } = &*expr.node else {
            panic!("expected If");
        };
        let ExprNode::Assign { value, .. } = &*else_branch.node else {
            panic!("expected Assign in else");
        };
        assert_eq!(
            value.ty,
            Some(Ty::Str),
            "Var{{x}} inside Assign{{value:}} in else should narrow to Str; \
             got {:?}",
            value.ty,
        );
    }

    #[test]
    fn narrowing_writes_back_to_var_ty_in_else_branch() {
        // `if x.nil? then nil else x end` — x narrows to String in the
        // else branch; the Var{x} read inside else should carry ty=Str
        // on its Expr, not the un-narrowed Option<String>. This is the
        // "narrowing write-back" gate — emit-side coercion paths read
        // value.ty directly, and a stale Option<String> there triggers
        // spurious .to_string().unwrap() chains (E0599 on rust's
        // action_controller_base render).
        let then_branch = nil_lit();
        let else_branch = var("x");
        let if_expr = synth(ExprNode::If {
            cond: send(Some(var("x")), "nil?", vec![]),
            then_branch,
            else_branch,
        });
        let mut expr = if_expr;

        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        let ctx = ctx_with_local("x", optional_str());
        typer.analyze_expr(&mut expr, &ctx);

        let ExprNode::If { else_branch, .. } = &*expr.node else {
            panic!("expected If");
        };
        assert_eq!(
            else_branch.ty,
            Some(Ty::Str),
            "else-branch Var{{x}} should reflect narrowed (non-nil) type"
        );
    }

    // ── block return propagation (7b) ──────────────────────────────

    use crate::expr::BlockStyle;

    fn lambda(params: Vec<&str>, body: Expr) -> Expr {
        synth(ExprNode::Lambda { extra_params: Vec::new(), rest_param: None,
            params: params.into_iter().map(Symbol::from).collect(),
            block_param: None,
            block_locals: Vec::new(),
            body,
            block_style: BlockStyle::Do,
        })
    }

    #[test]
    fn array_map_returns_block_body_type() {
        // arr.map { |x| x.to_s } on arr: Array[Int] should produce Array[Str]
        let arr = {
            let mut e = var("arr");
            e.ty = Some(Ty::Array { elem: std::sync::Arc::new(Ty::Int) });
            e
        };
        let block_body = send(Some(var("x")), "to_s", vec![]);
        let lam = lambda(vec!["x"], block_body);
        let call = synth(ExprNode::Send {
            recv: Some(arr),
            method: Symbol::from("map"),
            args: vec![],
            block: Some(lam),
            parenthesized: false,
        });

        let mut expr = call;
        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        let mut ctx = Ctx::default();
        ctx.local_bindings.insert(
            Symbol::from("arr"),
            Ty::Array { elem: std::sync::Arc::new(Ty::Int) },
        );
        let ty = typer.analyze_expr(&mut expr, &ctx);

        assert_eq!(ty, Ty::Array { elem: std::sync::Arc::new(Ty::Str) });
    }

    #[test]
    fn an_array_literal_holds_a_splatted_arrays_elements() {
        // [*arr, "x"] on arr: Array[Array[Str]] is Array[Array[Str] | Str],
        // and a splatted nil adds nothing.
        let splat = |name: &str| synth(ExprNode::Splat { value: var(name) });
        let mut expr = synth(ExprNode::Array {
            elements: vec![splat("arr"), splat("none"), synth(ExprNode::Lit { value: Literal::Str { value: "x".into() } })],
            style: Default::default(),
        });
        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        let mut ctx = Ctx::default();
        let inner = Ty::Array { elem: std::sync::Arc::new(Ty::Str) };
        ctx.local_bindings.insert(Symbol::from("arr"), Ty::Array { elem: std::sync::Arc::new(inner.clone()) });
        ctx.local_bindings.insert(Symbol::from("none"), Ty::Nil);
        let ty = typer.analyze_expr(&mut expr, &ctx);

        assert_eq!(ty, Ty::Array { elem: std::sync::Arc::new(union_of(inner, Ty::Str)) });
    }

    #[test]
    fn array_select_preserves_element_type() {
        // arr.select { |x| x > 0 } on arr: Array[Int] should still be Array[Int]
        let arr = {
            let mut e = var("arr");
            e.ty = Some(Ty::Array { elem: std::sync::Arc::new(Ty::Int) });
            e
        };
        let block_body = send(Some(var("x")), ">", vec![synth(ExprNode::Lit {
            value: Literal::Int { value: 0 },
        })]);
        let lam = lambda(vec!["x"], block_body);
        let call = synth(ExprNode::Send {
            recv: Some(arr),
            method: Symbol::from("select"),
            args: vec![],
            block: Some(lam),
            parenthesized: false,
        });

        let mut expr = call;
        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        let mut ctx = Ctx::default();
        ctx.local_bindings.insert(
            Symbol::from("arr"),
            Ty::Array { elem: std::sync::Arc::new(Ty::Int) },
        );
        let ty = typer.analyze_expr(&mut expr, &ctx);

        assert_eq!(ty, Ty::Array { elem: std::sync::Arc::new(Ty::Int) });
    }

    #[test]
    fn array_flat_map_flattens_one_level() {
        // arr.flat_map { |x| [x.to_s] } on arr: Array[Int] should be Array[Str]
        let arr = {
            let mut e = var("arr");
            e.ty = Some(Ty::Array { elem: std::sync::Arc::new(Ty::Int) });
            e
        };
        let inner_arr = synth(ExprNode::Array {
            elements: vec![send(Some(var("x")), "to_s", vec![])],
            style: Default::default(),
        });
        let lam = lambda(vec!["x"], inner_arr);
        let call = synth(ExprNode::Send {
            recv: Some(arr),
            method: Symbol::from("flat_map"),
            args: vec![],
            block: Some(lam),
            parenthesized: false,
        });

        let mut expr = call;
        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        let mut ctx = Ctx::default();
        ctx.local_bindings.insert(
            Symbol::from("arr"),
            Ty::Array { elem: std::sync::Arc::new(Ty::Int) },
        );
        let ty = typer.analyze_expr(&mut expr, &ctx);

        assert_eq!(ty, Ty::Array { elem: std::sync::Arc::new(Ty::Str) });
    }

    #[test]
    fn array_accumulator_element_refined_by_shovel() {
        // `ordered = []; ordered << 5; ordered` should read `Array[Int]`,
        // not `Array[untyped]` — the empty-literal accumulator's element
        // type is revealed at the `<<` push. Mirrors the Hash `h[k]=v`
        // accumulator refinement. This is the arrange_for_user shape that
        // was leaving the comment-threading collection untyped.
        let assign = synth(ExprNode::Assign {
            target: LValue::Var { id: VarId(0), name: Symbol::from("ordered") },
            value: synth(ExprNode::Array { elements: vec![], style: Default::default() }),
        });
        let five = synth(ExprNode::Lit { value: Literal::Int { value: 5 } });
        let push = send(Some(var("ordered")), "<<", vec![five]);
        let read = var("ordered");
        let mut seq =
            synth(ExprNode::Seq { exprs: vec![assign, push, read] });

        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        let ctx = Ctx::default();
        let ty = typer.analyze_expr(&mut seq, &ctx);
        assert_eq!(ty, Ty::Array { elem: std::sync::Arc::new(Ty::Int) });
    }

    #[test]
    fn array_accumulator_seed_literal_retro_stamped() {
        // The refinement must reach the SEED literal's stamped ty, not
        // just the forward binding: decl-site emitters (Go `parts :=
        // []string{}`, Crystal `[] of String`) type the declaration
        // from the literal, while later uses (`.join`) type off the
        // refined binding — a binding-only refinement made Go declare
        // `[]interface{}{}` and hand it to `strings.Join([]string)`.
        let assign = synth(ExprNode::Assign {
            target: LValue::Var { id: VarId(0), name: Symbol::from("ordered") },
            value: synth(ExprNode::Array { elements: vec![], style: Default::default() }),
        });
        let five = synth(ExprNode::Lit { value: Literal::Int { value: 5 } });
        let push = send(Some(var("ordered")), "<<", vec![five]);
        let read = var("ordered");
        let mut seq =
            synth(ExprNode::Seq { exprs: vec![assign, push, read] });

        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        let ctx = Ctx::default();
        typer.analyze_expr(&mut seq, &ctx);

        let expected = Ty::Array { elem: std::sync::Arc::new(Ty::Int) };
        let ExprNode::Seq { exprs } = &*seq.node else { panic!("seq") };
        assert_eq!(exprs[0].ty.as_ref(), Some(&expected));
        let ExprNode::Assign { value, .. } = &*exprs[0].node else { panic!("assign") };
        assert_eq!(value.ty.as_ref(), Some(&expected));
    }

    #[test]
    fn nil_seeded_local_refined_by_nested_write() {
        // `size = nil; [..].each { size = <Str> }` must leave `size`
        // reading `Str | Nil`, NOT the seed's bare `Nil`. A stale
        // `Ty::Nil` is not merely imprecise: Go's `nil?` emit folds a
        // `Ty::Nil` receiver to the literal `true`, so a following
        // `if !size.nil?` became `if !(true)` and its body was dropped
        // as dead code — a silent miscompile, not a type error.
        let seed = synth(ExprNode::Assign {
            target: LValue::Var { id: VarId(0), name: Symbol::from("size") },
            value: nil_lit(),
        });
        let str_lit = synth(ExprNode::Lit {
            value: Literal::Str { value: "16x16".into() },
        });
        let inner = synth(ExprNode::Assign {
            target: LValue::Var { id: VarId(0), name: Symbol::from("size") },
            value: str_lit,
        });
        // The write is nested inside a block, which is exactly why a
        // statement-level-only walk missed it.
        let each = send(Some(var("items")), "each", vec![lambda(vec!["x"], inner)]);
        let read = var("size");
        let mut seq = synth(ExprNode::Seq { exprs: vec![seed, each, read] });

        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        let ctx = Ctx::default();
        let ty = typer.analyze_expr(&mut seq, &ctx);

        let expected = union_of(Ty::Nil, Ty::Str);
        assert_eq!(ty, expected, "read of the refined local");
        // …and the SEED must agree, so decl-site emitters don't declare
        // from a type the rest of the body contradicts.
        let ExprNode::Seq { exprs } = &*seq.node else { panic!("seq") };
        assert_eq!(exprs[0].ty.as_ref(), Some(&expected), "seed stmt");
        let ExprNode::Assign { value, .. } = &*exprs[0].node else { panic!("assign") };
        assert_eq!(value.ty.as_ref(), Some(&expected), "seed literal");
    }

    #[test]
    fn hash_accumulator_refined_by_nested_index_write() {
        // `attrs = {}; [..].each { attrs[k] = <Untyped> }; attrs[:src] =
        // <Str>` must widen the seed to hold BOTH writes. The nested one
        // arrives as a two-arg `[]=` send (not an `LValue::Index`), and
        // missing it was worse than seeing nothing: the visible String
        // write alone monomorphized the hash to `map[string]string`,
        // which the invisible untyped write then failed to satisfy.
        let seed = synth(ExprNode::Assign {
            target: LValue::Var { id: VarId(0), name: Symbol::from("attrs") },
            value: synth(ExprNode::Hash { entries: vec![], kwargs: false }),
        });
        // The block params take their types from the iterated hash, so
        // `v` reads `Untyped` the way `opts.to_h.each` does in the real
        // helper. `opts` has to be a real ctx binding — a ty stamped on
        // the node is overwritten by the Var lookup during analysis.
        let nested_write = send(Some(var("attrs")), "[]=", vec![var("k"), var("v")]);
        let each = synth(ExprNode::Send {
            recv: Some(var("opts")),
            method: Symbol::from("each"),
            args: vec![],
            block: Some(lambda(vec!["k", "v"], nested_write)),
            parenthesized: true,
        });
        let str_val = synth(ExprNode::Lit {
            value: Literal::Str { value: "/a.png".into() },
        });
        let sym_key = synth(ExprNode::Lit {
            value: Literal::Sym { value: "src".into() },
        });
        let top_write = send(Some(var("attrs")), "[]=", vec![sym_key, str_val]);
        let read = var("attrs");
        let mut seq = synth(ExprNode::Seq {
            exprs: vec![seed, each, top_write, read],
        });

        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        let ctx = ctx_with_local(
            "opts",
            Ty::Hash {
                key: std::sync::Arc::new(Ty::Str),
                value: std::sync::Arc::new(Ty::Untyped),
            },
        );
        typer.analyze_expr(&mut seq, &ctx);

        let ExprNode::Seq { exprs } = &*seq.node else { panic!("seq") };
        let Some(Ty::Hash { value, .. }) = exprs[0].ty.as_ref() else {
            panic!("seed stamped as a Hash, got {:?}", exprs[0].ty)
        };
        // Both writes are represented — the value is no longer the
        // placeholder, and it is not the String write alone.
        assert!(
            !matches!(**value, Ty::Var { .. }),
            "seed value still the placeholder: {value:?}"
        );
        assert_ne!(**value, Ty::Str, "monomorphized to the visible write only");
    }

    #[test]
    fn nilable_hash_write_leaves_seed_placeholder() {
        // The counterweight to the test above: `params = {}; params[k] =
        // <Str | Nil>` must NOT stamp the seed. Ruby's `Array#[]` types
        // as `Str | Nil`, but no target emits it that way (Crystal's
        // `Array(String)#[]` raises rather than returning nil), so
        // stamping it contradicts the emit and outranks the author's
        // declared `Hash[String, String]` return — Crystal rejected
        // `Router.match_parts` for returning `Hash(String, String | Nil)`.
        let seed = synth(ExprNode::Assign {
            target: LValue::Var { id: VarId(0), name: Symbol::from("params") },
            value: synth(ExprNode::Hash { entries: vec![], kwargs: false }),
        });
        let nilable = {
            let mut e = var("ap");
            e.ty = Some(optional_str());
            e
        };
        let write = send(Some(var("params")), "[]=", vec![var("name"), nilable]);
        let mut seq = synth(ExprNode::Seq { exprs: vec![seed, write] });

        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        let ctx = Ctx::default();
        typer.analyze_expr(&mut seq, &ctx);

        let ExprNode::Seq { exprs } = &*seq.node else { panic!("seq") };
        let Some(Ty::Hash { value, .. }) = exprs[0].ty.as_ref() else {
            panic!("seed is a Hash, got {:?}", exprs[0].ty)
        };
        assert!(
            matches!(**value, Ty::Var { .. }),
            "nilable write must leave the placeholder, got {value:?}"
        );
    }

    #[test]
    fn hash_map_returns_array_of_block_ret() {
        // h.map { |k, v| v.to_s } on h: Hash[Sym, Int] should be Array[Str]
        let h = {
            let mut e = var("h");
            e.ty = Some(Ty::Hash {
                key: std::sync::Arc::new(Ty::Sym),
                value: std::sync::Arc::new(Ty::Int),
            });
            e
        };
        let block_body = send(Some(var("v")), "to_s", vec![]);
        let lam = lambda(vec!["k", "v"], block_body);
        let call = synth(ExprNode::Send {
            recv: Some(h),
            method: Symbol::from("map"),
            args: vec![],
            block: Some(lam),
            parenthesized: false,
        });

        let mut expr = call;
        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        let mut ctx = Ctx::default();
        ctx.local_bindings.insert(
            Symbol::from("h"),
            Ty::Hash {
                key: std::sync::Arc::new(Ty::Sym),
                value: std::sync::Arc::new(Ty::Int),
            },
        );
        let ty = typer.analyze_expr(&mut expr, &ctx);

        assert_eq!(ty, Ty::Array { elem: std::sync::Arc::new(Ty::Str) });
    }

    #[test]
    fn hash_transform_values_changes_value_type() {
        // h.transform_values { |v| v.to_s } on Hash[Sym, Int] → Hash[Sym, Str]
        let h = {
            let mut e = var("h");
            e.ty = Some(Ty::Hash {
                key: std::sync::Arc::new(Ty::Sym),
                value: std::sync::Arc::new(Ty::Int),
            });
            e
        };
        let block_body = send(Some(var("v")), "to_s", vec![]);
        let lam = lambda(vec!["v"], block_body);
        let call = synth(ExprNode::Send {
            recv: Some(h),
            method: Symbol::from("transform_values"),
            args: vec![],
            block: Some(lam),
            parenthesized: false,
        });

        let mut expr = call;
        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        let mut ctx = Ctx::default();
        ctx.local_bindings.insert(
            Symbol::from("h"),
            Ty::Hash {
                key: std::sync::Arc::new(Ty::Sym),
                value: std::sync::Arc::new(Ty::Int),
            },
        );
        let ty = typer.analyze_expr(&mut expr, &ctx);

        assert_eq!(
            ty,
            Ty::Hash {
                key: std::sync::Arc::new(Ty::Sym),
                value: std::sync::Arc::new(Ty::Str),
            }
        );
    }

    #[test]
    fn map_without_block_falls_back_to_input_elem() {
        // arr.map (no block — Symbol-to-Proc pattern handled elsewhere)
        // should still produce a sensible Array[elem] type.
        let arr = {
            let mut e = var("arr");
            e.ty = Some(Ty::Array { elem: std::sync::Arc::new(Ty::Int) });
            e
        };
        let call = synth(ExprNode::Send {
            recv: Some(arr),
            method: Symbol::from("map"),
            args: vec![],
            block: None,
            parenthesized: false,
        });

        let mut expr = call;
        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        let mut ctx = Ctx::default();
        ctx.local_bindings.insert(
            Symbol::from("arr"),
            Ty::Array { elem: std::sync::Arc::new(Ty::Int) },
        );
        let ty = typer.analyze_expr(&mut expr, &ctx);

        assert_eq!(ty, Ty::Array { elem: std::sync::Arc::new(Ty::Int) });
    }

    // ── diagnostic annotation ─────────────────────────────────────

    #[test]
    fn incompatible_add_annotates_diagnostic_on_send() {
        // Build: `1 + "hello"` — concrete Int + Str. Body-typer should
        // annotate the enclosing Send with an IncompatibleBinop
        // diagnostic.
        let lhs = synth(ExprNode::Lit { value: Literal::Int { value: 1 } });
        let rhs = synth(ExprNode::Lit {
            value: Literal::Str { value: "hello".to_string() },
        });
        let add = synth(ExprNode::Send {
            recv: Some(lhs),
            method: Symbol::from("+"),
            args: vec![rhs],
            block: None,
            parenthesized: false,
        });

        let mut expr = add;
        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        typer.analyze_expr(&mut expr, &Ctx::default());

        let diag = expr.diagnostic().as_ref().expect("diagnostic set");
        match diag {
            crate::diagnostic::DiagnosticKind::IncompatibleBinop {
                op,
                lhs_ty,
                rhs_ty,
            } => {
                assert_eq!(op.as_str(), "+");
                assert_eq!(lhs_ty, &Ty::Int);
                assert_eq!(rhs_ty, &Ty::Str);
            }
            other => panic!("expected IncompatibleBinop, got {other:?}"),
        }
    }

    #[test]
    fn incompatible_compare_annotates_diagnostic_on_send() {
        // `1 < "hello"` — Ruby's Comparable raises on mixed types.
        // Body-typer should annotate the Send.
        let lhs = synth(ExprNode::Lit { value: Literal::Int { value: 1 } });
        let rhs = synth(ExprNode::Lit {
            value: Literal::Str { value: "hello".to_string() },
        });
        let cmp = synth(ExprNode::Send {
            recv: Some(lhs),
            method: Symbol::from("<"),
            args: vec![rhs],
            block: None,
            parenthesized: false,
        });

        let mut expr = cmp;
        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        typer.analyze_expr(&mut expr, &Ctx::default());

        let diag = expr.diagnostic().as_ref().expect("diagnostic set");
        match diag {
            crate::diagnostic::DiagnosticKind::IncompatibleBinop {
                op,
                lhs_ty,
                rhs_ty,
            } => {
                assert_eq!(op.as_str(), "<");
                assert_eq!(lhs_ty, &Ty::Int);
                assert_eq!(rhs_ty, &Ty::Str);
            }
            other => panic!("expected IncompatibleBinop, got {other:?}"),
        }
    }

    #[test]
    fn compatible_compare_leaves_diagnostic_empty() {
        // Int < Int is valid.
        let lhs = synth(ExprNode::Lit { value: Literal::Int { value: 1 } });
        let rhs = synth(ExprNode::Lit { value: Literal::Int { value: 2 } });
        let cmp = synth(ExprNode::Send {
            recv: Some(lhs),
            method: Symbol::from("<"),
            args: vec![rhs],
            block: None,
            parenthesized: false,
        });

        let mut expr = cmp;
        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        typer.analyze_expr(&mut expr, &Ctx::default());

        assert!(expr.diagnostic().is_none());
    }

    #[test]
    fn incompatible_sub_annotates_diagnostic_on_send() {
        // `"a" - "b"` — Ruby's String doesn't define `-`, NoMethodError.
        let lhs = synth(ExprNode::Lit { value: Literal::Str { value: "a".to_string() } });
        let rhs = synth(ExprNode::Lit { value: Literal::Str { value: "b".to_string() } });
        let sub = synth(ExprNode::Send {
            recv: Some(lhs),
            method: Symbol::from("-"),
            args: vec![rhs],
            block: None,
            parenthesized: false,
        });

        let mut expr = sub;
        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        typer.analyze_expr(&mut expr, &Ctx::default());

        let diag = expr.diagnostic().as_ref().expect("diagnostic set");
        match diag {
            crate::diagnostic::DiagnosticKind::IncompatibleBinop {
                op, lhs_ty, rhs_ty,
            } => {
                assert_eq!(op.as_str(), "-");
                assert_eq!(lhs_ty, &Ty::Str);
                assert_eq!(rhs_ty, &Ty::Str);
            }
            other => panic!("expected IncompatibleBinop, got {other:?}"),
        }
    }

    #[test]
    fn compatible_sub_leaves_diagnostic_empty() {
        // Int - Int is valid.
        let lhs = synth(ExprNode::Lit { value: Literal::Int { value: 5 } });
        let rhs = synth(ExprNode::Lit { value: Literal::Int { value: 2 } });
        let sub = synth(ExprNode::Send {
            recv: Some(lhs),
            method: Symbol::from("-"),
            args: vec![rhs],
            block: None,
            parenthesized: false,
        });

        let mut expr = sub;
        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        typer.analyze_expr(&mut expr, &Ctx::default());

        assert!(expr.diagnostic().is_none());
    }

    #[test]
    fn incompatible_mul_annotates_diagnostic_on_send() {
        // `{} * {}` — Hash * Hash is NoMethodError in Ruby.
        let h = || {
            let mut e = synth(ExprNode::Hash {
                entries: vec![],
                kwargs: false,
            });
            e.ty = Some(Ty::Hash {
                key: std::sync::Arc::new(Ty::Sym),
                value: std::sync::Arc::new(Ty::Int),
            });
            e
        };
        let mul = synth(ExprNode::Send {
            recv: Some(h()),
            method: Symbol::from("*"),
            args: vec![h()],
            block: None,
            parenthesized: false,
        });

        let mut expr = mul;
        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        typer.analyze_expr(&mut expr, &Ctx::default());

        let diag = expr.diagnostic().as_ref().expect("diagnostic set");
        assert!(matches!(
            diag,
            crate::diagnostic::DiagnosticKind::IncompatibleBinop { op, .. } if op.as_str() == "*"
        ));
    }

    #[test]
    fn incompatible_div_annotates_diagnostic_on_send() {
        // `"a" / 2` — String doesn't define `/`.
        let lhs = synth(ExprNode::Lit { value: Literal::Str { value: "a".to_string() } });
        let rhs = synth(ExprNode::Lit { value: Literal::Int { value: 2 } });
        let div = synth(ExprNode::Send {
            recv: Some(lhs),
            method: Symbol::from("/"),
            args: vec![rhs],
            block: None,
            parenthesized: false,
        });

        let mut expr = div;
        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        typer.analyze_expr(&mut expr, &Ctx::default());

        let diag = expr.diagnostic().as_ref().expect("diagnostic set");
        assert!(matches!(
            diag,
            crate::diagnostic::DiagnosticKind::IncompatibleBinop { op, .. } if op.as_str() == "/"
        ));
    }

    #[test]
    fn compatible_add_leaves_diagnostic_empty() {
        // Int + Int must NOT be annotated — it's valid Ruby.
        let lhs = synth(ExprNode::Lit { value: Literal::Int { value: 1 } });
        let rhs = synth(ExprNode::Lit { value: Literal::Int { value: 2 } });
        let add = synth(ExprNode::Send {
            recv: Some(lhs),
            method: Symbol::from("+"),
            args: vec![rhs],
            block: None,
            parenthesized: false,
        });

        let mut expr = add;
        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        typer.analyze_expr(&mut expr, &Ctx::default());

        assert!(expr.diagnostic().is_none());
    }

    // ── union_of lattice laws ────────────────────────────────────────
    //
    // `union_of` is THE type join: every fixpoint pass folds observed
    // types through it, and fixpoint convergence checks compare joins
    // with derived `==`. For that comparison to be semantic — and for
    // join results to be independent of the order call sites happen to
    // be visited in — the join must be commutative, associative, and
    // produce one canonical form per set of variants. These tests
    // enumerate a bounded universe of Ty shapes (chosen to cover every
    // special case inside union_of: Bottom filtering, container-spine
    // merging, nested-union flattening, dedup) and check the laws over
    // every pair and triple exhaustively.

    fn law_universe() -> Vec<Ty> {
        let class = |name: &str| Ty::Class {
            id: ClassId(Symbol::from(name)),
            args: vec![].into(),
        };
        let arr = |elem: Ty| Ty::Array { elem: std::sync::Arc::new(elem) };
        let hash = |k: Ty, v: Ty| Ty::Hash {
            key: std::sync::Arc::new(k),
            value: std::sync::Arc::new(v),
        };
        vec![
            Ty::Int,
            Ty::Str,
            Ty::Time,
            Ty::Nil,
            Ty::Untyped,
            Ty::Bottom,
            Ty::Var { var: TyVar(7) },
            class("Story"),
            class("User"),
            Ty::Relation { of: ClassId(Symbol::from("Story")) },
            Ty::Relation { of: ClassId(Symbol::from("User")) },
            arr(Ty::Int),
            arr(Ty::Str),
            arr(Ty::Var { var: TyVar(3) }),
            hash(Ty::Str, Ty::Int),
            hash(Ty::Sym, Ty::Str),
            hash(
                Ty::Var { var: TyVar(1) },
                Ty::Var { var: TyVar(2) },
            ),
            Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() },
            Ty::Union { variants: vec![Ty::Int, Ty::Str].into() },
            Ty::Union {
                variants: vec![hash(Ty::Str, Ty::Int), Ty::Nil].into(),
            },
        ]
    }

    fn class_ty(name: &str) -> Ty {
        Ty::Class { id: crate::ident::ClassId(crate::ident::Symbol::from(name)), args: vec![].into() }
    }

    /// The join as it was before the large-union index: scan for an equal
    /// variant, flatten, sort.
    fn naive_union_of(a: Ty, b: Ty) -> Ty {
        fn push(t: Ty, out: &mut Vec<Ty>) {
            match t {
                Ty::Union { variants } => variants.iter().cloned().for_each(|v| push(v, out)),
                other => match out.iter().position(|v| *v == other) {
                    Some(i) => out[i] = Ty::canonical_min(out[i].clone(), other),
                    None => out.push(other),
                },
            }
        }
        let mut out = Vec::new();
        push(a, &mut out);
        push(b, &mut out);
        Ty::canonicalize_variants(&mut out);
        Ty::Union { variants: out.into() }
    }

    #[test]
    fn large_union_join_keeps_variant_order() {
        // 200 classes joined in a scrambled order, repeatedly: the stored
        // union is the same list whichever order they arrive in, and
        // re-joining members returns it untouched.
        let names: Vec<String> = (0..200).map(|i| format!("Model{:03}", (i * 37) % 200)).collect();
        let mut stored = Ty::Nil;
        for n in &names {
            stored = union_of(stored, class_ty(n));
        }
        let Ty::Union { variants } = &stored else { panic!("{stored:?}") };
        assert_eq!(variants.len(), 201);
        assert!(variants.windows(2).all(|w| Ty::cmp_nil_last(&w[0], &w[1]).is_lt()));
        assert_eq!(variants.last(), Some(&Ty::Nil));
        let mut sorted: Vec<&str> = variants[..200]
            .iter()
            .map(|v| match v { Ty::Class { id, .. } => id.0.as_str(), other => panic!("{other:?}") })
            .collect();
        let before = sorted.clone();
        sorted.sort();
        assert_eq!(sorted, before);
        for n in names.iter().rev() {
            assert_eq!(union_of(stored.clone(), class_ty(n)), stored);
            assert_eq!(union_of(class_ty(n), stored.clone()), stored);
        }
        assert_eq!(union_of(stored.clone(), Ty::Nil), stored);
        // A new variant lands in sorted position, not at the end.
        let joined = union_of(stored.clone(), class_ty("Model0005x"));
        let Ty::Union { variants: v2 } = &joined else { panic!() };
        assert_eq!(v2.len(), 202);
        assert_eq!(joined, naive_union_of(stored.clone(), class_ty("Model0005x")));
        // A union observed against it, partly overlapping.
        let other = Ty::Union { variants: vec![class_ty("Model010"), class_ty("Zed"), Ty::Int].into() };
        assert_eq!(union_of(stored.clone(), other.clone()), naive_union_of(stored.clone(), other));
    }

    #[test]
    fn large_union_join_with_records_and_containers_matches_naive() {
        let rec = |fields: &[(&str, Ty)]| {
            let mut m = indexmap::IndexMap::new();
            for (k, v) in fields {
                m.insert(crate::ident::Symbol::from(*k), v.clone());
            }
            Ty::Record { row: crate::ty::Row { fields: m.into(), rest: None } }
        };
        let mut variants: Vec<Ty> = (0..40).map(|i| class_ty(&format!("C{i:02}"))).collect();
        variants.push(rec(&[("a", Ty::Int), ("b", Ty::Str)]));
        variants.push(Ty::Int);
        let big = naive_union_of(Ty::Union { variants: variants.into() }, Ty::Str);
        for obs in [
            rec(&[("b", Ty::Str), ("a", Ty::Int)]),
            rec(&[("a", Ty::Int), ("b", Ty::Str)]),
            Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Int) },
            Ty::Array { elem: std::sync::Arc::new(Ty::Int) },
            class_ty("C07"),
            Ty::Nil,
            Ty::Union { variants: vec![class_ty("C07"), Ty::Int].into() },
        ] {
            assert_eq!(union_of(big.clone(), obs.clone()), naive_union_of(big.clone(), obs.clone()), "{obs:?}");
            let once = union_of(big.clone(), obs.clone());
            assert_eq!(union_of(once.clone(), obs.clone()), once);
            assert_eq!(crate::analyze::unify_param_ty(big.clone(), obs.clone()), drop_pending_arms(union_of(big.clone(), obs.clone())));
        }
    }

    /// Joining members into a large stored union must not be quadratic: a
    /// scan of `==` per variant took seconds at this size, the index and
    /// containment check take milliseconds. Generous bound, so it only
    /// trips on a regression to the scan. Only the re-joins are timed:
    /// growing the union one new variant at a time still re-sorts it per
    /// join, which a debug build takes tens of seconds for at this size.
    #[test]
    fn large_union_join_is_not_quadratic() {
        let n = 4000;
        let classes: Vec<Ty> = (0..n).map(|i| class_ty(&format!("Model{i:05}"))).collect();
        let mut variants = classes.clone();
        Ty::canonicalize_variants(&mut variants);
        let mut stored = Ty::Union { variants: variants.into() };
        let Ty::Union { variants } = &stored else { panic!() };
        assert!(Ty::is_canonical_union_without_records(variants));
        let started = std::time::Instant::now();
        for c in classes.iter().step_by(7) {
            stored = union_of(stored, c.clone());
        }
        let Ty::Union { variants } = &stored else { panic!() };
        assert_eq!(variants.len(), n);
        assert!(started.elapsed() < std::time::Duration::from_secs(20), "took {:?}", started.elapsed());
    }

    #[test]
    fn union_of_bottom_is_identity() {
        for t in law_universe() {
            assert_eq!(union_of(Ty::Bottom, t.clone()), t, "Bottom ⊔ {t:?}");
            assert_eq!(union_of(t.clone(), Ty::Bottom), t, "{t:?} ⊔ Bottom");
        }
    }

    #[test]
    fn union_of_is_idempotent() {
        for t in law_universe() {
            assert_eq!(union_of(t.clone(), t.clone()), t, "{t:?} ⊔ itself");
        }
    }

    #[test]
    fn union_of_is_commutative() {
        for a in law_universe() {
            for b in law_universe() {
                assert_eq!(
                    union_of(a.clone(), b.clone()),
                    union_of(b.clone(), a.clone()),
                    "{a:?} ⊔ {b:?} must equal {b:?} ⊔ {a:?}",
                );
            }
        }
    }

    #[test]
    fn union_many_is_the_fold_of_union_of() {
        let universe = law_universe();
        let wide: Vec<Ty> = (0..60).map(|i| Ty::Class { id: ClassId(Symbol::from(format!("C{i}").as_str())), args: vec![].into() }).collect();
        let fold = |tys: &[Ty]| tys.iter().cloned().filter(|t| !matches!(t, Ty::Bottom)).reduce(union_of).unwrap_or(Ty::Bottom);
        for a in &universe {
            for b in &universe {
                for c in &universe {
                    let tys = [a.clone(), b.clone(), c.clone(), a.clone()];
                    assert_eq!(union_many(tys.to_vec()), fold(&tys), "{tys:?}");
                }
            }
            let tys: Vec<Ty> = wide.iter().cloned().chain([a.clone()]).chain(wide.iter().rev().cloned()).chain(universe.iter().cloned()).collect();
            assert_eq!(union_many(tys.clone()), fold(&tys), "{a:?} among a wide union");
        }
        let nested = Ty::Union { variants: vec![Ty::Union { variants: vec![Ty::Untyped, Ty::Nil].into() }, Ty::Nil].into() };
        let tys = vec![nested.clone(), nested.clone(), nested];
        assert_eq!(union_many(tys.clone()), fold(&tys), "a union equal to the other arms is kept as it stands");
    }

    #[test]
    fn union_of_bool_int_nil_is_structural_not_debug_order() {
        // Debug-string sort put Bool before Int; `ty_tag` puts Int first.
        let got = union_of(union_of(Ty::Bool, Ty::Int), Ty::Nil);
        assert_eq!(
            got,
            Ty::Union {
                variants: vec![Ty::Int, Ty::Bool, Ty::Nil].into()
            }
        );
    }

    #[test]
    fn union_of_is_associative() {
        let universe = law_universe();
        for a in &universe {
            for b in &universe {
                for c in &universe {
                    assert_eq!(
                        union_of(union_of(a.clone(), b.clone()), c.clone()),
                        union_of(a.clone(), union_of(b.clone(), c.clone())),
                        "({a:?} ⊔ {b:?}) ⊔ {c:?} must equal {a:?} ⊔ ({b:?} ⊔ {c:?})",
                    );
                }
            }
        }
    }

    #[test]
    fn union_of_absorbs_existing_variants() {
        // a ⊔ b then re-joining either operand must be a no-op —
        // this is what lets the fixpoint detect convergence.
        for a in law_universe() {
            for b in law_universe() {
                let joined = union_of(a.clone(), b.clone());
                assert_eq!(
                    union_of(joined.clone(), a.clone()),
                    joined,
                    "({a:?} ⊔ {b:?}) ⊔ {a:?} must absorb",
                );
                assert_eq!(
                    union_of(joined.clone(), b.clone()),
                    joined,
                    "({a:?} ⊔ {b:?}) ⊔ {b:?} must absorb",
                );
            }
        }
    }

    #[test]
    fn union_of_relations_has_no_cross_model_subtyping() {
        // `Relation{of: A} ⊔ Relation{of: A}` is itself (structural
        // equality); differing models join to a flat Union — the
        // lattice must NOT invent subtyping across models (no merged
        // spine like the Hash/Array pointwise join: two relations
        // over different models are genuinely distinct results).
        let rel = |name: &str| Ty::Relation { of: ClassId(Symbol::from(name)) };
        assert_eq!(union_of(rel("Story"), rel("Story")), rel("Story"));
        match union_of(rel("Story"), rel("Comment")) {
            Ty::Union { variants } => {
                assert_eq!(variants.len(), 2, "distinct models stay distinct variants");
                assert!(variants.iter().all(|v| matches!(v, Ty::Relation { .. })));
            }
            other => panic!("expected a union, got {other:?}"),
        }
    }

    #[test]
    fn union_of_merges_container_spines_through_unions() {
        // Regression pin for the associativity break: the Hash/Hash
        // structural join must fire even when one side arrives wrapped
        // in a Union (the `(H₁ ⊔ Nil) ⊔ H₂` association order). A flat
        // union carrying two Hash spines forces every consumer to fan
        // out per variant — union_of's own doc names that shape as the
        // harmful one.
        let h1 = Ty::Hash {
            key: std::sync::Arc::new(Ty::Str),
            value: std::sync::Arc::new(Ty::Int),
        };
        let h2 = Ty::Hash {
            key: std::sync::Arc::new(Ty::Sym),
            value: std::sync::Arc::new(Ty::Str),
        };
        let via_nil_first = union_of(union_of(h1.clone(), Ty::Nil), h2.clone());
        let via_hashes_first = union_of(union_of(h1.clone(), h2.clone()), Ty::Nil);
        assert_eq!(via_nil_first, via_hashes_first);

        let spines = match &via_nil_first {
            Ty::Union { variants } => variants
                .iter()
                .filter(|v| matches!(v, Ty::Hash { .. }))
                .count(),
            other => panic!("expected a union, got {other:?}"),
        };
        assert_eq!(spines, 1, "hash spines must merge, got {via_nil_first:?}");
    }

    fn record(fields: &[(&str, Ty)]) -> Ty {
        Ty::Record {
            row: Row {
                fields: fields.iter().map(|(k, t)| (Symbol::from(*k), t.clone())).collect(),
                rest: None,
            },
        }
    }

    fn field_order(t: &Ty) -> Vec<String> {
        match t {
            Ty::Record { row } => row.fields.keys().map(|k| k.as_str().to_string()).collect(),
            other => panic!("expected a record, got {other:?}"),
        }
    }

    /// Record rows are equal regardless of field order, so a union's
    /// canonical variant order must not depend on it either.
    #[test]
    fn union_of_orders_records_regardless_of_field_order() {
        let ab_int = record(&[("a", Ty::Int), ("b", Ty::Int)]);
        let ba_int = record(&[("b", Ty::Int), ("a", Ty::Int)]);
        let ab_str = record(&[("a", Ty::Str), ("b", Ty::Int)]);
        assert_eq!(
            union_of(ab_int.clone(), ab_str.clone()),
            union_of(ab_str.clone(), ba_int.clone()),
        );
        for (x, y) in [(ab_int.clone(), ab_str.clone()), (ba_int.clone(), ab_str.clone())] {
            check_record_laws(x, y);
        }
    }

    fn check_record_laws(x: Ty, y: Ty) {
        let universe = [x.clone(), y.clone(), Ty::Nil, Ty::Int, union_of(x, Ty::Nil), union_of(y, Ty::Str)];
        for a in &universe {
            for b in &universe {
                assert_eq!(union_of(a.clone(), b.clone()), union_of(b.clone(), a.clone()), "{a:?} ⊔ {b:?}");
                for c in &universe {
                    assert_eq!(
                        union_of(union_of(a.clone(), b.clone()), c.clone()),
                        union_of(a.clone(), union_of(b.clone(), c.clone())),
                    );
                }
            }
        }
    }

    /// Two arrivals of one record in different field orders keep one
    /// of the source orders, and the same one whichever came first:
    /// some targets emit fields in that order.
    #[test]
    fn union_of_keeps_one_source_field_order_for_equal_records() {
        let ab = record(&[("a", Ty::Int), ("b", Ty::Str)]);
        let ba = record(&[("b", Ty::Str), ("a", Ty::Int)]);
        let one = union_of(ab.clone(), ba.clone());
        let other = union_of(ba.clone(), ab.clone());
        assert_eq!(field_order(&one), field_order(&other));
        let nil_first = union_of(union_of(ba.clone(), Ty::Nil), ab.clone());
        let nil_last = union_of(union_of(ab, Ty::Nil), ba);
        let order = |t: &Ty| match t {
            Ty::Union { variants } => field_order(&variants[0]),
            other => panic!("expected a union, got {other:?}"),
        };
        assert_eq!(order(&nil_first), order(&nil_last));
        assert_eq!(order(&nil_first), field_order(&one));
    }

    // Lattice laws for every join that feeds a slot the fixpoint carries
    // from one round to the next (#617, "Any order"). A worklist that
    // visits producers in another order joins the same observations in
    // another order and grouping, so each carried-slot join has to be
    // commutative, associative and idempotent, with pending (`Var`) as
    // its identity. The universe is generated from `law_universe` plus
    // the unknown-arm shapes the joins classify, normalized through the
    // join under test (a carried slot only ever holds a join's output),
    // and every law is checked over every pair and triple.

    fn pending() -> Ty {
        Ty::Var { var: TyVar(0) }
    }

    fn carried_slot_universe(join: fn(Ty, Ty) -> Ty) -> Vec<Ty> {
        let mut raw = law_universe();
        raw.extend([
            Ty::Var { var: TyVar(2) },
            Ty::Union { variants: vec![Ty::Str, Ty::Untyped].into() },
            Ty::Union { variants: vec![Ty::Int, Ty::Var { var: TyVar(4) }].into() },
            Ty::Union { variants: vec![Ty::Untyped, Ty::Nil].into() },
            Ty::Union { variants: vec![Ty::Var { var: TyVar(5) }, Ty::Nil].into() },
            Ty::Union { variants: vec![Ty::Var { var: TyVar(6) }, Ty::Untyped, Ty::Nil].into() },
            Ty::Union {
                variants: vec![
                    Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Untyped) },
                    Ty::Nil,
                ].into(),
            },
        ]);
        let mut out: Vec<Ty> = Vec::new();
        for t in raw {
            let t = join(pending(), t);
            if !out.contains(&t) {
                out.push(t);
            }
        }
        out
    }

    fn check_carried_slot_join_laws(name: &str, join: fn(Ty, Ty) -> Ty) {
        let universe = carried_slot_universe(join);
        for a in &universe {
            assert_eq!(join(pending(), a.clone()), *a, "{name}: pending ⊔ {a:?}");
            assert_eq!(join(a.clone(), pending()), *a, "{name}: {a:?} ⊔ pending");
            assert_eq!(join(a.clone(), a.clone()), *a, "{name}: {a:?} ⊔ itself");
            for b in &universe {
                let ab = join(a.clone(), b.clone());
                assert_eq!(ab, join(b.clone(), a.clone()), "{name}: {a:?} ⊔ {b:?} must commute");
                for c in &universe {
                    assert_eq!(
                        join(ab.clone(), c.clone()),
                        join(a.clone(), join(b.clone(), c.clone())),
                        "{name}: ({a:?} ⊔ {b:?}) ⊔ {c:?} must associate",
                    );
                }
            }
        }
    }

    #[test]
    fn param_slot_join_is_a_lattice_join() {
        check_carried_slot_join_laws("unify_param_ty", crate::analyze::unify_param_ty);
    }

    /// Two pending observations: the result must not depend on which
    /// one arrived first (it kept the later one).
    #[test]
    fn param_slot_join_of_two_pending_values_commutes() {
        let (v1, v2) = (Ty::Var { var: TyVar(1) }, Ty::Var { var: TyVar(2) });
        let join = crate::analyze::unify_param_ty;
        assert_eq!(join(v1.clone(), v2.clone()), join(v2, v1));
    }

    /// An `untyped` arm inside a union is classified like a bare
    /// `untyped`, so the answer doesn't depend on whether a producer
    /// joined `Int` and `Str` first.
    #[test]
    fn param_slot_join_classifies_untyped_arms_inside_unions() {
        let join = crate::analyze::unify_param_ty;
        let str_or_untyped = Ty::Union { variants: vec![Ty::Str, Ty::Untyped].into() };
        assert_eq!(
            join(Ty::Int, str_or_untyped),
            join(join(Ty::Int, Ty::Str), Ty::Untyped),
        );
    }

    /// `nil` alone doesn't absorb `untyped` (#617, rule (a)): a nil
    /// observation beside an untyped one is no evidence the parameter
    /// is always nil. A non-nil concrete type still absorbs it.
    #[test]
    fn param_slot_join_keeps_untyped_beside_nil_alone() {
        let join = crate::analyze::unify_param_ty;
        let nil_or_untyped = Ty::Union { variants: vec![Ty::Untyped, Ty::Nil].into() };
        assert_eq!(join(Ty::Nil, Ty::Untyped), nil_or_untyped);
        assert_eq!(join(Ty::Untyped, Ty::Nil), nil_or_untyped);
        let str_or_nil = Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
        assert_eq!(join(nil_or_untyped.clone(), Ty::Str), str_or_nil);
        assert_eq!(join(Ty::Str, nil_or_untyped), str_or_nil);
    }

    /// A parameter observed as `{}` at one call site and as a filled
    /// Hash at another is that Hash, as for an ivar.
    #[test]
    fn param_slot_join_drops_pending_inside_hash_spines() {
        let filled = Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Int) };
        assert_eq!(crate::analyze::unify_param_ty(empty_hash(), filled.clone()), filled);
    }

    #[test]
    fn ivar_slot_join_is_a_lattice_join() {
        check_carried_slot_join_laws("join_ivar_slot", join_ivar_slot);
    }

    /// `@ivar = <ty>` with the value's type already stamped.
    fn ivar_write(name: &str, ty: Ty) -> Expr {
        let mut value = synth(ExprNode::Lit { value: Literal::Nil });
        value.ty = Some(ty);
        synth(ExprNode::Assign { target: LValue::Ivar { name: Symbol::from(name) }, value })
    }

    /// `@ivar[key] = <ty>`, the `[]=` Send form.
    fn ivar_index_write(name: &str, ty: Ty) -> Expr {
        let mut key = synth(ExprNode::Lit { value: Literal::Str { value: "k".to_string() } });
        key.ty = Some(Ty::Str);
        let mut value = synth(ExprNode::Lit { value: Literal::Nil });
        value.ty = Some(ty);
        synth(ExprNode::Send {
            recv: Some(synth(ExprNode::Ivar { name: Symbol::from(name) })),
            method: Symbol::from("[]="),
            args: vec![key, value],
            block: None,
            parenthesized: false,
        })
    }

    /// The ivar's harvested type after `stmts`, run in the order given.
    fn harvested_ivar(name: &str, stmts: Vec<Expr>) -> Ty {
        let mut out = HashMap::default();
        crate::analyze::extract_ivar_assignments(&synth(ExprNode::Seq { exprs: stmts }), &mut out);
        out.remove(&Symbol::from(name)).expect("ivar harvested")
    }

    fn empty_hash() -> Ty {
        Ty::Hash { key: std::sync::Arc::new(Ty::Var { var: TyVar(0) }), value: std::sync::Arc::new(Ty::Var { var: TyVar(0) }) }
    }

    /// `@h = {}` and `@h[k] = v` give one type whichever is harvested
    /// first: the `{}` literal's `Var`s are pending in both joins.
    #[test]
    fn empty_hash_seed_and_index_writes_join_in_any_order() {
        let seed_first = harvested_ivar("h", vec![
            ivar_write("h", empty_hash()),
            ivar_index_write("h", Ty::Int),
            ivar_index_write("h", Ty::Str),
        ]);
        let writes_first = harvested_ivar("h", vec![
            ivar_index_write("h", Ty::Int),
            ivar_index_write("h", Ty::Str),
            ivar_write("h", empty_hash()),
        ]);
        let want = Ty::Hash {
            key: std::sync::Arc::new(Ty::Str),
            value: std::sync::Arc::new(Ty::Union { variants: vec![Ty::Int, Ty::Str].into() }),
        };
        assert_eq!(seed_first, want);
        assert_eq!(writes_first, want);
    }

    /// A nullable Hash ivar (`@data = nil` on one path, `{}` on
    /// another) still records its `[]=` writes. Ignoring them left
    /// `Hash[Var, Var] | Nil` (or the first write's value type) after
    /// a `String` and an `Integer` were stored, the shape of the
    /// unsound `@data` typing on #617's soundness frontier.
    #[test]
    fn index_writes_widen_a_nullable_hash_ivar() {
        let want = Ty::Union {
            variants: vec![
                Ty::Hash {
                    key: std::sync::Arc::new(Ty::Str),
                    value: std::sync::Arc::new(Ty::Union { variants: vec![Ty::Int, Ty::Str].into() }),
                },
                Ty::Nil,
            ].into(),
        };
        let seeded = harvested_ivar("data", vec![
            ivar_write("data", Ty::Nil),
            ivar_write("data", empty_hash()),
            ivar_index_write("data", Ty::Str),
            ivar_index_write("data", Ty::Int),
        ]);
        assert_eq!(seeded, want);
        let written_first = harvested_ivar("data", vec![
            ivar_index_write("data", Ty::Str),
            ivar_write("data", Ty::Nil),
            ivar_index_write("data", Ty::Int),
            ivar_write("data", empty_hash()),
        ]);
        assert_eq!(written_first, want);
    }

    /// `_kinds[k] = v` through a reader of `@kinds` (`def _kinds =
    /// @kinds ||= {}`) types `@kinds` as `@kinds[k] = v` does. A
    /// receiverless call of a method that is not such a reader writes
    /// no ivar.
    #[test]
    fn index_writes_through_a_memoizing_reader_type_its_ivar() {
        let through = |reader: &str, ty: Ty| {
            let mut write = ivar_index_write("unused", ty);
            if let ExprNode::Send { recv: Some(recv), .. } = &mut *write.node {
                *recv = synth(ExprNode::Send {
                    recv: None,
                    method: Symbol::from(reader),
                    args: vec![],
                    block: None,
                    parenthesized: false,
                });
            }
            write
        };
        let mut readers: HashMap<Symbol, Symbol> = HashMap::default();
        readers.insert(Symbol::from("_kinds"), Symbol::from("kinds"));
        let env = crate::analyze::ivar_set::IvarNameEnv {
            self_class: None,
            owned: None,
            lookup: None,
            models_by_ivar: None,
            hash_readers: Some(&readers),
            untyped_keys: false,
        };
        let mut out = HashMap::default();
        let body = synth(ExprNode::Seq { exprs: vec![
            through("_kinds", Ty::Int),
            through("_kinds", Ty::Str),
            through("other", Ty::Float),
        ] });
        crate::analyze::extract_ivar_assignments_in(&body, &mut out, &env);
        let want = Ty::Hash {
            key: std::sync::Arc::new(Ty::Str),
            value: std::sync::Arc::new(Ty::Union { variants: vec![Ty::Int, Ty::Str].into() }),
        };
        assert_eq!(out.remove(&Symbol::from("kinds")), Some(want));
        assert!(out.is_empty(), "{out:?}");
    }

    /// A later same-name definition that is not a reader overrides the
    /// reader, so the name is no ivar's reader: a write through it must
    /// not join the first definition's ivar.
    #[test]
    fn a_reader_overridden_by_a_non_reader_is_no_reader() {
        use crate::dialect::{AccessorKind, MethodDef, MethodReceiver, MethodVisibility};
        let def = |name: &str, body: Expr| MethodDef {
            visibility: MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: crate::span::Span::synthetic(),
            name: Symbol::from(name),
            receiver: MethodReceiver::Instance,
            params: Vec::new(),
            body,
            signature: None,
            effects: crate::effect::EffectSet::default(),
            enclosing_class: None,
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        };
        let reader = |ivar: &str| synth(ExprNode::Ivar { name: Symbol::from(ivar) });
        let other = || synth(ExprNode::Lit { value: Literal::Nil });
        let methods = vec![
            def("_kinds", reader("kinds")),
            def("_kinds", other()),
            def("_names", other()),
            def("_names", reader("names")),
            def("_tags", reader("tags")),
        ];
        let readers = crate::analyze::hash_readers(methods.iter(), MethodReceiver::Instance);
        let mut want: HashMap<Symbol, Symbol> = HashMap::default();
        want.insert(Symbol::from("_tags"), Symbol::from("tags"));
        assert_eq!(readers, want);
    }

    /// The widening still leaves an ivar holding a class instance (or
    /// a nullable one) alone: that class's own `[]=` runs, not Hash's.
    #[test]
    fn index_writes_leave_a_class_instance_ivar_alone() {
        let foo = Ty::Class { id: ClassId(Symbol::from("Foo")), args: vec![].into() };
        let nullable_foo = Ty::Union { variants: vec![foo, Ty::Nil].into() };
        let got = harvested_ivar("x", vec![
            ivar_write("x", nullable_foo.clone()),
            ivar_index_write("x", Ty::Int),
        ]);
        assert_eq!(got, nullable_foo);
    }

    /// Every order of `stmts`, for the order-independence checks below.
    fn permutations(stmts: Vec<Expr>) -> Vec<Vec<Expr>> {
        if stmts.len() <= 1 {
            return vec![stmts];
        }
        let mut out = Vec::new();
        for i in 0..stmts.len() {
            let mut rest = stmts.clone();
            let first = rest.remove(i);
            for mut tail in permutations(rest) {
                tail.insert(0, first.clone());
                out.push(tail);
            }
        }
        out
    }

    /// A `[]=` write harvested before the `{}` seed is kept, whatever
    /// the slot holds when it arrives (nothing, `nil` or a pending
    /// `Var`): the harvest gives one type in every statement order.
    #[test]
    fn index_writes_before_the_hash_seed_are_kept_in_any_order() {
        let want_nullable = Ty::Union {
            variants: vec![
                Ty::Hash {
                    key: std::sync::Arc::new(Ty::Str),
                    value: std::sync::Arc::new(Ty::Union { variants: vec![Ty::Int, Ty::Str].into() }),
                },
                Ty::Nil,
            ].into(),
        };
        let stmts = vec![
            ivar_write("data", Ty::Nil),
            ivar_write("data", empty_hash()),
            ivar_index_write("data", Ty::Str),
            ivar_index_write("data", Ty::Int),
        ];
        for order in permutations(stmts) {
            assert_eq!(harvested_ivar("data", order.clone()), want_nullable, "order {order:?}");
        }
        let want = Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Int) };
        let stmts = vec![
            ivar_write("data", Ty::Var { var: TyVar(3) }),
            ivar_write("data", empty_hash()),
            ivar_index_write("data", Ty::Int),
        ];
        for order in permutations(stmts) {
            assert_eq!(harvested_ivar("data", order.clone()), want, "order {order:?}");
        }
    }

    /// A class instance's `[]=` is that class's, before or after the
    /// instance is assigned.
    #[test]
    fn index_writes_leave_a_class_instance_ivar_alone_in_any_order() {
        let foo = Ty::Class { id: ClassId(Symbol::from("Foo")), args: vec![].into() };
        let nullable_foo = Ty::Union { variants: vec![foo, Ty::Nil].into() };
        for order in permutations(vec![ivar_write("x", nullable_foo.clone()), ivar_index_write("x", Ty::Int)]) {
            assert_eq!(harvested_ivar("x", order), nullable_foo);
        }
    }

    #[test]
    fn concrete_value_shapes_are_truthy_for_boolean_operators() {
        let values = [
            Ty::Date,
            Ty::Tuple { elems: vec![Ty::Int].into() },
            Ty::Record { row: Row::default() },
            Ty::Fn(Box::new(crate::ty::FnTy {
                params: Vec::new().into(), block: None, ret: std::sync::Arc::new(Ty::Str),
                effects: crate::effect::EffectSet::pure(),
            })),
        ];
        for left in values {
            assert!(never_falsy(&left), "{left:?} must short-circuit `||`");
            assert_eq!(falsy_part(&left), None, "{left:?} must yield the right arm of `&&`");
        }
    }

    #[test]
    fn nil_arms_of_concrete_value_unions_remain_falsy() {
        for truthy in [
            Ty::Date,
            Ty::Tuple { elems: vec![Ty::Int].into() },
            Ty::Record { row: Row::default() },
            Ty::Fn(Box::new(crate::ty::FnTy {
                params: Vec::new().into(), block: None, ret: std::sync::Arc::new(Ty::Str),
                effects: crate::effect::EffectSet::pure(),
            })),
        ] {
            let left = Ty::Union { variants: vec![truthy, Ty::Nil].into() };
            assert!(!never_falsy(&left), "{left:?} must not always short-circuit `||`");
            assert_eq!(falsy_part(&left), Some(Ty::Nil), "{left:?} must retain nil for `&&`");
        }
    }

    #[test]
    fn case_match_hash_pattern_binds_value_omission_key_from_hash_value_ty() {
        use crate::expr::{MatchArm, MatchPattern};

        // case h
        // in {status: "ok", data:}
        //   data
        // end
        //
        // `h` is statically `Hash[Sym, Str]`; the value-omission bind
        // `data:` should type as the hash's uniform value type (`Str`),
        // and so should the arm body that reads it back.
        let h_ty = Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Str) };
        let pattern = MatchPattern::Hash {
            constant: None,
            pairs: vec![
                (
                    Symbol::from("status"),
                    Some(MatchPattern::Value {
                        expr: synth(ExprNode::Lit {
                            value: Literal::Str { value: "ok".to_string() },
                        }),
                    }),
                ),
                (Symbol::from("data"), None),
            ],
            rest: None,
        };
        let arm = MatchArm { pattern, guard: None, body: var("data") };
        let mut expr = synth(ExprNode::CaseMatch {
            scrutinee: var("h"),
            arms: vec![arm],
            else_body: None,
        });

        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        let ctx = ctx_with_local("h", h_ty);
        let ty = typer.analyze_expr(&mut expr, &ctx);
        assert_eq!(ty, Ty::Str, "case/in result should be the arm body's type");

        let ExprNode::CaseMatch { arms, .. } = &*expr.node else {
            panic!("expected CaseMatch, got {:?}", expr.node);
        };
        assert_eq!(
            arms[0].body.ty,
            Some(Ty::Str),
            "`data` should read as the hash's value type, not Untyped"
        );
    }

    #[test]
    fn case_match_array_pattern_with_constant_binds_untyped() {
        use crate::expr::{MatchArm, MatchPattern};

        // case r
        // in Success(page)
        //   page
        // else
        //   nil
        // end
        //
        // `Success` is an unregistered (gem) class — a constant-
        // narrowed pattern's bindings type `Untyped`, a deliberate
        // gradual opt-out rather than an error (mirrors how a bare
        // `Const` read of an unknown class always resolves rather than
        // failing to type at all).
        let pattern = MatchPattern::Array {
            constant: Some(synth(ExprNode::Const { path: vec![Symbol::from("Success")] })),
            pre: vec![MatchPattern::Bind { name: Symbol::from("page") }],
            rest: None,
            post: vec![],
        };
        let arm = MatchArm { pattern, guard: None, body: var("page") };
        let mut expr = synth(ExprNode::CaseMatch {
            scrutinee: var("r"),
            arms: vec![arm],
            else_body: Some(nil_lit()),
        });

        let classes = empty_classes();
        let typer = BodyTyper::new(&classes);
        let ctx = ctx_with_local("r", Ty::Untyped);
        typer.analyze_expr(&mut expr, &ctx);

        let ExprNode::CaseMatch { arms, .. } = &*expr.node else {
            panic!("expected CaseMatch, got {:?}", expr.node);
        };
        assert_eq!(arms[0].body.ty, Some(Ty::Untyped));
    }

    fn declared_sym_str_hash() -> Ty {
        Ty::Hash {
            key: std::sync::Arc::new(Ty::Sym),
            value: std::sync::Arc::new(Ty::Str),
        }
    }

    fn empty_hash_lit() -> Expr {
        synth(ExprNode::Hash {
            entries: vec![],
            kwargs: false,
        })
    }

    fn assert_stamped_sym_str_hash(e: &Expr) {
        match e.ty.as_ref() {
            Some(Ty::Hash { key, value }) => {
                assert!(matches!(key.as_ref(), Ty::Sym), "key={key:?}");
                assert!(matches!(value.as_ref(), Ty::Str), "value={value:?}");
            }
            other => panic!("expected Hash[Symbol, String], got {other:?}"),
        }
    }

    /// Declared Hash return must stamp both arms of a trailing `If`
    /// that yields bare `{}` (CodeRabbit: stop-at-If gap).
    #[test]
    fn stamp_empty_return_covers_if_branch_tails() {
        let expected = declared_sym_str_hash();
        let mut body = synth(ExprNode::If {
            cond: var("flag"),
            then_branch: empty_hash_lit(),
            else_branch: empty_hash_lit(),
        });
        stamp_expected_on_empty_return_tail(&mut body, &expected);
        let ExprNode::If {
            then_branch,
            else_branch,
            ..
        } = &*body.node
        else {
            panic!("expected If");
        };
        assert_stamped_sym_str_hash(then_branch);
        assert_stamped_sym_str_hash(else_branch);
    }

    /// An earlier `return {}` in a sequence must be stamped even when
    /// the value-producing tail is something else.
    #[test]
    fn stamp_empty_return_covers_early_return_in_seq() {
        let expected = declared_sym_str_hash();
        let mut body = synth(ExprNode::Seq {
            exprs: vec![
                synth(ExprNode::Return {
                    value: empty_hash_lit(),
                }),
                nil_lit(),
            ],
        });
        stamp_expected_on_empty_return_tail(&mut body, &expected);
        let ExprNode::Seq { exprs } = &*body.node else {
            panic!("expected Seq");
        };
        let ExprNode::Return { value } = &*exprs[0].node else {
            panic!("expected Return");
        };
        assert_stamped_sym_str_hash(value);
        assert!(
            exprs[1].ty.is_none(),
            "non-return mid/tail Nil must not be stamped as Hash"
        );
    }

    /// `return {}` inside `while` exits the enclosing method and must
    /// receive the declared Hash shape (CodeRabbit follow-up).
    #[test]
    fn stamp_empty_return_covers_return_inside_while() {
        let expected = declared_sym_str_hash();
        let mut body = synth(ExprNode::While {
            cond: var("flag"),
            body: synth(ExprNode::Return {
                value: empty_hash_lit(),
            }),
            until_form: false,
        });
        stamp_expected_on_empty_return_tail(&mut body, &expected);
        let ExprNode::While { body: loop_body, .. } = &*body.node else {
            panic!("expected While");
        };
        let ExprNode::Return { value } = &*loop_body.node else {
            panic!("expected Return in While body");
        };
        assert_stamped_sym_str_hash(value);
    }

    /// `return {}` in an attached method block (`Send.block` Lambda)
    /// exits the enclosing method; stamp it. A Lambda passed as an
    /// ordinary arg is left alone.
    #[test]
    fn stamp_empty_return_covers_return_in_send_block_not_arg_lambda() {
        let expected = declared_sym_str_hash();
        let block_lambda = synth(ExprNode::Lambda {
            params: vec![],
            rest_param: None,
            extra_params: vec![],
            block_param: None,
            block_locals: Vec::new(),
            body: synth(ExprNode::Return {
                value: empty_hash_lit(),
            }),
            block_style: Default::default(),
        });
        let arg_lambda = synth(ExprNode::Lambda {
            params: vec![],
            rest_param: None,
            extra_params: vec![],
            block_param: None,
            block_locals: Vec::new(),
            body: synth(ExprNode::Return {
                value: empty_hash_lit(),
            }),
            block_style: Default::default(),
        });
        let mut body = synth(ExprNode::Send {
            recv: None,
            method: Symbol::from("each"),
            args: vec![arg_lambda],
            block: Some(block_lambda),
            parenthesized: false,
        });
        stamp_expected_on_empty_return_tail(&mut body, &expected);
        let ExprNode::Send { args, block, .. } = &*body.node else {
            panic!("expected Send");
        };
        let ExprNode::Lambda { body: block_body, .. } = &*block.as_ref().unwrap().node else {
            panic!("expected block Lambda");
        };
        let ExprNode::Return { value } = &*block_body.node else {
            panic!("expected Return in block");
        };
        assert_stamped_sym_str_hash(value);
        let ExprNode::Lambda { body: arg_body, .. } = &*args[0].node else {
            panic!("expected arg Lambda");
        };
        let ExprNode::Return { value: arg_ret } = &*arg_body.node else {
            panic!("expected Return in arg lambda");
        };
        assert!(
            arg_ret.ty.is_none(),
            "arg-position lambda return must not inherit the method Hash return"
        );
    }

    /// `lambda { return {} }` / `define_method(...) { return {} }` are
    /// closure-local (same carve-out as `collect_return_types`); do not
    /// stamp the enclosing method's Hash return onto them.
    #[test]
    fn stamp_empty_return_skips_lambda_and_define_method_blocks() {
        let expected = declared_sym_str_hash();
        for method in ["lambda", "define_method"] {
            let block = synth(ExprNode::Lambda {
                params: vec![],
                rest_param: None,
                extra_params: vec![],
                block_param: None,
                block_locals: Vec::new(),
                body: synth(ExprNode::Return {
                    value: empty_hash_lit(),
                }),
                block_style: Default::default(),
            });
            let mut body = synth(ExprNode::Send {
                recv: None,
                method: Symbol::from(method),
                args: vec![],
                block: Some(block),
                parenthesized: false,
            });
            stamp_expected_on_empty_return_tail(&mut body, &expected);
            let ExprNode::Send { block, .. } = &*body.node else {
                panic!("expected Send");
            };
            let ExprNode::Lambda { body: block_body, .. } = &*block.as_ref().unwrap().node else {
                panic!("expected block Lambda");
            };
            let ExprNode::Return { value } = &*block_body.node else {
                panic!("expected Return in {method} block");
            };
            assert!(
                value.ty.is_none(),
                "{method} block return must not inherit the enclosing Hash return"
            );
        }
    }
}

/// The type a `filter_map` block keeps when its value is `l && r`.
/// Whatever stops the `&&` is falsy (`nil` or `false`), and
/// `filter_map` drops it, so only `r`'s type reaches the result. The
/// caller strips `r`'s nil as for any `filter_map`. `None` when the
/// block's value is something else, or `r` has no type yet.
///
/// Only the `&&` at the block's tail: there `l`'s Bool can only be
/// `false`. A block answering a plain Bool keeps its `true`s. A value
/// the block yields by `next` is an element too, so its type joins
/// `r`'s. A `break` answers the whole call instead, so a block with one
/// keeps its usual typing.
fn filter_map_and_value(body: &Expr) -> Option<Ty> {
    let tail = match &*body.node {
        ExprNode::Seq { exprs } => exprs.last()?,
        _ => body,
    };
    let ExprNode::BoolOp { op: crate::expr::BoolOpKind::And, right, .. } = &*tail.node else {
        return None;
    };
    let mut yielded = vec![super::Analyzer::class_object_return_ty(right)?];
    if !block_exits(body, &mut yielded, true) {
        return None;
    }
    yielded.into_iter().reduce(union_of)
}

/// Return type of a `Current.set(...) { ... }` block: normal body completion
/// joined with every escaping `next` and `break` value owned by this block
/// (skipping inner lambdas and loops, which own their own `next`/`break`).
fn current_set_block_ret(body: &Expr) -> Ty {
    fn collect_jumps(e: &Expr, out: &mut Vec<Ty>) {
        match &*e.node {
            ExprNode::Next { value } | ExprNode::Break { value } => match value {
                None => out.push(Ty::Nil),
                Some(v) => {
                    out.push(super::Analyzer::class_object_expr_ty(v).unwrap_or(Ty::Untyped));
                    collect_jumps(v, out);
                }
            },
            ExprNode::Lambda { .. } | ExprNode::While { .. } => {}
            _ => e.node.for_each_child(&mut |child| collect_jumps(child, out)),
        }
    }
    let mut exits = Vec::new();
    collect_jumps(body, &mut exits);
    if let Some(ty) = super::Analyzer::class_object_expr_ty(body)
        && !matches!(ty, Ty::Bottom)
    {
        exits.push(ty);
    }
    if exits.is_empty() {
        body.ty.clone().unwrap_or(Ty::Nil)
    } else {
        union_many(exits)
    }
}

/// Collect this block's `next` values, leaving out inner blocks and loops,
/// which own their `next`. A bare `next` is nil; only `filter_map` drops
/// a literal `next false`. `false` on a `break` or an untyped value.
fn block_exits(e: &Expr, yielded: &mut Vec<Ty>, drop_false: bool) -> bool {
    match &*e.node {
        ExprNode::Break { .. } => false,
        ExprNode::Next { value } => match value {
            None => {
                yielded.push(Ty::Nil);
                true
            }
            // `filter_map` drops a `next false` as it drops the `&&`'s false: no element
            Some(v) if drop_false && matches!(&*v.node, ExprNode::Lit { value: crate::expr::Literal::Bool { value: false } }) => true,
            Some(v) => match super::Analyzer::class_object_return_ty(v) {
                Some(ty) => {
                    yielded.push(ty);
                    block_exits(v, yielded, drop_false)
                }
                None => false,
            },
        },
        ExprNode::Lambda { .. } | ExprNode::While { .. } => true,
        _ => {
            let mut ok = true;
            e.node.for_each_child(&mut |child| ok &= block_exits(child, yielded, drop_false));
            ok
        }
    }
}

pub(super) fn class_object_boolop_ty(left: &Expr, op: crate::expr::BoolOpKind, surface: crate::expr::BoolOpSurface, right: &Expr) -> Option<Ty> {
    use crate::expr::BoolOpKind::{And, Or};
    let lt = super::Analyzer::class_object_expr_ty(left)?;
    // `a&.b` stops at `nil` alone.
    let safe = crate::expr::is_safe_navigation(op, surface, left);
    let falsy = matches!(lt, Ty::Nil)
        || !safe && matches!(&*left.node, ExprNode::Lit { value: Literal::Bool { value: false } });
    let truthy = never_falsy(&lt)
        || matches!(&*left.node, ExprNode::Lit { value: Literal::Bool { value: true } });
    let right = || super::Analyzer::class_object_expr_ty(right);
    Some(match op {
        Or if truthy => lt,
        And if falsy => lt,
        Or if falsy => right()?,
        And if truthy => right()?,
        Or => union_of(narrowing::remove_nil(&lt), right()?),
        And => match (if safe { without_false(&lt) } else { Some(lt) }).as_ref().and_then(falsy_part) {
            Some(f) => union_of(f, right()?),
            None => right()?,
        },
    })
}

fn without_false(ty: &Ty) -> Option<Ty> {
    match ty {
        Ty::Bool => None,
        Ty::Union { variants } => {
            let kept: Vec<Ty> = variants.iter().filter_map(without_false).collect();
            match kept.len() {
                0 => None,
                1 => kept.into_iter().next(),
                _ => Some(Ty::Union { variants: kept.into() }),
            }
        }
        t => Some(t.clone()),
    }
}

/// The arms of `ty` a falsy value can come from -- `nil`, `false`, and
/// anything not known to be truthy. `None` when there are none.
fn falsy_part(ty: &Ty) -> Option<Ty> {
    match ty {
        Ty::Union { variants } => {
            let kept: Vec<Ty> = variants.iter().filter_map(falsy_part).collect();
            match kept.len() {
                0 => None,
                1 => kept.into_iter().next(),
                _ => Some(Ty::Union { variants: kept.into() }),
            }
        }
        t if never_falsy(t) => None,
        t => Some(t.clone()),
    }
}

/// The locals `body` binds other than by `x ||= v`: an assignment, a destructuring, another compound assignment, a block parameter.
pub(crate) fn rebound_locals(body: &Expr) -> crate::det::HashSet<Symbol> {
    fn walk(e: &Expr, out: &mut crate::det::HashSet<Symbol>) {
        match &*e.node {
            ExprNode::Assign { target: LValue::Var { name, .. }, .. } => {
                out.insert(name.clone());
            }
            ExprNode::OpAssign { target: LValue::Var { name, .. }, op, .. } if !matches!(op, crate::expr::OpAssignOp::OrOr) => {
                out.insert(name.clone());
            }
            ExprNode::MultiAssign { targets, .. } => {
                for t in targets {
                    if let LValue::Var { name, .. } = t {
                        out.insert(name.clone());
                    }
                }
            }
            ExprNode::Lambda { params, rest_param, extra_params, block_param, .. } => {
                out.extend(params.iter().chain(rest_param.iter()).chain(block_param.iter()).cloned());
                out.extend(extra_params.iter().map(|p| p.name.clone()));
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, out));
    }
    let mut out = crate::det::HashSet::default();
    walk(body, &mut out);
    out
}

/// The locals a `x ||= v` anywhere in `body` assigns.
pub(crate) fn or_assigned_locals(body: &Expr) -> crate::det::HashSet<Symbol> {
    fn walk(e: &Expr, out: &mut crate::det::HashSet<Symbol>) {
        if let ExprNode::OpAssign { target: LValue::Var { name, .. }, op: crate::expr::OpAssignOp::OrOr, .. } = &*e.node {
            out.insert(name.clone());
        }
        e.node.for_each_child(&mut |c| walk(c, out));
    }
    let mut out = crate::det::HashSet::default();
    walk(body, &mut out);
    out
}

/// Can this type NEVER be Ruby-falsy?
///
/// Ruby's falsy set is exactly `nil` and `false`; every other object,
/// `0` and `""` included, is truthy. So a type that admits neither
/// makes `x || y` short-circuit on every run, and the result is `x`'s
/// type rather than a union with `y`'s.
///
/// A whitelist, not a blacklist: `Untyped`, `Var` and anything else the
/// enum grows must fall through to the union, because being wrong here
/// drops a real arm from a real type.
pub(crate) fn never_falsy(ty: &Ty) -> bool {
    match ty {
        Ty::Int
        | Ty::Float
        | Ty::Str
        | Ty::Sym
        | Ty::Date
        | Ty::Time
        | Ty::Array { .. }
        | Ty::Hash { .. }
        | Ty::Tuple { .. }
        | Ty::Record { .. }
        | Ty::Relation { .. }
        | Ty::Fn(_) => true,
        // `Object` and `BasicObject` (and `Kernel`, included in `Object`)
        // admit `nil` and `false`, as do `NilClass` and `FalseClass`.
        Ty::Class { id, .. } => !matches!(
            id.0.as_str().trim_start_matches("::"),
            "Object" | "BasicObject" | "Kernel" | "NilClass" | "FalseClass"
        ),
        // `Bool` is the whole point of the exclusion — it is the one
        // scalar that carries `false`.
        Ty::Union { variants } => variants.iter().all(never_falsy),
        _ => false,
    }
}

// Not the `(str, now)` form: only one argument is grounded to `ActiveSupport.parse_time` / `zone_parse`.
fn time_parse_ty(recv: &Expr, method: &Symbol, args: &[Expr]) -> Option<Ty> {
    if method.as_str() == "strptime" && args.len() == 2 && crate::emit::ruby::is_time_zone_call(recv) {
        return Some(Ty::Union { variants: vec![Ty::Time, Ty::Nil].into() });
    }
    if method.as_str() != "parse" || args.len() != 1 {
        return None;
    }
    if is_time_const(recv) {
        return Some(Ty::Time);
    }
    match &*recv.node {
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "zone" && args.is_empty() && is_time_const(r) =>
        {
            Some(Ty::Union { variants: vec![Ty::Time, Ty::Nil].into() })
        }
        _ => None,
    }
}

#[derive(Clone, PartialEq, Eq)]
enum PureReceiver {
    Local(Symbol),
    Ivar(Symbol),
    SelfRef,
}

fn pure_is_a_const_send(expr: &Expr) -> Option<(PureReceiver, &Expr)> {
    let ExprNode::Send { recv, method, args, block: None, .. } = &*expr.node else {
        return None;
    };
    if !matches!(method.as_str(), "is_a?" | "kind_of?") {
        return None;
    }
    let [arg] = args.as_slice() else {
        return None;
    };
    if !matches!(&*arg.node, ExprNode::Const { .. }) {
        return None;
    }
    let pure_recv = match recv.as_ref().map(|r| &*r.node) {
        None | Some(ExprNode::SelfRef) => PureReceiver::SelfRef,
        Some(ExprNode::Var { name, .. }) => PureReceiver::Local(name.clone()),
        Some(ExprNode::Ivar { name }) => PureReceiver::Ivar(name.clone()),
        _ => return None,
    };
    Some((pure_recv, arg))
}

fn pure_is_a_const_send_mut(expr: &mut Expr) -> Option<(PureReceiver, &mut Expr)> {
    let ExprNode::Send { recv, method, args, block: None, .. } = &mut *expr.node else {
        return None;
    };
    if !matches!(method.as_str(), "is_a?" | "kind_of?") {
        return None;
    }
    let [arg] = args.as_mut_slice() else {
        return None;
    };
    if !matches!(&*arg.node, ExprNode::Const { .. }) {
        return None;
    }
    let pure_recv = match recv.as_ref().map(|r| &*r.node) {
        None | Some(ExprNode::SelfRef) => PureReceiver::SelfRef,
        Some(ExprNode::Var { name, .. }) => PureReceiver::Local(name.clone()),
        Some(ExprNode::Ivar { name }) => PureReceiver::Ivar(name.clone()),
        _ => return None,
    };
    Some((pure_recv, arg))
}

fn flatten_or_leaves<'b>(expr: &'b Expr, out: &mut Vec<&'b Expr>) {
    if let ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, left, right, .. } = &*expr.node {
        flatten_or_leaves(left, out);
        flatten_or_leaves(right, out);
    } else {
        out.push(expr);
    }
}

fn flatten_or_leaves_mut<'b>(expr: &'b mut Expr, out: &mut Vec<&'b mut Expr>) {
    if matches!(&*expr.node, ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, .. }) {
        if let ExprNode::BoolOp { left, right, .. } = &mut *expr.node {
            flatten_or_leaves_mut(left, out);
            flatten_or_leaves_mut(right, out);
        }
    } else {
        out.push(expr);
    }
}

fn prune_or_leaves(expr: Expr, drop: &[bool], cursor: &mut usize) -> Option<Expr> {
    if matches!(&*expr.node, ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, .. }) {
        let Expr { span, node, ty, effects, leading_blank_line, cold, decisions } = expr;
        let ExprNode::BoolOp { op, surface, left, right } = *node else { unreachable!() };
        let left_kept = prune_or_leaves(left, drop, cursor);
        let right_kept = prune_or_leaves(right, drop, cursor);
        match (left_kept, right_kept) {
            (Some(l), Some(r)) => Some(Expr {
                span,
                node: Box::new(ExprNode::BoolOp { op, surface, left: l, right: r }),
                ty,
                effects,
                leading_blank_line,
                cold,
                decisions,
            }),
            (Some(kept), None) | (None, Some(kept)) => Some(kept),
            (None, None) => None,
        }
    } else {
        let idx = *cursor;
        *cursor += 1;
        if drop[idx] { None } else { Some(expr) }
    }
}

impl BodyTyper<'_> {
    /// Whether `expr` is an unmodeled reference to `ActiveSupport::TimeWithZone`
    /// (not an app-defined class, module, or value constant — even when a value
    /// constant is still untyped in pass 1 or read from an unindexed ERB view).
    fn is_unmodeled_time_with_zone_const(&self, expr: &Expr) -> bool {
        let ExprNode::Const { path } = &*expr.node else {
            return false;
        };
        if written_class_id(path).0.as_str() != "ActiveSupport::TimeWithZone" {
            return false;
        }
        let Some(resolver) = self.const_resolver.as_ref() else {
            return false;
        };
        let generated = expr.span.file.0 == 0
            || expr.decisions & crate::expr::GENERATED_CONST_REF != 0;
        if !generated
            && matches!(
                resolver.reference(expr.span, path),
                Some(Some(ResolvedConstant::Value { .. } | ResolvedConstant::Namespace { .. }))
            )
        {
            return false;
        }
        // Covers generated refs, unindexed files (e.g. ERB views where `reference` returns
        // `None`), and load-order `Some(None)` misses whenever the app defines top-level
        // `ActiveSupport::TimeWithZone` as a constant or namespace.
        if resolver.has_source_constant("ActiveSupport::TimeWithZone")
            || resolver.has_source_namespace("ActiveSupport::TimeWithZone")
        {
            return false;
        }
        matches!(expr.ty.as_ref(), Some(Ty::Var { .. }))
            || (expr.decisions & crate::expr::RESOLVED_CLASS_REF == 0
                && matches!(
                    expr.ty.as_ref(),
                    Some(Ty::Class { id, args })
                        if args.is_empty() && id.0.as_str() == "ActiveSupport::TimeWithZone"
                )
                && !self
                    .classes()
                    .contains_key(&ClassId(Symbol::from("ActiveSupport::TimeWithZone"))))
    }

    fn is_ruby_time_class_const(&self, expr: &Expr, ctx: &Ctx) -> bool {
        let ExprNode::Const { path } = &*expr.node else {
            return false;
        };
        if written_class_id(path).0.as_str() != "Time" {
            return false;
        }
        // In unindexed files (e.g. ERB views), `is_class_object` consults
        // `ctx.constants.get_global("Time")`, so any app value constant whose
        // bare/last segment is `Time` is conservatively rejected there rather
        // than risking a false positive.
        if expr.decisions & crate::expr::RESOLVED_CLASS_REF == 0
            && let Some(resolver) = self.const_resolver.as_ref()
            && resolver.has_source_constant("Time")
            && !resolver.has_source_namespace("Time")
        {
            return false;
        }
        crate::expr::ExprCold::diagnostic(&expr.cold).is_none()
            && self.is_class_object(expr, ctx)
            && matches!(
                expr.ty.as_ref(),
                Some(Ty::Class { id, args }) if args.is_empty() && id.0.as_str() == "Time"
            )
    }

    fn is_resolved_class_object_const(&self, expr: &Expr, ctx: &Ctx) -> bool {
        let ExprNode::Const { path } = &*expr.node else {
            return false;
        };
        if crate::expr::ExprCold::diagnostic(&expr.cold).is_some() || !self.is_class_object(expr, ctx) {
            return false;
        }
        if expr.decisions & crate::expr::RESOLVED_CLASS_REF != 0 {
            return true;
        }
        let id = written_class_id(path);
        // Guard unindexed files (e.g. ERB views), where `is_class_object` falls back to
        // `expr.ty == Ty::Class { id }` even for unknown or qualified value constants.
        if let Some(resolver) = self.const_resolver.as_ref()
            && resolver.has_source_constant(id.0.as_str())
            && !resolver.has_source_namespace(id.0.as_str())
        {
            return false;
        }
        self.classes().contains_key(&id) || const_resolution::is_core_runtime_namespace(id.0.as_str())
    }

    /// Fold redundant `x.is_a?(ActiveSupport::TimeWithZone)` / `x.kind_of?(ActiveSupport::TimeWithZone)`
    /// checks in an `||` / `or` chain that already checks Ruby's `Time` on the same pure receiver
    /// (with only diagnostic-free class-object `is_a?`/`kind_of?` checks on that same receiver in
    /// between). Roundhouse represents zoned times as `Time`, and on Rails `ActiveSupport::TimeWithZone`
    /// both `is_a?(Time)` and `kind_of?(Time)` are true (`instance_of?(Time)` is false and stays excluded).
    fn fold_redundant_time_with_zone_or(&self, expr: &mut Expr, ctx: &Ctx) {
        // Fast syntactic pre-check before touching the `OnceCell` or analyzing any constant:
        // require a syntactic `TWZ` leaf and a syntactic `Time` leaf on the same `PureReceiver`
        // with only syntactic `is_a?`/`kind_of?(Const)` leaves on that same receiver in between.
        let has_syntactic_candidate = {
            let mut leaves = Vec::new();
            flatten_or_leaves(expr, &mut leaves);
            let parsed: Vec<Option<(PureReceiver, &str)>> = leaves
                .iter()
                .map(|leaf| {
                    let (recv, arg) = pure_is_a_const_send(leaf)?;
                    let ExprNode::Const { path } = &*arg.node else { return None };
                    let name = match written_class_id(path).0.as_str() {
                        "ActiveSupport::TimeWithZone" => "ActiveSupport::TimeWithZone",
                        "Time" => "Time",
                        _ => "",
                    };
                    Some((recv, name))
                })
                .collect();
            parsed.iter().enumerate().any(|(i, item)| {
                let Some((recv, "ActiveSupport::TimeWithZone")) = item else {
                    return false;
                };
                parsed.iter().enumerate().any(|(j, other)| {
                    if j == i {
                        return false;
                    }
                    let Some((other_recv, "Time")) = other else {
                        return false;
                    };
                    if other_recv != recv {
                        return false;
                    }
                    let (lo, hi) = if i < j { (i, j) } else { (j, i) };
                    parsed[lo + 1..hi]
                        .iter()
                        .all(|mid| matches!(mid, Some((mid_recv, _)) if mid_recv == recv))
                })
            })
        };
        if !has_syntactic_candidate || self.const_resolver.is_none() || self.has_custom_is_a() {
            return;
        }

        // Analyze ONLY the candidate `Const` arguments (matching `Case` at `mod.rs:5441-5447`).
        let mut leaves = Vec::new();
        flatten_or_leaves_mut(expr, &mut leaves);
        for leaf in leaves.iter_mut() {
            if let Some((_, arg)) = pure_is_a_const_send_mut(leaf) {
                self.analyze_expr(arg, ctx);
            }
        }

        enum OrLeafKind {
            Other,
            Time(PureReceiver),
            Twz(PureReceiver),
            ClassConst(PureReceiver),
        }

        let kinds: Vec<OrLeafKind> = leaves
            .iter()
            .map(|leaf| {
                let Some((recv, arg)) = pure_is_a_const_send(leaf) else {
                    return OrLeafKind::Other;
                };
                if self.is_unmodeled_time_with_zone_const(arg) {
                    return OrLeafKind::Twz(recv);
                }
                if self.is_ruby_time_class_const(arg, ctx) {
                    return OrLeafKind::Time(recv);
                }
                if self.is_resolved_class_object_const(arg, ctx) {
                    return OrLeafKind::ClassConst(recv);
                }
                OrLeafKind::Other
            })
            .collect();

        let mut drop = vec![false; kinds.len()];
        let mut any_dropped = false;
        for (i, kind) in kinds.iter().enumerate() {
            let OrLeafKind::Twz(recv) = kind else {
                continue;
            };
            let has_sibling_time = kinds.iter().enumerate().any(|(j, other)| {
                if j == i {
                    return false;
                }
                let OrLeafKind::Time(other_recv) = other else {
                    return false;
                };
                if other_recv != recv {
                    return false;
                }
                let (lo, hi) = if i < j { (i, j) } else { (j, i) };
                kinds[lo + 1..hi].iter().all(|mid| {
                    matches!(
                        mid,
                        OrLeafKind::ClassConst(r) | OrLeafKind::Time(r) | OrLeafKind::Twz(r)
                            if r == recv
                    )
                })
            });
            if has_sibling_time {
                drop[i] = true;
                any_dropped = true;
            }
        }
        if !any_dropped {
            return;
        }

        let root_span = expr.span;
        let root_leading_blank_line = expr.leading_blank_line;
        let root_stmt_decisions =
            expr.decisions & (crate::expr::RUNS_IN_CLASS_BODY | crate::expr::DISCARDED_VALUE);
        let placeholder = Expr::new(root_span, ExprNode::Lit { value: crate::expr::Literal::Nil });
        let original = std::mem::replace(expr, placeholder);
        let mut cursor = 0;
        let mut pruned = prune_or_leaves(original, &drop, &mut cursor)
            .expect("at least one sibling Time operand survives");
        debug_assert_eq!(cursor, drop.len());
        pruned.span = root_span;
        pruned.leading_blank_line = root_leading_blank_line;
        pruned.decisions |= root_stmt_decisions;
        *expr = pruned;
    }

    /// `when ActiveSupport::TimeWithZone, Time` shares one arm for both names:
    /// Roundhouse represents zoned times as `Time`, so when `ActiveSupport::TimeWithZone`
    /// is unmodeled (not an app-defined class) and shares a `when` clause with Ruby's
    /// `Time` (separated only by pure constant/literal patterns), drop the redundant
    /// `TimeWithZone` arm so `when Time` handles both without inventing an empty
    /// `ActiveSupport::TimeWithZone` class. Standalone uses (`is_a?`, a `when` arm of
    /// its own) remain unresolved errors.
    fn drop_redundant_time_with_zone_arms(&self, arms: &mut Vec<crate::expr::Arm>) {
        let is_unmodeled_twz = |arm: &crate::expr::Arm| -> bool {
            if arm.guard.is_some() {
                return false;
            }
            let crate::expr::Pattern::Expr { expr } = &arm.pattern else {
                return false;
            };
            self.is_unmodeled_time_with_zone_const(expr)
        };
        let is_ruby_time = |arm: &crate::expr::Arm| -> bool {
            if arm.guard.is_some() {
                return false;
            }
            let crate::expr::Pattern::Expr { expr } = &arm.pattern else {
                return false;
            };
            let ExprNode::Const { path } = &*expr.node else {
                return false;
            };
            if written_class_id(path).0.as_str() != "Time" {
                return false;
            }
            crate::expr::ExprCold::diagnostic(&expr.cold).is_none()
                && matches!(
                    expr.ty.as_ref(),
                    Some(Ty::Class { id, args }) if args.is_empty() && id.0.as_str() == "Time"
                )
        };
        let is_pure_pattern = |arm: &crate::expr::Arm| -> bool {
            match &arm.pattern {
                crate::expr::Pattern::Lit { .. } => true,
                crate::expr::Pattern::Expr { expr } => matches!(&*expr.node, ExprNode::Const { .. }),
                _ => false,
            }
        };
        let same_when_arm = |a: &crate::expr::Arm, b: &crate::expr::Arm| -> bool {
            a.guard.is_none()
                && b.guard.is_none()
                && a.body.span == b.body.span
                && a.body == b.body
        };

        let mut drop_indices = Vec::new();
        for (i, arm) in arms.iter().enumerate() {
            if !is_unmodeled_twz(arm) {
                continue;
            }
            let has_sibling_time = arms.iter().enumerate().any(|(j, other)| {
                if j == i || !is_ruby_time(other) || !same_when_arm(arm, other) {
                    return false;
                }
                let (lo, hi) = if i < j { (i, j) } else { (j, i) };
                arms[lo + 1..hi]
                    .iter()
                    .all(|mid| same_when_arm(arm, mid) && is_pure_pattern(mid))
            });
            if has_sibling_time {
                drop_indices.push(i);
            }
        }
        for i in drop_indices.into_iter().rev() {
            arms.remove(i);
        }
    }

    // A declared constructor can return another class. Only the default
    // Class#new operation promises an instance of the receiving class.
    fn defines_class_method(&self, ty: Option<&Ty>, name: &str) -> bool {
        let Some(Ty::Class { id, .. }) = ty else { return false };
        let mut next = Some(id);
        let mut seen = crate::det::HashSet::default();
        while let Some(id) = next {
            if !seen.insert(id) { break; }
            let Some(class) = self.classes().get(id) else { break };
            if class.source_class_methods.contains(&Symbol::from(name)) {
                return true;
            }
            next = class.parent.as_ref();
        }
        false
    }

    fn generic_instance_type(&self, id: &crate::ident::ClassId, args: &[Expr]) -> Option<Ty> {
        let methods = &self.classes().get(id)?.instance_methods;
        let init = methods.get(&Symbol::from("initialize"))?;
        if let Some(ty) = init.constructed_type(id, args) {
            return Some(ty);
        }
        // Concrete initializer arguments supply no evidence for T. Recover
        // the binder from a sibling, but never mask a failed generic match.
        if !matches!(init, Ty::Fn(_)) || init.contains_class_param() {
            return None;
        }
        let binder = methods.values().find_map(|sig| sig.class_binder(id))?;
        Some(Ty::Class { id: id.clone(), args: vec![Ty::Untyped; binder.names.len()].into() })
    }

    fn has_declared_constructor(&self, ty: Option<&Ty>) -> bool {
        let Some(Ty::Class { id, .. }) = ty else { return false };
        let mut next = Some(id);
        let mut seen = crate::det::HashSet::default();
        while let Some(id) = next {
            if !seen.insert(id) { break; }
            let Some(class) = self.classes().get(id) else { break };
            if class.declares_constructor
                || matches!(class.class_methods.get(&Symbol::from("new")), Some(Ty::Fn { .. })) {
                return true;
            }
            next = class.parent.as_ref();
        }
        false
    }
}

fn is_time_const(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "Time")
}

// The empty scalar-list form stays unmodeled; the double-array form follows the admitted Params.expect_array reader.
fn expect_hash_arg_ty(recv: Option<&Expr>, recv_ty: Option<&Ty>, method: &str, args: &[crate::expr::Expr], upload_array_fields: Option<&std::collections::BTreeSet<Symbol>>) -> Option<Ty> {
    use crate::expr::ExprNode;
    if method != "expect" {
        return None;
    }
    let (key, value) = match recv_ty {
        Some(Ty::Hash { key, value }) => (key.clone(), value.clone()),
        Some(Ty::Class { id, .. }) if id.0.as_str() == "ActionController::Parameters" => {
            (std::sync::Arc::new(Ty::Str), std::sync::Arc::new(Ty::Untyped))
        }
        _ => return None,
    };
    let [arg] = args else { return None };
    let ExprNode::Hash { entries, .. } = &*arg.node else { return None };
    let [(resource, permitted)] = entries.as_slice() else { return None };
    let ExprNode::Array { elements, .. } = &*permitted.node else { return None };
    if let [inner] = elements.as_slice()
        && matches!(&*resource.node, ExprNode::Lit { value: Literal::Sym { .. } | Literal::Str { .. } })
        && let ExprNode::Array { elements: fields, .. } = &*inner.node
        && !recv.is_some_and(|expr| matches!(&*expr.node,
            ExprNode::Send { recv: Some(receiver), method, args, .. }
                if matches!(&*receiver.node, ExprNode::SelfRef)
                    && method.as_str() == "params" && args.is_empty()))
        && recv.is_some_and(|expr| matches!(&*expr.node,
                ExprNode::Send { recv: None, method, args, .. }
                    if method.as_str() == "params" && args.is_empty())
                || matches!(&*expr.node, ExprNode::Ivar { name } if name.as_str() == "params"))
        && fields.iter().all(|field| match &*field.node {
            ExprNode::Lit { value: Literal::Sym { .. } | Literal::Str { .. } } => true,
            ExprNode::Hash { entries, .. } => entries.iter().all(|(name, filter)| {
                matches!(&*name.node, ExprNode::Lit { value: Literal::Sym { .. } | Literal::Str { .. } })
                    && matches!(&*filter.node, ExprNode::Array { elements, .. } if elements.is_empty())
            }),
            _ => false,
        })
    {
        return Some(Ty::Array { elem: Ty::Hash {
            key: Ty::Str.into(),
            value: send::param_value_ty().into(),
        }.into() });
    }
    if elements.last().is_some_and(|field| matches!(&*field.node, ExprNode::Hash { entries, .. } if !entries.is_empty()))
        && matches!(&*resource.node, ExprNode::Lit { value: Literal::Sym { .. } })
        && recv.is_some_and(|expr| matches!(&*expr.node,
            ExprNode::Send { recv: None, method, args, block: None, .. }
                if method.as_str() == "params" && args.is_empty()))
    {
        let mut fields = indexmap::IndexMap::new();
        for (index, field) in elements.iter().enumerate() {
            match &*field.node {
                ExprNode::Lit { value: Literal::Sym { value } } => { fields.insert(value.clone(), Ty::Str); }
                ExprNode::Hash { entries, .. } if index + 1 == elements.len() => {
                    for (name, filter) in entries {
                        let name = match &*name.node {
                            ExprNode::Lit { value: Literal::Sym { value } } => value.clone(),
                            _ => return None,
                        };
                        let record = || Ty::Hash { key: Ty::Str.into(), value: send::param_value_ty().into() };
                        let ty = match &*filter.node {
                            ExprNode::Hash { entries, .. } if entries.is_empty() => {
                                Ty::Union { variants: vec![record(), Ty::Nil].into() }
                            }
                            ExprNode::Array { elements: filters, .. } => {
                                if filters.is_empty() {
                                    let elem = if upload_array_fields.is_some_and(|fields| fields.contains(&name)) {
                                        Ty::Union { variants: vec![Ty::Str,
                                            Ty::Class { id: crate::lower::controller_to_library::params::uploaded_file_class(), args: vec![].into() }
                                        ].into() }
                                    } else { Ty::Str };
                                    Ty::Array { elem: elem.into() }
                                } else if filters.iter().all(|f| matches!(&*f.node, ExprNode::Lit { value: Literal::Sym { .. } })) {
                                    Ty::Union { variants: vec![record(), Ty::Nil].into() }
                                } else if let [inner] = filters.as_slice()
                                    && let ExprNode::Array { elements: nested, .. } = &*inner.node
                                    && !nested.is_empty()
                                    && nested.iter().all(|f| matches!(&*f.node, ExprNode::Lit { value: Literal::Sym { .. } }))
                                {
                                    let rec = record();
                                    Ty::Union { variants: vec![
                                        Ty::Array { elem: rec.clone().into() },
                                        Ty::Hash { key: Ty::Str.into(), value: rec.into() },
                                        Ty::Nil,
                                    ].into() }
                                } else {
                                    return None;
                                }
                            }
                            _ => return None,
                        };
                        fields.insert(name, ty);
                    }
                }
                _ => return None,
            }
        }
        return Some(Ty::Record { row: Row { fields: fields.into(), rest: None } });
    }
    if elements.is_empty() || !elements.iter().all(|e| matches!(&*e.node, ExprNode::Lit { value: crate::expr::Literal::Sym { .. } })) {
        return None;
    }
    Some(Ty::Hash { key, value })
}

// Not every `params[...]` read: a scalar read stays a String, and only a call no String answers (or a Symbol-keyed index) reads the request's nested shape.
fn promotes_to_param_value(
    recv: &crate::expr::Expr,
    recv_ty: Option<&Ty>,
    method: &crate::ident::Symbol,
    args: &[crate::expr::Expr],
    locals: &HashMap<Symbol, Ty>,
) -> bool {
    use crate::expr::{ExprNode, Literal};
    // Keep the canonical strong-params chain intact for typed factory
    // discovery. Nested indexed values still use the request-value runtime.
    if method.as_str() == "permit"
        && matches!(&*recv.node, ExprNode::Send { recv: Some(root), method, .. }
            if method.as_str() == "require" && matches!(&*root.node,
                ExprNode::Send { recv: None, method, args, .. }
                if method.as_str() == "params" && args.is_empty()))
    {
        return false;
    }
    let stringish = match recv_ty {
        Some(Ty::Str) => true,
        Some(Ty::Union { variants }) => {
            variants.iter().any(|v| matches!(v, Ty::Str)) && variants.iter().all(|v| matches!(v, Ty::Str | Ty::Nil))
        }
        _ => false,
    };
    // Not only the source's `params`: after the controller lowering it reads `@params`, a `Hash[String, untyped]`.
    let untyped = match recv_ty {
        Some(Ty::Untyped) => true,
        Some(Ty::Union { variants }) => variants.iter().all(|v| matches!(v, Ty::Untyped | Ty::Nil)),
        _ => false,
    };
    // The fork models the full parameter-value union before this
    // contextual runtime lowering, including nested Parameters/uploads.
    let parameter_value = recv_ty.is_some_and(|ty| match ty {
        Ty::Union { variants } => variants.iter().any(|v|
            matches!(v, Ty::Class { id, .. } if id.0.as_str() == "ActionController::Parameters")),
        _ => false,
    });
    let lowered = untyped && is_ivar_params_rooted(recv, locals);
    if !((stringish || parameter_value) && is_params_rooted(recv, locals)) && !lowered {
        return false;
    }
    let keyed = matches!(
        method.as_str(),
        "[]" | "[]=" | "fetch" | "dig" | "key?" | "has_key?" | "delete" | "slice" | "except"
    ) && matches!(args.first().map(|a| &*a.node), Some(ExprNode::Lit { value: Literal::Sym { .. } }));
    let structural = STRUCTURAL.contains(&method.as_str());
    keyed || (structural && matches!(send::str_method(method), Ty::Var { .. }))
}

// Not a field on `Ctx`: a name no Ruby local can take rides in `local_bindings`, which every scope already clones.
fn param_local_mark(name: &Symbol) -> Symbol {
    Symbol::from(format!("#params-local:{}", name.as_str()).as_str())
}

fn is_param_local(e: &crate::expr::Expr, locals: &HashMap<Symbol, Ty>) -> bool {
    matches!(&*e.node, crate::expr::ExprNode::Var { name, .. } if locals.contains_key(&param_local_mark(name)))
}

fn reads_structurally(e: &crate::expr::Expr, name: &Symbol) -> bool {
    use crate::expr::{ExprNode, Literal};
    if let ExprNode::Send { recv: Some(r), method, args, .. } = &*e.node {
        if matches!(&*r.node, ExprNode::Var { name: n, .. } if n == name) {
            let keyed = matches!(method.as_str(), "[]" | "[]=" | "fetch" | "dig" | "key?" | "has_key?")
                && matches!(args.first().map(|a| &*a.node), Some(ExprNode::Lit { value: Literal::Sym { .. } }));
            if keyed || STRUCTURAL.contains(&method.as_str()) {
                return true;
            }
        }
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found = found || reads_structurally(c, name));
    found
}

const STRUCTURAL: &[&str] = &[
    "each", "each_pair", "each_value", "each_key", "each_with_index", "reverse_each", "map", "collect",
    "flat_map", "filter_map", "select", "filter", "reject", "any?", "all?", "none?", "keys", "values", "to_a",
    "first", "last", "compact", "uniq", "sort", "sort_by", "merge", "key?", "has_key?", "dig", "permit",
    "permit!", "to_unsafe_h", "require",
];

fn is_params_rooted(e: &crate::expr::Expr, locals: &HashMap<Symbol, Ty>) -> bool {
    use crate::expr::ExprNode;
    match &*e.node {
        ExprNode::Send { recv: None, method, args, .. } => method.as_str() == "params" && args.is_empty(),
        ExprNode::Send { recv: Some(r), method, .. } => {
            matches!(method.as_str(), "[]" | "fetch" | "dig" | "require") && is_params_rooted(r, locals)
        }
        _ => is_param_local(e, locals),
    }
}

fn is_ivar_params_rooted(e: &crate::expr::Expr, locals: &HashMap<Symbol, Ty>) -> bool {
    use crate::expr::ExprNode;
    match &*e.node {
        ExprNode::Send { recv: Some(r), method, .. }
            if matches!(method.as_str(), "[]" | "fetch" | "dig" | "slice" | "except" | "to_h" | "merge") =>
        {
            matches!(&*r.node, ExprNode::Ivar { name } if name.as_str() == "params")
                || is_ivar_params_rooted(r, locals)
                || is_param_local(r, locals)
        }
        _ => is_param_local(e, locals),
    }
}

/// `[a, b].min` / `.max` (no count, no block) on an array LITERAL: the
/// literal has at least one element, so the extremum is an element, never
/// the `nil` an empty collection would give. `[x, LIMIT].min` is the
/// clamp idiom; typing it `T?` (as `Enumerable#min` does for an arbitrary
/// array) makes every `MAX - [x, LIMIT].min` look like arithmetic on nil.
///
/// Nil is stripped from the element type only when some element excludes
/// Nil: comparing nil with a non-nil value raises, so a nil result cannot
/// occur. A single nilable element (`[maybe].min`) or an all-nilable
/// literal can still return nil without a comparison error.
fn rooted_in_refused_constant(expr: &Expr) -> bool {
    match &*expr.node {
        ExprNode::Const { .. } => matches!(
            &expr.diagnostic(),
            Some(crate::diagnostic::DiagnosticKind::Unsupported { construct, .. }) if construct.as_str() == "constant"
        ),
        ExprNode::Send { recv: Some(recv), .. } => rooted_in_refused_constant(recv),
        _ => false,
    }
}

fn literal_extremum_ty(recv: Option<&Expr>, recv_ty: &Ty, method: &Symbol, args: &[Expr]) -> Option<Ty> {
    if !matches!(method.as_str(), "min" | "max") || !args.is_empty() {
        return None;
    }
    let recv = recv?;
    let ExprNode::Array { elements, .. } = &*recv.node else { return None };
    if elements.is_empty() {
        return None;
    }
    let Ty::Array { elem } = recv_ty else { return None };
    // A nil result needs every element to be nilable. One non-nilable
    // element makes a nil result raise instead of returning nil.
    let some_non_nil = elements.iter().any(|e| match e.ty.as_ref() {
        Some(Ty::Nil) | None => false,
        Some(Ty::Union { variants }) => !variants.iter().any(|v| matches!(v, Ty::Nil)),
        Some(_) => true,
    });
    if !some_non_nil {
        return None;
    }
    Some(match &**elem {
        Ty::Union { variants } => {
            let kept: Vec<Ty> = variants.iter().filter(|v| !matches!(v, Ty::Nil)).cloned().collect();
            match kept.len() {
                0 => return None,
                1 => kept.into_iter().next().unwrap(),
                _ => Ty::Union { variants: kept.into() },
            }
        }
        other => other.clone(),
    })
}

// Exact top-level stdlib names used by receiver dispatch.
pub(crate) const RUBY_TOP_LEVEL: &[&str] = &[
    "Base64", "Benchmark", "BigDecimal", "CGI", "CSV", "Comparable", "Complex", "Coverage",
    "Date", "DateTime", "Digest", "Dir", "ERB", "Encoding", "Enumerable", "Errno", "Etc",
    "Fiber", "File", "FileUtils", "Find", "Forwardable", "GC", "IO", "IPAddr", "JSON",
    "Kernel", "Logger", "Marshal", "Math", "Monitor", "MonitorMixin", "Mutex", "Net", "ObjectSpace", "Open3",
    "OpenSSL", "OpenStruct", "PP", "Pathname", "Prism", "Process", "Psych", "Random",
    "Rational", "Ripper", "SecureRandom", "Set", "Shellwords", "Signal", "Singleton",
    "Socket", "StringIO", "Struct", "Tempfile", "Thread", "Time", "Timeout", "URI", "YAML",
    "Zlib",
];

// Ruby core classes accepted in source type declarations (`#: Object`,
// `T.let(x, Numeric)`). Kept separate from `RUBY_TOP_LEVEL` because `include`
// validation also consults `RUBY_TOP_LEVEL` and these are classes, not modules.
const RUBY_CORE_DECLARED_TYPES: &[&str] = &[
    "ActiveRecord::Base", "ActiveRecord::Relation",
    "BasicObject", "Binding", "Class", "Data", "Enumerator",
    "Method", "Module", "Numeric", "Object", "UnboundMethod",
];

/// Resolve lexical class names in a declared type (`ExprNode::Cast`, RBS/Sorbet
/// signatures) and lower two synthetic spellings that have no separate entry in
/// `classes`:
/// - Tapioca per-model relation types (`Model::PrivateRelation`,
///   `Model::PrivateAssociationRelation`, `Model::PrivateCollectionProxy`) →
///   `Ty::Relation { of: Model }` when `Model` is an indexed ActiveRecord model.
/// - Flattened `ActiveSupport::Concern` class-method modules
///   (`Concern::ClassMethods`) → `Class[Concern]` when `Concern` is an indexed
///   module and no separate `Concern::ClassMethods` class exists.
pub(crate) fn resolve_declared_type(
    ty: &Ty,
    scope: Option<&str>,
    classes: &HashMap<ClassId, ClassInfo>,
) -> Ty {
    let resolve_id = |id: &ClassId| -> Option<ClassId> {
        let trimmed = id.0.as_str().trim_start_matches("::");
        let normalized = ClassId(Symbol::from(trimmed));
        match scope {
            Some(s) if !id.0.as_str().starts_with("::") => lexical_class(&normalized, s, classes),
            _ => classes.get(&normalized).is_some_and(NamedInTypes::named).then_some(normalized),
        }
    };
    let go = |inner: &Ty| resolve_declared_type(inner, scope, classes);
    match ty {
        Ty::Class { id, args } => {
            if args.is_empty() {
                let raw = id.0.as_str();
                let rooted = raw.starts_with("::");
                let trimmed = raw.trim_start_matches("::");
                if trimmed == "ActiveSupport::TimeWithZone" && resolve_id(id).is_none() {
                    return Ty::Time;
                }
                for suffix in ["::PrivateRelation", "::PrivateAssociationRelation", "::PrivateCollectionProxy"] {
                    if let Some(owner_str) = trimmed.strip_suffix(suffix)
                        && !owner_str.is_empty()
                    {
                        let owner_raw = if rooted {
                            ClassId(Symbol::from(format!("::{owner_str}").as_str()))
                        } else {
                            ClassId(Symbol::from(owner_str))
                        };
                        if let Some(owner) = resolve_id(&owner_raw)
                            && classes.get(&owner).is_some_and(|info| info.active_record_model)
                        {
                            let concrete = ClassId(Symbol::from(
                                format!("{}{suffix}", owner.0.as_str()).as_str(),
                            ));
                            if !classes.contains_key(&concrete) {
                                return Ty::Relation { of: owner };
                            }
                        }
                    }
                }
                if let Some(owner_str) = trimmed.strip_suffix("::ClassMethods")
                    && !owner_str.is_empty()
                {
                    let owner_raw = if rooted {
                        ClassId(Symbol::from(format!("::{owner_str}").as_str()))
                    } else {
                        ClassId(Symbol::from(owner_str))
                    };
                    if let Some(owner) = resolve_id(&owner_raw)
                        && classes.get(&owner).is_some_and(|info| info.is_module)
                    {
                        let concrete = ClassId(Symbol::from(
                            format!("{}::ClassMethods", owner.0.as_str()).as_str(),
                        ));
                        if !classes.contains_key(&concrete) {
                            return Ty::Class {
                                id: ClassId(Symbol::from("Class")),
                                args: vec![Ty::Class { id: owner, args: vec![].into() }].into(),
                            };
                        }
                        return Ty::Class { id: concrete, args: vec![].into() };
                    }
                }
            }
            let resolved_id = resolve_id(id).unwrap_or_else(|| id.clone());
            Ty::Class {
                id: resolved_id,
                args: args.iter().map(go).collect(),
            }
        }
        Ty::Array { elem } => Ty::Array { elem: std::sync::Arc::new(go(elem)) },
        Ty::Hash { key, value } => Ty::Hash {
            key: std::sync::Arc::new(go(key)),
            value: std::sync::Arc::new(go(value)),
        },
        Ty::Tuple { elems } => Ty::Tuple { elems: elems.iter().map(go).collect() },
        Ty::Record { row } => Ty::Record {
            row: crate::ty::Row {
                fields: row.fields.iter().map(|(k, v)| (k.clone(), go(v))).collect::<indexmap::IndexMap<_, _>>().into(),
                rest: row.rest,
            },
        },
        Ty::Union { variants } => Ty::Union { variants: variants.iter().map(go).collect() },
        Ty::Fn(fn_ty) => {
            let crate::ty::FnTy { params, block, ret, effects } = &**fn_ty;
            Ty::Fn(Box::new(crate::ty::FnTy {
                params: params
                    .iter()
                    .map(|p| crate::ty::Param {
                        name: p.name.clone(),
                        ty: go(&p.ty).into(),
                        kind: p.kind.clone(),
                    })
                    .collect(),
                block: block.as_ref().map(|b| std::sync::Arc::new(go(b))),
                ret: std::sync::Arc::new(go(ret)),
                effects: effects.clone(),
            }))
        }
        other => other.clone(),
    }
}

/// A value the program drops: the expression itself and, through an `if`'s
/// branches and a sequence's last statement, the one that would have
/// answered it.
fn mark_discarded(e: &mut Expr) {
    set_discarded(e, true);
}

fn set_discarded(e: &mut Expr, discarded: bool) {
    if discarded {
        e.decisions |= crate::expr::DISCARDED_VALUE;
    } else {
        e.decisions &= !crate::expr::DISCARDED_VALUE;
    }
    match &mut *e.node {
        ExprNode::If { then_branch, else_branch, .. } => {
            set_discarded(then_branch, discarded);
            set_discarded(else_branch, discarded);
        }
        ExprNode::Seq { exprs } => {
            if let Some(last) = exprs.last_mut() {
                set_discarded(last, discarded);
            }
        }
        _ => {}
    }
}

/// Whether no value of `ty`, of Ruby's built-in kinds only, answers `method`: a conversion protocol whose answering
/// classes are known (`to_proc` only Symbol, Hash, Method and Proc answer). Any other method is not known here.
/// Whether every value `ty` may be is of a core class whose own method `method` is.
fn builtin_always_answers(ty: &Ty, method: &Symbol) -> bool {
    let answers = |t: &Ty| -> bool {
        let names: &[&str] = match t {
            Ty::Array { .. } => &["to_ary", "to_a", "each", "map", "size", "length", "empty?", "first", "last"],
            Ty::Hash { .. } => &["to_hash", "to_h", "each", "keys", "values", "size", "length", "empty?"],
            Ty::Str => &["to_str", "to_s", "size", "length", "empty?"],
            _ => return false,
        };
        names.contains(&method.as_str())
    };
    match ty {
        Ty::Union { variants } => !variants.is_empty() && variants.iter().all(answers),
        t => answers(t),
    }
}

fn builtin_never_answers(ty: &Ty, method: &Symbol) -> bool {
    let answers: &[&str] = match method.as_str() {
        "to_proc" => &["Symbol", "Hash", "Proc", "Method"],
        "call" => &["Proc", "Method"],
        _ => return false,
    };
    let variants: Vec<&Ty> = match ty {
        Ty::Union { variants } => variants.iter().collect(),
        t => vec![t],
    };
    !variants.is_empty()
        && variants.iter().all(|v| match v {
            Ty::Str | Ty::Int | Ty::Float | Ty::Bool | Ty::Nil | Ty::Array { .. } => true,
            Ty::Sym => !answers.contains(&"Symbol"),
            Ty::Hash { .. } => !answers.contains(&"Hash"),
            _ => false,
        })
}

/// `kept`, with `x = nil` ahead of it for each local the untaken branch first assigns: Ruby defines a local an
/// assignment names wherever the parser meets it, a branch that never runs included (`x = y if false` leaves `x` nil).
fn declare_dropped_locals(kept: Expr, dropped: &Expr, cond: &Expr, ctx: &Ctx) -> Expr {
    fn assigned(e: &Expr, out: &mut Vec<(crate::ident::VarId, Symbol)>) {
        // Every form that makes a local: `x = `, `x ||= `, and each target of `a, b = `.
        let mut push = |target: &crate::expr::LValue| {
            if let crate::expr::LValue::Var { id, name } = target
                && !out.iter().any(|(_, n)| n == name)
            {
                out.push((*id, name.clone()));
            }
        };
        match &*e.node {
            ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => push(target),
            ExprNode::MultiAssign { targets, .. } => targets.iter().for_each(&mut push),
            _ => {}
        }
        // Not a block's own: its locals are its body's.
        if matches!(&*e.node, ExprNode::Lambda { .. }) {
            return;
        }
        e.node.for_each_child(&mut |c| assigned(c, out));
    }
    let mut names = Vec::new();
    assigned(dropped, &mut names);
    // Nor one the condition binds (`if (x = find)`): it already holds what the kept branch reads.
    let mut in_cond = Vec::new();
    assigned(cond, &mut in_cond);
    let fresh: Vec<_> = names
        .into_iter()
        .filter(|(_, n)| !ctx.local_bindings.contains_key(n) && !in_cond.iter().any(|(_, c)| c == n))
        .collect();
    if fresh.is_empty() {
        return kept;
    }
    let span = kept.span;
    let mut exprs: Vec<Expr> = fresh
        .into_iter()
        .map(|(id, name)| {
            let nil = Expr::new(span, ExprNode::Lit { value: Literal::Nil });
            Expr::new(span, ExprNode::Assign { target: crate::expr::LValue::Var { id, name }, value: nil })
        })
        .collect();
    exprs.push(kept);
    Expr::new(span, ExprNode::Seq { exprs })
}

/// The locals `expr` reads.
fn locals_read(expr: &Expr) -> Vec<Symbol> {
    let mut out = Vec::new();
    fn walk(e: &Expr, out: &mut Vec<Symbol>) {
        if let ExprNode::Var { name, .. } = &*e.node {
            out.push(name.clone());
        }
        e.node.for_each_child(&mut |c| walk(c, out));
    }
    walk(expr, &mut out);
    out
}

/// `MultiJson.dump(value)` whose value the stand-in (`ingest::multi_json`) does not write: oj calls a record's or any
/// other object's `to_json`, which runs Rails' encoder (`<>&` escaped), and an untyped value may be one. An object of
/// a class the program gives its own `to_json` is written as that answers, which the stand-in calls.
fn multi_json_dump_refusal(
    recv: Option<&Expr>,
    method: &Symbol,
    args: &[Expr],
    own_to_json: &dyn Fn(&ClassId) -> bool,
) -> Option<crate::diagnostic::DiagnosticKind> {
    let ExprNode::Const { path } = &*recv?.node else { return None };
    if !matches!(path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().as_slice(), ["MultiJson"])
        || !matches!(method.as_str(), "dump" | "generate" | "encode")
    {
        return None;
    }
    fn written(ty: &Ty, own: &dyn Fn(&ClassId) -> bool) -> bool {
        match ty {
            Ty::Int | Ty::Float | Ty::Bool | Ty::Str | Ty::Sym | Ty::Nil | Ty::Time => true,
            Ty::Class { id, .. } => own(id),
            Ty::Array { elem } => written(elem, own),
            // A key of any class: oj's compat dump writes its `to_s`, as the stand-in does.
            Ty::Hash { value, .. } => written(value, own),
            Ty::Tuple { elems } => elems.iter().all(|t| written(t, own)),
            Ty::Record { row } => row.rest.is_none() && row.fields.values().all(|t| written(t, own)),
            Ty::Union { variants } => variants.iter().all(|t| written(t, own)),
            _ => false,
        }
    }
    // What a splat of `ty` puts in an Array: a Hash's entries as `[k, v]` pairs, an Array's elements, nothing for nil.
    fn splatted(ty: &Ty, own: &dyn Fn(&ClassId) -> bool) -> bool {
        match ty {
            Ty::Hash { key, value } => written(key, own) && written(value, own),
            Ty::Array { elem } => written(elem, own),
            Ty::Union { variants } => variants.iter().all(|t| splatted(t, own)),
            // Nil adds nothing, a scalar itself.
            other => matches!(other, Ty::Nil) || written(other, own),
        }
    }
    // A literal by its elements: an empty `{}` or `[]` in it leaves an unresolved element in the literal's own type.
    fn written_expr(expr: &Expr, own: &dyn Fn(&ClassId) -> bool) -> bool {
        match &*expr.node {
            ExprNode::Hash { entries, .. } => entries.iter().all(|(_, v)| written_expr(v, own)),
            ExprNode::Array { elements, .. } => elements.iter().all(|e| written_expr(e, own)),
            // `[*{k => v}]` writes each entry as a `[k, v]` Array: its key is a value there, not a Hash key.
            ExprNode::Splat { value } => value.ty.as_ref().is_some_and(|t| splatted(t, own)),
            _ => expr.ty.as_ref().is_some_and(|t| written(t, own)),
        }
    }
    let value = args.first()?;
    if written_expr(value, own_to_json) {
        return None;
    }
    let ty = value.ty.as_ref();
    Some(crate::diagnostic::DiagnosticKind::Unsupported {
        target: None,
        construct: Symbol::from("MultiJson.dump"),
        detail: format!(
            "of a {} value: oj writes an object through its `to_json`, and only Hashes, Arrays, Strings, Symbols, numbers, booleans, nil and Times are modeled",
            ty.map_or("untyped".to_string(), crate::rbs::print_ty)
        ),
    })
}

fn seed_literal(e: &Expr) -> Option<&Expr> {
    let ExprNode::Assign { value, .. } = &*e.node else { return None };
    let mut value = value;
    while let ExprNode::Assign { value: inner, .. } = &*value.node {
        value = inner;
    }
    Some(value)
}

// Not the statement and its direct child alone: in `a = b = []` that child is `b = []`, and the literal kept its bare type.
fn restamp_seed_links(seed: &mut Expr, ty: &Ty, literal: bool) {
    seed.ty = Some(ty.clone());
    let mut link = seed;
    while let ExprNode::Assign { value, .. } = &mut *link.node {
        let is_literal = !matches!(&*value.node, ExprNode::Assign { .. });
        if is_literal && !literal {
            break;
        }
        value.ty = Some(ty.clone());
        if is_literal {
            value.decisions |= crate::expr::REFINED_EMPTY_SEED;
        }
        link = value;
    }
}
