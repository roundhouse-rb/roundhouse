//! `config/routes.rb` — parse the `Rails.application.routes.draw do … end`
//! DSL into a `RouteTable`. Recognizes verb shortcuts (`get`/`post`/…),
//! `root`, `resources`/`resource`, `namespace`/`scope`, `concern`/`concerns`,
//! `with_options` (replayed into each call it wraps),
//! and the file-inclusion forms — `draw(:name)`, `load(path)`,
//! `instance_eval(File.read(path))` — over split files under
//! `config/routes/`.
//!
//! Recovery discipline: in survey mode an unsupported DSL construct
//! (`authenticate`, `authenticated`, `unauthenticated`, `use_doorkeeper`, …) records a gap and drops
//! that one entry — the rest of the table still flattens. In strict
//! mode it still fails loud so the fixture that introduces a new form
//! forces a recognizer. Not-modeled ≠ absent: a dropped entry is a
//! ledger line, never a silently empty route table. Engine mounts recover
//! in every mode with a located error carried on the route table; strict
//! emission refuses it unless explicitly overridden. A route-body
//! statement that is not a call and is not a walked `if`/`unless` or a
//! local write (`case`, and the rest) records that same gap; `if` and
//! `unless` are walked, not gaps: a literal keeps its arm, any other both and is refused.
//!
//! `devise_scope` is path-transparent and its routes are kept. The
//! authentication guards (`authenticate`, `authenticated`, and
//! `unauthenticated`) are unsupported: flattening them would expose
//! guarded handlers because the generated runtime does not enforce
//! Warden/Devise route constraints. `devise_for` is drawn from Devise's
//! own source, as any gem's routing method is (`gem_routes`).

use std::cell::{Cell, OnceCell, RefCell};
use crate::det::{HashMap, HashSet};

use indexmap::IndexMap;
use ruby_prism::Node;

use crate::dialect::{DirectHelper, HttpMethod, ResourceScope, RouteSpec, RouteTable};
use crate::naming::camelize;
use crate::{ClassId, Symbol};
use crate::diagnostic::Diagnostic;
use crate::span::Span;

use super::util::{
    bool_value, constant_id_str, constant_path_of, find_call_named, flatten_statements, string_value, symbol_list_value,
    symbol_or_string_value, symbol_value,
};
use super::{IngestError, IngestResult};

use crate::ingest::prism_api::PrismLocation;
/// Source-backed Rails engines that the whole-app walker can identify
/// without booting Rails. Keys are exact fully-qualified engine constants
/// (`Catalog::Engine`); `namespace` is the explicit literal
/// `isolate_namespace` value used to resolve engine-local controllers.
#[derive(Clone, Debug)]
pub(super) struct EngineRouteSource {
    pub source: Vec<u8>,
    pub file: String,
    pub namespace: String,
    pub app_root: String,
}

#[derive(Default)]
pub(super) struct RackAppTargets {
    pub callable: HashSet<String>,
    pub rebound: HashSet<String>,
}

impl RackAppTargets {
    /// Object's constants are the top-level Ruby bindings. Keep spelling
    /// separate from binding identity so qualified writes cannot hide one.
    pub(super) fn binding_name(mut name: &str) -> &str {
        while let Some(rest) = name.strip_prefix("Object::") {
            name = rest;
        }
        name
    }
}

/// Ruby from host and engine app roots, prepared for the mounted-helper
/// boundary check. ERB is compiled for AST inspection and keeps its offset map.
#[derive(Clone, Debug)]
pub(super) struct RouteHelperSource {
    pub source: Vec<u8>,
    pub original: String,
    pub file: String,
    pub engine_class: Option<String>,
    pub erb_map: Option<Vec<crate::erb::ErbSegment>>,
}

pub fn ingest_routes(source: &[u8], file: &str) -> IngestResult<RouteTable> {
    ingest_routes_with_draws(source, file, &HashMap::default())
}

/// `draws` maps a route-file key to the split file Rails loads into the
/// DSL: key → (source, path). The key is the file's path under
/// `config/routes/` without the extension (`draw(:admin)` →
/// `admin`; `load(root.join("config", "routes", "services",
/// "internal.rb"))` → `services/internal`). The app ingester reads the
/// directory; tests pass maps directly.
pub fn ingest_routes_with_draws(
    source: &[u8],
    file: &str,
    draws: &HashMap<String, (Vec<u8>, String)>,
) -> IngestResult<RouteTable> {
    ingest_routes_with_dsl(source, file, draws, &HashSet::default())
}

/// [`ingest_routes_with_draws`] plus the block-taking methods an app
/// added to the routing DSL: `block_wrappers` names methods of a module
/// the app prepends into `ActionDispatch::Routing::Mapper`
/// (`routing_method :main_pod do … end`) — each is a scope that runs its
/// block in the enclosing mapper without changing any path.
pub fn ingest_routes_with_dsl(
    source: &[u8],
    file: &str,
    draws: &HashMap<String, (Vec<u8>, String)>,
    block_wrappers: &HashSet<String>,
) -> IngestResult<RouteTable> {
    ingest_routes_with_engines(
        source,
        file,
        draws,
        block_wrappers,
        &HashMap::default(),
        &HashMap::default(),
        &RackAppTargets::default(),
        &OnceCell::new(),
        &|| Vec::new(),
    )
}

/// Whole-app route ingest with path-sourced isolated engine route sets.
/// A direct engine mount expands to an ordinary scope so the shared
/// flattener and target routers own path and controller composition. The
/// helper-source loader runs only after a mount is accepted and reaches the
/// proxy-use scan; its `OnceCell` snapshot is reused by later accepted mounts.
pub(super) fn ingest_routes_with_engines(
    source: &[u8],
    file: &str,
    draws: &HashMap<String, (Vec<u8>, String)>,
    block_wrappers: &HashSet<String>,
    engine_routes: &HashMap<String, EngineRouteSource>,
    engine_refusals: &HashMap<String, String>,
    rack_apps: &RackAppTargets,
    helper_sources: &OnceCell<Vec<RouteHelperSource>>,
    load_helper_sources: &dyn Fn() -> Vec<RouteHelperSource>,
) -> IngestResult<RouteTable> {
    let file_routes = ingest_route_file(
        true,
        source,
        file,
        draws,
        block_wrappers,
        engine_routes,
        engine_refusals,
        rack_apps,
        helper_sources,
        load_helper_sources,
    )?;
    Ok(merge_route_files(vec![file_routes]))
}

/// One route file's table, with the blocks the file gave
/// `Rails.application.routes.prepend` / `append` kept apart: Rails draws a
/// prepended block before every `draw` and an appended one after them all,
/// whichever file adds it, so a table over several files orders them at
/// [`merge_route_files`].
pub(super) struct FileRoutes {
    /// `entries` and `direct_helpers` stay empty: they are in the three below until the files are merged.
    table: RouteTable,
    drawn: Drawn,
    prepended: Drawn,
    appended: Drawn,
}

/// Routes in the order they are drawn, each `direct` helper with how many of `entries` come before it.
#[derive(Default)]
struct Drawn {
    entries: Vec<RouteSpec>,
    direct_helpers: Vec<(usize, DirectHelper)>,
}

impl Drawn {
    fn extend(&mut self, later: Drawn) {
        let before = self.entries.len();
        self.entries.extend(later.entries);
        self.direct_helpers.extend(later.direct_helpers.into_iter().map(|(at, helper)| (before + at, helper)));
    }

    /// A `routes.draw` block's body.
    fn body(body: Node<'_>, file: &str, cx: &Ctx<'_>) -> IngestResult<Drawn> {
        let mut drawn = Drawn::default();
        // A `concern`'s are drawn where `concerns` names it, after the routes it draws there.
        let mut in_concerns: HashMap<String, Vec<DirectHelper>> = HashMap::default();
        for stmt in flatten_statements(body) {
            let call = stmt.as_call_node().map(|c| (constant_id_str(&c.name()).to_string(), called_names(&c)));
            if let Some((method, names)) = &call
                && method == "concern"
                && let Some(name) = names.first()
            {
                in_concerns.insert(name.clone(), collect_direct_helpers(&stmt, file)?);
                drawn.entries.extend(ingest_route_stmts(std::iter::once(stmt), file, None, cx)?);
                continue;
            }
            if let Some((method, names)) = call
                && method == "concerns"
            {
                drawn.entries.extend(ingest_route_stmts(std::iter::once(stmt), file, None, cx)?);
                let helpers = names.iter().filter_map(|n| in_concerns.get(n)).flatten().cloned();
                drawn.direct_helpers.extend(helpers.map(|helper| (drawn.entries.len(), helper)));
                continue;
            }
            let helpers = collect_direct_helpers(&stmt, file)?;
            drawn.direct_helpers.extend(helpers.into_iter().map(|helper| (drawn.entries.len(), helper)));
            drawn.entries.extend(ingest_route_stmts(std::iter::once(stmt), file, None, cx)?);
        }
        Ok(drawn)
    }

    /// The `direct` helpers no later route or `direct` of the same name replaces (#1585): Rails keeps the last definition.
    fn kept_direct_helpers(&mut self) -> Vec<DirectHelper> {
        let mut kept: Vec<DirectHelper> = Vec::new();
        for (at, helper) in std::mem::take(&mut self.direct_helpers) {
            kept.retain(|earlier| earlier.name != helper.name);
            // Flattened with the routes before it: a later route of a name already taken has none of its own.
            let before = crate::lower::routes::flatten_route_entries(&self.entries[..at]).len();
            let all = crate::lower::routes::flatten_route_entries(&self.entries);
            if !all[before..].iter().any(|route| route.named && route.as_name == helper.name.as_str()) {
                kept.push(helper);
            }
        }
        kept
    }
}

/// The route files of one route set (an app's `config/routes.rb` and each
/// engine's), in the order Rails loads them, as one table: the prepended
/// blocks first, then every file's drawn routes, then the appended blocks.
pub(super) fn merge_route_files(files: Vec<FileRoutes>) -> RouteTable {
    let mut table = RouteTable::default();
    let mut all = Drawn::default();
    let mut drawn = Drawn::default();
    let mut appended = Drawn::default();
    for file in files {
        all.extend(file.prepended);
        drawn.extend(file.drawn);
        table.redirects.extend(file.table.redirects);
        table.diagnostics.extend(file.table.diagnostics);
        table.url_protocols.extend(file.table.url_protocols);
        appended.extend(file.appended);
    }
    all.extend(drawn);
    all.extend(appended);
    table.direct_helpers = all.kept_direct_helpers();
    table.diagnostics.extend(undrawable_route_diagnostics(&all.entries));
    table.entries = all.entries;
    table
}

/// `app_file` is the app's own `config/routes.rb`, which may draw inside a
/// wrapper; an in-repo engine's file contributes only its top-level
/// `Rails.application.routes.draw` / `prepend` / `append` blocks, since a
/// `Engine.routes.draw` is the engine's own route set (composed at its
/// mount).
#[allow(clippy::too_many_arguments)]
pub(super) fn ingest_route_file(
    app_file: bool,
    source: &[u8],
    file: &str,
    draws: &HashMap<String, (Vec<u8>, String)>,
    block_wrappers: &HashSet<String>,
    engine_routes: &HashMap<String, EngineRouteSource>,
    engine_refusals: &HashMap<String, String>,
    rack_apps: &RackAppTargets,
    helper_sources: &OnceCell<Vec<RouteHelperSource>>,
    load_helper_sources: &dyn Fn() -> Vec<RouteHelperSource>,
) -> IngestResult<FileRoutes> {
    // The file's own locals (`pages_actions = %w[…].freeze`): with no frame, `eval::bind` kept nothing a later loop could read.
    eval::push_frame();
    let out = ingest_route_file_in_frame(
        app_file, source, file, draws, block_wrappers, engine_routes, engine_refusals, rack_apps, helper_sources, load_helper_sources,
    );
    eval::pop_frame();
    out
}

#[allow(clippy::too_many_arguments)]
fn ingest_route_file_in_frame(
    app_file: bool,
    source: &[u8],
    file: &str,
    draws: &HashMap<String, (Vec<u8>, String)>,
    block_wrappers: &HashSet<String>,
    engine_routes: &HashMap<String, EngineRouteSource>,
    engine_refusals: &HashMap<String, String>,
    rack_apps: &RackAppTargets,
    helper_sources: &OnceCell<Vec<RouteHelperSource>>,
    load_helper_sources: &dyn Fn() -> Vec<RouteHelperSource>,
) -> IngestResult<FileRoutes> {
    super::sources::register(file, &String::from_utf8_lossy(source));
    let result = super::prism::parse(source, file);
    let root = result.node();
    let cx = Ctx {
        draws,
        wrappers: block_wrappers,
        engine_routes,
        engine_refusals,
        rack_apps,
        helper_sources,
        load_helper_sources,
        concerns: RefCell::new(HashMap::default()),
        active: RefCell::new(Vec::new()),
        hoisted: RefCell::new(Vec::new()),
        diagnostics: RefCell::new(Vec::new()),
        url_protocols: RefCell::new(Vec::new()),
        mount_scope_depth: Cell::new(0),
        scope_controller: RefCell::new(None),
        scope_constraints: RefCell::new(Some(Vec::new())),
        path_names: RefCell::new(IndexMap::new()),
        mounted_engines: RefCell::new(HashSet::default()),
        mounted_rack_apps: RefCell::new(HashSet::default()),
        strict: false,
        hash_loops: Cell::new(!names_using(source)),
        shallow_options: RefCell::new(Vec::new()),
        shallow_used: Cell::new(false),
    };

    // Every `Rails.application.routes.draw do … end` in the file: Rails
    // appends each to the same route set, and a components-style tree
    // concatenates several. An ENGINE's route set
    // (`RetailComponent::Engine.routes.draw`) is a different set — its
    // helpers live on the engine, not on the app's `url_helpers` — so it
    // is not folded into this table.
    ROUTE_PATH_LOCALS.with(|l| l.borrow_mut().clear());
    ROUTE_LAMBDA_LOCALS.with(|l| l.borrow_mut().clear());
    let mut draw_calls = top_level_app_draws(&root);
    if draw_calls.is_empty() && app_file {
        // A draw nested inside something else (a conditional, a
        // wrapper) — the first one found, as before.
        if let Some(call) = find_call_named(&root, "draw") {
            draw_calls.push(call);
        }
    }

    let mut drawn = Drawn::default();
    for draw_call in &draw_calls {
        let Some(block_node) = draw_call.block() else { continue };
        let Some(block) = block_node.as_block_node() else { continue };
        if let Some(body) = block.body() {
            drawn.extend(Drawn::body(body, file, &cx)?);
        }
    }
    // A route set behind a guard or wrapper (`if flag`, `flag &&`) reaches the walk alone.
    let statements = root.as_program_node().into_iter().flat_map(|program| program.statements().body().iter());
    drawn.entries.extend(ingest_route_stmts(statements.filter(wrapped_route_set), file, None, &cx)?);
    // A `load`ed file carries its own `Rails.application.routes.draw`,
    // which starts a fresh mapper: its routes sit at the top of the
    // table whatever scope the `load` call was written inside.
    drawn.entries.extend(cx.hoisted.take());

    // `Rails.application.routes.prepend` / `append` blocks (Core's
    // online_store catch-alls): the same DSL, drawn at the head or the
    // tail of the route set.
    let mut prepended = Drawn::default();
    let mut appended = Drawn::default();
    for call in top_level_app_route_blocks(&root, &["prepend", "append"]) {
        let Some(block) = call.block().and_then(|b| b.as_block_node()) else { continue };
        let Some(body) = block.body() else { continue };
        let into = Drawn::body(body, file, &cx)?;
        if constant_id_str(&call.name()) == "prepend" {
            prepended.extend(into);
        } else {
            appended.extend(into);
        }
    }

    let mut diagnostics = cx.diagnostics.take();
    if cx.shallow_used.get() {
        let refused = cx.shallow_options.take();
        diagnostics.extend(refused.into_iter().map(|span| {
            Diagnostic::unsupported(span, None, "route scope option", "`shallow_path:` and `shallow_prefix:` are not modeled: a shallow route takes its scope's own path and name")
        }));
    }
    diagnostics.extend(refused_route_diagnostics(&drawn.entries, source, file));
    diagnostics.extend(refused_route_diagnostics(&prepended.entries, source, file));
    diagnostics.extend(refused_route_diagnostics(&appended.entries, source, file));
    Ok(FileRoutes {
        table: RouteTable { redirects: redirect_sink::drain(), diagnostics, url_protocols: cx.url_protocols.take(), ..Default::default() },
        drawn,
        prepended,
        appended,
    })
}

/// The `draw do … end` calls that are statements of the program itself
/// and draw the APPLICATION's routes: `Rails.application.routes.draw`
/// (or any `<something>.routes.draw` whose receiver is not an engine).
fn top_level_app_draws<'pr>(root: &Node<'pr>) -> Vec<ruby_prism::CallNode<'pr>> {
    top_level_app_route_blocks(root, &["draw"])
}

fn wrapped_route_set(stmt: &Node<'_>) -> bool {
    !stmt.as_call_node().is_some_and(|c| is_app_route_block(&c, &["draw", "prepend", "append"]))
        && has_app_route_block(stmt, &["draw", "prepend", "append"])
}

/// A `<app>.routes.<method> do … end` call anywhere in `node`; a `prepend` or `append` on any other value doesn't count.
fn has_app_route_block(node: &Node<'_>, methods: &[&str]) -> bool {
    struct Finder<'a> {
        methods: &'a [&'a str],
        found: bool,
    }
    impl<'pr> ruby_prism::Visit<'pr> for Finder<'_> {
        fn visit_call_node(&mut self, call: &ruby_prism::CallNode<'pr>) {
            if is_app_route_block(call, self.methods) {
                self.found = true;
                return;
            }
            ruby_prism::visit_call_node(self, call);
        }
    }
    let mut finder = Finder { methods, found: false };
    ruby_prism::Visit::visit(&mut finder, node);
    finder.found
}

/// The top-level `<app>.routes.<method> do … end` calls for each of
/// `methods` (`draw`, or the `prepend` / `append` an app adds blocks with).
fn top_level_app_route_blocks<'pr>(root: &Node<'pr>, methods: &[&str]) -> Vec<ruby_prism::CallNode<'pr>> {
    let Some(program) = root.as_program_node() else { return Vec::new() };
    program
        .statements()
        .body()
        .iter()
        .filter_map(|stmt| stmt.as_call_node())
        .filter(|call| is_app_route_block(call, methods))
        .collect()
}

/// `<recv>.routes.<method> do … end` where `<recv>` is not an `…::Engine`.
fn is_app_route_block(call: &ruby_prism::CallNode<'_>, methods: &[&str]) -> bool {
    if !methods.contains(&constant_id_str(&call.name())) || call.block().is_none() {
        return false;
    }
    let Some(recv) = call.receiver() else { return false };
    let Some(routes) = recv.as_call_node() else { return false };
    if constant_id_str(&routes.name()) != "routes" {
        return false;
    }
    let Some(owner) = routes.receiver() else { return false };
    let is_engine = owner
        .as_constant_path_node()
        .and_then(|p| p.name())
        .map(|n| constant_id_str(&n).ends_with("Engine"))
        .unwrap_or(false)
        || owner
            .as_constant_read_node()
            .map(|c| constant_id_str(&c.name()).ends_with("Engine"))
            .unwrap_or(false);
    !is_engine
}

/// What a frame holds for a name a scope writes as a default (`scope id: "12"`): no pattern Ruby's `Regexp#source` answers.
const DEFAULTED: &str = "\0default";

/// Inherited `scope`/`constraints` frames (`None` = all keys masked; the flag tells `constraints` from what a scope writes bare).
type ScopeConstraints = Option<Vec<(bool, IndexMap<Symbol, Option<String>>)>>;
/// What the DSL walk carries besides the syntax in front of it.
struct Ctx<'a> {
    draws: &'a HashMap<String, (Vec<u8>, String)>,
    /// App-defined block-taking DSL methods (see [`ingest_routes_with_dsl`]).
    wrappers: &'a HashSet<String>,
    /// Exact source-backed engine classes with literal isolated namespaces.
    engine_routes: &'a HashMap<String, EngineRouteSource>,
    /// Why an isolated source engine's mount is not admitted, by class.
    engine_refusals: &'a HashMap<String, String>,
    /// Literal app constants with a source-defined public singleton call(env).
    rack_apps: &'a RackAppTargets,
    /// Per-route-ingest snapshot shared by all accepted-mount helper scans.
    helper_sources: &'a OnceCell<Vec<RouteHelperSource>>,
    /// Invoked by the first accepted mount that reaches helper-use diagnosis.
    load_helper_sources: &'a dyn Fn() -> Vec<RouteHelperSource>,
    /// `concern :name do |options| … end`, by name. A concern is a macro
    /// re-run at each `concerns :name` call site, so its body is kept as
    /// source and re-read there.
    concerns: RefCell<HashMap<String, Concern>>,
    /// Route files currently being included, so a file that loads itself
    /// (directly or through another) ends the walk instead of the stack.
    active: RefCell<Vec<String>>,
    /// Entries of `load`ed files that drew at top level.
    hoisted: RefCell<Vec<RouteSpec>>,
    /// Located errors recovered while retaining sibling routes.
    diagnostics: RefCell<Vec<Diagnostic>>,
    /// `root … protocol:` options, by the helper stem they set the protocol of.
    url_protocols: RefCell<Vec<(String, crate::span::Span)>>,
    /// Fixed runtime mounts cannot inherit path/constraint DSL wrappers.
    mount_scope_depth: Cell<usize>,
    /// The `controller:` of the enclosing `scope controller: :x do` /
    /// `controller :x do`: a verb route with no `to:` and no controller of
    /// its own dispatches to it (Rails' scope default).
    scope_controller: RefCell<Option<String>>,
    scope_constraints: RefCell<ScopeConstraints>,
    /// The segments an enclosing scope, or `resources_path_names`, gives an action by its name.
    path_names: RefCell<IndexMap<Symbol, String>>,
    /// One route set cannot mount the same engine class more than once
    /// in this supported slice: Rails route helper proxies are mount-specific.
    mounted_engines: RefCell<HashSet<String>>,
    mounted_rack_apps: RefCell<HashSet<String>>,
    /// A mounted engine's route set: a statement the host walk drops quietly fails it instead.
    strict: bool,
    /// Whether a literal Hash loop may be written out (`literal_hash_each_calls`): not in an engine's walk, nor once a
    /// route file names `using`, where a refinement could change what `each` yields.
    hash_loops: Cell<bool>,
    /// Not refused where they are written: without a shallow route they change nothing.
    shallow_options: RefCell<Vec<Span>>,
    shallow_used: Cell<bool>,
}

impl Ctx<'_> {
    /// Walk with `controller` as the scope's default controller, restoring
    /// the enclosing one afterwards.
    fn with_scope_controller<T>(&self, controller: Option<String>, walk: impl FnOnce() -> T) -> T {
        let previous = self.scope_controller.replace(controller);
        let result = walk();
        *self.scope_controller.borrow_mut() = previous;
        result
    }

    /// Restore the enclosing mount context even when a nested walk fails.
    fn with_mount_scope<T>(&self, depth: usize, walk: impl FnOnce() -> T) -> T {
        let previous = self.mount_scope_depth.replace(depth);
        let result = walk();
        self.mount_scope_depth.set(previous);
        result
    }

    fn with_scope_constraints<T>(&self, next: ScopeConstraints, walk: impl FnOnce() -> T) -> T {
        let previous = self.scope_constraints.replace(next);
        let result = walk();
        *self.scope_constraints.borrow_mut() = previous;
        result
    }
    fn push_scope_constraints<T>(&self, is_block: bool, frame: Option<IndexMap<Symbol, Option<String>>>, walk: impl FnOnce() -> T) -> T {
        let Some(frame) = frame else { return self.with_scope_constraints(None, walk); };
        if frame.is_empty() { return walk(); }
        let Some(mut next) = self.scope_constraints.borrow().clone() else { return walk(); };
        next.push((is_block, frame));
        self.with_scope_constraints(Some(next), walk)
    }
    /// `skip` are the names the route gives a requirement of its own, `own_defaults` the ones it gives a default.
    fn apply_scope_constraints(&self, mut out: IndexMap<Symbol, String>, skip: &HashSet<Symbol>, own_defaults: &HashSet<Symbol>) -> IndexMap<Symbol, String> {
        let Some(frames) = &*self.scope_constraints.borrow() else { return out; };
        // Rails' `Mapping`: what a scope writes bare (`id: /re/`) goes ahead of any `constraints`, and within each the innermost.
        let mut seen = skip.clone();
        let mut taken: HashMap<&Symbol, &String> = HashMap::default();
        let mut defaulted: HashSet<Symbol> = own_defaults.clone();
        for of_constraints in [false, true] {
            for (_, frame) in frames.iter().rev().filter(|(is_constraints, _)| *is_constraints == of_constraints) {
                for (k, v) in frame {
                    // Rails' `Mapping` puts a glob's own `/.+?/` over a scope's `constraints:`.
                    if of_constraints && PATH_PARAMS.with(|p| p.borrow().iter().any(|name| name.strip_prefix('*') == Some(k.as_str()))) {
                        continue;
                    }
                    if v.as_deref() == Some(DEFAULTED) {
                        defaulted.insert(k.clone());
                    }
                    if !of_constraints && defaulted.contains(k) {
                        continue;
                    }
                    if seen.insert(k.clone()) && let Some(rx) = v {
                        taken.insert(k, rx);
                    }
                }
            }
        }
        // In the scopes' order, not that of precedence: a `scope` and the `constraints` block it stands for emit alike.
        for (_, frame) in frames.iter().rev() {
            for k in frame.keys() {
                if let Some(rx) = taken.get(k) {
                    out.entry(k.clone()).or_insert_with(|| (*rx).clone());
                }
            }
        }
        for (_, frame) in frames.iter().filter(|(is_constraints, _)| !is_constraints) {
            for k in frame.keys() {
                out.insert(Symbol::from(format!("{}{}", crate::lower::routes::SCOPE_OPTION, k.as_str())), String::new());
            }
        }
        out
    }
}

/// The runtime supplies only the top-level `/cable` endpoint. Accept the
/// generated Rails hashrocket form and its equivalent `at:` spelling.
fn runtime_cable_mount(call: &ruby_prism::CallNode<'_>) -> bool {
    fn cable_server(node: &Node<'_>) -> bool {
        let Some(server) = node.as_call_node() else { return false };
        constant_id_str(&server.name()) == "server"
            && server.arguments().is_none()
            && server.block().is_none()
            && server.receiver().and_then(|r| constant_path_of(&r))
                .is_some_and(|parts| parts == ["ActionCable"])
    }
    let Some(args) = call.arguments() else { return false };
    let mut server = false;
    let mut path = None;
    for arg in args.arguments().iter() {
        if cable_server(&arg) {
            server = true;
            continue;
        }
        let Some(hash) = arg.as_keyword_hash_node() else { return false };
        for item in hash.elements().iter() {
            let Some(assoc) = item.as_assoc_node() else { return false };
            if cable_server(&assoc.key()) {
                server = true;
                path = string_value(&assoc.value());
            } else if symbol_value(&assoc.key()).as_deref() == Some("at") {
                path = string_value(&assoc.value());
            } else {
                return false;
            }
        }
    }
    server && path.as_deref() == Some("/cable") && call.block().is_none()
}

/// Takes the spans off the routes of a conditional, which may not be drawn.
fn unplace(entries: &mut [RouteSpec]) {
    for entry in entries {
        match entry {
            RouteSpec::Explicit { span, .. } | RouteSpec::Root { span, .. } => *span = Span::synthetic(),
            RouteSpec::Scope { entries, .. } | RouteSpec::Exclusive { entries } | RouteSpec::Shallow { entries, .. } | RouteSpec::Guarded { entries, .. } => {
                unplace(entries)
            }
            RouteSpec::Resources { nested, .. } => unplace(nested),
            _ => {}
        }
    }
}

/// Not per file: a name may be taken by a route of another one.
fn undrawable_route_diagnostics(entries: &[RouteSpec]) -> Vec<Diagnostic> {
    // Not an engine's names: its routes are a set of their own.
    fn without_engine_names(entries: &mut Vec<RouteSpec>) {
        // Nor what `unplace` left: Rails draws one arm of an `if`, so a name both give is given once.
        entries.retain(|entry| !matches!(entry, RouteSpec::Explicit { span, .. } | RouteSpec::Root { span, .. } if span.is_synthetic()));
        for entry in entries {
            match entry {
                RouteSpec::Scope { mount: true, suppress_helpers, .. } => *suppress_helpers = true,
                RouteSpec::Scope { entries, .. } | RouteSpec::Exclusive { entries } | RouteSpec::Shallow { entries, .. } | RouteSpec::Guarded { entries, .. } => {
                    without_engine_names(entries)
                }
                RouteSpec::Resources { nested, .. } => without_engine_names(nested),
                _ => {}
            }
        }
    }
    let mut entries = entries.to_vec();
    without_engine_names(&mut entries);
    let mut seen = HashSet::default();
    crate::lower::routes::flatten_route_entries(&entries)
        .into_iter()
        .filter_map(|route| Some((route.span, route.undrawable?)))
        .filter(|found| seen.insert(found.clone()))
        .map(|(span, why)| Diagnostic::unsupported(span, None, "route", format!("Rails does not draw this route: {why}")))
        .collect()
}

/// One located `unsupported` per route the router leaves out of its
/// dispatch table because a `constraints:` requirement is outside the
/// segment-pattern subset (`lower::segment_pattern`). The URL helper is
/// still generated, so links to the route keep working; a request for it
/// is not served. Located at the regex literal when it can be found.
fn refused_route_diagnostics(entries: &[RouteSpec], source: &[u8], file: &str) -> Vec<Diagnostic> {
    let mut seen = HashSet::default();
    let mut seen_guards = HashSet::default();
    let mut defaults_seen = HashSet::default();
    let mut out = Vec::new();
    for route in crate::lower::routes::flatten_route_entries(entries) {
        for (key, (_, span)) in &route.param_defaults {
            let segment = route.path_params.iter().take(route.required_params).any(|p| p == key);
            let kept = key == crate::lower::routes::FORMAT_REQUIRED_KEY
                || key == crate::lower::routes::SCOPE_FORMAT_KEY
                || key == crate::lower::routes::SCOPE_FORMAT_CONSTRAINT_KEY
                || key == crate::dialect::FORMAT_REQUIREMENT
                || if key == "format" { route.format.is_some() && !segment } else { segment };
            // A scope's default reaches every route under it; refuse it once at its source.
            if !kept && defaults_seen.insert((*span, key.clone())) {
                let detail = format!("no required segment of {} {} carries `{key}`", format!("{:?}", route.method).to_uppercase(), route.path);
                out.push(Diagnostic::unsupported(*span, None, "route defaults", detail));
            }
        }
        let Some((param, rx)) = &route.refused else { continue };
        // At the constraint, once: every route it guards is refused for it.
        if param == crate::lower::routes::GUARD_REFUSAL {
            // One the Ruby-family router asks is refused per target instead (`route_guard_gaps_for_target`).
            if let Some(guard) = route.guards.iter().find(|g| !crate::lower::route_guards::enforceable(g))
                && seen_guards.insert(guard.span)
            {
                out.push(Diagnostic::unsupported(
                    guard.span,
                    None,
                    "request constraint",
                    "the routes it guards are not dispatched: the router cannot ask this constraint with the request, and matching by verb and path alone would answer every request it refuses; their URL helpers are still generated",
                ));
            }
            continue;
        }
        let verb = format!("{:?}", route.method).to_uppercase();
        if !seen.insert((verb.clone(), route.path.clone())) {
            continue;
        }
        // An endpoint written in Ruby is refused at its call
        // (`refuse_unmodeled_endpoint`), where ingest has its location.
        if param == crate::lower::routes::ENDPOINT_REFUSAL {
            continue;
        }
        let needle = format!("/{rx}/");
        let (start, end) = source
            .windows(needle.len())
            .position(|w| w == needle.as_bytes())
            .map(|at| (at as u32, (at + needle.len()) as u32))
            .unwrap_or((0, 0));
        out.push(Diagnostic::unsupported(
            Span { file: super::sources::file_id(file), start, end },
            None,
            "route constraint",
            format!(
                "{verb} {} is not dispatched: `{param}:` requirement `{rx}` is outside the \
                 router's segment-pattern subset (no lookahead, backreference, anchors, \
                 unbounded repetition of an alternation, or a repeat that would backtrack); \
                 its URL helper is still generated",
                route.path
            ),
        ));
    }
    out
}

/// `format: true` on a scope makes `.:format` a REQUIRED suffix of every
/// route inside. Record it for the helpers and name the part the router
/// does not enforce.
fn note_required_format(
    call: &ruby_prism::CallNode<'_>,
    file: &str,
    cx: &Ctx<'_>,
    key: &str,
    value: &ruby_prism::Node<'_>,
    defaults: &mut IndexMap<Symbol, (String, Span)>,
) {
    if key != "format" || value.as_true_node().is_none() {
        return;
    }
    // The helpers take the format as a required last param; the router peels
    // it like an optional suffix, so a request without it is still served.
    defaults.insert(Symbol::from(crate::lower::routes::FORMAT_REQUIRED_KEY), ("true".to_string(), Span::synthetic()));
    let detail = "`format: true` (a required `.:format` suffix) is only modeled in the route helpers; \
                  the router also serves a request without the suffix";
    let location = call.location();
    cx.diagnostics.borrow_mut().push(Diagnostic::unsupported(
        Span {
            file: super::sources::file_id(file),
            start: location.start_offset() as u32,
            end: location.end_offset() as u32,
        },
        None,
        "route scope option",
        detail,
    ));
    super::survey::record(&IngestError::Unsupported {
        file: file.into(),
        message: format!("route scope option: {detail}"),
    });
}

/// `format: false` takes away the default an enclosing scope's format left. Not its requirement as well: a scope inside
/// this one may allow a format again (`FORMAT_DISABLED` is what that one lifts).
fn mask_scope_format(value: &ruby_prism::Node<'_>, file: &str, defaults: &mut IndexMap<Symbol, (String, Span)>) {
    let span = super::util::node_span(value, file);
    defaults.insert(Symbol::from(crate::lower::routes::SCOPE_FORMAT_KEY), (crate::dialect::FORMAT_NONE.to_string(), span));
}

/// `namespace :api, format: "json"`: Rails' `match` takes `@scope[:format]`
/// for a route that names none, so each route inside answers json and holds
/// an extension to it, as a route's own `format: "json"` does. Recorded on
/// the scope's defaults: `SCOPE_FORMAT_KEY` for the forced format (an explicit
/// `defaults: { format: }` wins over it), `(.:format)` for the requirement
/// (`lower::routes::with_format_requirement`).
fn note_scope_format(value: &ruby_prism::Node<'_>, file: &str, defaults: &mut IndexMap<Symbol, (String, Span)>) -> bool {
    if value.as_false_node().is_some() {
        let span = super::util::node_span(value, file);
        defaults.insert(Symbol::from(crate::lower::routes::SCOPE_FORMAT_KEY), (crate::dialect::FORMAT_NONE.to_string(), span));
        defaults.insert(Symbol::from(crate::dialect::FORMAT_REQUIREMENT), (crate::dialect::FORMAT_NONE.to_string(), span));
        return true;
    }
    let Some(format) = string_value(value) else { return false };
    let Some(requirement) = plain_literal_source(&format) else { return false };
    let span = super::util::node_span(value, file);
    defaults.insert(Symbol::from(crate::lower::routes::SCOPE_FORMAT_KEY), (format, span));
    defaults.insert(Symbol::from(crate::dialect::FORMAT_REQUIREMENT), (requirement, span));
    true
}

/// A route whose endpoint is Ruby the router cannot run (a lambda, a proc,
/// a `redirect { … }` block): located at the route call. The route keeps
/// its URL helper; a request for it is not served.
fn refuse_unmodeled_endpoint(
    call: &ruby_prism::CallNode<'_>,
    file: &str,
    cx: &Ctx<'_>,
    method: &HttpMethod,
    path: &str,
    kind: &str,
) {
    let verb = format!("{method:?}").to_uppercase();
    let location = call.location();
    cx.diagnostics.borrow_mut().push(Diagnostic::unsupported(
        Span {
            file: super::sources::file_id(file),
            start: location.start_offset() as u32,
            end: location.end_offset() as u32,
        },
        None,
        "route endpoint",
        format!(
            "{verb} {path} is not dispatched: its endpoint is a {kind}, which the router cannot \
             run; its URL helper is still generated"
        ),
    ));
}

/// Attach a located unsupported-mount diagnostic and the matching survey
/// record to the original mount or engine route call.
fn route_mount_gap(
    call: &ruby_prism::CallNode<'_>,
    file: &str,
    cx: &Ctx<'_>,
    detail: &str,
) {
    let location = call.location();
    cx.diagnostics.borrow_mut().push(Diagnostic::unsupported(
        Span {
            file: super::sources::file_id(file),
            start: location.start_offset() as u32,
            end: location.end_offset() as u32,
        },
        None,
        "route mount",
        detail,
    ));
    super::survey::record(&IngestError::Unsupported {
        file: file.into(),
        message: format!("route mount: {detail}"),
    });
}

/// Keep isolated PATH engine composition separate from source-proven in-app
/// Rack singletons. Only a bare top-level constant with literal `at:` is admitted.
fn ingest_literal_mount(
    call: &ruby_prism::CallNode<'_>,
    file: &str,
    cx: &Ctx<'_>,
) -> Option<RouteSpec> {
    let unsupported = |detail: &str| {
        route_mount_gap(call, file, cx, detail);
        None
    };
    let engine_target = call.arguments().and_then(|args| args.arguments().iter().next())
        .and_then(|node| constant_path_of(&node))
        .is_some_and(|parts| cx.engine_routes.contains_key(&parts.join("::")));
    if cx.mount_scope_depth.get() != 0 {
        return unsupported(if engine_target { "only top-level literal engine mounts are composed" }
            else { "only top-level literal in-app Rack mounts are composed" });
    }
    if call.receiver().is_some() || call.block().is_some() {
        return unsupported("receiver-qualified and block mounts are not composed");
    }
    let Some(args) = call.arguments() else {
        return unsupported("Rack mount requires a literal in-app constant with a source-defined public singleton `call(env)` and one literal `at:` prefix");
    };
    let args: Vec<_> = args.arguments().iter().collect();
    if args.len() != 2 {
        return unsupported(if engine_target {
            "mount supports only an exact engine constant and one literal `at:` option"
        } else {
            "Rack mount requires a literal in-app constant with a source-defined public singleton `call(env)` and one literal `at:` option; hash syntax and other arities are not composed"
        });
    }
    let Some(engine_parts) = constant_path_of(&args[0]) else {
        return unsupported("Rack mount target must be a literal in-app constant with a source-defined public singleton `call(env)`; dynamic mount targets are not composed");
    };
    let engine_name = engine_parts.join("::");
    let Some(option_hash) = args[1].as_keyword_hash_node() else {
        return unsupported("mount supports only the literal keyword form `at: \"/prefix\"`");
    };
    let option_items: Vec<_> = option_hash.elements().iter().collect();
    if option_items.len() != 1 {
        return unsupported("mount options beyond a literal `at:` prefix, including `as:`, are not composed");
    }
    let Some(assoc) = option_items[0].as_assoc_node() else {
        return unsupported("mount requires a literal `at:` prefix");
    };
    if symbol_value(&assoc.key()).as_deref() != Some("at") {
        return unsupported("mount supports only a literal `at:` prefix; helper options are not composed");
    }
    let Some(literal_path) = string_value(&assoc.value()) else {
        return unsupported("dynamic mount paths are not composed");
    };
    let Some(path) = literal_mount_prefix(&literal_path) else {
        return unsupported("mount path must be one absolute, static, non-root prefix without a trailing slash");
    };
    let engine = match cx.engine_routes.get(&engine_name) {
        Some(engine) => engine,
        None if cx.rack_apps.rebound.contains(RackAppTargets::binding_name(&engine_name)) => {
            return unsupported(&format!(
                "Rack target `{engine_name}` may be rebound by a source constant write; reassigned mount targets are not composed"
            ));
        }
        None if cx.rack_apps.callable.contains(&engine_name) => {
            if !cx.mounted_rack_apps.borrow_mut().insert(engine_name.clone()) {
                return unsupported("mounting the same Rack app constant more than once requires distinct `as:` names, which are not composed");
            }
            let location = call.location();
            return Some(RouteSpec::RackMount {
                target: ClassId(Symbol::from(engine_name.as_str())),
                path: format!("/{path}"),
                span: Span {
                    file: super::sources::file_id(file),
                    start: location.start_offset() as u32,
                    end: location.end_offset() as u32,
                },
            });
        }
        None if cx.engine_refusals.contains_key(&engine_name) => {
            return unsupported(&format!("engine `{engine_name}` is not mounted: {}", cx.engine_refusals[&engine_name]));
        }
        None => return unsupported(&format!(
            "Rack target `{engine_name}` is not a unique in-app class or module with a source-defined public singleton `call(env)` taking one positional argument"
        )),
    };
    if !cx.mounted_engines.borrow_mut().insert(engine_name.clone()) {
        return unsupported("mounting the same engine class more than once is not composed");
    }

    let engine_source = String::from_utf8_lossy(&engine.source);
    super::sources::register(&engine.file, &engine_source);
    let parsed = super::prism::parse(&engine.source, &engine.file);
    if parsed.errors().next().is_some() {
        return unsupported("engine route source has a Ruby parse error");
    }
    let draws = top_level_engine_draws(parsed.node(), &engine_name);
    let top_level_statements = parsed
        .node()
        .as_program_node()
        .map(|program| program.statements().body().iter().count())
        .unwrap_or_default();
    if draws.len() != 1 || top_level_statements != 1 {
        return unsupported("engine route source must contain exactly one top-level matching `<Engine>.routes.draw` block and no other top-level code");
    }
    let mut entries = Vec::new();
    for draw in draws {
        let Some(block) = draw.block().and_then(|node| node.as_block_node()) else { continue };
        let Some(body) = block.body() else { continue };
        if let Some(detail) = unsupported_engine_route_guard(&body) {
            route_mount_gap(&draw, &engine.file, cx, detail);
            return None;
        }
        if has_mount_block_call(&body, &["authenticate", "authenticated", "unauthenticated"]) {
            route_mount_gap(
                &draw,
                &engine.file,
                cx,
                "authentication guards in engine routes are not enforced and cannot be composed",
            );
            return None;
        }
        if has_mount_block_call(&body, &["devise_scope"]) {
            route_mount_gap(
                &draw,
                &engine.file,
                cx,
                "`devise_scope` in engine routes is not composed",
            );
            return None;
        }
        if has_mount_block_call(&body, &["direct"]) {
            route_mount_gap(&draw, &engine.file, cx, "engine `direct` URL helpers and mounted helper proxies are not composed");
            return None;
        }
        if has_mount_block_call(&body, &["redirect"]) {
            route_mount_gap(&draw, &engine.file, cx, "engine `redirect` targets are not composed");
            return None;
        }
        match walk_engine_body(body, &engine.file) {
            Ok(EngineWalk { recorded: Some(recorded), .. }) => {
                let detail = format!("engine route set contains unsupported routing DSL ({recorded})");
                route_mount_gap(&draw, &engine.file, cx, &detail);
                return None;
            }
            Ok(EngineWalk { diagnosed: true, .. }) => {
                route_mount_gap(&draw, &engine.file, cx, "engine route set contains nested or unsupported mounts");
                return None;
            }
            Ok(EngineWalk { entries: mut inner, .. }) => entries.append(&mut inner),
            Err(err) => {
                route_mount_gap(&draw, &engine.file, cx, &format!("engine route set contains unsupported routing DSL ({err})"));
                return None;
            }
        }
    }
    diagnose_engine_helper_uses(&engine_name, &engine.namespace, &entries, cx);

    let scope = RouteSpec::Scope {
        path: Some(path),
        module: Some(engine.namespace.clone()),
        // Not on a proxy object as Rails keeps them: `engine_helpers` rewrites each call to the prefixed name.
        as_prefix: Some(engine_proxy_name(&engine.namespace)),
        defaults: IndexMap::new(),
        nest: false,
        suppress_helpers: false, mount: true, within: ResourceScope::Nested,
        entries,
    };
    super::engine_helpers::mounted(&engine.namespace, &scope);
    Some(scope)
}

struct EngineWalk {
    entries: Vec<RouteSpec>,
    recorded: Option<String>,
    diagnosed: bool,
}

/// One engine draw body walked on its own: no host draws, wrappers or mounts.
fn walk_engine_body(body: Node<'_>, file: &str) -> IngestResult<EngineWalk> {
    let empty_draws = HashMap::default();
    let empty_wrappers = HashSet::default();
    let empty_engine_routes = HashMap::default();
    let empty_engine_refusals = HashMap::default();
    let empty_rack_apps = RackAppTargets::default();
    let empty_helper_sources = OnceCell::new();
    let empty_helper_loader = || Vec::new();
    let engine_cx = Ctx {
        draws: &empty_draws,
        wrappers: &empty_wrappers,
        engine_routes: &empty_engine_routes,
        engine_refusals: &empty_engine_refusals,
        rack_apps: &empty_rack_apps,
        helper_sources: &empty_helper_sources,
        load_helper_sources: &empty_helper_loader,
        concerns: RefCell::new(HashMap::default()),
        active: RefCell::new(Vec::new()),
        hoisted: RefCell::new(Vec::new()),
        diagnostics: RefCell::new(Vec::new()),
        url_protocols: RefCell::new(Vec::new()),
        mount_scope_depth: Cell::new(1),
        scope_controller: RefCell::new(None),
        scope_constraints: RefCell::new(Some(Vec::new())),
        path_names: RefCell::new(IndexMap::new()),
        mounted_engines: RefCell::new(HashSet::default()),
        mounted_rack_apps: RefCell::new(HashSet::default()),
        strict: true,
        hash_loops: Cell::new(false),
        shallow_options: RefCell::new(Vec::new()),
        shallow_used: Cell::new(false),
    };
    // Not the survey's recovery: a route it records and skips would leave the engine's table short.
    let mark = super::survey::mark();
    let walked = ingest_route_body(body, file, None, &engine_cx);
    let recorded = super::survey::first_since(mark);
    super::survey::rewind(mark);
    let diagnosed = !engine_cx.diagnostics.borrow().is_empty();
    walked.map(|entries| EngineWalk { entries, recorded, diagnosed })
}

/// The name Rails gives an isolated engine's route proxy: `MissionControl::Jobs` → `mission_control_jobs`.
pub(super) fn engine_proxy_name(namespace: &str) -> String {
    let proxy = namespace.split("::").map(crate::naming::snake_case).collect::<Vec<_>>().join("_");
    if proxy.is_empty() { "engine".to_string() } else { proxy }
}

/// The helper names an engine's own code calls bare, read from its route file
/// alone so the code that calls them can be rewritten as it is ingested.
pub(super) fn engine_helper_names(engine_name: &str, engine: &EngineRouteSource) -> HashSet<String> {
    let parsed = super::prism::parse_silent(&engine.source);
    let mut names = HashSet::default();
    for draw in top_level_engine_draws(parsed.node(), engine_name) {
        let Some(body) = draw.block().and_then(|node| node.as_block_node()).and_then(|block| block.body()) else { continue };
        if let Ok(walk) = walk_engine_body(body, &engine.file) {
            names.extend(engine_route_helper_methods(&walk.entries));
        }
    }
    names
}

/// Reject helper calls that would require Rails' engine-specific route helper
/// proxy. Scan host and engine sources separately so valid host helpers keep
/// their meaning while engine and mounted-proxy helpers remain explicit gaps.
fn diagnose_engine_helper_uses(
    engine_class: &str,
    namespace: &str,
    entries: &[RouteSpec],
    cx: &Ctx<'_>,
) {
    let engine_helpers = engine_route_helper_methods(entries);
    let proxy = engine_proxy_name(namespace);
    let mounted_helpers = HashSet::from_iter([
        format!("{proxy}_path"),
        format!("{proxy}_url"),
    ]);
    let helper_sources = cx.helper_sources.get_or_init(|| (cx.load_helper_sources)());
    for source in helper_sources {
        let engine_origin = source.engine_class.as_deref() == Some(engine_class);
        let parsed = super::prism::parse_silent(&source.source);
        let mut finder = HelperUseFinder {
            engine_helpers: &engine_helpers,
            mounted_helpers: &mounted_helpers,
            proxy: &proxy,
            engine_origin,
            matches: Vec::new(),
        };
        ruby_prism::Visit::visit(&mut finder, &parsed.node());
        if finder.matches.is_empty() {
            continue;
        }
        super::sources::register(&source.file, &source.original);
        for (location, helper) in finder.matches {
            let mut start = location.start_offset() as u32;
            let mut end = location.end_offset() as u32;
            if let Some(map) = &source.erb_map {
                start = crate::erb::translate_offset(map, start);
                end = crate::erb::translate_offset(map, end).max(start);
            }
            let span = Span { file: super::sources::file_id(&source.file), start, end };
            let origin = if engine_origin {
                format!("engine `{engine_class}`")
            } else {
                "host source".to_string()
            };
            let detail = format!(
                "{origin} uses `{helper}` from an isolated engine mount; engine helper proxies are not composed"
            );
            cx.diagnostics.borrow_mut().push(Diagnostic::unsupported(
                span,
                None,
                "route mount",
                &detail,
            ));
            super::survey::record(&IngestError::Unsupported {
                file: source.file.clone(),
                message: format!("route mount: {detail}"),
            });
        }
    }
}

/// Derive the path and URL helper names from the isolated engine's unscoped
/// routes; these names are used only for diagnostics, never added to the host.
fn engine_route_helper_methods(entries: &[RouteSpec]) -> HashSet<String> {
    let mut app = crate::App::new();
    app.routes.entries.push(RouteSpec::Scope {
        path: None,
        module: None,
        as_prefix: None,
        defaults: IndexMap::new(),
        nest: false,
        suppress_helpers: false, mount: false, within: ResourceScope::Nested,
        entries: entries.to_vec(),
    });
    let mut methods = HashSet::default();
    for route in crate::lower::routes::flatten_routes_for_helpers(&app) {
        if !route.named || route.as_name.is_empty() {
            continue;
        }
        methods.insert(format!("{}_path", route.as_name));
        methods.insert(format!("{}_url", route.as_name));
    }
    methods
}

/// Track direct or literal-reflective engine helper calls within one source,
/// using its host/engine origin to distinguish unsupported proxy use.
struct HelperUseFinder<'h, 'pr> {
    engine_helpers: &'h HashSet<String>,
    mounted_helpers: &'h HashSet<String>,
    proxy: &'h str,
    engine_origin: bool,
    matches: Vec<(ruby_prism::Location<'pr>, String)>,
}

impl<'h, 'pr> ruby_prism::Visit<'pr> for HelperUseFinder<'h, 'pr> {
    /// Record helper calls whose resolution depends on an unmodeled engine
    /// proxy, then visit children to catch nested proxy/helper chains.
    fn visit_call_node(&mut self, call: &ruby_prism::CallNode<'pr>) {
        if let Some(helper) = effective_literal_call_name(call) {
            let engine_helper = self.engine_helpers.contains(&helper);
            let mounted_helper = self.mounted_helpers.contains(&helper);
            let receiver = call.receiver();
            let matched = if self.engine_origin {
                (engine_helper || mounted_helper)
                    && receiver.as_ref().is_none_or(|recv| recv.as_self_node().is_some())
            } else {
                (engine_helper
                    && receiver.as_ref().is_some_and(|recv| engine_proxy_receiver(recv, self.proxy)))
                    || (mounted_helper
                        && (receiver.as_ref().is_none()
                            || receiver.as_ref().is_some_and(|recv| {
                                recv.as_self_node().is_some()
                                    || receiver_chain_has(recv, "url_helpers")
                                    || receiver_chain_has(recv, "routes")
                                    || receiver_chain_has(recv, "main_app")
                            })))
            };
            // `ingest::engine_helpers` rewrites a literal call it can see; a reflective one stays a gap.
            let rewritten = constant_id_str(&call.name()) == helper.as_str()
                && engine_helper
                && if self.engine_origin {
                    receiver.as_ref().is_none_or(|recv| recv.as_self_node().is_some())
                } else {
                    receiver.as_ref().and_then(|recv| recv.as_call_node()).is_some_and(|recv| {
                        constant_id_str(&recv.name()) == self.proxy
                            && recv.arguments().is_none()
                            && recv.receiver().is_none_or(|r| r.as_self_node().is_some())
                    })
                };
            if matched && !rewritten {
                self.matches.push((call.location(), helper));
            }
        }
        ruby_prism::visit_call_node(self, call);
    }
}

/// Resolve the called method when the source uses a literal reflective
/// dispatcher. Other dynamic `send` forms remain outside this targeted scan.
fn effective_literal_call_name(call: &ruby_prism::CallNode<'_>) -> Option<String> {
    let method = constant_id_str(&call.name());
    if matches!(method, "send" | "public_send" | "__send__") {
        call.arguments()
            .and_then(|args| args.arguments().iter().next())
            .and_then(|argument| symbol_or_string_value(&argument))
    } else {
        Some(method.to_string())
    }
}

/// Recognize a literal mounted-engine proxy call, optionally invoked on `self`.
fn engine_proxy_receiver(node: &Node<'_>, proxy: &str) -> bool {
    let Some(call) = node.as_call_node() else { return false };
    effective_literal_call_name(&call).as_deref() == Some(proxy)
        && call.receiver().is_none_or(|receiver| receiver.as_self_node().is_some())
}

/// Search a receiver chain for a named Rails routing context, including a
/// literal reflective call such as `public_send(:routes)`.
fn receiver_chain_has(node: &Node<'_>, name: &str) -> bool {
    let Some(call) = node.as_call_node() else { return false };
    effective_literal_call_name(&call).as_deref() == Some(name)
        || call.receiver().is_some_and(|recv| receiver_chain_has(&recv, name))
}

/// Validate the shared literal-prefix grammar and return its relative form.
/// Engines compose this as a route scope; Rack apps retain prefix matching
/// and shift the remainder themselves. Roots and Rails pattern syntax stay out.
fn literal_mount_prefix(path: &str) -> Option<String> {
    if !path.starts_with('/') || path == "/" || path.ends_with('/') || path.contains("//") {
        return None;
    }
    if path.chars().any(|ch| matches!(ch, ':' | '*' | '(' | ')' | '?' | '#' | '\\')) {
        return None;
    }
    let relative = path.trim_start_matches('/');
    if relative.split('/').any(|segment| segment.is_empty() || segment == "." || segment == "..") {
        return None;
    }
    Some(relative.to_string())
}

/// Find top-level `Engine.routes.draw` calls owned by this exact engine class.
/// Nested draws and calls for another engine do not satisfy the mount grammar.
fn top_level_engine_draws<'pr>(
    root: Node<'pr>,
    engine_name: &str,
) -> Vec<ruby_prism::CallNode<'pr>> {
    let Some(program) = root.as_program_node() else { return Vec::new() };
    program.statements().body().iter().filter_map(|stmt| stmt.as_call_node())
        .filter(|draw| {
            constant_id_str(&draw.name()) == "draw" && draw.block().is_some()
                && draw.receiver().and_then(|recv| recv.as_call_node()).is_some_and(|routes| {
                    constant_id_str(&routes.name()) == "routes"
                        && routes.receiver().and_then(|owner| constant_path_of(&owner))
                            .is_some_and(|parts| parts.join("::") == engine_name)
                })
        })
        .collect()
}

/// Check an engine route subtree for routing wrappers whose behavior the
/// literal mount slice does not model, such as Devise guards or `direct`.
fn has_mount_block_call(node: &Node<'_>, names: &[&str]) -> bool {
    struct Finder<'a> {
        names: &'a [&'a str],
        found: bool,
    }
    impl<'pr> ruby_prism::Visit<'pr> for Finder<'_> {
        fn visit_call_node(&mut self, call: &ruby_prism::CallNode<'pr>) {
            if self.names.iter().any(|name| constant_id_str(&call.name()) == *name) {
                self.found = true;
                return;
            }
            ruby_prism::visit_call_node(self, call);
        }
    }
    let mut finder = Finder { names, found: false };
    ruby_prism::Visit::visit(&mut finder, node);
    finder.found
}

/// Conditions and routing constraints change whether a Rails engine route
/// is reachable. The shared route parser deliberately flattens these host
/// DSL forms; doing that inside a mount could expose a route or erase a
/// request predicate, so the literal-engine slice rejects them first.
fn unsupported_engine_route_guard(node: &Node<'_>) -> Option<&'static str> {
    struct GuardFinder {
        detail: Option<&'static str>,
    }
    impl<'pr> ruby_prism::Visit<'pr> for GuardFinder {
        fn visit_if_node(&mut self, node: &ruby_prism::IfNode<'pr>) {
            self.detail.get_or_insert("conditional engine routes are not composed");
            ruby_prism::visit_if_node(self, node);
        }

        fn visit_unless_node(&mut self, node: &ruby_prism::UnlessNode<'pr>) {
            self.detail.get_or_insert("conditional engine routes are not composed");
            ruby_prism::visit_unless_node(self, node);
        }

        fn visit_call_node(&mut self, call: &ruby_prism::CallNode<'pr>) {
            if constant_id_str(&call.name()) == "prepend" {
                self.detail.get_or_insert("engine route prepends are not composed");
            }
            if constant_id_str(&call.name()) == "constraints"
                || call.arguments().is_some_and(|arguments| {
                    arguments.arguments().iter().any(|argument| {
                        let has_constraints_key = |elements: Vec<Node<'pr>>| {
                            elements.into_iter().any(|element| {
                                element.as_assoc_node().is_some_and(|assoc| {
                                    symbol_value(&assoc.key()).as_deref() == Some("constraints")
                                })
                            })
                        };
                        argument
                            .as_keyword_hash_node()
                            .is_some_and(|hash| has_constraints_key(hash.elements().iter().collect()))
                            || argument
                                .as_hash_node()
                                .is_some_and(|hash| has_constraints_key(hash.elements().iter().collect()))
                    })
                })
            {
                self.detail.get_or_insert("engine route constraints, including lambda predicates, are not composed");
            }
            ruby_prism::visit_call_node(self, call);
        }
    }
    let mut finder = GuardFinder { detail: None };
    ruby_prism::Visit::visit(&mut finder, node);
    finder.detail
}

struct Concern {
    /// The block parameter the options hash is bound to (`|options|`).
    param: Option<String>,
    /// The block body, as source; `None` for an empty concern.
    body: Option<Vec<u8>>,
    file: String,
}

/// Every `direct :name do |…| … end` in the draw block, at any nesting
/// depth (Rails accepts one inside a `namespace`/`scope` too).
///
/// The block's parameters become the helper's, and its body is ingested
/// as an ordinary Expr — the whole point is that a `direct` body is
/// arbitrary Ruby, so nothing here tries to interpret it. The
/// `route_for` call it evaluates to is resolved later, at lowering,
/// where the flattened route table is available.
fn collect_direct_helpers(node: &Node<'_>, file: &str) -> IngestResult<Vec<DirectHelper>> {
    let mut out = Vec::new();
    collect_direct_helpers_into(node, file, &mut out)?;
    Ok(out)
}

/// The Symbols a `concern :a` / `concerns :a, :b` / `concerns [:a, :b]` names.
fn called_names(call: &ruby_prism::CallNode<'_>) -> Vec<String> {
    let mut out = Vec::new();
    for arg in call.arguments().into_iter().flat_map(|args| args.arguments().iter()) {
        match arg.as_array_node() {
            Some(list) => out.extend(list.elements().iter().filter_map(|e| symbol_value(&e))),
            None => out.extend(symbol_value(&arg)),
        }
    }
    out
}

fn collect_direct_helpers_into(
    node: &Node<'_>,
    file: &str,
    out: &mut Vec<DirectHelper>,
) -> IngestResult<()> {
    if let Some(call) = node.as_call_node() {
        if constant_id_str(&call.name()) == "direct" {
            if let Some(helper) = ingest_direct_helper(&call, file)? {
                out.push(helper);
                // Don't descend into a `direct` body — a `route_for`
                // inside it is the helper's content, not another route.
                return Ok(());
            }
        }
    }
    // Explicit descent, matching how every other walk in this tree
    // recurses (prism's Node exposes no generic child visitor). Inside a
    // routes file a `direct` can only be nested in another block-taking
    // DSL call — `namespace`, `scope`, `resources` — so statements and
    // call blocks are the whole path.
    if let Some(stmts) = node.as_statements_node() {
        for stmt in stmts.body().iter() {
            collect_direct_helpers_into(&stmt, file, out)?;
        }
        return Ok(());
    }
    if let Some(call) = node.as_call_node() {
        if let Some(body) = call
            .block()
            .and_then(|b| b.as_block_node())
            .and_then(|b| b.body())
        {
            collect_direct_helpers_into(&body, file, out)?;
        }
    }
    Ok(())
}

fn ingest_direct_helper(
    call: &ruby_prism::CallNode<'_>,
    file: &str,
) -> IngestResult<Option<DirectHelper>> {
    let Some(name) = call
        .arguments()
        .and_then(|args| args.arguments().iter().next().and_then(|a| symbol_value(&a)))
    else {
        return Ok(None);
    };
    let Some(block) = call.block().and_then(|b| b.as_block_node()) else {
        return Ok(None);
    };
    let params: Vec<Symbol> = block
        .parameters()
        .and_then(|p| p.as_block_parameters_node())
        .and_then(|p| p.parameters())
        .map(|pn| {
            pn.requireds()
                .iter()
                .filter_map(|r| {
                    r.as_required_parameter_node()
                        .map(|rp| Symbol::from(constant_id_str(&rp.name())))
                })
                .collect()
        })
        .unwrap_or_default();
    let Some(body) = block.body() else {
        return Ok(None);
    };
    let body = super::expr::ingest_expr(&body, file)?;
    Ok(Some(DirectHelper { name: Symbol::from(name), params, body }))
}

/// Walk the statements inside a `routes.draw do ... end` block (or a
/// nested `resources :x do ... end` block) and collect their `RouteSpec`
/// entries. Recognized forms: verb shortcuts, `root "c#a"`,
/// `resources`/`resource`, `namespace`/`scope`, and `draw(:name)`.
/// True for a `Rails.env.*` route guard predicate (e.g. `Rails.env.local?`,
/// `Rails.env.development?`, `!Rails.env.production?`, or boolean combinations
/// of them). Used to wrap conditional route arms in `RouteSpec::Guarded` so the
/// runtime router evaluates them dynamically against `Rails.env`.
fn is_rails_env_predicate(node: &Node<'_>) -> bool {
    if let Some(p) = node.as_parentheses_node() {
        return p.body().and_then(|b| b.as_statements_node()).is_some_and(|s| {
            let mut it = s.body().iter();
            it.next().is_some_and(|first| it.next().is_none() && is_rails_env_predicate(&first))
        });
    }
    if let Some(and) = node.as_and_node() {
        return is_rails_env_predicate(&and.left()) && is_rails_env_predicate(&and.right());
    }
    if let Some(or) = node.as_or_node() {
        return is_rails_env_predicate(&or.left()) && is_rails_env_predicate(&or.right());
    }
    let Some(call) = node.as_call_node() else { return false };
    let name = constant_id_str(&call.name());
    if name == "!" && call.arguments().is_none() {
        return call.receiver().is_some_and(|r| is_rails_env_predicate(&r));
    }
    let Some(recv) = call.receiver().and_then(|r| r.as_call_node()) else { return false };
    if constant_id_str(&recv.name()) != "env" || recv.arguments().is_some() {
        return false;
    }
    let is_rails = recv.receiver().is_some_and(|r| {
        r.as_constant_read_node().is_some_and(|c| constant_id_str(&c.name()) == "Rails")
            || r.as_constant_path_node().is_some_and(|c| {
                c.parent().is_none() && c.name().is_some_and(|n| constant_id_str(&n) == "Rails")
            })
    });
    if !is_rails {
        return false;
    }
    (name.ends_with('?') && call.arguments().is_none()) || matches!(name, "==" | "!=")
}

/// `parent` carries the enclosing `resources :<name>` (its plural name)
/// so bare-verb member/nested shortcuts (`get "suggest"` with no `to:`)
/// can infer their controller; `None` at the top level.
fn ingest_route_body(
    body: Node<'_>,
    file: &str,
    parent: Option<&str>,
    cx: &Ctx<'_>,
) -> IngestResult<Vec<RouteSpec>> {
    ingest_route_stmts(flatten_statements(body).into_iter(), file, parent, cx)
}

/// Walk route statements, recording unsupported entries in survey mode and
/// returning their errors in strict mode.
fn ingest_route_stmts<'pr>(
    stmts: impl Iterator<Item = Node<'pr>>,
    file: &str,
    parent: Option<&str>,
    cx: &Ctx<'_>,
) -> IngestResult<Vec<RouteSpec>> {
    let mut entries = Vec::new();
    for stmt in stmts {
        // A conditional around routes (`if Rails.env.development?`) is
        // decided at boot, not here: both arms are walked, so the
        // helpers of every environment's table exist, and the guard is refused unless a literal settles it.
        // Includes the modifier form `get "/x" if flag`. A mount inside
        // is nested, so the runtime cable exemption does not apply.
        let guard = stmt.as_if_node().map(|c| (c.predicate(), c.statements().map(|s| s.as_node()), c.subsequent()))
            .or_else(|| stmt.as_unless_node().map(|c| (c.predicate(), c.else_clause().map(|e| e.as_node()), c.statements().map(|s| s.as_node()))));
        if let Some((predicate, then_arm, else_arm)) = guard {
            let known = bool_value(&predicate).or(predicate.as_nil_node().map(|_| false));
            let effectful = then_arm.is_some() || else_arm.is_some();
            let diagnosed = cx.diagnostics.borrow().len();
            // Runtime-evaluated `Rails.env.*` guards (e.g. `draw :development if Rails.env.local?`):
            // still record the strict-mode diagnostic when unknown, and wrap each arm in a
            // `RouteSpec::Guarded` so the runtime router and `named_routes` respect `Rails.env`
            // (including under `Rails.env.stub` / production-mode tests).
            let env_guard_expr = if known.is_none() && is_rails_env_predicate(&predicate) {
                super::expr::ingest_expr(&predicate, file).ok()
            } else {
                None
            };
            if let Some(pred_expr) = env_guard_expr {
                let then_walked = if let Some(arm) = then_arm {
                    cx.with_mount_scope(cx.mount_scope_depth.get() + 1, || {
                        ingest_route_stmts(flatten_statements(arm).into_iter(), file, parent, cx)
                    })?
                } else {
                    Vec::new()
                };
                let else_walked = if let Some(arm) = else_arm {
                    cx.with_mount_scope(cx.mount_scope_depth.get() + 1, || {
                        ingest_route_stmts(flatten_statements(arm).into_iter(), file, parent, cx)
                    })?
                } else {
                    Vec::new()
                };
                if effectful && cx.diagnostics.borrow().len() == diagnosed {
                    route_refusal(&stmt, file, cx, "conditional routes", "these declarations can change routes or mapper state depending on the guard");
                }
                let pred_span = pred_expr.span;
                if !then_walked.is_empty() {
                    let guard_lambda = crate::expr::Expr::new(
                        pred_span,
                        crate::expr::ExprNode::Lambda {
                            params: vec![Symbol::from("__rh_env_guard")],
                            rest_param: None,
                            extra_params: Vec::new(),
                            block_param: None,
                            block_locals: Vec::new(),
                            body: pred_expr.clone(),
                            block_style: crate::expr::BlockStyle::Brace,
                        },
                    );
                    entries.push(RouteSpec::Guarded { guard: guard_lambda, entries: then_walked });
                }
                if !else_walked.is_empty() {
                    let negated = crate::expr::Expr::new(
                        pred_span,
                        crate::expr::ExprNode::Send {
                            recv: Some(pred_expr),
                            method: Symbol::from("!"),
                            args: Vec::new(),
                            block: None,
                            parenthesized: false,
                        },
                    );
                    let else_span = Span {
                        file: pred_span.file,
                        start: pred_span.start,
                        end: pred_span.end.saturating_add(1),
                    };
                    let guard_lambda = crate::expr::Expr::new(
                        else_span,
                        crate::expr::ExprNode::Lambda {
                            params: vec![Symbol::from("__rh_env_guard")],
                            rest_param: None,
                            extra_params: Vec::new(),
                            block_param: None,
                            block_locals: Vec::new(),
                            body: negated,
                            block_style: crate::expr::BlockStyle::Brace,
                        },
                    );
                    entries.push(RouteSpec::Guarded { guard: guard_lambda, entries: else_walked });
                }
                continue;
            }
            let arms = [then_arm.filter(|_| known != Some(false)), else_arm.filter(|_| known != Some(true))].into_iter().flatten();
            let mut walked = cx.with_mount_scope(cx.mount_scope_depth.get() + 1, || ingest_route_stmts(arms.flat_map(flatten_statements), file, parent, cx))?;
            if known.is_none() {
                unplace(&mut walked);
            }
            if known.is_none() && effectful && cx.diagnostics.borrow().len() == diagnosed {
                route_refusal(&stmt, file, cx, "conditional routes", "these declarations can change routes or mapper state depending on the guard");
            }
            entries.extend(walked);
            continue;
        }
        if let Some(rest) = stmt.as_else_node() {
            if let Some(body) = rest.statements() {
                entries.extend(ingest_route_stmts(body.body().iter(), file, parent, cx)?);
            }
            continue;
        }
        // `prefix = options[:prefix] || ""` at the top of a concern.
        if let Some(write) = stmt.as_local_variable_write_node() {
            let value = eval::value(&write.value()).unwrap_or(eval::RVal::Unknown);
            eval::bind(constant_id_str(&write.name()), value);
            // `routes_path = Engine.root.join("config", "routes", "x")` — a
            // later `load(routes_path.join("y.rb"))` names a route file.
            let mut parts = Vec::new();
            path_fragments(&write.value(), &mut parts);
            ROUTE_PATH_LOCALS.with(|l| {
                l.borrow_mut().insert(constant_id_str(&write.name()).to_string(), parts);
            });
            // `with_query = ->(path, request) { … }` — a route-file helper
            // lambda callable inside `redirect { … }` blocks.
            if let Ok(expr) = super::expr::ingest_expr(&write.value(), file) {
                if let crate::expr::ExprNode::Lambda {
                    params,
                    rest_param: None,
                    extra_params,
                    block_param: None,
                    body,
                    ..
                } = *expr.node
                {
                    if extra_params.is_empty() {
                        ROUTE_LAMBDA_LOCALS.with(|l| {
                            l.borrow_mut()
                                .insert(constant_id_str(&write.name()).to_string(), (params, body));
                        });
                    }
                }
            }
            continue;
        }
        // `case` / `case in`, and any other non-call, used to fall
        // through a bare `continue`: the routes inside vanished with
        // no record. Same treatment as an unknown DSL call. The
        // predicate is not evaluated.
        let Some(call) = stmt.as_call_node() else {
            let err = non_call_route_stmt(&stmt, file);
            if super::survey::is_active() {
                super::survey::record(&err);
                continue;
            }
            return Err(err);
        };
        // `Dir.glob('rest_routes/**/*.rb', base: 'config/routes').each
        // do |r| draw(r.sub(/\.rb$/, '')) end` (and `Dir[...]`) — the
        // idiom a Mastodon-class app uses to mass-`draw` a whole
        // directory instead of one call per file (Procore draws 1,561
        // files this way). Checked BEFORE the receiver-skip below: that
        // skip exists to avoid re-finding the outer `Rails.application
        // .routes.draw` as a nested call, but `Dir.glob(...).each`
        // legitimately has a receiver (`Dir.glob(...)`) and would
        // otherwise fall through it and vanish with no ledger entry.
        if constant_id_str(&call.name()) == "each" {
            if let Some(recv) = call.receiver() {
                if let Some(pattern) = dir_glob_routes_pattern(&recv) {
                    match ingest_glob_draw_each(&call, &pattern, file, cx) {
                        Ok(new_entries) => entries.extend(new_entries),
                        Err(err) if super::survey::is_active() => super::survey::record(&err),
                        Err(err) => return Err(err),
                    }
                    continue;
                }
            }
        }

        // discourse's `get(**{ "#{root_path}/account-created/" => "users#account_created" }.merge(index == 1 ? { as: :x } : {}))`.
        if let Some(source) = splat_merged_call(&call) {
            let result = super::prism::parse(source.as_bytes(), file);
            let root = result.node();
            let Some(merged) = root.as_program_node().and_then(|p| p.statements().body().iter().next()) else {
                return Err(receiver_block_route_stmt(&call, file));
            };
            entries.extend(ingest_route_stmts(std::iter::once(merged), file, parent, cx)?);
            continue;
        }

        // `{ open: "open_order" }.each do |path, action| post path, to: … end`: each pair's call, written out by hand.
        if let Some(calls) = literal_hash_each_calls(&call).filter(|_| cx.hash_loops.get()) {
            for source in calls {
                let result = super::prism::parse(source.as_bytes(), file);
                let root = result.node();
                let unrolled = root.as_program_node().and_then(|p| p.statements().body().iter().next());
                entries.extend(ingest_route_stmts(unrolled.into_iter(), file, parent, cx)?);
            }
            continue;
        }

        // `%w[alpha beta].each { |page| get page, to: "pages##{page}" }`
        // — Rails evaluates `routes.rb` as Ruby, so a loop draws one
        // route per element. A literal Array of Strings or Symbols is
        // unrolled here, the block parameter bound in the evaluator's
        // frame, where the path / `to:` / resource-name readers already
        // look (`rstring` / `rsymbol`).
        if let Some(elements) = literal_each_elements(&call) {
            match ingest_literal_each(&call, elements, file, parent, cx) {
                Ok(new_entries) => entries.extend(new_entries),
                Err(err) if super::survey::is_active() => super::survey::record(&err),
                Err(err) => return Err(err),
            }
            continue;
        }

        // `{ "memory.git" => "", LegacyPaths::GIT_REPOSITORY => "legacy_" }.each do |repo, prefix| ... end`
        // and `{ "" => %i[show page], "/search" => %i[search search_page] }.each do |suffix, (action, name)| ... end`:
        // unroll literal Hash loops through the same `eval` frame as `literal_each_elements`.
        if cx.hash_loops.get()
            && let Some((key_param, val_binding, pairs)) = literal_hash_each_entries(&call)
        {
            match ingest_literal_hash_each(&call, &key_param, &val_binding, pairs, file, parent, cx) {
                Ok(new_entries) => entries.extend(new_entries),
                Err(err) if super::survey::is_active() => super::survey::record(&err),
                Err(err) => return Err(err),
            }
            continue;
        }

        if let Some(local) = call.receiver().and_then(|recv| recv.as_local_variable_read_node()) {
            // Not forgotten like a list: a forgotten String reads as an absent option (`controller: p` defaulted), and
            // `p.replace("new")` may change the one a later `path: p` reads, an alias of it too.
            if matches!(eval::get(constant_id_str(&local.name()).as_ref()), Some(eval::RVal::Str(_))) {
                let err = IngestError::Unsupported {
                    file: file.into(),
                    message: format!(
                        "a call on the String `{}` the routes read may change it in place; the walker reads it as bound",
                        constant_id_str(&local.name())
                    ),
                };
                // Not recorded and skipped: the statements after it in the loop would read the String as bound.
                return Err(err);
            }
            eval::forget_lists();
        }
        if call.receiver().is_some_and(|recv| cx.strict || recv.as_self_node().is_none()) {
            // Any other receiver-bearing call with a block (`PAGES.each`,
            // `3.times`, `.each_with_index`) holds routes the walker
            // cannot evaluate. Skipping it, as below, dropped them with
            // no record; it is a gap, like an unknown DSL call. The
            // nested `routes.draw` the skip exists for is left to it.
            if call.block().is_some_and(|b| b.as_block_node().is_some())
                && constant_id_str(&call.name()) != "draw"
                && !is_app_route_block(&call, &["prepend", "append"])
            {
                let err = receiver_block_route_stmt(&call, file);
                if super::survey::is_active() {
                    super::survey::record(&err);
                    continue;
                }
                return Err(err);
            }
            if constant_id_str(&call.name()) == "mount" {
                route_mount_gap(
                    &call,
                    file,
                    cx,
                    "receiver-qualified mount targets are not composed",
                );
            }
            if cx.strict {
                return Err(receiver_block_route_stmt(&call, file));
            }
            if is_app_route_block(&call, &["draw", "prepend", "append"]) { route_refusal(&call.as_node(), file, cx, "nested route set", "only top-level draws, prepends and appends are read"); }
            // `Rails.application.routes.draw` gets re-found as a nested
            // call when we walk a weird input; skip anything with an
            // explicit receiver here.
            continue;
        }
        let method = constant_id_str(&call.name()).to_string();

        if method == "with_options" {
            match ingest_with_options(&call, &[], file, parent, cx) {
                Ok(inner) => entries.extend(inner),
                Err(err) if super::survey::is_active() => super::survey::record(&err),
                Err(err) => return Err(err),
            }
            continue;
        }

        // Block-wrapping DSLs we passthrough by flattening their
        // block contents into the outer entry list:
        //
        //   - `constraints :id => /regex/ do …` — restricts URL
        //     param matching; the route still resolves to the same
        //     controller#action.
        //   - `member do …` / `collection do …` (Rails resource-
        //     scoping wrappers) — these DO change the id segment the
        //     flattener prepends (`/resource/:id/reply` for member,
        //     `/resource/search` for collection, vs the bare-verb
        //     default `/resource/:resource_id/…`), so we tag each
        //     flattened child with its `ResourceScope` and let the
        //     flattener build the right path. `find_comment` reading
        //     `params[:id]` depends on the member routes carrying `:id`.
        //   - `devise_scope` — a path-transparent Devise mapping wrapper.
        //     Authentication guards are not passthroughs: the generated
        //     router cannot enforce their Warden constraint, so the generic
        //     unsupported-DSL path drops their children with a survey gap.
        if matches!(
            method.as_str(),
            "constraints"
                | "member"
                | "collection"
                | "new"
                | "devise_scope"
        ) {
            if let Some(block_node) = call.block() {
                if let Some(block) = block_node.as_block_node() {
                    if let Some(inner_body) = block.body() {
                        // Evaluate `constraints(...)` arguments ONCE before
                        // walking the block body so a reassignment inside the
                        // block (`re = /[0-9]+/`) cannot retroactively alter
                        // the block's captured constraint or suppress an error.
                        let captured_constraints = (method == "constraints").then(|| {
                            call.arguments().map(|a| {
                                let plain = a.arguments().iter().all(|arg| {
                                    arg.as_keyword_hash_node()
                                        .map(|h| h.elements().iter().collect::<Vec<_>>())
                                        .or_else(|| arg.as_hash_node().map(|h| h.elements().iter().collect()))
                                        .is_some_and(|els| {
                                            els.iter().all(|el| {
                                                el.as_assoc_node().and_then(|x| symbol_value(&x.key())).is_some()
                                            })
                                        })
                                });
                                let eval_res = block_constraints_hash(&a, file)
                                    .and_then(|c| block_request_guard(&a, file).map(|g| (c, g)));
                                (plain, eval_res)
                            })
                        });
                        let mask = match &captured_constraints {
                            None | Some(None) => Some(IndexMap::new()),
                            Some(Some((plain, eval_res))) => plain.then(|| {
                                eval_res
                                    .as_ref()
                                    .map(|(c, _)| c.iter().map(|(k, v)| (k.clone(), Some(v.clone()))).collect())
                                    .unwrap_or_default()
                            }),
                        };
                        let mut inner = cx.push_scope_constraints(true, mask, || cx.with_mount_scope(cx.mount_scope_depth.get() + 1, || {
                            ingest_route_body(inner_body, file, parent, cx)
                        }))?;
                        let scope = match method.as_str() {
                            "member" => Some(ResourceScope::Member),
                            "collection" => Some(ResourceScope::Collection),
                            "new" => Some(ResourceScope::New),
                            _ => None, // constraints / devise_scope: no path change
                        };
                        if let Some(scope) = scope {
                            retag_scope(&mut inner, scope);
                        }
                        // `constraints(slug: %r{[^@/.]+}) do … end` — the
                        // block's own per-param regex requirements, merged
                        // DOWN into every route the block flattens to
                        // (transitively, through nested scopes/resources).
                        // A lambda/object arg (`constraints(SomeGuard.new)`)
                        // yields no hash here; `block_request_guard` wraps
                        // the block's routes in a `RouteSpec::Guarded`.
                        // Non-literal / modified regex values refuse via
                        // the shared reader (same fail-closed policy as
                        // the `constraints:` kwarg on a route/resource).
                        // Survey recovery matches the per-entry path below:
                        // record the gap, drop THIS block's children, keep
                        // sibling routes outside the block.
                        if let Some(captured) = captured_constraints {
                            match captured {
                                None => entries.extend(inner),
                                Some((_, Ok((block_constraints, guard)))) => {
                                    merge_outer_constraints(&mut inner, &block_constraints);
                                    match guard {
                                        Some(guard) => entries.push(RouteSpec::Guarded { guard, entries: inner }),
                                        None => entries.extend(inner),
                                    }
                                }
                                Some((_, Err(err))) if super::survey::is_active() => {
                                    super::survey::record(&err);
                                }
                                Some((_, Err(err))) => return Err(err),
                            }
                        } else {
                            entries.extend(inner);
                        }
                    }
                }
            }
            continue;
        }

        if method == "connect" {
            route_refusal(&call.as_node(), file, cx, "`connect` route", "it is drawn as a GET of that path alone: Rails takes CONNECT too, and any path under it");
        }
        if method == "resources_path_names" {
            let names = scope_path_names(&call.arguments().map(|a| a.arguments().iter().flat_map(|arg| match (arg.as_keyword_hash_node(), arg.as_hash_node()) {
                (Some(h), _) => h.elements().iter().collect::<Vec<_>>(),
                (_, Some(h)) => h.elements().iter().collect(),
                _ => vec![arg],
            }).collect::<Vec<_>>()).unwrap_or_default(), file)?;
            cx.path_names.borrow_mut().extend(names);
            continue;
        }
        if method == "defaults" {
            let (given, values) = block_defaults(&call, file)?;
            let mut inner = block_entries(&call, file, parent, cx)?;
            if !given || !merge_block_defaults(&mut inner, &values) {
                route_refusal(&call.as_node(), file, cx, "route defaults", "`defaults` over anything but literal values and verb routes is not modeled");
            }
            entries.extend(inner);
            continue;
        }

        if !route_options_kept(&call, &method) {
            route_refusal(&call.as_node(), file, cx, "route defaults", "this route option or defaults form is not modeled");
        } else if method == "root"
            && let Some((stem, span)) = root_url_protocol(&call, file)
        {
            // A scope renames the helper (`admin_root`), which the call sites are matched by.
            if cx.mount_scope_depth.get() == 0 {
                cx.url_protocols.borrow_mut().push((stem, span));
            } else {
                route_refusal(&call.as_node(), file, cx, "route defaults", "a scoped root's `protocol:` is not modeled");
            }
        }
        // Per-entry recovery: one `mount`/`use_doorkeeper` must not
        // zero the whole table. Survey mode records the gap and keeps
        // walking; strict mode still fails loud.
        match ingest_route_call(&call, &method, file, parent, cx) {
            Ok(Some(spec)) if method == "match" => match expand_match_via(&call, spec, file) {
                Ok(expanded) => entries.extend(expanded),
                Err(err) if super::survey::is_active() => super::survey::record(&err),
                Err(err) => return Err(err),
            },
            Ok(Some(spec)) => entries.push(spec),
            Ok(None) if cx.strict && (method == "root" || http_method_from(&method).is_some()) => {
                return Err(IngestError::Unsupported { file: file.into(), message: format!("`{method}` route dropped from an engine's route set") });
            }
            Ok(None) => {}
            Err(err) if super::survey::is_active() => super::survey::record(&err),
            Err(err) => return Err(err),
        }
    }
    Ok(entries)
}

/// The `path_names:` entries of a scope, or of `resources_path_names`.
fn scope_path_names(elements: &[Node<'_>], file: &str) -> IngestResult<Vec<(Symbol, String)>> {
    elements
        .iter()
        .map(|el| {
            el.as_assoc_node()
                .and_then(|a| Some((symbol_or_string_value(&a.key())?, symbol_or_string_value(&a.value())?)))
                .map(|(action, named)| (Symbol::from(action), named.trim_matches('/').to_string()))
                .ok_or_else(|| IngestError::Unsupported { file: file.into(), message: "a `path_names` entry is not a literal name".into() })
        })
        .collect()
}

type BlockDefaults = IndexMap<Symbol, (crate::expr::Literal, Span)>;

/// `defaults id: "home" do … end`: its values, and whether each is a literal.
fn block_defaults(call: &ruby_prism::CallNode<'_>, file: &str) -> IngestResult<(bool, BlockDefaults)> {
    let mut values = IndexMap::new();
    let mut literal = true;
    for arg in call.arguments().iter().flat_map(|a| a.arguments().iter().collect::<Vec<_>>()) {
        let elements: Vec<_> = match (arg.as_keyword_hash_node(), arg.as_hash_node()) {
            (Some(h), _) => h.elements().iter().collect(),
            (_, Some(h)) => h.elements().iter().collect(),
            _ => return Ok((false, values)),
        };
        for el in elements {
            match el.as_assoc_node().and_then(|a| Some((symbol_value(&a.key())?, route_default_literal(&a.value())?))) {
                Some((key, value)) if key != "format" => {
                    values.insert(Symbol::from(key), (value, super::util::node_span(&el, file)));
                }
                _ => literal = false,
            }
        }
    }
    Ok((literal, values))
}

/// False when an entry is one these values cannot be given to.
fn merge_block_defaults(entries: &mut [RouteSpec], values: &BlockDefaults) -> bool {
    let mut all = true;
    for entry in entries {
        all &= match entry {
            RouteSpec::Explicit { defaults, .. } => {
                for (key, value) in values {
                    defaults.entry(key.clone()).or_insert_with(|| value.clone());
                }
                true
            }
            RouteSpec::Scope { entries, defaults, .. } => {
                // The inner scope's own value is over this one.
                let left: BlockDefaults = values.iter().filter(|(key, _)| !defaults.contains_key(*key)).map(|(k, v)| (k.clone(), v.clone())).collect();
                merge_block_defaults(entries, &left)
            }
            RouteSpec::Exclusive { entries } | RouteSpec::Shallow { entries, .. } | RouteSpec::Guarded { entries, .. } => {
                merge_block_defaults(entries, values)
            }
            _ => false,
        };
    }
    all
}

fn empty_route_splat(node: &Node<'_>) -> bool {
    node.as_assoc_splat_node().and_then(|s| s.value()).is_some_and(|v| empty_splat_value(&v))
}

/// `nil`, `{}` (whose own entries are empty splats) or a parenthesized one: a keyword splat Ruby reads as nothing.
fn empty_splat_value(value: &Node<'_>) -> bool {
    if let Some(p) = value.as_parentheses_node() {
        let stmts: Vec<Node<'_>> = p.body().and_then(|b| b.as_statements_node()).map(|s| s.body().iter().collect()).unwrap_or_default();
        return matches!(stmts.as_slice(), [only] if empty_splat_value(only));
    }
    value.as_nil_node().is_some() || value.as_hash_node().is_some_and(|h| h.elements().iter().all(|item| empty_route_splat(&item)))
}

fn route_default_literal(node: &Node<'_>) -> Option<crate::expr::Literal> {
    use crate::expr::Literal;
    if let Some(value) = string_value(node) { return Some(Literal::Str { value }); }
    if let Some(value) = symbol_value(node) { return Some(Literal::Sym { value: Symbol::from(value) }); }
    if let Some(value) = super::util::integer_value(node) { return Some(Literal::Int { value }); }
    if let Some(value) = bool_value(node) { return Some(Literal::Bool { value }); }
    node.as_nil_node().map(|_| Literal::Nil)
}

/// Rails' route options a verb reads as itself rather than as a default (`Mapper::Mapping`'s keys).
fn route_reserved_option(key: &str) -> bool {
    matches!(key, "anchor" | "module" | "shallow" | "shallow_path" | "shallow_prefix" | "param" | "only" | "except" | "internal" | "format")
}

/// Literal `defaults:` the table keeps (scope ones are checked per route), and no option the ingesters skip.
fn route_options_kept(call: &ruby_prism::CallNode<'_>, method: &str) -> bool {
    let default_kept = |default: Node<'_>| empty_route_splat(&default) || default.as_assoc_node().is_some_and(|pair| symbol_value(&pair.key()).is_some_and(|key|
        if http_method_from(method).is_some() && matches!(key.as_str(), "controller" | "action") { false } else
        if matches!(method, "scope" | "namespace") || key == "format" { symbol_or_string_value(&pair.value()).is_some() && (matches!(method, "scope" | "namespace") || http_method_from(method).is_some()) }
        else { http_method_from(method).is_some() && route_default_literal(&pair.value()).is_some() }));
    let literal_format = |value: Node<'_>| symbol_or_string_value(&value).is_some() || bool_value(&value).is_some()
        || value.as_nil_node().is_some() || value.as_regular_expression_node().is_some();
    let (mut defaults_seen, mut path_seen, mut format_seen) = (false, false, false);
    let mut read = |arg: Node<'_>| {
        if arg.as_interpolated_string_node().is_some() || rname(&arg).is_some() { path_seen = true; return true; }
        arg.as_keyword_hash_node().is_some_and(|options| options.elements().iter().all(|option| {
            if empty_route_splat(&option) { return true; }
            option.as_assoc_node().is_some_and(|pair| match symbol_value(&pair.key()) {
                Some(key) if key == "format" => !std::mem::replace(&mut format_seen, true) && literal_format(pair.value())
                    && (http_method_from(method).is_some()
                        || pair.value().as_true_node().is_some()
                        || pair.value().as_regular_expression_node().is_some()
                        || (matches!(method, "root" | "scope" | "namespace" | "resources" | "resource")
                            && pair.value().as_false_node().is_some())
                        || (matches!(method, "scope" | "namespace")
                            && string_value(&pair.value()).is_some_and(|v| plain_literal_source(&v).is_some()))),
                Some(key) if key != "defaults" && (pair.value().as_regular_expression_node().is_some() || (method == "scope" && eval::regex(&pair.value()).is_some_and(|(rx, unsupported_modifiers)| !unsupported_modifiers && scope_constraint_supported(&rx)))) => true,
                Some(key) if key == "defaults" => !std::mem::replace(&mut defaults_seen, true)
                    && pair.value().as_hash_node().is_some_and(|hash| hash.elements().iter().all(&default_kept)),
                Some(key) if key == "protocol" && method == "root" => true,
                Some(key) => matches!(key.as_str(), "path" | "as" | "controller" | "action" | "constraints" | "to" | "via")
                    || (http_method_from(method).is_some() && key == "on")
                    || (http_method_from(method).is_some() && !route_reserved_option(&key) && route_default_literal(&pair.value()).is_some())
                    || (matches!(method, "scope" | "namespace" | "resources" | "resource") && matches!(key.as_str(), "module" | "only" | "except" | "shallow" | "path_names"))
                    || (matches!(method, "resources" | "resource") && matches!(key.as_str(), "param" | "concerns")),
                None => http_method_from(method).is_some() && !std::mem::replace(&mut path_seen, true)
                    && (pair.key().as_string_node().is_some() || pair.key().as_interpolated_string_node().is_some()),
            })
        }))
    };
    let routed = http_method_from(method).is_some() || matches!(method, "root" | "scope" | "namespace" | "resources" | "resource");
    !routed || call.arguments().is_none_or(|args| args.arguments().iter().all(&mut read))
}

/// The `protocol:` of a `root` route, under the helper stem its `as:` names (`root` without one).
fn root_url_protocol(call: &ruby_prism::CallNode<'_>, file: &str) -> Option<(String, crate::span::Span)> {
    let args = call.arguments()?;
    let pairs: Vec<_> = args
        .arguments()
        .iter()
        .filter_map(|arg| arg.as_keyword_hash_node())
        .flat_map(|options| options.elements().iter().filter_map(|option| option.as_assoc_node()).collect::<Vec<_>>())
        .collect();
    let protocol = pairs.iter().find(|pair| symbol_value(&pair.key()).as_deref() == Some("protocol"))?;
    // The last `as:`, as `ingest_root_route` names the helper by it.
    let stem = pairs
        .iter()
        .rev()
        .find(|pair| symbol_value(&pair.key()).as_deref() == Some("as"))
        .and_then(|pair| symbol_or_string_value(&pair.value()))
        .unwrap_or_else(|| "root".to_string());
    Some((stem, super::util::node_span(&protocol.as_node(), file)))
}

fn route_refusal(node: &Node<'_>, file: &str, cx: &Ctx<'_>, construct: &str, detail: &str) {
    cx.diagnostics.borrow_mut().push(Diagnostic::unsupported(super::util::node_span(node, file), None, construct, detail));
}

/// One option a `with_options` block hands to the calls inside it: the
/// symbol key, the source of its `key: value` pair, and whether the value
/// is a hash literal (the one case `deep_merge` would combine).
#[derive(Clone)]
struct MergedOption {
    key: String,
    source: String,
    hash_value: bool,
}

fn with_options_gap(file: &str, detail: &str) -> IngestError {
    IngestError::Unsupported {
        file: file.into(),
        message: format!("with_options: {detail}"),
    }
}

/// The `key: value` pairs of a literal option hash, or `None` when the hash
/// splats (`**opts`): its keys are then unknown. A non-symbol key is `None`
/// under `symbol_keys_only`, and otherwise skipped (`get "/p" => "c#a"`:
/// a string key never collides with a merged symbol key).
fn literal_option_pairs(node: &Node<'_>, symbol_keys_only: bool) -> Option<Vec<MergedOption>> {
    let elements = if let Some(hash) = node.as_keyword_hash_node() {
        hash.elements()
    } else {
        node.as_hash_node()?.elements()
    };
    let mut pairs = Vec::new();
    for element in elements.iter() {
        let assoc = element.as_assoc_node()?;
        let Some(key) = symbol_value(&assoc.key()) else {
            if symbol_keys_only {
                return None;
            }
            continue;
        };
        let location = assoc.location();
        pairs.push(MergedOption {
            key,
            source: String::from_utf8_lossy(location.as_slice()).into_owned(),
            hash_value: assoc.value().as_hash_node().is_some()
                || assoc.value().as_keyword_hash_node().is_some(),
        });
    }
    Some(pairs)
}

/// `inner` deep-merged over `outer`, as `Hash#deep_merge` orders it: an
/// inner key replaces the outer one in place, new keys follow. Two hash
/// values under one key would be merged key by key; that is declined
/// rather than guessed.
fn deep_merge_options(
    outer: &[MergedOption],
    inner: Vec<MergedOption>,
    file: &str,
) -> IngestResult<Vec<MergedOption>> {
    let mut merged = outer.to_vec();
    for option in inner {
        match merged.iter_mut().find(|o| o.key == option.key) {
            Some(existing) if existing.hash_value && option.hash_value => {
                return Err(with_options_gap(
                    file,
                    &format!("deep-merging two hashes under `{}:` is not composed", option.key),
                ));
            }
            Some(existing) => *existing = option,
            None => merged.push(option),
        }
    }
    Ok(merged)
}

/// `with_options to: "accounts#show" do get "/@:username" … end` —
/// ActiveSupport's `Object#with_options`. A block without parameters is
/// `instance_eval`ed on an `OptionMerger`, which deep-merges the options
/// into the trailing hash of every call it receives (the call's own keys
/// win) or appends them as keywords when there is none. That is replayed
/// here: each call is re-read with the merged options written into its
/// source, keeping its byte offsets, and walked as if it had been spelled
/// that way.
///
/// A call that has its own block is declined: the block's closure still
/// sees the merger as `self`, so Rails merges the options into the calls
/// nested in it too (`member`, `get` inside `resources`), a fan-out this
/// replay does not model. Nested `with_options` compose. Non-call
/// statements, receiver-qualified calls, and a sole lambda argument (which
/// `OptionMerger` wraps instead of merging) are declined.
fn ingest_with_options(
    call: &ruby_prism::CallNode<'_>,
    outer: &[MergedOption],
    file: &str,
    parent: Option<&str>,
    cx: &Ctx<'_>,
) -> IngestResult<Vec<RouteSpec>> {
    let Some(block) = call.block().and_then(|b| b.as_block_node()) else {
        return Err(with_options_gap(file, "only the block form is composed"));
    };
    if block.parameters().is_some() {
        return Err(with_options_gap(
            file,
            "a block with a parameter (`|options|`) is not composed",
        ));
    }
    let args: Vec<Node<'_>> = call
        .arguments()
        .map(|a| a.arguments().iter().collect())
        .unwrap_or_default();
    let [options] = args.as_slice() else {
        return Err(with_options_gap(file, "expects exactly one literal option hash"));
    };
    let Some(own) = literal_option_pairs(options, true) else {
        return Err(with_options_gap(
            file,
            "options must be a literal hash with symbol keys and no splat",
        ));
    };
    let merged = deep_merge_options(outer, own, file)?;
    let Some(body) = block.body() else { return Ok(Vec::new()) };

    let mut entries = Vec::new();
    for stmt in flatten_statements(body) {
        let result = match stmt.as_call_node() {
            Some(inner)
                if inner.receiver().is_none()
                    && constant_id_str(&inner.name()) == "with_options" =>
            {
                ingest_with_options(&inner, &merged, file, parent, cx)
            }
            Some(inner) if inner.receiver().is_none() && inner.block().is_none() => {
                ingest_with_options_call(&inner, &merged, file, parent, cx)
            }
            Some(inner) if inner.receiver().is_none() => Err(with_options_gap(
                file,
                &format!(
                    "`{}` with a block is not composed (Rails merges the options into its nested calls too)",
                    constant_id_str(&inner.name())
                ),
            )),
            _ => Err(with_options_gap(
                file,
                "only receiverless route calls inside the block are composed",
            )),
        };
        match result {
            Ok(inner) => entries.extend(inner),
            Err(err) if super::survey::is_active() => super::survey::record(&err),
            Err(err) => return Err(err),
        }
    }
    Ok(entries)
}

/// One call inside a `with_options` block, re-read with `options` merged
/// into its trailing hash.
fn ingest_with_options_call(
    call: &ruby_prism::CallNode<'_>,
    options: &[MergedOption],
    file: &str,
    parent: Option<&str>,
    cx: &Ctx<'_>,
) -> IngestResult<Vec<RouteSpec>> {
    let args: Vec<Node<'_>> = call
        .arguments()
        .map(|a| a.arguments().iter().collect())
        .unwrap_or_default();
    if let [only] = args.as_slice() {
        if only.as_lambda_node().is_some() {
            return Err(with_options_gap(
                file,
                "a call whose only argument is a lambda is not composed",
            ));
        }
    }
    // A braced positional hash (`get "/p", { to: "c#a" }`) is not read
    // as options by the route ingesters, so merging into it would claim
    // options that never reach the route.
    if args.last().is_some_and(|a| a.as_hash_node().is_some()) {
        return Err(with_options_gap(file, "a positional option hash is not composed"));
    }
    let trailing = args.last().filter(|a| a.as_keyword_hash_node().is_some());
    let own = match trailing {
        Some(hash) => match literal_option_pairs(hash, false) {
            Some(pairs) => pairs,
            None => {
                return Err(with_options_gap(
                    file,
                    "a call whose options splat (`**opts`) is not composed",
                ));
            }
        },
        None => Vec::new(),
    };
    let mut added = Vec::new();
    for option in options {
        match own.iter().find(|o| o.key == option.key) {
            Some(existing) if existing.hash_value && option.hash_value => {
                return Err(with_options_gap(
                    file,
                    &format!("deep-merging two hashes under `{}:` is not composed", option.key),
                ));
            }
            Some(_) => {}
            None => added.push(option.source.as_str()),
        }
    }

    let walk = |stmt: Node<'_>| {
        cx.with_mount_scope(cx.mount_scope_depth.get() + 1, || {
            ingest_route_stmts(std::iter::once(stmt), file, parent, cx)
        })
    };
    if added.is_empty() {
        return walk(call.as_node());
    }
    let added = added.join(", ");
    let (offset, text) = match args.last() {
        Some(last) => (last.location().end_offset(), format!(", {added}")),
        None => match call.closing_loc() {
            Some(close) => (close.start_offset(), added),
            None => match call.message_loc() {
                Some(name) => (name.end_offset(), format!(" {added}")),
                None => return Err(with_options_gap(file, "call has no name to merge into")),
            },
        },
    };
    let location = call.location();
    let start = location.start_offset();
    let original = location.as_slice();
    // Pad to the call's own offset so diagnostics still point into the
    // route file; only what follows the insertion point shifts.
    let mut source = vec![b' '; start];
    source.extend_from_slice(&original[..offset - start]);
    source.extend_from_slice(text.as_bytes());
    source.extend_from_slice(&original[offset - start..]);
    let result = super::prism::parse(&source, file);
    let root = result.node();
    let Some(stmt) = root
        .as_program_node()
        .and_then(|p| p.statements().body().iter().next())
    else {
        return Err(with_options_gap(file, "merged call did not re-parse"));
    };
    walk(stmt)
}

/// Apply a `member do`/`collection do` scope to every explicit route in
/// `entries`, looking through the facet-less scopes a wrapper (`routing_method
/// :x do`, `concerns`, a conditional's arm) leaves in between.
fn retag_scope(entries: &mut Vec<RouteSpec>, scope: ResourceScope) {
    for entry in entries.iter_mut() {
        match entry {
            RouteSpec::Explicit { scope: s, .. } => *s = scope,
            // Rails keeps the member/collection level inside a nested
            // `scope` or `RouteSpec::Guarded`: its path goes after the
            // resource's segment.
            RouteSpec::Scope { within, entries, .. } => {
                *within = scope;
                retag_scope(entries, scope);
            }
            RouteSpec::Guarded { entries, .. } => {
                retag_scope(entries, scope);
            }
            RouteSpec::Shallow { entries, .. } => retag_scope(entries, scope),
            // A resource declared in the block nests under the segment
            // (`collection { resource :token }` is `/customers/token`).
            RouteSpec::Resources { .. } => {
                let resource = entry.clone();
                *entry = RouteSpec::Scope {
                    path: None,
                    module: None,
                    as_prefix: None,
                    defaults: IndexMap::new(),
                    nest: false,
                    suppress_helpers: false, mount: false,
                    within: scope,
                    entries: vec![resource],
                };
            }
            RouteSpec::Root { .. } => {
                let root = entry.clone();
                *entry = RouteSpec::Scope {
                    path: None,
                    module: None,
                    as_prefix: None,
                    defaults: IndexMap::new(),
                    nest: false,
                    suppress_helpers: false, mount: false,
                    within: scope,
                    entries: vec![root],
                };
            }
            _ => {}
        }
    }
}

/// Merge an enclosing `constraints(...) do … end` block's per-param
/// regex requirements into every route it flattens to, transitively
/// through nested scopes/namespaces/resources. Matches Rails 8.1's
/// merge rule: a key the route (or a closer-nested block, already
/// folded in by the time this runs — see below) set for itself WINS;
/// `outer` only fills params nothing closer has already claimed.
///
/// Recursion order makes "innermost wins" fall out for free: a nested
/// `constraints(...) do … end` runs this same merge for ITS OWN block
/// before returning its entries up to the enclosing call, so by the
/// time the outer block merges here, any param the inner block set is
/// already present on the child's `constraints` map and `or_insert`
/// leaves it alone.
pub(super) fn apply_outer_constraints(entries: &mut [RouteSpec], outer: &IndexMap<Symbol, String>) {
    merge_outer_constraints(entries, outer)
}

fn merge_outer_constraints(entries: &mut [RouteSpec], outer: &IndexMap<Symbol, String>) {
    if outer.is_empty() {
        return;
    }
    for entry in entries {
        match entry {
            RouteSpec::Explicit { constraints, .. } => {
                for (k, v) in outer {
                    constraints.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
            RouteSpec::Resources { name, as_name, param, singular, constraints, nested, .. } => {
                for (k, v) in outer {
                    constraints.entry(k.clone()).or_insert_with(|| v.clone());
                }
                merge_outer_constraints(nested, outer);
                if !*singular {
                    constrain_nested_param(as_name.as_ref().unwrap_or(name), param.as_ref(), constraints, nested);
                }
            }
            RouteSpec::Scope { entries, .. } | RouteSpec::Exclusive { entries } | RouteSpec::Shallow { entries, .. } | RouteSpec::Guarded { entries, .. } => {
                merge_outer_constraints(entries, outer);
            }
            RouteSpec::Root { constraints, .. } => {
                for (k, v) in outer {
                    constraints.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
            RouteSpec::RackMount { .. } => {}
            RouteSpec::Deferred { constraints, .. } => {
                for (k, v) in outer {
                    constraints.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
        }
    }
}

/// What a resource asks of its own `:id` it asks of the `:<name>_id` its nested routes carry too (Rails' `nested_options`).
fn constrain_nested_param(name: &Symbol, param: Option<&Symbol>, constraints: &IndexMap<Symbol, String>, nested: &mut [RouteSpec]) {
    let param = param.map_or("id", |p| p.as_str());
    let Some(rx) = constraints.get(&Symbol::from(param)) else { return };
    let nested_param = Symbol::from(format!("{}_{param}", crate::naming::singularize(name.as_str())));
    merge_outer_constraints(nested, &IndexMap::from([(nested_param, rx.clone())]));
}

/// A `scope`'s `only:` and `except:`, for each resource in it that writes neither.
fn scope_actions(call: &ruby_prism::CallNode<'_>, file: &str) -> IngestResult<(Vec<Symbol>, Vec<Symbol>)> {
    let all = || ALL_RESOURCE_ACTIONS.iter().copied().map(Symbol::from).collect::<Vec<_>>();
    let (mut only, mut except) = (Vec::new(), Vec::new());
    let options = call.arguments().and_then(|args| args.arguments().iter().find_map(|arg| arg.as_keyword_hash_node()));
    for el in options.iter().flat_map(|o| o.elements().iter().collect::<Vec<_>>()) {
        let Some(pair) = el.as_assoc_node() else { continue };
        let Some(key) = symbol_value(&pair.key()).filter(|k| k == "only" || k == "except") else { continue };
        let list = symbol_list_value(&pair.value());
        let none = pair.value().as_array_node().is_some_and(|a| a.elements().iter().next().is_none());
        if list.is_empty() && !none {
            return Err(IngestError::Unsupported { file: file.into(), message: format!("scope `{key}:` is not a literal list of actions") });
        }
        match (key.as_str(), none) {
            ("only", false) => only = list,
            ("only", true) => except = all(),
            // Not an empty list, which an enclosing scope's `only:` would fill.
            (_, true) if only.is_empty() => only = all(),
            _ => except = list,
        }
    }
    Ok((only, except))
}

fn merge_scope_actions(entries: &mut [RouteSpec], actions: &(Vec<Symbol>, Vec<Symbol>)) {
    if actions.0.is_empty() && actions.1.is_empty() {
        return;
    }
    for entry in entries {
        match entry {
            RouteSpec::Resources { only, except, nested, .. } => {
                if only.is_empty() && except.is_empty() {
                    (*only, *except) = actions.clone();
                }
                merge_scope_actions(nested, actions);
            }
            RouteSpec::Scope { entries, .. } | RouteSpec::Exclusive { entries } | RouteSpec::Shallow { entries, .. } | RouteSpec::Guarded { entries, .. } => {
                merge_scope_actions(entries, actions);
            }
            _ => {}
        }
    }
}

/// The call `ingest::gem_routes` writes around routes drawn under a scope the method set for itself.
pub(super) const EXCLUSIVE_SCOPE: &str = "__roundhouse_exclusive_scope";

std::thread_local! {
    /// The constants the app's route files read, folded from their owners
    /// (`ingest::app` builds it as a model body's `ClassConsts`).
    static ROUTE_CONSTANTS: RefCell<Option<super::model::ClassConsts>> = const { RefCell::new(None) };
}

/// Ingest routes with `consts` answering the constants a `constraints:`
/// value names (`Regexp.union(KindsController::KINDS)`, `ID_RE`).
pub(super) fn with_route_constants<R>(consts: super::model::ClassConsts, f: impl FnOnce() -> R) -> R {
    let prev = ROUTE_CONSTANTS.with(|cell| cell.replace(Some(consts)));
    let out = f();
    ROUTE_CONSTANTS.with(|cell| *cell.borrow_mut() = prev);
    out
}

/// A `constraints:` value the route files' constants fold to a regex:
/// a constant naming one, or `Regexp.union` of a String list constant.
fn folded_regex(node: &Node<'_>) -> Option<(String, String)> {
    ROUTE_CONSTANTS.with(|cell| cell.borrow().as_ref().and_then(|consts| consts.regex(node)))
}

/// A constant path or name in a route file that folds to a scalar literal
/// (`LegacyPaths::GIT_REPOSITORY`).
fn folded_atom(node: &Node<'_>) -> Option<crate::expr::Literal> {
    ROUTE_CONSTANTS.with(|cell| cell.borrow().as_ref().and_then(|consts| consts.atom(node)))
}

/// Param→regex-source map from a `constraints:` / `constraints(...)`
/// hash's assoc elements. Fail-closed: a value that isn't a literal
/// regex or a plain-name String or Symbol, or a regex literal carrying
/// `/i`/`/x`/`/m` (which `regex_source` cannot express), is
/// `Unsupported` rather than silently omitted or stripped (#857/#1087). Shared by the explicit-route kwarg, the
/// `resources`/`resource` kwarg, and the block-form reader below.
fn read_param_regex_constraints<'a>(
    elements: impl IntoIterator<Item = Node<'a>>,
    file: &str,
    context: &str,
) -> IngestResult<IndexMap<Symbol, String>> {
    let mut out = IndexMap::new();
    for el in elements {
        let Some(a) = el.as_assoc_node() else { continue };
        let Some(param) = symbol_value(&a.key()) else { continue };
        // A literal `subdomain: "api"` is still asked of the request, not of a segment: `request_keyed` guards it.
        if asks_request(param.as_str()) {
            continue;
        }
        // `format` names the `(.:format)` extension, not a path param: a
        // requirement on it, which forces no format of its own.
        let key = if param == "format" { crate::dialect::FORMAT_REQUIREMENT } else { param.as_str() };
        let constraint_value = a.value();
        match regex_source(&constraint_value) {
            Some(_) if regex_has_unsupported_modifiers(&constraint_value) => {
                return Err(IngestError::Unsupported {
                    file: file.into(),
                    message: format!(
                        "{context} constraints: {param}: regex modifiers (/i, /x, /m) are not carried into the lowered constraint"
                    ),
                });
            }
            Some(src) => {
                out.insert(Symbol::from(key), src);
            }
            // `Regexp.union(Owner::LIST)` / `NAME_RE`: what the constant
            // folds to, under the same modifier rule as a literal.
            None if let Some((src, flags)) = folded_regex(&constraint_value) => {
                if !flags.is_empty() {
                    return Err(IngestError::Unsupported {
                        file: file.into(),
                        message: format!(
                            "{context} constraints: {param}: regex modifiers (/i, /x, /m) are not carried into the lowered constraint"
                        ),
                    });
                }
                out.insert(Symbol::from(key), src);
            }
            // A local bound to a regex literal (`slug_format = /[a-z0-9-]+/`):
            // same modifier rule as a literal.
            None if let Some((src, unsupported_modifiers)) = eval::regex(&constraint_value) => {
                if unsupported_modifiers {
                    return Err(IngestError::Unsupported {
                        file: file.into(),
                        message: format!(
                            "{context} constraints: {param}: regex modifiers (/i, /x, /m) are not carried into the lowered constraint"
                        ),
                    });
                }
                out.insert(Symbol::from(key), src);
            }
            // `constraints: { format: :csv }` / `{ id: "main" }`: Rails
            // matches the text exactly. Only a plain name is taken (see
            // `plain_literal_source`); any other value stays a gap.
            None if let Some(src) = string_value(&constraint_value)
                .or_else(|| symbol_value(&constraint_value))
                .as_deref()
                .and_then(plain_literal_source) =>
            {
                out.insert(Symbol::from(key), src);
            }
            None => {
                return Err(IngestError::Unsupported {
                    file: file.into(),
                    message: format!(
                        "{context} constraints: {param} is not a literal regex or a plain name"
                    ),
                });
            }
        }
    }
    Ok(out)
}

std::thread_local! {
    /// The names the path segments of the calls around this one bind.
    static PATH_PARAMS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Whether Rails asks the request for a `constraints` key: not where the path has a segment of that name.
fn asks_request(key: &str) -> bool {
    crate::lower::route_guards::REQUEST_KEYS.contains(&key) && !PATH_PARAMS.with(|p| p.borrow().iter().any(|name| name == key))
}

/// Whether a path written in the call's block has a `:key` segment.
fn block_binds_segment(call: &ruby_prism::CallNode<'_>, key: &str) -> bool {
    let Some(block) = call.block() else { return false };
    let text = String::from_utf8_lossy(block.location().as_slice()).into_owned();
    [':', '*'].iter().any(|mark| {
        text.match_indices(&format!("{mark}{key}")).any(|(at, found)| {
            text[..at].ends_with(['/', '"', '\'', '(']) && !text[at + found.len()..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        })
    })
}

/// Runs `walk` with the `:name` and `*name` segments the call writes.
fn within_path_of<T>(call: &ruby_prism::CallNode<'_>, walk: impl FnOnce() -> T) -> T {
    fn names(text: &str, out: &mut Vec<String>) {
        for (at, mark) in text.match_indices([':', '*']) {
            let name: String = text[at + 1..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
            if !name.is_empty() {
                if mark == "*" {
                    out.push(format!("*{name}"));
                }
                out.push(name);
            }
        }
    }
    let mut found = Vec::new();
    for arg in call.arguments().iter().flat_map(|args| args.arguments().iter().collect::<Vec<_>>()) {
        if let Some(text) = rstring(&arg) {
            names(&text, &mut found);
        } else if let Some(options) = arg.as_keyword_hash_node() {
            for pair in options.elements().iter().filter_map(|el| el.as_assoc_node()) {
                if let Some(text) = rstring(&pair.key()).filter(|_| pair.key().as_symbol_node().is_none()) {
                    names(&text, &mut found);
                } else if symbol_value(&pair.key()).is_some_and(|k| k == "path") && let Some(text) = rstring(&pair.value()) {
                    names(&text, &mut found);
                } else if symbol_value(&pair.key()).is_some_and(|k| k == "param") && let Some(text) = rname(&pair.value()) {
                    found.push(text);
                }
            }
        }
    }
    let depth = PATH_PARAMS.with(|p| {
        let depth = p.borrow().len();
        p.borrow_mut().extend(found);
        depth
    });
    let out = walk();
    PATH_PARAMS.with(|p| p.borrow_mut().truncate(depth));
    out
}

/// A `constraints` Hash naming a request attribute (`constraints host: …, protocol: "https://"`): Rails asks the request.
fn request_keyed(value: &Node<'_>) -> bool {
    let elements: Vec<Node<'_>> = if let Some(kh) = value.as_keyword_hash_node() {
        kh.elements().iter().collect()
    } else if let Some(h) = value.as_hash_node() {
        h.elements().iter().collect()
    } else {
        return false;
    };
    elements.iter().any(|el| {
        el.as_assoc_node()
            .and_then(|a| symbol_value(&a.key()))
            .is_some_and(|key| asks_request(key.as_str()))
    })
}

/// The guard a `constraints:` value sets: any value but a Hash of segment requirements alone.
fn constraint_guard(value: &Node<'_>, file: &str) -> Option<crate::expr::Expr> {
    let segments_only = (value.as_hash_node().is_some() || value.as_keyword_hash_node().is_some()) && !request_keyed(value);
    (!segments_only).then(|| {
        let mut guard = guard_expr(value, file);
        // Not the keys the path answers: the guard would ask the request for those too.
        if let crate::expr::ExprNode::Hash { entries, .. } = &mut *guard.node {
            let written = entries.len();
            entries.retain(|(key, _)| matches!(&*key.node, crate::expr::ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if asks_request(value.as_str())));
            // A guard is known by its span: one asked for less, under a scope whose path answers the rest, is another.
            if entries.len() < written && let (Some((first, _)), Some((_, last))) = (entries.first(), entries.last()) {
                guard.span = Span { end: last.span.end, ..first.span };
            }
        }
        guard
    })
}

/// The param→regex-source map from a `constraints(...)` call's own
/// arguments — the block-level counterpart of the route-level
/// `constraints:` kwarg hash. Accepts both the bare-kwargs spelling
/// (`constraints(slug: /.../)`, an implicit keyword hash) and an
/// explicit Hash literal (`constraints({slug: /.../})`). A non-hash
/// arg — the request-based `constraints(SomeGuard.new)` shape — yields
/// an empty map, and a request key is skipped; `block_request_guard` reads them instead (#727). Hash
/// entries ride the shared fail-closed reader.
/// `constraints(->(req) { … }) do … end`, `constraints(SomeGuard.new) do … end`, `constraints(host: …) do … end`.
fn block_request_guard(args: &ruby_prism::ArgumentsNode<'_>, file: &str) -> IngestResult<Option<crate::expr::Expr>> {
    Ok(args.arguments().iter().find_map(|arg| constraint_guard(&arg, file)))
}

fn block_constraints_hash(
    args: &ruby_prism::ArgumentsNode<'_>,
    file: &str,
) -> IngestResult<IndexMap<Symbol, String>> {
    let mut out = IndexMap::new();
    for arg in args.arguments().iter() {
        let elements: Vec<Node<'_>> = if let Some(kh) = arg.as_keyword_hash_node() {
            kh.elements().iter().collect()
        } else if let Some(h) = arg.as_hash_node() {
            h.elements().iter().collect()
        } else {
            continue;
        };
        out.extend(read_param_regex_constraints(
            elements,
            file,
            "constraints block",
        )?);
    }
    Ok(out)
}

/// The `Unsupported` error for a route-body statement that is not a
/// call and not a form the walker already keeps (`if`/`unless`, a
/// local write). Names the construct and its line so the ledger entry
/// points at the routes that went missing. The line comes from this
/// parse's bytes first: a test or a re-ingest can register a second
/// text under the same path, and `line_at` keeps the first.
fn non_call_route_stmt(stmt: &Node<'_>, file: &str) -> IngestError {
    let location = stmt.location();
    let line = super::sources::line_at_parse(&location)
        .or_else(|| super::sources::line_at(file, location.start_offset()))
        .map(|line| format!(", line {line}"))
        .unwrap_or_default();
    let construct = match conditional_keyword(stmt) {
        Some(keyword) => format!("conditional `{keyword}` block (predicate not statically known)"),
        None => "non-call statement".to_string(),
    };
    IngestError::Unsupported {
        file: file.into(),
        message: format!("unsupported routes DSL: {construct}{line}"),
    }
}

/// The `Unsupported` error for a receiver-bearing call with a block that
/// the walker cannot evaluate (`PAGES.each { … }`, `3.times { … }`),
/// naming the method and its line, as `non_call_route_stmt` does.
fn receiver_block_route_stmt(call: &ruby_prism::CallNode<'_>, file: &str) -> IngestError {
    let location = call.location();
    let line = super::sources::line_at_parse(&location)
        .or_else(|| super::sources::line_at(file, location.start_offset()))
        .map(|line| format!(", line {line}"))
        .unwrap_or_default();
    IngestError::Unsupported {
        file: file.into(),
        message: format!(
            "unsupported routes DSL: `.{}` block on a receiver that is not a literal Array of Strings or Symbols{line}",
            constant_id_str(&call.name())
        ),
    }
}

/// `verb(**{ A }.merge(cond ? { B } : { C }))`, as the source of `verb(A, B)` (or `verb(A, C)`): the
/// merged pairs' own source, a later key replacing an earlier one, padded to the call's offset so
/// what it reports still points into the route file. `None` for any other shape, or a condition
/// the evaluator does not settle.
fn splat_merged_call(call: &ruby_prism::CallNode<'_>) -> Option<String> {
    if call.receiver().is_some() || call.block().is_some() {
        return None;
    }
    let args: Vec<Node<'_>> = call.arguments()?.arguments().iter().collect();
    let [only] = args.as_slice() else { return None };
    let elements: Vec<Node<'_>> = only.as_keyword_hash_node()?.elements().iter().collect();
    let [splat] = elements.as_slice() else { return None };
    let merge = splat.as_assoc_splat_node()?.value()?.as_call_node()?;
    if constant_id_str(&merge.name()) != "merge" || merge.block().is_some() {
        return None;
    }
    let base = merge.receiver()?;
    let base = base.as_hash_node()?;
    let merged: Vec<Node<'_>> = merge.arguments()?.arguments().iter().collect();
    let [other] = merged.as_slice() else { return None };
    let chosen = match other.as_if_node() {
        Some(ternary) => {
            let arm = if eval::truth(&ternary.predicate())? {
                ternary.statements().map(|s| s.as_node())
            } else {
                ternary.subsequent().and_then(|e| e.as_else_node()).and_then(|e| e.statements()).map(|s| s.as_node())
            };
            let stmts = flatten_statements(arm?);
            let [hash] = stmts.as_slice() else { return None };
            hash.as_hash_node()?.elements().iter().collect::<Vec<_>>()
        }
        None => other.as_hash_node()?.elements().iter().collect(),
    };
    let mut pairs: Vec<(String, String)> = Vec::new();
    for pair in base.elements().iter().chain(chosen) {
        let assoc = pair.as_assoc_node()?;
        let key = String::from_utf8_lossy(assoc.key().location().as_slice()).into_owned();
        let text = String::from_utf8_lossy(pair.location().as_slice()).into_owned();
        pairs.retain(|(k, _)| *k != key);
        pairs.push((key, text));
    }
    let name = String::from_utf8_lossy(call.message_loc()?.as_slice()).into_owned();
    let start = call.location().start_offset();
    let mut source = " ".repeat(start);
    source.push_str(&format!("{name}({})", pairs.into_iter().map(|(_, t)| t).collect::<Vec<_>>().join(", ")));
    Some(source)
}

/// A literal Hash loop's one route call for each pair, as source padded to the call's line and offset, each block
/// variable replaced by the pair's literal: the loop written out by hand, which Rails draws the same
/// (`{ open: "open_order" }.each do |path, action| post path, to: "orders##{action}" end` is
/// `post :open, to: "orders#open_order"`). Only this shape: a non-empty Hash literal written in place with unique keys
/// and plain literal keys and values (`plain_literal`); `each` with no arguments and two distinct ordinary block
/// parameters; a body of one `get`, `post`, `put`, `patch` or `delete` with a path and `to:` alone, a variable being
/// the whole path or a `#{…}` of a `"…"` path or `to:` (`variable_slots`), with no backslash or heredoc in the call.
/// `None` for anything else, which stays the gap it is.
fn literal_hash_each_calls(call: &ruby_prism::CallNode<'_>) -> Option<Vec<String>> {
    let hash = call.receiver()?.as_hash_node()?;
    (constant_id_str(&call.name()) == "each" && call.arguments().is_none() && hash.elements().iter().next().is_some()).then_some(())?;
    let declared = call.block()?.as_block_node()?.parameters()?.as_block_parameters_node()?;
    let params = declared.parameters()?;
    let names: Vec<&str> =
        params.requireds().iter().map(|p| p.as_required_parameter_node().map(|p| constant_id_str(&p.name()))).collect::<Option<_>>()?;
    (names.len() == 2 && names[0] != names[1] && declared.locals().iter().next().is_none() && params.optionals().iter().next().is_none()
        && params.rest().is_none() && params.posts().iter().next().is_none() && params.keywords().iter().next().is_none()
        && params.keyword_rest().is_none() && params.block().is_none()).then_some(())?;
    let body = flatten_statements(call.block()?.as_block_node()?.body()?);
    let route = body.first().filter(|_| body.len() == 1)?.as_call_node()?;
    // No backslash or heredoc in the call: a substitution next to an escape (`"/\x6#{p}"`) could change what it
    // means, and a heredoc's body lies outside the call's source.
    let call_text = route.location().as_slice();
    (route.receiver().is_none() && route.block().is_none() && !call_text.contains(&b'\\') && !call_text.windows(2).any(|w| w == b"<<")
        && matches!(constant_id_str(&route.name()), "get" | "post" | "put" | "patch" | "delete")).then_some(())?;
    let args: Vec<Node<'_>> = route.arguments()?.arguments().iter().collect();
    let [path, options] = args.as_slice() else { return None };
    let options: Vec<Node<'_>> = options.as_keyword_hash_node()?.elements().iter().collect();
    let [to] = options.as_slice() else { return None };
    let to = to.as_assoc_node()?;
    (to.key().as_symbol_node().is_some() && symbol_value(&to.key()).as_deref() == Some("to")).then_some(())?;
    let mut slots = Vec::new();
    variable_slots(path, &names, true, &mut slots)?;
    variable_slots(&to.value(), &names, false, &mut slots)?;
    let pairs: Vec<[(bool, String); 2]> = hash.elements().iter()
        .map(|e| e.as_assoc_node().and_then(|a| Some([plain_literal(&a.key())?, plain_literal(&a.value())?]))).collect::<Option<_>>()?;
    (pairs.iter().map(|p| &p[0]).collect::<HashSet<_>>().len() == pairs.len()).then_some(())?;
    let (start, text) = (route.location().start_offset(), call_text);
    let line = super::sources::line_at_parse(&route.location()).unwrap_or(1) as usize;
    Some(pairs.iter().map(|pair| {
        let (mut source, mut at) = ("\n".repeat(line - 1) + &" ".repeat(start - (line - 1)), start);
        for &(from, end, index, inside) in &slots {
            let (symbol, value) = &pair[index];
            source.push_str(&String::from_utf8_lossy(&text[at - start..from - start]));
            source.push_str(&if inside { value.clone() } else if *symbol { format!(":{value}") } else { format!("\"{value}\"") });
            at = end;
        }
        source.push_str(&String::from_utf8_lossy(&text[at - start..]));
        source
    }).collect())
}

/// Whether `source` names `using` anywhere, as a refinement's activation must.
fn names_using(source: &[u8]) -> bool {
    source.split(|b| !b.is_ascii_alphanumeric() && *b != b'_').any(|word| word == b"using")
}

/// Where a route call's path (`whole`) or `to:` holds a block variable, as (start, end, which parameter, inside a
/// String): the bare variable as the whole path, or each `#{variable}` of a `"…"` String whose other parts are text.
/// A String literal holds none. `None` for anything else.
fn variable_slots(node: &Node<'_>, names: &[&str], whole: bool, slots: &mut Vec<(usize, usize, usize, bool)>) -> Option<()> {
    let index = |n: &Node<'_>| n.as_local_variable_read_node().and_then(|r| names.iter().position(|name| *name == constant_id_str(&r.name())));
    if let Some(i) = index(node).filter(|_| whole) {
        slots.push((node.location().start_offset(), node.location().end_offset(), i, false));
    } else if node.as_string_node().is_none() {
        let string = node.as_interpolated_string_node().filter(|s| s.opening_loc().is_some_and(|o| o.as_slice() == b"\""))?;
        for part in string.parts().iter().filter(|part| part.as_string_node().is_none()) {
            let inner = flatten_statements(part.as_embedded_statements_node()?.statements()?.as_node());
            let [variable] = inner.as_slice() else { return None };
            slots.push((part.location().start_offset(), part.location().end_offset(), index(variable)?, true));
        }
    }
    Some(())
}

/// A Symbol or String literal written plainly (`:a`, `a:`, `"a/b"`), as (a Symbol, its text): a word, or for a String
/// words joined by `/` or `-`, so it reads back the same written anywhere. `None` for anything else.
fn plain_literal(node: &Node<'_>) -> Option<(bool, String)> {
    let (symbol, raw, text) = match (node.as_symbol_node(), node.as_string_node()) {
        (Some(s), _) => (true, s.content_loc().as_slice(), s.unescaped().to_vec()),
        (_, Some(s)) => (false, s.content_loc().as_slice(), s.unescaped().to_vec()),
        _ => return None,
    };
    let word = |b: &u8| b.is_ascii_alphanumeric() || *b == b'_';
    (raw == text.as_slice() && text.first().is_some_and(|b| word(b) && !(symbol && b.is_ascii_digit()))
        && text.iter().all(|b| word(b) || (!symbol && matches!(b, b'/' | b'-'))))
    .then(|| (symbol, String::from_utf8_lossy(&text).into_owned()))
}

/// The elements of `[…].each { |x| … }` when the receiver is an Array
/// literal (`%w[…]`, `%i[…]`, `[:a, "b"]`) of String or Symbol literals,
/// the call takes no arguments and its block exactly one required
/// parameter. `None` for any other shape.
fn literal_each_elements(call: &ruby_prism::CallNode<'_>) -> Option<Vec<eval::RVal>> {
    let indexed = match constant_id_str(&call.name()) {
        "each" => false,
        "each_with_index" => true,
        _ => return None,
    };
    if call.arguments().is_some() {
        return None;
    }
    let block = call.block()?.as_block_node()?;
    let params = block.parameters()?.as_block_parameters_node()?.parameters()?;
    if params.requireds().iter().count() != 1 + usize::from(indexed)
        || params.optionals().iter().count() != 0
        || params.rest().is_some()
        || params.posts().iter().count() != 0
        || params.keywords().iter().count() != 0
        || params.keyword_rest().is_some()
        || params.block().is_some()
    {
        return None;
    }
    if !params.requireds().iter().all(|p| p.as_required_parameter_node().is_some()) {
        return None;
    }
    // A literal, a `.freeze` of one, or a local holding either (forem's `pages_actions = %w[…].freeze`).
    match eval::value(&call.receiver()?)? {
        eval::RVal::List(elements) => Some(elements),
        _ => None,
    }
}

/// Walk the block of a `literal_each_elements` loop once per element.
/// Each walk gets a frame that copies the enclosing one (a loop inside a
/// `concern` still reads `options`) with the block parameter bound to
/// the element.
fn ingest_literal_each(
    call: &ruby_prism::CallNode<'_>,
    elements: Vec<eval::RVal>,
    file: &str,
    parent: Option<&str>,
    cx: &Ctx<'_>,
) -> IngestResult<Vec<RouteSpec>> {
    let Some(block) = call.block().and_then(|b| b.as_block_node()) else {
        return Ok(Vec::new());
    };
    let names: Vec<String> = block
        .parameters()
        .and_then(|p| p.as_block_parameters_node())
        .and_then(|p| p.parameters())
        .map(|p| p.requireds().iter().filter_map(|r| r.as_required_parameter_node().map(|r| constant_id_str(&r.name()).to_string())).collect())
        .unwrap_or_default();
    let Some(param) = names.first().cloned() else {
        return Ok(Vec::new());
    };
    // `each_with_index`'s second parameter.
    let index = names.get(1).cloned();
    // A loop body is a block, like `if`/`unless` arms, `constraints`/
    // `member`/`collection`/`devise_scope` and the generic
    // `block_entries` for `namespace`/`scope`/concern blocks — every
    // one of them raises `mount_scope_depth` before recursing. Without
    // it here, a `mount` inside the loop read as top-level: on a
    // 2+-element loop the first iteration's mount succeeded and the
    // second then hit the check meant for two separate top-level
    // mounts of the same engine ("mounting the same engine class more
    // than once"), so one source `mount` executed twice by the loop
    // silently half-worked instead of being a located gap on every
    // iteration (rubys/roundhouse#1027 review).
    let mut entries = Vec::new();
    // The block parameter shadows a local of the same name; popping the body's frame must not write it back.
    let shadowed = eval::get(&param);
    let shadowed_index = index.as_ref().and_then(|name| eval::get(name));
    for (at, element) in elements.into_iter().enumerate() {
        let Some(body) = block.body() else { break };
        eval::push_inherited_frame();
        eval::bind(&param, element);
        if let Some(name) = &index {
            eval::bind(name, eval::RVal::Int(at as i64));
        }
        let walked = cx.with_mount_scope(cx.mount_scope_depth.get() + 1, || {
            ingest_route_body(body, file, parent, cx)
        });
        eval::pop_frame();
        if let Some(outer) = &shadowed {
            eval::bind(&param, outer.clone());
        }
        if let (Some(name), Some(outer)) = (&index, &shadowed_index) {
            eval::bind(name, outer.clone());
        }
        entries.extend(walked?);
    }
    Ok(entries)
}

enum HashValBinding {
    Single(String),
    Tuple(Vec<String>),
}

/// A literal Hash `.each do |k, v|` (or `.each do |k, (a, b)|`) loop whose
/// keys and values evaluate through `eval::value` (including folded scalar
/// constants and `%i[...]` / `%w[...]` list values).
fn literal_hash_each_entries(
    call: &ruby_prism::CallNode<'_>,
) -> Option<(String, HashValBinding, Vec<(eval::HashKey, eval::RVal)>)> {
    if constant_id_str(&call.name()) != "each" || call.arguments().is_some() {
        return None;
    }
    let block = call.block()?.as_block_node()?;
    let declared = block.parameters()?.as_block_parameters_node()?;
    let params = declared.parameters()?;
    if params.requireds().iter().count() != 2
        || declared.locals().iter().next().is_some()
        || params.optionals().iter().next().is_some()
        || params.rest().is_some()
        || params.posts().iter().next().is_some()
        || params.keywords().iter().next().is_some()
        || params.keyword_rest().is_some()
        || params.block().is_some()
    {
        return None;
    }
    let reqs: Vec<Node<'_>> = params.requireds().iter().collect();
    let key_param = constant_id_str(&reqs[0].as_required_parameter_node()?.name()).to_string();
    let val_binding = if let Some(p) = reqs[1].as_required_parameter_node() {
        let name = constant_id_str(&p.name()).to_string();
        if name == key_param {
            return None;
        }
        HashValBinding::Single(name)
    } else if let Some(mt) = reqs[1].as_multi_target_node() {
        if mt.rest().is_some() || mt.rights().iter().next().is_some() {
            return None;
        }
        let mut names = Vec::new();
        for slot in mt.lefts().iter() {
            let name = constant_id_str(&slot.as_required_parameter_node()?.name()).to_string();
            if name == key_param || names.contains(&name) {
                return None;
            }
            names.push(name);
        }
        if names.is_empty() {
            return None;
        }
        HashValBinding::Tuple(names)
    } else {
        return None;
    };
    // Require an inline literal Hash receiver so mutable local Hashes (`mappings.each { ... }`)
    // are never iterated from a stale snapshot.
    let recv = call.receiver()?;
    if recv.as_hash_node().is_none() {
        return None;
    }
    let eval::RVal::Hash(pairs) = eval::value(&recv)? else {
        return None;
    };
    if pairs.is_empty() {
        return None;
    }
    // Single-value loops whose body is a plain route call are handled (or explicitly kept as located gaps)
    // by `literal_hash_each_calls`; this path handles tuple value destructuring (`|k, (a, b)|`) and
    // scope/namespace or nested literal-Hash loop bodies.
    if matches!(val_binding, HashValBinding::Single(_)) {
        let body = block.body()?;
        let stmts = flatten_statements(body);
        if stmts.is_empty()
            || !stmts.iter().all(|stmt| {
                stmt.as_call_node().is_some_and(|inner| {
                    (inner.receiver().is_none()
                        && inner.block().is_some()
                        && matches!(constant_id_str(&inner.name()), "scope" | "namespace"))
                        || literal_hash_each_entries(&inner).is_some()
                })
            })
        {
            return None;
        }
    }
    let mut seen_keys = Vec::with_capacity(pairs.len());
    for (k, v) in &pairs {
        if !matches!(k, eval::HashKey::Str(_) | eval::HashKey::Sym(_)) {
            return None;
        }
        if seen_keys.contains(k) || matches!(v, eval::RVal::Unknown) {
            return None;
        }
        match &val_binding {
            HashValBinding::Single(_) => {
                if !matches!(v, eval::RVal::Str(_) | eval::RVal::Sym(_)) {
                    return None;
                }
            }
            HashValBinding::Tuple(names) => match v {
                eval::RVal::List(elems)
                    if elems.len() == names.len()
                        && elems.iter().all(|e| matches!(e, eval::RVal::Str(_) | eval::RVal::Sym(_))) => {}
                _ => return None,
            },
        }
        seen_keys.push(k.clone());
    }
    Some((key_param, val_binding, pairs))
}

fn hash_key_to_rval(key: eval::HashKey) -> eval::RVal {
    match key {
        eval::HashKey::Str(s) => eval::RVal::Str(s),
        eval::HashKey::Sym(s) => eval::RVal::Sym(s),
        eval::HashKey::Int(i) => eval::RVal::Int(i),
        eval::HashKey::Bool(b) => eval::RVal::Bool(b),
        eval::HashKey::Nil => eval::RVal::Nil,
    }
}

fn ingest_literal_hash_each(
    call: &ruby_prism::CallNode<'_>,
    key_param: &str,
    val_binding: &HashValBinding,
    pairs: Vec<(eval::HashKey, eval::RVal)>,
    file: &str,
    parent: Option<&str>,
    cx: &Ctx<'_>,
) -> IngestResult<Vec<RouteSpec>> {
    let Some(block) = call.block().and_then(|b| b.as_block_node()) else {
        return Ok(Vec::new());
    };
    let mut bound_names = vec![key_param.to_string()];
    match val_binding {
        HashValBinding::Single(name) => bound_names.push(name.clone()),
        HashValBinding::Tuple(names) => bound_names.extend(names.iter().cloned()),
    }
    let shadowed: Vec<(String, Option<eval::RVal>)> =
        bound_names.iter().map(|n| (n.clone(), eval::get(n))).collect();
    let mut entries = Vec::new();
    for (k, v) in pairs {
        let Some(body) = block.body() else { break };
        eval::push_inherited_frame();
        eval::bind(key_param, hash_key_to_rval(k));
        match val_binding {
            HashValBinding::Single(name) => eval::bind(name, v),
            HashValBinding::Tuple(names) => {
                if let eval::RVal::List(elems) = v {
                    for (name, elem) in names.iter().zip(elems) {
                        eval::bind(name, elem);
                    }
                }
            }
        }
        let walked = cx.with_mount_scope(cx.mount_scope_depth.get() + 1, || {
            ingest_route_body(body, file, parent, cx)
        });
        eval::pop_frame();
        for (name, outer) in &shadowed {
            if let Some(val) = outer {
                eval::bind(name, val.clone());
            }
        }
        entries.extend(walked?);
    }
    Ok(entries)
}

fn conditional_keyword(stmt: &Node<'_>) -> Option<&'static str> {
    if stmt.as_case_node().is_some() || stmt.as_case_match_node().is_some() {
        Some("case")
    } else {
        None
    }
}

/// Redirect routes collected during the entry walk.
///
/// A thread-local sink rather than an accumulator threaded through
/// nine recursive signatures, and rather than the second walk
/// `direct_helpers` uses: the action name has to be unique across the
/// whole table, and only the walk that sees every route in order can
/// say that. Same shape as `survey`'s collector, same reason.
mod redirect_sink {
    use std::cell::RefCell;

    use crate::dialect::RedirectRoute;
    use crate::ident::Symbol;

    thread_local! {
        static SINK: RefCell<Vec<RedirectRoute>> = const { RefCell::new(Vec::new()) };
    }

    /// Record one redirect and answer the action name synthesized for
    /// it: the path, made into an identifier, with a counter appended
    /// if an earlier route already took that name.
    pub(super) fn push(path: &str, location: String, status: u16) -> Symbol {
        push_with(path, location, status, false, false)
    }

    pub(super) fn push_keeping_query(path: &str, location: String, status: u16) -> Symbol {
        push_with(path, location, status, false, true)
    }

    fn push_with(
        path: &str,
        location: String,
        status: u16,
        location_is_expression: bool,
        keep_query: bool,
    ) -> Symbol {
        SINK.with(|sink| {
            let mut sink = sink.borrow_mut();
            let base = action_name(path);
            let mut name = base.clone();
            let mut n = 1;
            while sink.iter().any(|r| r.action.as_str() == name) {
                n += 1;
                name = format!("{base}_{n}");
            }
            let action = Symbol::from(name.as_str());
            sink.push(RedirectRoute {
                action: action.clone(),
                location,
                status,
                location_is_expression,
                keep_query,
            });
            action
        })
    }

    pub(super) fn drain() -> Vec<RedirectRoute> {
        SINK.with(|sink| std::mem::take(&mut *sink.borrow_mut()))
    }

    /// `/` → `root`, `/admin` → `admin`, `/a/b` → `a_b`, `/x/:id` →
    /// `x_id`. A leading digit cannot start a method name, so it gets a
    /// prefix rather than being dropped.
    fn action_name(path: &str) -> String {
        let mut name: String = path
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        name = name.trim_matches('_').to_string();
        while name.contains("__") {
            name = name.replace("__", "_");
        }
        if name.is_empty() {
            return "root".to_string();
        }
        if name.starts_with(|c: char| c.is_ascii_digit()) {
            return format!("redirect_{name}");
        }
        name
    }
}

/// The controller the synthesized redirect actions live on. Named for
/// what it is so an emitted tree reads honestly; an app that happens to
/// define this class would collide, which is why the name is one no
/// generator produces.
pub const REDIRECT_CONTROLLER: &str = "RoundhouseRedirectsController";

/// Placeholder for "the enclosing scope's module is the controller": Rails
/// dispatches a target-less `get "token"` in `namespace :reportify` to
/// `reportify#token`. Lowering resolves it against the module prefix
/// (`lower::routes::qualify_controller`).
pub const MODULE_CONTROLLER: &str = "RoundhouseModuleController";

/// The pseudo-controller of a route whose endpoint is Ruby the router
/// cannot run (`to: ->(env) { … }`, `to: proc { … }`, a `redirect { |p, req|
/// … }` block). The action names the endpoint kind. Such a route keeps its
/// URL helper but is never dispatched; lowering marks it refused, so a
/// request for it is not served and the gap is reported by name.
pub const UNMODELED_ENDPOINT_CONTROLLER: &str = "RoundhouseUnmodeledEndpoint";

/// What kind of Ruby endpoint a non-string `to:` value is, for the ledger.
fn unmodeled_endpoint_kind(node: &Node<'_>) -> &'static str {
    if node.as_lambda_node().is_some() {
        return "lambda endpoint";
    }
    match node.as_call_node() {
        Some(call) if call.receiver().is_none() => match constant_id_str(&call.name()) {
            "redirect" => "redirect block",
            "proc" | "lambda" => "proc endpoint",
            _ => "dynamic endpoint",
        },
        _ => "dynamic endpoint",
    }
}

/// Rails' own health-check controller (`get "up" => "rails/health#show"`
/// in every `rails new` app). Ingest synthesizes it when a route
/// targets it and the app defines none; see
/// `project::emits_namespaced_controllers` for the targets that receive it.
pub const RAILS_HEALTH_CONTROLLER: &str = "Rails::HealthController";

/// `redirect("/path")` / `redirect("/path", status: 302)` — the literal
/// form, which is all that can be served without running Rails'
/// redirect block. Answers the location and the status Rails would use.
/// A scheme at the start (`https:`, `mailto:`), as `URI.parse` reads one: not a `://` later in the query
/// (`login?next=https://auth.example` is a relative path).
fn has_uri_scheme(location: &str) -> bool {
    let Some(colon) = location.find(':') else { return false };
    let scheme = &location[..colon];
    scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
}

fn redirect_literal(node: &Node<'_>) -> Option<(String, u16, bool)> {
    let call = node.as_call_node()?;
    if call.receiver().is_some() {
        return None;
    }
    let name = call.name();
    if constant_id_str(&name) != "redirect" {
        return None;
    }
    if let Some(block) = call.block().and_then(|block| block.as_block_node()) {
        let (location, status) = redirect_block(block, redirect_status_from_call(&call)?)?;
        return Some((location, status, false));
    }
    let Some(arguments) = call.arguments() else { return None };
    let mut location = None;
    let mut status = 301;
    let mut path_option = false;
    for argument in arguments.arguments().iter() {
        if let Some(s) = string_value(&argument) {
            location.get_or_insert(s);
            continue;
        }
        let Some(hash) = argument.as_keyword_hash_node() else { return None };
        for element in hash.elements().iter() {
            let Some(assoc) = element.as_assoc_node() else { continue };
            let Some(key) = symbol_value(&assoc.key()) else { continue };
            match key.as_str() {
                "status" => status = redirect_status_code(&assoc.value())?,
                // `redirect(path: "/login")` is Rails' options form of a
                // path-only redirect: the same location a positional
                // string carries, without host, protocol, or query.
                // Other options (`subdomain:`, `host:`) rebuild the
                // request URL and stay unmodeled.
                "path" => {
                    // Distinct from a positional string: the caller marks
                    // this route so the synthesized action keeps the
                    // request query string. Rails' options hash wins
                    // over a positional string, so `redirect("/old",
                    // path: "/new")` goes to `/new`, not `/old`.
                    path_option = true;
                    location = Some(string_value(&assoc.value())?);
                }
                _ => return None,
            }
        }
    }
    // Rails' Redirect roots a relative path (`redirect("~%{user}/threads")`) at the script name before it adds the
    // request's host; a path with no leading slash would otherwise read as relative to the request's own path.
    let location = location?;
    let location = if location.starts_with('/') || has_uri_scheme(&location) { location } else { format!("/{location}") };
    Some((location, status, path_option))
}

/// `redirect { |params, request| "/path" }` when the block returns a
/// string. One or two block parameters are accepted. A block that does
/// not return a string stays unsupported.
fn redirect_block(block: ruby_prism::BlockNode<'_>, status: u16) -> Option<(String, u16)> {
    let params = block.parameters().and_then(|params| params.as_block_parameters_node());
    let names = params
        .and_then(|params| params.parameters())
        .map(|list| {
            list.requireds()
                .iter()
                .filter_map(|param| param.as_required_parameter_node())
                .map(|param| constant_id_str(&param.name()).to_string())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if names.len() > 2 || names.iter().any(|name| !name.starts_with('_') && name != "params" && name != "request" && name != "req") {
        return None;
    }
    let body = block.body()?;
    let mut source = super::expr::ingest_expr(&body, "<redirect>").ok()?;
    let unused_underscored: Vec<&str> = names.iter().filter(|n| n.starts_with('_')).map(String::as_str).collect();
    if !unused_underscored.is_empty() && expr_references_any(&source, &unused_underscored) {
        return None;
    }
    inline_route_lambdas(&mut source);
    if !redirect_expression_is_string(&source) {
        return None;
    }
    // The synthesized action reads the request as `request`. A block
    // parameter named `req` is the same object (both `req.path` and
    // passing `req` to a helper like `LegacyPaths.location(req)`).
    if names.iter().any(|n| n == "req") {
        fn rename_req_var(expr: &mut crate::expr::Expr) {
            if let crate::expr::ExprNode::Var { name, .. } = &mut *expr.node {
                if name.as_str() == "req" {
                    *name = Symbol::from("request");
                }
            }
            expr.node.for_each_child_mut(&mut rename_req_var);
        }
        rename_req_var(&mut source);
    }
    let rendered = crate::emit::ruby::emit_expr(&source);
    Some((format!("\u{0}{rendered}"), status))
}

fn expr_references_any(expr: &crate::expr::Expr, names: &[&str]) -> bool {
    let mut found = false;
    fn walk(e: &crate::expr::Expr, names: &[&str], found: &mut bool) {
        if *found || names.is_empty() {
            return;
        }
        match &*e.node {
            crate::expr::ExprNode::Var { name, .. } if names.contains(&name.as_str()) => {
                *found = true;
                return;
            }
            crate::expr::ExprNode::Send { recv: None, method, args, block: None, .. }
                if args.is_empty() && names.contains(&method.as_str()) =>
            {
                *found = true;
                return;
            }
            crate::expr::ExprNode::Let { name, value, body, .. } => {
                walk(value, names, found);
                let inner: Vec<&str> = names.iter().copied().filter(|n| *n != name.as_str()).collect();
                walk(body, &inner, found);
                return;
            }
            crate::expr::ExprNode::Lambda {
                params,
                rest_param,
                extra_params,
                block_param,
                block_locals,
                body,
                ..
            } => {
                for p in extra_params {
                    if let Some(d) = &p.default {
                        walk(d, names, found);
                    }
                }
                let inner: Vec<&str> = names
                    .iter()
                    .copied()
                    .filter(|n| {
                        !params.iter().any(|p| p.as_str() == *n)
                            && rest_param.as_ref().map(|p| p.as_str()) != Some(*n)
                            && !extra_params.iter().any(|p| p.name.as_str() == *n)
                            && block_param.as_ref().map(|p| p.as_str()) != Some(*n)
                            && !block_locals.iter().any(|p| p.as_str() == *n)
                    })
                    .collect();
                walk(body, &inner, found);
                return;
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, names, found));
    }
    walk(expr, names, &mut found);
    found
}

/// `status:` on `redirect`. An integer is the code. A symbol is read
/// from the runtime status table, and kept only when
/// `redirect_status_symbol` would emit that same name. Every other
/// code is emitted as `:moved_permanently`, so accepting it here would
/// serve the route at the wrong status. A string or an unknown symbol
/// is not a redirect this can serve.
fn redirect_status_code(node: &Node<'_>) -> Option<u16> {
    let code = if let Some(code) = node
        .as_integer_node()
        .and_then(|i| super::util::integer_i64(&i.value()))
        .and_then(|i| u16::try_from(i).ok())
    {
        code
    } else {
        crate::lower::status_literal::status_sym_code(&symbol_value(node)?)?
    };
    // `redirect_status_symbol` maps every other code to
    // `:moved_permanently`. Accepting 200 or 418 here would serve 301.
    matches!(code, 300 | 301 | 302 | 303 | 304 | 307 | 308).then_some(code)
}

fn redirect_status_from_call(call: &ruby_prism::CallNode<'_>) -> Option<u16> {
    let Some(arguments) = call.arguments() else { return Some(301) };
    for argument in arguments.arguments().iter() {
        let Some(hash) = argument.as_keyword_hash_node() else { continue };
        for element in hash.elements().iter() {
            let Some(assoc) = element.as_assoc_node() else { continue };
            let Some(key) = symbol_value(&assoc.key()) else { continue };
            if key.as_str() == "status" {
                return redirect_status_code(&assoc.value());
            }
        }
    }
    Some(301)
}

fn redirect_expression_is_string(expr: &crate::expr::Expr) -> bool {
    redirect_expression_is_string_in(expr, &mut HashSet::default())
}

/// A redirect block's value is a string. Locals count once this block
/// has assigned them a string (`base = "/widgets/#{params[:id]}"`, then
/// `query.empty? ? base : "#{base}?#{query}"`). Each branch of an `if`
/// sees the assignments from before it, not from the other branch. A
/// name both branches assign a string is visible after the `if`.
fn redirect_expression_is_string_in(
    expr: &crate::expr::Expr,
    strings: &mut HashSet<Symbol>,
) -> bool {
    use crate::expr::{ExprNode, LValue, Literal};
    match &*expr.node {
        ExprNode::Lit { value: Literal::Str { .. } } => true,
        ExprNode::StringInterp { .. } => true,
        ExprNode::Var { name, .. } => strings.contains(name),
        ExprNode::If { then_branch, else_branch, .. } => {
            let mut then_strings = strings.clone();
            let mut else_strings = strings.clone();
            let then_ok = redirect_expression_is_string_in(then_branch, &mut then_strings);
            let else_ok = redirect_expression_is_string_in(else_branch, &mut else_strings);
            // A name both branches still treat as a string is a string
            // after the `if`. A name written on only one side stays local
            // to that side.
            strings.clear();
            strings.extend(then_strings.intersection(&else_strings).cloned());
            then_ok && else_ok
        }
        ExprNode::Assign { target: LValue::Var { name, .. }, value } => {
            let ok = redirect_expression_is_string_in(value, strings);
            if ok {
                strings.insert(name.clone());
            } else {
                strings.remove(name);
            }
            ok
        }
        ExprNode::Send { method, recv, args, block, .. } => {
            // `strip` returns a string. `empty?`, `present?`, and `!`
            // return booleans (`present?` lowers to the runtime predicate),
            // so a redirect whose value is that predicate stays unsupported.
            if matches!(method.as_str(), "!" | "empty?" | "present?") {
                for arg in args {
                    redirect_expression_is_string_in(arg, strings);
                }
                if let Some(recv) = recv {
                    redirect_expression_is_string_in(recv, strings);
                }
                return false;
            }
            if method.as_str() == "strip" {
                let recv_ok = recv.as_ref().is_some_and(|recv| redirect_expression_is_string_in(recv, strings));
                for arg in args {
                    redirect_expression_is_string_in(arg, strings);
                }
                return recv_ok;
            }
            // A class/module helper returning a redirect target (`LegacyPaths.location(request)`).
            // Predicate methods (`foo?`) return booleans and stay excluded.
            if !method.as_str().ends_with('?')
                && block.is_none()
                && matches!(recv.as_ref().map(|r| &*r.node), Some(ExprNode::Const { .. }))
            {
                return true;
            }
            matches!(
                method.as_str(),
                "query_string"
                    | "path"
                    | "fullpath"
                    | "to_s"
                    | "+"
                    | "[]"
                    | "join"
                    | "image_path"
                    | "asset_path"
                    | "stylesheet_path"
                    | "javascript_path"
            )
        }
        ExprNode::Seq { exprs } => {
            let mut last = false;
            for expr in exprs {
                last = redirect_expression_is_string_in(expr, strings);
            }
            last
        }
        _ => false,
    }
}

thread_local! {
    static GEM_DSL: RefCell<HashSet<String>> = RefCell::new(HashSet::default());
}

/// The routing methods gems add to the mapper (`ingest::gem_routes`), read in place for later.
pub(super) fn set_gem_dsl(names: HashSet<String>) {
    GEM_DSL.with(|g| *g.borrow_mut() = names);
}

/// Recognize a route DSL call; unknown calls return an unsupported-DSL error.
fn ingest_route_call(
    call: &ruby_prism::CallNode<'_>,
    method: &str,
    file: &str,
    parent: Option<&str>,
    cx: &Ctx<'_>,
) -> IngestResult<Option<RouteSpec>> {
    within_path_of(call, || {
        let guard = if matches!(method, "resources" | "resource" | "root") || http_method_from(method).is_some() { request_guard(call, file)? } else { None };
        let spec = ingest_unguarded_route_call(call, method, file, parent, cx)?;
        Ok(match (spec, guard) {
            (Some(spec), Some(guard)) => Some(RouteSpec::Guarded { guard, entries: vec![spec] }),
            (spec, _) => spec,
        })
    })
}

/// A route's `constraints:` that is not a Hash of segment requirements: a lambda, a proc or an object
/// answering `matches?`, which Rails asks with the request (`constraints: ->(req) { req.format == :json }`).
fn request_guard(call: &ruby_prism::CallNode<'_>, file: &str) -> IngestResult<Option<crate::expr::Expr>> {
    let Some(args) = call.arguments() else { return Ok(None) };
    for arg in args.arguments().iter() {
        let Some(kh) = arg.as_keyword_hash_node() else { continue };
        for element in kh.elements().iter() {
            let Some(pair) = element.as_assoc_node() else { continue };
            if symbol_value(&pair.key()).as_deref() != Some("constraints") {
                continue;
            }
            if let Some(guard) = constraint_guard(&pair.value(), file) {
                return Ok(Some(guard));
            }
        }
    }
    Ok(None)
}

/// The constraint as an expression, or one holding only its place when it does not ingest (`->(req, &block) { … }`):
/// it is never run, only refused where it is written, so an argument it cannot read still leaves its routes' helpers.
/// Runs with survey mode off so a failed subexpression fails closed to the `nil` placeholder instead of silently
/// surviving as a substituted `nil` inside an enforceable-looking lambda.
fn guard_expr(node: &Node<'_>, file: &str) -> crate::expr::Expr {
    let span = super::util::node_span(node, file);
    let mut guard = super::survey::strictly(|| super::expr::ingest_expr(node, file))
        .unwrap_or_else(|_| crate::expr::Expr::new(span, crate::expr::ExprNode::Lit { value: crate::expr::Literal::Nil }));
    // A survey pass answers a failed ingest with a synthetic span, which would merge two constraints' refusals.
    guard.span = span;
    guard
}

fn ingest_unguarded_route_call(
    call: &ruby_prism::CallNode<'_>,
    method: &str,
    file: &str,
    parent: Option<&str>,
    cx: &Ctx<'_>,
) -> IngestResult<Option<RouteSpec>> {
    // Verb shortcuts (`get "/p", to: "c#a"` and the hashrocket form
    // `get "/p" => "c#a"`). `ingest_explicit_route` returns Ok(None)
    // for shapes it intentionally drops (today: `to: redirect(...)`
    // helpers — not bench-critical, not modeled in `RouteSpec`).
    if let Some(http) = http_method_from(method) {
        // A `match` takes its verbs from `via:` in `expand_match_via`,
        // once the entry is built; expanding it here too would copy
        // each of these routes again per verb.
        let via = if method == "match" { Vec::new() } else { via_methods(call) };
        if via.is_empty() {
            return ingest_explicit_route(call, http, file, parent, cx);
        }
        let mut entries = Vec::new();
        let mut dropped = false;
        for method in via {
            // A dropped target is the same for every verb. Do not ingest
            // it again: that repeated the survey line and, before the
            // empty check, panicked.
            if dropped {
                continue;
            }
            if let Some(route) = ingest_explicit_route(call, method, file, parent, cx)? {
                entries.push(route);
            } else {
                dropped = true;
            }
        }
        let Some(first) = entries.pop() else { return Ok(None) };
        if entries.is_empty() {
            return Ok(Some(first));
        }
        entries.insert(0, first);
        return Ok(Some(entries.into_iter().reduce(|left, right| match (left, right) {
            (RouteSpec::Scope { mut entries, .. }, route) => {
                entries.push(route);
                RouteSpec::Scope { path: None, module: None, as_prefix: None, defaults: IndexMap::new(), nest: false, suppress_helpers: false, mount: false, within: ResourceScope::Nested, entries }
            }
            (left, right) => RouteSpec::Scope { path: None, module: None, as_prefix: None, defaults: IndexMap::new(), nest: false, suppress_helpers: false, mount: false, within: ResourceScope::Nested, entries: vec![left, right] },
        }).expect("via produced a route")));
    }
    match method {
        "root" => ingest_root_route(call, file, cx),
        "resources" => ingest_each_resource(call, file, cx, false).map(Some),
        "resource" => ingest_each_resource(call, file, cx, true).map(Some),
        "namespace" => ingest_namespace_route(call, file, cx).map(Some),
        "scope" => ingest_scope_route(call, file, cx).map(Some),
        // `nested do … end` — the explicit form of the nesting a
        // `resources` block already applies to a child `resources` or
        // verb call. It carries no facets of its own; what it does is
        // force the ENCLOSING resource's `/parent/:parent_id` prefix to
        // be materialized before anything inside runs, which is the
        // only way a `scope path:` lands inside it rather than in front
        // of it (`scope` is not one of the calls Rails auto-nests).
        "nested" => Ok(Some(RouteSpec::Scope {
            path: None,
            module: None,
            as_prefix: None,
            defaults: IndexMap::new(),
            nest: true,
            suppress_helpers: false, mount: false, within: ResourceScope::Nested,
            entries: block_entries(call, file, None, cx)?,
        })),
        // `controller :domains do get "x", action: :y end` — the block
        // form of `scope controller: :domains`.
        "controller" if call.block().is_some() => {
            let Some(name) = first_name_arg(call) else {
                return Err(IngestError::Unsupported {
                    file: file.into(),
                    message: "unsupported routes DSL: `controller` without a literal name".into(),
                });
            };
            let entries =
                cx.with_scope_controller(Some(name), || block_entries(call, file, None, cx))?;
            Ok(Some(RouteSpec::Scope {
                path: None,
                module: None,
                as_prefix: None,
                defaults: IndexMap::new(),
                nest: false,
                suppress_helpers: false, mount: false, within: ResourceScope::Nested,
                entries,
            }))
        }
        "shallow" if call.block().is_some() => {
            cx.shallow_used.set(true);
            Ok(Some(RouteSpec::Shallow { on: true, entries: block_entries(call, file, parent, cx)? }))
        }
        "draw" | "load" | "instance_eval" => ingest_route_file_include(call, &method, file, cx),
        // `concern :name do |options| … end` defines a macro and adds no
        // route; `concerns :name, k: v` runs it here.
        "concern" => {
            register_concern(call, file, cx);
            Ok(None)
        }
        "concerns" => ingest_concerns(call, file, parent, cx),
        // `resolve("Model") { |m| route_for(…) }` teaches `polymorphic_url`
        // how to build a URL for a model. It names no route and defines
        // no helper, so there is nothing for the table to hold.
        "resolve" => Ok(None),
        // Keep supported siblings and the ordinary error stream. Isolated
        // PATH engines and source-proven Rack constants have separate paths;
        // unproven and dynamic targets retain a located gap.
        "mount" => {
            if cx.mount_scope_depth.get() == 0 && runtime_cable_mount(call) {
                return Ok(None);
            }
            Ok(ingest_literal_mount(call, file, cx))
        }
        // `direct :fresh_user_avatar do |user, options| … end` — a
        // custom URL helper, not a route: it adds no path to the table,
        // it names a `<name>_path`/`_url` builder whose body is
        // arbitrary Ruby. No `RouteSpec` variant can hold that, and
        // generating the helper needs both a typed signature for the
        // block's params and query-string support in the emitted
        // helpers (`route_for :user_avatar, token, v: …` →
        // "/users/…/avatar?v=…"), which the segment-interpolation
        // builder has no notion of. Dropped here with the helper NAME
        // in the ledger line, so the hole reads as "`x_path` is
        // missing" rather than "some DSL was skipped".
        // Collected out-of-band by `collect_direct_helpers` — it is a
        // custom URL helper, not a route, so it contributes no entry
        // here.
        "direct" => Ok(None),
        // Written only by `ingest::gem_routes`: the routes a gem's method drew under a scope it set for itself.
        EXCLUSIVE_SCOPE if call.receiver().is_none() && GEM_DSL.with(|g| !g.borrow().is_empty()) => {
            Ok(Some(RouteSpec::Exclusive { entries: block_entries(call, file, None, cx)? }))
        }
        // A block-taking method the app added to the mapper
        // (`routing_method :x do … end`): a scope over the enclosing
        // mapper that changes no path.
        _ if cx.wrappers.contains(method) => Ok(Some(RouteSpec::Scope {
            path: None,
            module: None,
            as_prefix: None,
            defaults: IndexMap::new(),
            nest: false,
            suppress_helpers: false, mount: false, within: ResourceScope::Nested,
            entries: block_entries(call, file, parent, cx)?,
        })),
        // A gem's own routing method: kept where it stands, drawn once its body can run.
        _ if call.receiver().is_none() && GEM_DSL.with(|g| g.borrow().contains(method)) => {
            let call_expr = super::expr::ingest_expr(&call.as_node(), file)?;
            let span = Span {
                file: super::sources::file_id(file),
                start: call.location().start_offset() as u32,
                end: call.location().end_offset() as u32,
            };
            Ok(Some(RouteSpec::Deferred { call: call_expr, span, constraints: IndexMap::new() }))
        }
        // Unknown DSL — `concern`, `use_doorkeeper`, and Devise's
        // route-authentication guards (`authenticate` / `authenticated` /
        // `unauthenticated`), among others, land here. Strict ingest fails
        // loud so the fixture that introduces them forces a recognizer;
        // survey callers get a per-entry ledger line (see ingest_route_stmts).
        _ => Err(IngestError::Unsupported {
            file: file.into(),
            message: format!("unsupported routes DSL: `{method}`"),
        }),
    }
}

fn via_methods(call: &ruby_prism::CallNode<'_>) -> Vec<HttpMethod> {
    let Some(args) = call.arguments() else { return Vec::new() };
    for arg in args.arguments().iter() {
        let Some(hash) = arg.as_keyword_hash_node() else { continue };
        for element in hash.elements().iter() {
            let Some(assoc) = element.as_assoc_node() else { continue };
            if symbol_value(&assoc.key()).as_deref() != Some("via") {
                continue;
            }
            let values = assoc.value().as_array_node().map(|array| array.elements().iter().collect()).unwrap_or_else(|| vec![assoc.value()]);
            return values.iter().filter_map(|value| symbol_value(value).as_deref().and_then(http_method_from)).collect();
        }
    }
    Vec::new()
}

/// `match "x", to: "c#a", via: %i[get post]` is one route per verb in
/// Rails (`GET|POST /x`); the entry ingests once with the `Any`
/// placeholder and is copied here with each listed verb. Only
/// `via: :all` keeps `Any`, the verb the runtime router matches
/// against every request method. A verb the table cannot represent
/// (`via: :trace`), a `via:` that is not a literal, or no `via:` at all
/// (which Rails refuses) is unsupported rather than widened to `Any`.
fn expand_match_via(
    call: &ruby_prism::CallNode<'_>,
    spec: RouteSpec,
    file: &str,
) -> Result<Vec<RouteSpec>, IngestError> {
    let unsupported = |message: String| IngestError::Unsupported { file: file.into(), message };
    let names = match_via_names(call).map_err(unsupported)?;
    let mut verbs = Vec::with_capacity(names.len());
    for name in &names {
        let verb = match name.as_str() {
            "all" => HttpMethod::Any,
            other => http_method_from(other)
                .filter(|m| *m != HttpMethod::Any)
                .ok_or_else(|| unsupported(format!("unsupported `match` verb: `via: :{other}`")))?,
        };
        verbs.push(verb);
    }
    if verbs.contains(&HttpMethod::Any) {
        return Ok(vec![spec]);
    }
    Ok(verbs
        .into_iter()
        .map(|verb| {
            fn answer(entry: &mut RouteSpec, verb: &HttpMethod) {
                match entry {
                    RouteSpec::Explicit { method, .. } => *method = verb.clone(),
                    RouteSpec::Guarded { entries, .. } => entries.iter_mut().for_each(|entry| answer(entry, verb)),
                    _ => {}
                }
            }
            let mut entry = spec.clone();
            answer(&mut entry, &verb);
            entry
        })
        .collect())
}

/// The `via:` value of a call as written: `:get`, `"post"`, or a
/// literal list of either, lowercased. An error when `via:` is absent,
/// empty, or anything but symbol/string literals.
fn match_via_names(call: &ruby_prism::CallNode<'_>) -> Result<Vec<String>, String> {
    // Ruby keeps the last of duplicate keys, so `via: :get, via: :post`
    // is `via: :post`.
    let via = call.arguments().and_then(|args| {
        args.arguments()
            .iter()
            .filter_map(|arg| arg.as_keyword_hash_node())
            .flat_map(|kh| kh.elements().iter().collect::<Vec<_>>())
            .filter_map(|el| el.as_assoc_node())
            .filter(|assoc| symbol_value(&assoc.key()).as_deref() == Some("via"))
            .map(|assoc| assoc.value())
            .last()
    });
    let Some(via) = via else {
        return Err("`match` without `via:` (Rails requires the verbs)".into());
    };
    let names: Vec<String> = match via.as_array_node() {
        Some(arr) => arr
            .elements()
            .iter()
            .map(|n| via_name(&n))
            .collect::<Result<_, _>>()?,
        None => vec![via_name(&via)?],
    };
    if names.is_empty() {
        return Err("unsupported `match` option: non-literal `via:`".into());
    }
    Ok(names)
}

/// One `via:` element, lowercased. Rails upcases any other spelling of
/// a verb (`:GET`, `"post"` both work), but only the exact symbol
/// `:all` means every verb: `"all"` and `:ALL` become a literal `ALL`
/// request method that no request carries, so those are unsupported
/// rather than widened to `Any`.
fn via_name(node: &Node<'_>) -> Result<String, String> {
    if symbol_value(node).as_deref() == Some("all") {
        return Ok("all".into());
    }
    let name = symbol_or_string_value(node)
        .ok_or_else(|| "unsupported `match` option: non-literal `via:`".to_string())?;
    if name.eq_ignore_ascii_case("all") {
        let spelled = if symbol_value(node).is_some() {
            format!(":{name}")
        } else {
            format!("{name:?}")
        };
        return Err(format!(
            "unsupported `match` verb: `via: {spelled}` (only the symbol `:all` means every verb)"
        ));
    }
    Ok(name.to_lowercase())
}

fn http_method_from(name: &str) -> Option<HttpMethod> {
    Some(match name {
        // `connect "chat/live"` is a GET but for the extended CONNECT of HTTP/2, which no server here answers.
        "get" | "connect" => HttpMethod::Get,
        "post" => HttpMethod::Post,
        "put" => HttpMethod::Put,
        "patch" => HttpMethod::Patch,
        "delete" => HttpMethod::Delete,
        "head" => HttpMethod::Head,
        "options" => HttpMethod::Options,
        "match" => HttpMethod::Any,
        _ => return None,
    })
}

/// First positional symbol-or-string argument (`namespace :admin`,
/// `scope "v2"`, `draw(:api)`).
fn first_name_arg(call: &ruby_prism::CallNode<'_>) -> Option<String> {
    let args = call.arguments()?;
    for arg in args.arguments().iter() {
        if let Some(s) = rsymbol(&arg) {
            return Some(s);
        }
        if let Some(s) = rstring(&arg) {
            return Some(s);
        }
        // Keyword hash → options-only call (`scope module: :web`).
        if arg.as_keyword_hash_node().is_some() {
            return None;
        }
    }
    None
}

fn block_entries(
    call: &ruby_prism::CallNode<'_>,
    file: &str,
    parent: Option<&str>,
    cx: &Ctx<'_>,
) -> IngestResult<Vec<RouteSpec>> {
    cx.with_mount_scope(cx.mount_scope_depth.get() + 1, || match call.block() {
        Some(block_node) => match block_node.as_block_node() {
            Some(block) => match block.body() {
                Some(body) => ingest_route_body(body, file, parent, cx),
                None => Ok(Vec::new()),
            },
            None => Ok(Vec::new()),
        },
        None => Ok(Vec::new()),
    })
}

/// Literal `defaults: { format: :json, user_id: "me" }` on `scope` or `namespace`.
fn parse_scope_defaults(
    value: &Node<'_>,
    file: &str,
    defaults: &mut IndexMap<Symbol, (String, Span)>,
) {
    if let Some(h) = value.as_hash_node() {
        for el in h.elements().iter() {
            let Some(a) = el.as_assoc_node() else { continue };
            let Some(k) = symbol_value(&a.key()) else { continue };
            let Some(v) = string_value(&a.value()).or_else(|| symbol_value(&a.value())) else {
                continue;
            };
            defaults.insert(Symbol::from(k.as_str()), (v, super::util::node_span(value, file)));
        }
    }
}

/// `namespace :admin do … end` — `scope` with path, controller module,
/// and helper prefix all set to the name. Resets the enclosing
/// `resources` inference context (Rails does not infer member
/// controllers across a namespace boundary).
fn ingest_namespace_route(
    call: &ruby_prism::CallNode<'_>,
    file: &str,
    cx: &Ctx<'_>,
) -> IngestResult<RouteSpec> {
    let Some(name) = first_name_arg(call) else {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: "namespace without a name".into(),
        });
    };
    // `namespace :api, path: nil` / `path: ""` / `as: :x` / `module: nil`:
    // Rails seeds the scope's path, module and `as` with the name and lets
    // the options replace each (`nil` or an empty string drops the facet).
    // Core's `namespace :api, path: ""` is a controller module and a helper
    // prefix with no URL segment.
    let (mut path, mut module, mut as_prefix) =
        (Some(name.clone()), Some(name.clone()), Some(name));
    let mut shallow: Option<bool> = None;
    let mut defaults: IndexMap<Symbol, (String, Span)> = IndexMap::new();
    let mut format_disabled: Option<&str> = None;
    if let Some(args) = call.arguments() {
        for arg in args.arguments().iter() {
            let Some(kh) = arg.as_keyword_hash_node() else { continue };
            for el in kh.elements().iter() {
                let Some(assoc) = el.as_assoc_node() else { continue };
                let Some(key) = symbol_value(&assoc.key()) else { continue };
                let value = assoc.value();
                note_required_format(call, file, cx, key.as_str(), &value, &mut defaults);
                if key == "format" {
                    if value.as_false_node().is_some() {
                        mask_scope_format(&value, file, &mut defaults);
                        format_disabled = Some("true");
                    } else if note_scope_format(&value, file, &mut defaults)
                        || value.as_true_node().is_some()
                        || value.as_regular_expression_node().is_some()
                    {
                        format_disabled = Some("false");
                    }
                    continue;
                }
                if key == "defaults" {
                    parse_scope_defaults(&value, file, &mut defaults);
                    continue;
                }
                if read_scope_shallow(&key, &el, &value, file, cx, &mut shallow)? {
                    continue;
                }
                let facet = if value.as_nil_node().is_some() { Some(None) } else { rname(&value).map(Some) };
                let Some(facet) = facet else { continue };
                let facet = facet.filter(|v| !v.trim_matches('/').is_empty());
                match key.as_str() {
                    "path" => path = facet,
                    "module" => module = facet,
                    "as" => as_prefix = facet,
                    _ => {}
                }
            }
        }
    }
    let mut entries = block_entries(call, file, None, cx)?;
    merge_scope_actions(&mut entries, &scope_actions(call, file)?);
    if let Some(disabled) = format_disabled {
        let mut outer = IndexMap::new();
        outer.insert(
            Symbol::from(crate::dialect::FORMAT_DISABLED),
            disabled.to_string(),
        );
        merge_outer_constraints(&mut entries, &outer);
    }
    Ok(RouteSpec::Scope {
        path,
        module,
        as_prefix,
        defaults,
        // Rails' `namespace` inside a `resources` block is `nested { super }`:
        // the parent's `/shops/:shop_id` (and `shop_` name) lands BEFORE the
        // namespace's own segment, unlike a plain `scope`.
        nest: true,
        suppress_helpers: false, mount: false, within: ResourceScope::Nested,
        entries: shallow_entries(shallow, entries, cx),
    })
}

fn read_scope_shallow(key: &str, option: &Node<'_>, value: &Node<'_>, file: &str, cx: &Ctx<'_>, shallow: &mut Option<bool>) -> IngestResult<bool> {
    match key {
        "shallow" => {
            // Not left as it was for nil: Rails' `merge_shallow_scope` reads it as false.
            *shallow = Some(match bool_value(value) {
                Some(on) => on,
                None if value.as_nil_node().is_some() => false,
                None => return Err(IngestError::Unsupported { file: file.into(), message: "scope `shallow:` is not a literal `true` or `false`".into() }),
            });
        }
        "shallow_path" | "shallow_prefix" => cx.shallow_options.borrow_mut().push(super::util::node_span(option, file)),
        _ => return Ok(false),
    }
    Ok(true)
}

fn shallow_entries(shallow: Option<bool>, entries: Vec<RouteSpec>, cx: &Ctx<'_>) -> Vec<RouteSpec> {
    let Some(on) = shallow else { return entries };
    if on {
        cx.shallow_used.set(true);
    }
    vec![RouteSpec::Shallow { on, entries }]
}

/// `scope <path> [, path:, module:, as:] do … end` — each facet
/// independent. A positional symbol/string is the path segment
/// (`scope :v1_alpha, as: :v1_alpha, module: :v1`).
/// Read one `scope` segment requirement only when the route matcher compiles it unconditionally; otherwise drop it as main does.
fn scope_constraint_supported(rx: &str) -> bool {
    crate::lower::routes::digit_class_regex(rx)
        || (crate::lower::segment_pattern::dot_span(rx).is_none()
            && crate::lower::segment_pattern::compile(rx).is_some())
}

fn read_scope_constraint(el: ruby_prism::Node<'_>, key: &Symbol, file: &str) -> Option<String> {
    let rx = read_param_regex_constraints(std::iter::once(el), file, "scope").ok()?.shift_remove(key)?;
    scope_constraint_supported(&rx).then_some(rx)
}

fn ingest_scope_route(
    call: &ruby_prism::CallNode<'_>,
    file: &str,
    cx: &Ctx<'_>,
) -> IngestResult<RouteSpec> {
    // `scope :v3, :admin` is `scope "v3/admin"`.
    let names: Vec<String> = call.arguments().map(|args| args.arguments().iter().map_while(|arg| rname(&arg)).collect()).unwrap_or_default();
    let mut path = if names.len() > 1 { Some(names.join("/")) } else { first_name_arg(call) };
    let mut module: Option<String> = None;
    let mut as_prefix: Option<String> = None;
    let mut defaults: IndexMap<Symbol, (String, Span)> = IndexMap::new();
    let mut controller: Option<String> = None;
    let mut frame: IndexMap<Symbol, Option<String>> = IndexMap::new();
    let mut bare: IndexMap<Symbol, Option<String>> = IndexMap::new();
    let mut seen_keys: HashSet<String> = HashSet::default();
    let mut mask_all = false;
    let mut format_disabled: Option<&str> = None;
    let mut constrained_format: Option<String> = None;
    let mut named_segments: Vec<(Symbol, String)> = Vec::new();
    let mut shallow: Option<bool> = None;
    let guard = request_guard(call, file)?;
    if let Some(args) = call.arguments() {
        for (idx, arg) in args.arguments().iter().enumerate() {
            let Some(kh) = arg.as_keyword_hash_node() else { if idx > 0 || rname(&arg).is_none() { mask_all = true; } continue; };
            for el in kh.elements().iter() {
                let Some(assoc) = el.as_assoc_node() else { mask_all = true; continue; };
                let Some(key) = symbol_value(&assoc.key()) else { mask_all = true; continue; };
                if !seen_keys.insert(key.clone()) { mask_all = true; }
                let value = assoc.value();
                note_required_format(call, file, cx, key.as_str(), &value, &mut defaults);
                if read_scope_shallow(&key, &el, &value, file, cx, &mut shallow)? {
                    continue;
                }
                let val = rname(&value);
                match key.as_str() {
                    "path" => path = val.or(path),
                    "module" => module = val,
                    "as" => as_prefix = val,
                    // `scope controller: :billing do … end`: the default
                    // controller of the verbs inside.
                    "controller" => controller = val,
                    // `defaults: { user_id: "me" }` fills a dynamic
                    // segment the caller omits, which makes the
                    // generated helper's parameter OPTIONAL — this used
                    // to be dropped as "shapes the request, not the
                    // (path, controller, action) triple", and that is
                    // true of the triple but not of the signature.
                    // campfire calls `user_profile_url` with no argument.
                    "defaults" => parse_scope_defaults(&value, file, &mut defaults),
                    "path_names" => match value.as_hash_node() {
                        Some(h) => named_segments = scope_path_names(&h.elements().iter().collect::<Vec<_>>(), file)?,
                        None => return Err(IngestError::Unsupported { file: file.into(), message: "scope `path_names:` is not a literal Hash".into() }),
                    },
                    "constraints" => match value.as_hash_node() {
                        Some(h) => {
                            let is_format = |e: &ruby_prism::Node<'_>| e.as_assoc_node().and_then(|a| symbol_value(&a.key())).is_some_and(|k| k == "format");
                            if let Some(found) = read_param_regex_constraints(h.elements().iter().filter(is_format), file, "scope")?
                                .shift_remove(&Symbol::from(crate::dialect::FORMAT_REQUIREMENT))
                            {
                                constrained_format = Some(found);
                            }
                            for el in h.elements().iter() {
                                let Some(k) = el.as_assoc_node().and_then(|a| symbol_value(&a.key())) else { mask_all = true; continue; };
                                if asks_request(k.as_str()) && block_binds_segment(call, k.as_str()) {
                                    return Err(IngestError::Unsupported {
                                        file: file.into(),
                                        message: format!("scope `constraints: {{ {k}: }}` over a path with a `:{k}` segment of its own"),
                                    });
                                }
                                if !matches!(k.as_str(), "format" | "format_suffix" | crate::dialect::FORMAT_REQUIREMENT | crate::dialect::FORMAT_DISABLED | crate::lower::routes::FORMAT_REQUIRED_KEY) && !k.starts_with('*') && !asks_request(k.as_str()) {
                                    let sym = Symbol::from(k.as_str());
                                    frame.entry(sym.clone()).and_modify(|v| *v = None).or_insert_with(|| read_scope_constraint(el, &sym, file));
                                }
                            }
                        }
                        None => mask_all = true,
                    }
                    "format" if value.as_false_node().is_some() => {
                        mask_scope_format(&value, file, &mut defaults);
                        format_disabled = Some("true");
                    }
                    "format"
                        if note_scope_format(&value, file, &mut defaults)
                            || value.as_true_node().is_some()
                            || value.as_regular_expression_node().is_some() =>
                    {
                        format_disabled = Some("false");
                    }
                    // `format:` stays on `note_required_format`; router/lowering internal keys and other scope options are not segment requirements.
                    "format" | "format_suffix" | crate::dialect::FORMAT_REQUIREMENT | crate::dialect::FORMAT_DISABLED | crate::lower::routes::FORMAT_REQUIRED_KEY | "only" | "except" | "action" | "to" | "via" | "blocks" | "options" => {}
                    // A default, which hides no requirement of a `constraints:`.
                    _ if val.is_some() || value.as_integer_node().is_some() || value.as_nil_node().is_some() => {
                        bare.insert(Symbol::from(key.as_str()), Some(DEFAULTED.to_string()));
                    }
                    _ if !key.starts_with('*') && !asks_request(key.as_str()) => {
                        let sym = Symbol::from(key.as_str());
                        bare.entry(sym.clone()).and_modify(|v| *v = None).or_insert_with(|| (value.as_regular_expression_node().is_some() || eval::regex(&value).is_some()).then(|| read_scope_constraint(el, &sym, file)).flatten());
                    }
                    _ => {}
                }
            }
        }
    }
    // After every option, not where it is written: Rails' `constraints: { format: }` replaces the requirement a
    // `format: "json"` beside it forces, in either order, and leaves that default format in place.
    // A scope's explicit `format: false` still disables the `(.:format)` suffix independently of `constraints: { format: }`.
    if let Some(src) = constrained_format {
        if defaults
            .get(&Symbol::from(crate::dialect::FORMAT_REQUIREMENT))
            .map(|(v, _)| v.as_str())
            != Some(crate::dialect::FORMAT_NONE)
        {
            defaults.insert(Symbol::from(crate::dialect::FORMAT_REQUIREMENT), (src.clone(), Span::synthetic()));
        }
        defaults.insert(Symbol::from(crate::lower::routes::SCOPE_FORMAT_CONSTRAINT_KEY), (src, Span::synthetic()));
    }
    // Not where the scope names none itself: `resources_path_names` in it then changes the enclosing one's, as in Rails.
    let outer_names = (!named_segments.is_empty()).then(|| cx.path_names.borrow().clone());
    cx.path_names.borrow_mut().extend(named_segments);
    let entries = cx.push_scope_constraints(true, (!mask_all).then_some(frame), || {
        cx.push_scope_constraints(false, (!mask_all).then_some(bare), || match controller {
            Some(controller) => cx.with_scope_controller(Some(controller), || block_entries(call, file, None, cx)),
            None => block_entries(call, file, None, cx),
        })
    });
    if let Some(names) = outer_names {
        cx.path_names.replace(names);
    }
    let mut entries = entries?;
    merge_scope_actions(&mut entries, &scope_actions(call, file)?);
    if let Some(disabled) = format_disabled {
        let mut outer = IndexMap::new();
        outer.insert(
            Symbol::from(crate::dialect::FORMAT_DISABLED),
            disabled.to_string(),
        );
        merge_outer_constraints(&mut entries, &outer);
    }
    let scope = RouteSpec::Scope { path, module, as_prefix, defaults, nest: false, suppress_helpers: false, mount: false, within: ResourceScope::Nested, entries: shallow_entries(shallow, entries, cx) };
    Ok(match guard {
        Some(guard) => RouteSpec::Guarded { guard, entries: vec![scope] },
        None => scope,
    })
}

/// `draw(:admin)` / `load(root.join("config", "routes", "admin.rb"))` /
/// `instance_eval(File.read(root.join("config/routes/admin.rb")))` —
/// Rails runs another route file. All three name a file under
/// `config/routes/`, and the ingester keys those by their path below
/// that directory (`admin`, `services/internal`).
///
/// `draw(:name)` runs the file inside the CURRENT mapper, so its
/// statements are route DSL directly and inherit the enclosing scope:
/// included entries ride a facet-less Scope the flattener composes
/// transparently. `load` runs the file as plain Ruby, and a routes file
/// written for it carries its own `Rails.application.routes.draw do …
/// end` — a fresh mapper, so its routes belong at the top of the table
/// wherever the `load` was written.
fn ingest_route_file_include(
    call: &ruby_prism::CallNode<'_>,
    method: &str,
    file: &str,
    cx: &Ctx<'_>,
) -> IngestResult<Option<RouteSpec>> {
    let Some(args) = call.arguments() else {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: format!("{method} without a route-file name"),
        });
    };
    let first = args.arguments().iter().next();
    let key = first.as_ref().and_then(|arg| {
        if method == "draw" {
            // `draw(:admin)`; a path-shaped argument also names a file.
            symbol_or_string_value(arg).or_else(|| route_file_key(arg))
        } else {
            route_file_key(arg)
        }
    });
    let Some(key) = key else {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: format!("{method} of a route file whose path is not a literal"),
        });
    };
    let Some((source, path)) = resolve_draw_name(&key, cx.draws) else {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: format!("{method}(:{key}) — config/routes/{key}.rb not found"),
        });
    };
    if cx.active.borrow().iter().any(|k| k == &key) {
        return Ok(None);
    }
    super::sources::register(path, &String::from_utf8_lossy(source));
    let result = super::prism::parse(source, path);
    cx.hash_loops.set(cx.hash_loops.get() && !names_using(source));
    let root = result.node();
    let Some(program) = root.as_program_node() else {
        return Err(IngestError::Parse {
            file: path.clone(),
            message: "route file is not a program".into(),
        });
    };
    cx.active.borrow_mut().push(key);
    // The included file runs with its own locals (`load`'s top level,
    // `draw`'s `instance_eval`): a `routes_path =` there must not change
    // the caller's later `load(routes_path.join(…))`, nor a concern's
    // `base =` its later `"#{base}/…"` paths.
    let caller_locals = ROUTE_PATH_LOCALS.with(|l| std::mem::take(&mut *l.borrow_mut()));
    let caller_lambdas = ROUTE_LAMBDA_LOCALS.with(|l| std::mem::take(&mut *l.borrow_mut()));
    eval::push_frame();
    let included = (|| -> IngestResult<Option<RouteSpec>> {
        let drawn = top_level_app_draws(&root);
        if method != "draw" && !drawn.is_empty() {
            let caller_names = cx.path_names.take();
            let entries = cx.with_mount_scope(0, || cx.with_scope_constraints(Some(Vec::new()), || -> IngestResult<Vec<RouteSpec>> {
                let mut entries = Vec::new();
                for draw_call in &drawn {
                    let Some(block) = draw_call.block().and_then(|b| b.as_block_node()) else {
                        continue;
                    };
                    if let Some(body) = block.body() {
                        entries.extend(ingest_route_body(body, path, None, cx)?);
                    }
                }
                entries.extend(ingest_route_stmts(program.statements().body().iter().filter(wrapped_route_set), path, None, cx)?);
                Ok(entries)
            }));
            cx.path_names.replace(caller_names);
            let entries = entries?;
            cx.hoisted.borrow_mut().extend(entries);
            return Ok(None);
        }
        let entries =
            ingest_route_stmts(program.statements().body().iter(), path, None, cx)?;
        Ok(Some(RouteSpec::Scope {
            path: None,
            module: None,
            as_prefix: None,
            defaults: IndexMap::new(),
            nest: false,
            suppress_helpers: false, mount: false, within: ResourceScope::Nested,
            entries,
        }))
    })();
    eval::pop_frame();
    cx.active.borrow_mut().pop();
    ROUTE_PATH_LOCALS.with(|l| *l.borrow_mut() = caller_locals);
    ROUTE_LAMBDA_LOCALS.with(|l| *l.borrow_mut() = caller_lambdas);
    included
}

/// The route-file key a path expression names: the literal fragments of
/// `root.join("config", "routes", "services", "internal.rb").to_s`,
/// `Rails.root.join("config/routes/x.rb")`, `File.read(…)` of either,
/// read below the last `config/routes/` and without the extension.
fn route_file_key(node: &Node<'_>) -> Option<String> {
    let mut parts = Vec::new();
    path_fragments(node, &mut parts);
    let joined = parts.join("/");
    let below = joined.rsplit_once("config/routes/")?.1;
    let key = below.strip_suffix(".rb").unwrap_or(below);
    (!key.is_empty()).then(|| key.to_string())
}

thread_local! {
    /// Path fragments of the route file's local variables, by name.
    static ROUTE_PATH_LOCALS: RefCell<HashMap<String, Vec<String>>> = RefCell::new(HashMap::default());
    /// Simple local lambdas (`name = ->(a, b) { … }`) bound in the current route
    /// file, available for beta-reduction inside `redirect { … }` blocks.
    static ROUTE_LAMBDA_LOCALS: RefCell<HashMap<String, (Vec<Symbol>, crate::expr::Expr)>> = RefCell::new(HashMap::default());
}

fn substitute_lambda_params(
    expr: &mut crate::expr::Expr,
    bindings: &HashMap<Symbol, crate::expr::Expr>,
) {
    use crate::expr::ExprNode;
    if bindings.is_empty() {
        return;
    }
    match &mut *expr.node {
        ExprNode::Var { name, .. } => {
            if let Some(replacement) = bindings.get(name) {
                *expr = replacement.clone();
                return;
            }
        }
        ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
            if let Some(replacement) = bindings.get(method) {
                *expr = replacement.clone();
                return;
            }
        }
        ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, body, .. } => {
            let mut inner = bindings.clone();
            for p in params.iter().chain(rest_param.iter()).chain(block_param.iter()).chain(block_locals.iter()) {
                inner.remove(p);
            }
            for ep in extra_params.iter() {
                inner.remove(&ep.name);
            }
            substitute_lambda_params(body, &inner);
            return;
        }
        _ => {}
    }
    expr.node.for_each_child_mut(&mut |c| substitute_lambda_params(c, bindings));
}

fn inline_route_lambdas(expr: &mut crate::expr::Expr) {
    use crate::expr::ExprNode;
    expr.node.for_each_child_mut(&mut |c| inline_route_lambdas(c));
    let callee_name = |node: &crate::expr::Expr| -> Option<String> {
        match &*node.node {
            ExprNode::Var { name, .. } => Some(name.as_str().to_string()),
            ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => {
                Some(method.as_str().to_string())
            }
            _ => None,
        }
    };
    let call_info = match &*expr.node {
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "call" =>
        {
            callee_name(r).map(|n| (n, args.clone()))
        }
        ExprNode::Apply { fun, args, block: None } => callee_name(fun).map(|n| (n, args.clone())),
        _ => None,
    };
    if let Some((name, args)) = call_info {
        let found = ROUTE_LAMBDA_LOCALS.with(|l| l.borrow().get(&name).cloned());
        if let Some((params, mut lbody)) = found
            && params.len() == args.len()
        {
            let bindings: HashMap<Symbol, crate::expr::Expr> =
                params.into_iter().zip(args).collect();
            substitute_lambda_params(&mut lbody, &bindings);
            *expr = lbody;
        }
    }
}

fn path_fragments(node: &Node<'_>, out: &mut Vec<String>) {
    if let Some(read) = node.as_local_variable_read_node() {
        ROUTE_PATH_LOCALS.with(|l| {
            if let Some(parts) = l.borrow().get(constant_id_str(&read.name())) {
                out.extend(parts.iter().cloned());
            }
        });
    } else if let Some(s) = string_value(node) {
        out.push(s.trim_matches('/').to_string());
    } else if let Some(sym) = symbol_value(node) {
        out.push(sym);
    } else if let Some(call) = node.as_call_node() {
        if let Some(recv) = call.receiver() {
            path_fragments(&recv, out);
        }
        if let Some(args) = call.arguments() {
            for arg in args.arguments().iter() {
                path_fragments(&arg, out);
            }
        }
    } else if let Some(parens) = node.as_parentheses_node() {
        if let Some(body) = parens.body() {
            for stmt in flatten_statements(body) {
                path_fragments(&stmt, out);
            }
        }
    }
}

/// `concern :graphql_routes do |options| … end`.
fn register_concern(call: &ruby_prism::CallNode<'_>, file: &str, cx: &Ctx<'_>) {
    let Some(name) = call
        .arguments()
        .and_then(|args| args.arguments().iter().next())
        .and_then(|arg| symbol_or_string_value(&arg))
    else {
        return;
    };
    let Some(block) = call.block().and_then(|b| b.as_block_node()) else { return };
    let param = block
        .parameters()
        .and_then(|p| p.as_block_parameters_node())
        .and_then(|p| p.parameters())
        .and_then(|p| {
            p.requireds()
                .iter()
                .next()
                .and_then(|r| r.as_required_parameter_node().map(|r| constant_id_str(&r.name()).to_string()))
                .or_else(|| {
                    p.optionals().iter().next().and_then(|o| {
                        o.as_optional_parameter_node()
                            .map(|o| constant_id_str(&o.name()).to_string())
                    })
                })
        });
    let body = block.body().map(|b| {
        let location = b.location();
        // Reparse only the macro body, retaining its original byte offsets so
        // a recovered mount diagnostic still points into the defining file.
        let mut source = vec![b' '; location.start_offset()];
        source.extend_from_slice(location.as_slice());
        source
    });
    cx.concerns
        .borrow_mut()
        .insert(name, Concern { param, body, file: file.to_string() });
}

/// `concerns :a, :b, k: v` — run each named concern here, its options
/// bound to the block's parameter. Rails builds a fresh options hash per
/// concern from the trailing keywords.
fn ingest_concerns(
    call: &ruby_prism::CallNode<'_>,
    file: &str,
    parent: Option<&str>,
    cx: &Ctx<'_>,
) -> IngestResult<Option<RouteSpec>> {
    let Some(args) = call.arguments() else { return Ok(None) };
    let mut names = Vec::new();
    let mut options = eval::RVal::Hash(Vec::new());
    for arg in args.arguments().iter() {
        if let Some(name) = symbol_or_string_value(&arg) {
            names.push(name);
        } else if arg.as_keyword_hash_node().is_some() || arg.as_hash_node().is_some() {
            options = eval::value(&arg).unwrap_or(eval::RVal::Hash(Vec::new()));
        }
    }
    let entries = run_concerns(&names, &options, file, parent, cx)?;
    Ok(Some(RouteSpec::Scope {
        path: None,
        module: None,
        as_prefix: None,
        defaults: IndexMap::new(),
        nest: false,
        suppress_helpers: false, mount: false, within: ResourceScope::Nested,
        entries,
    }))
}

/// Replay each named concern's body where it is used, `options` bound to
/// the block's parameter. Shared by `concerns :a, :b` and the
/// `resources :x, concerns: :a` option, which Rails routes through the
/// same `concerns` call inside the resource's scope.
fn run_concerns(
    names: &[String],
    options: &eval::RVal,
    file: &str,
    parent: Option<&str>,
    cx: &Ctx<'_>,
) -> IngestResult<Vec<RouteSpec>> {
    let mut entries = Vec::new();
    for name in names {
        let (param, body, def_file) = {
            let concerns = cx.concerns.borrow();
            let Some(concern) = concerns.get(name) else {
                return Err(IngestError::Unsupported {
                    file: file.into(),
                    message: format!("concerns :{name} — no such concern"),
                });
            };
            (concern.param.clone(), concern.body.clone(), concern.file.clone())
        };
        let Some(body) = body else { continue };
        if cx.active.borrow().iter().any(|k| k == &format!("concern:{name}")) {
            continue;
        }
        let result = super::prism::parse(&body, &def_file);
        let root = result.node();
        let Some(program) = root.as_program_node() else { continue };
        eval::push_frame();
        if let Some(param) = &param {
            eval::bind(param, options.clone());
        }
        cx.active.borrow_mut().push(format!("concern:{name}"));
        let ran = ingest_route_stmts(program.statements().body().iter(), &def_file, parent, cx);
        cx.active.borrow_mut().pop();
        eval::pop_frame();
        entries.extend(ran?);
    }
    Ok(entries)
}

/// The values a route file computes with — the small slice of Ruby a
/// `concern` needs (`options[:prefix] || ""`, `"#{prefix}x"`), evaluated
/// where the DSL reads a name or a path. Anything else is unknown, and
/// an unknown name drops its route exactly as before.
mod eval {
    use std::cell::RefCell;
    use crate::det::HashMap;

    use ruby_prism::Node;

    use crate::ingest::util::{constant_id_str, flatten_statements};

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) enum HashKey {
        Str(String),
        Sym(String),
        Int(i64),
        Bool(bool),
        Nil,
    }

    #[derive(Clone, Debug)]
    pub(super) enum RVal {
        Str(String),
        Sym(String),
        Nil,
        Hash(Vec<(HashKey, RVal)>),
        /// `%w[welcome editor_guide]`, and a local or `.freeze` of one: what a route loop walks.
        List(Vec<RVal>),
        /// `each_with_index`'s index.
        Int(i64),
        Bool(bool),
        /// A regex literal (`slug_format = /[a-z0-9-]+/`), with whether it carries
        /// modifiers (`/i`, `/x`, `/m`) the lowered constraint does not carry.
        Regex { source: String, unsupported_modifiers: bool },
        Unknown,
    }

    thread_local! {
        static FRAMES: RefCell<Vec<HashMap<String, RVal>>> = const { RefCell::new(Vec::new()) };
        /// Per frame, whether it is a loop body's copy of the one below it (`push_inherited_frame`).
        static INHERITED: RefCell<Vec<bool>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn push_frame() {
        FRAMES.with(|f| f.borrow_mut().push(HashMap::default()));
        INHERITED.with(|i| i.borrow_mut().push(false));
    }

    /// A frame that starts as a copy of the enclosing one: a block body
    /// (a literal-Array loop) still sees what its scope bound.
    pub(super) fn push_inherited_frame() {
        FRAMES.with(|f| {
            let mut frames = f.borrow_mut();
            let top = frames.last().cloned().unwrap_or_default();
            frames.push(top);
        });
        INHERITED.with(|i| i.borrow_mut().push(true));
    }

    pub(super) fn pop_frame() {
        let copy = INHERITED.with(|i| i.borrow_mut().pop()).unwrap_or(false);
        FRAMES.with(|f| {
            let mut frames = f.borrow_mut();
            let Some(popped) = frames.pop() else { return };
            // A loop body's assignment to a local its scope already has is the scope's, as in Ruby;
            // one of its own (a new name) ends with the body.
            if copy && let Some(outer) = frames.last_mut() {
                for (name, value) in popped {
                    if let Some(slot) = outer.get_mut(&name) {
                        *slot = value;
                    }
                }
            }
        });
    }

    pub(super) fn bind(name: &str, value: RVal) {
        FRAMES.with(|f| {
            if let Some(top) = f.borrow_mut().last_mut() {
                top.insert(name.to_string(), value);
            }
        });
    }

    /// A call on a local was passed over (`pages << "x"`, `pages.concat(…)`, through an alias too):
    /// no list the frame holds is known any more, so a later loop over one is a gap, not the old list.
    pub(super) fn forget_lists() {
        // Down through the loop bodies' copies to the file's own frame, not the top one alone (a copy is
        // popped after its loop), and no further: an included file's frame is not its caller's.
        let inherited = INHERITED.with(|i| i.borrow().clone());
        FRAMES.with(|f| {
            for (frame, copy) in f.borrow_mut().iter_mut().rev().zip(inherited.iter().rev()) {
                for value in frame.values_mut() {
                    // Not the lists alone: `patterns[:slug] = /…/` changes a Hash a later constraint reads.
                    if matches!(value, RVal::List(_) | RVal::Hash(_)) {
                        *value = RVal::Unknown;
                    }
                }
                if !copy {
                    break;
                }
            }
        });
    }

    pub(super) fn get(name: &str) -> Option<RVal> {
        lookup(name)
    }

    fn lookup(name: &str) -> Option<RVal> {
        FRAMES.with(|f| f.borrow().last().and_then(|top| top.get(name).cloned()))
    }

    fn hash_key(v: &RVal) -> Option<HashKey> {
        match v {
            RVal::Str(s) => Some(HashKey::Str(s.clone())),
            RVal::Sym(s) => Some(HashKey::Sym(s.clone())),
            RVal::Int(i) => Some(HashKey::Int(*i)),
            RVal::Bool(b) => Some(HashKey::Bool(*b)),
            RVal::Nil => Some(HashKey::Nil),
            _ => None,
        }
    }

    fn text(v: &RVal) -> Option<String> {
        match v {
            RVal::Str(s) | RVal::Sym(s) => Some(s.clone()),
            RVal::Nil => Some(String::new()),
            RVal::Int(i) => Some(i.to_string()),
            _ => None,
        }
    }

    /// Evaluate `node`; `None` for anything outside the slice.
    pub(super) fn value(node: &Node<'_>) -> Option<RVal> {
        if let Some(s) = node.as_string_node() {
            return Some(RVal::Str(String::from_utf8_lossy(s.unescaped()).into_owned()));
        }
        if let Some(s) = node.as_symbol_node() {
            return Some(RVal::Sym(String::from_utf8_lossy(s.unescaped()).into_owned()));
        }
        if node.as_nil_node().is_some() {
            return Some(RVal::Nil);
        }
        if let Some(int) = node.as_integer_node() {
            return String::from_utf8_lossy(int.location().as_slice()).replace('_', "").parse().ok().map(RVal::Int);
        }
        if node.as_true_node().is_some() {
            return Some(RVal::Bool(true));
        }
        if node.as_false_node().is_some() {
            return Some(RVal::Bool(false));
        }
        if let Some(re) = node.as_regular_expression_node() {
            return Some(RVal::Regex {
                source: String::from_utf8_lossy(re.content_loc().as_slice()).into_owned(),
                unsupported_modifiers: re.is_ignore_case() || re.is_extended() || re.is_multi_line(),
            });
        }
        if let Some(call) = node.as_call_node()
            && matches!(constant_id_str(&call.name()), "==" | "!=")
            && call.block().is_none()
            && let (Some(recv), Some(args)) = (call.receiver(), call.arguments())
            && let [other] = args.arguments().iter().collect::<Vec<_>>().as_slice()
        {
            let same = match (value(&recv)?, value(other)?) {
                (RVal::Int(a), RVal::Int(b)) => a == b,
                (RVal::Str(a), RVal::Str(b)) | (RVal::Sym(a), RVal::Sym(b)) => a == b,
                (RVal::Nil, RVal::Nil) => true,
                (RVal::Bool(a), RVal::Bool(b)) => a == b,
                _ => return None,
            };
            return Some(RVal::Bool(same == (constant_id_str(&call.name()) == "==")));
        }
        if let Some(array) = node.as_array_node() {
            return array
                .elements()
                .iter()
                .map(|el| (el.as_string_node().is_some() || el.as_symbol_node().is_some()).then(|| value(&el)).flatten())
                .collect::<Option<Vec<_>>>()
                .map(RVal::List);
        }
        if let Some(call) = node.as_call_node()
            && constant_id_str(&call.name()) == "freeze"
            && call.arguments().is_none()
            && call.block().is_none()
            && let Some(recv) = call.receiver()
        {
            return value(&recv);
        }
        if let Some(read) = node.as_local_variable_read_node() {
            return lookup(constant_id_str(&read.name()));
        }
        if node.as_constant_read_node().is_some() || node.as_constant_path_node().is_some() {
            return super::folded_atom(node).and_then(|lit| match lit {
                crate::expr::Literal::Str { value } => Some(RVal::Str(value)),
                crate::expr::Literal::Sym { value } => Some(RVal::Sym(value.as_str().to_string())),
                crate::expr::Literal::Int { value } => Some(RVal::Int(value)),
                crate::expr::Literal::Bool { value } => Some(RVal::Bool(value)),
                crate::expr::Literal::Nil => Some(RVal::Nil),
                _ => None,
            });
        }
        if let Some(interp) = node.as_interpolated_string_node() {
            return interpolate(interp.parts().iter()).map(RVal::Str);
        }
        if let Some(interp) = node.as_interpolated_symbol_node() {
            return interpolate(interp.parts().iter()).map(RVal::Sym);
        }
        if let Some(or) = node.as_or_node() {
            let left = value(&or.left())?;
            return match left {
                RVal::Nil => value(&or.right()),
                other => Some(other),
            };
        }
        if let Some(parens) = node.as_parentheses_node() {
            let body = parens.body()?;
            let stmts = flatten_statements(body);
            return match stmts.as_slice() {
                [only] => value(only),
                _ => None,
            };
        }
        if let Some(call) = node.as_call_node() {
            // Concern bodies are reparsed without the block-parameter
            // declaration, so a bound parameter like `options` parses as a
            // receiverless CallNode. Resolve it through the bound frame.
            if call.receiver().is_none() && call.arguments().is_none() && call.block().is_none() {
                if let Some(bound) = lookup(constant_id_str(&call.name())) {
                    return Some(bound);
                }
            }
            // `options[:key]`
            if constant_id_str(&call.name()) == "[]" {
                let recv = value(&call.receiver()?)?;
                let args = call.arguments()?;
                let key = hash_key(&value(&args.arguments().iter().next()?)?)?;
                return match recv {
                    RVal::Hash(pairs) => Some(
                        pairs
                            .into_iter()
                            .rev()
                            .find(|(k, _)| *k == key)
                            .map(|(_, v)| v)
                            .unwrap_or(RVal::Nil),
                    ),
                    RVal::Nil => Some(RVal::Nil),
                    _ => None,
                };
            }
            return None;
        }
        if let Some(hash) = node.as_keyword_hash_node() {
            return pairs(hash.elements().iter());
        }
        if let Some(hash) = node.as_hash_node() {
            return pairs(hash.elements().iter());
        }
        None
    }

    fn pairs<'pr>(elements: impl Iterator<Item = Node<'pr>>) -> Option<RVal> {
        let mut out = Vec::new();
        for el in elements {
            let assoc = el.as_assoc_node()?;
            let key = hash_key(&value(&assoc.key())?)?;
            out.push((key, value(&assoc.value()).unwrap_or(RVal::Unknown)));
        }
        Some(RVal::Hash(out))
    }

    fn interpolate<'pr>(parts: impl Iterator<Item = Node<'pr>>) -> Option<String> {
        let mut out = String::new();
        for part in parts {
            if let Some(s) = part.as_string_node() {
                out.push_str(&String::from_utf8_lossy(s.unescaped()));
            } else if let Some(embedded) = part.as_embedded_statements_node() {
                let stmts = flatten_statements(embedded.statements()?.as_node());
                let [only] = stmts.as_slice() else { return None };
                out.push_str(&text(&value(only)?)?);
            } else {
                return None;
            }
        }
        Some(out)
    }

    /// Whether `node` is true or false where it is evaluated; `None` when not known here.
    pub(super) fn truth(node: &Node<'_>) -> Option<bool> {
        match value(node)? {
            RVal::Nil | RVal::Bool(false) => Some(false),
            RVal::Unknown => None,
            _ => Some(true),
        }
    }

    /// A string: a literal, or an expression that evaluates to one.
    pub(super) fn string(node: &Node<'_>) -> Option<String> {
        match value(node)? {
            RVal::Str(s) => Some(s),
            _ => None,
        }
    }

    /// A symbol: a literal, or an expression that evaluates to one.
    pub(super) fn symbol(node: &Node<'_>) -> Option<String> {
        match value(node)? {
            RVal::Sym(s) => Some(s),
            _ => None,
        }
    }

    /// A regular expression: a literal, or a local/expression that evaluates to one.
    pub(super) fn regex(node: &Node<'_>) -> Option<(String, bool)> {
        match value(node)? {
            RVal::Regex { source, unsupported_modifiers } => Some((source, unsupported_modifiers)),
            _ => None,
        }
    }
}

/// [`string_value`], plus a string the surrounding concern computed.
fn rstring(node: &Node<'_>) -> Option<String> {
    string_value(node).or_else(|| eval::string(node))
}

/// [`symbol_value`], plus a symbol the surrounding concern computed
/// (`as: :"#{route_prefix}web_pixel_javascript"`).
fn rsymbol(node: &Node<'_>) -> Option<String> {
    symbol_value(node).or_else(|| eval::symbol(node))
}

/// [`symbol_or_string_value`], with the same allowance.
fn rname(node: &Node<'_>) -> Option<String> {
    rsymbol(node).or_else(|| rstring(node))
}

/// Resolve a `draw(:name)` argument against the `config/routes/` file
/// map. `draws` is keyed by the path RELATIVE TO `config/routes/`
/// (without `.rb`), so a subdirectory-nested file's full relative name
/// (`draw('financials/financials_erp_routes')`) matches directly.
/// Falls back to a bare-stem match (the last path segment) when exactly
/// one file under `config/routes/` carries that stem, for backwards
/// compatibility with a `draw(:name)` call that predates any
/// subdirectory nesting; an ambiguous stem (two files share it in
/// different subdirectories) reports not-found rather than guessing.
fn resolve_draw_name<'a>(
    name: &str,
    draws: &'a HashMap<String, (Vec<u8>, String)>,
) -> Option<&'a (Vec<u8>, String)> {
    if let Some(entry) = draws.get(name) {
        return Some(entry);
    }
    let mut matches = draws.iter().filter(|(key, _)| key.rsplit('/').next() == Some(name));
    let first = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(first.1)
}

/// Parse and ingest one `config/routes/<name>.rb` split file's
/// top-level statements as route DSL (no `routes.draw` wrapper — Rails
/// loads it straight into the calling `draw` block's context). Shared
/// by a single named `draw(:name)` (`ingest_draw_route`) and by every
/// file a `Dir.glob(...).each { draw(...) }` mass-draw matches
/// (`ingest_glob_draw_each`) — both hand the same (source, path) pair
/// from the `draws` map to the same parse-and-walk.
fn ingest_routes_file_entries(
    source: &[u8],
    path: &str,
    cx: &Ctx<'_>,
) -> IngestResult<Vec<RouteSpec>> {
    super::sources::register(path, &String::from_utf8_lossy(source));
    let result = super::prism::parse(source, path);
    cx.hash_loops.set(cx.hash_loops.get() && !names_using(source));
    let root = result.node();
    let Some(program) = root.as_program_node() else {
        return Err(IngestError::Parse {
            file: path.to_string(),
            message: "route file is not a program".into(),
        });
    };
    if cx.active.borrow().iter().any(|active| active == path) {
        return Ok(Vec::new());
    }
    cx.active.borrow_mut().push(path.to_string());
    let result = ingest_route_stmts(program.statements().body().iter(), path, None, cx);
    cx.active.borrow_mut().pop();
    result
}

/// Recognize the receiver of a top-level `<recv>.each do |v| draw(...)
/// end` as `Dir.glob(PATTERN[, base: 'config/routes'])` or
/// `Dir[PATTERN]`, and return PATTERN made relative to
/// `config/routes/` — the same coordinate space `draws`' keys live in.
/// `None` for any other receiver shape, or for a `base:`/prefix that
/// doesn't target `config/routes/` (a glob over some other directory is
/// not this idiom; let it fail loud downstream rather than guess).
fn dir_glob_routes_pattern(recv: &Node<'_>) -> Option<String> {
    let call = recv.as_call_node()?;
    let dir_receiver = call.receiver()?;
    let dir_path = constant_path_of(&dir_receiver)?;
    if dir_path.len() != 1 || dir_path[0] != "Dir" {
        return None;
    }
    let method = constant_id_str(&call.name());
    let args = call.arguments()?;
    if method == "glob" {
        let mut pattern: Option<String> = None;
        let mut base: Option<String> = None;
        for arg in args.arguments().iter() {
            if pattern.is_none() {
                if let Some(s) = string_value(&arg) {
                    pattern = Some(s);
                    continue;
                }
            }
            if let Some(kh) = arg.as_keyword_hash_node() {
                for el in kh.elements().iter() {
                    let Some(assoc) = el.as_assoc_node() else { continue };
                    if symbol_value(&assoc.key()).as_deref() == Some("base") {
                        base = string_value(&assoc.value());
                    }
                }
            }
        }
        let pattern = pattern?;
        return match base {
            Some(b) if b.trim_end_matches('/') == "config/routes" => Some(pattern),
            Some(_) => None,
            None => pattern.strip_prefix("config/routes/").map(|s| s.to_string()),
        };
    }
    if method == "[]" {
        let pattern = args.arguments().iter().next().and_then(|a| string_value(&a))?;
        return pattern.strip_prefix("config/routes/").map(|s| s.to_string());
    }
    None
}

/// `Dir.glob(PATTERN, base: 'config/routes').each do |v| draw(...) end`
/// — draw every `config/routes/` file the glob matches, sorted, each
/// riding its own facet-less Scope exactly like a single named
/// `draw(:name)` does. The block's own argument expression (typically
/// `v.sub(/\.rb$/, '')`, stripping the extension `Dir.glob` includes) is
/// NOT evaluated — the glob match against the VFS already gives the
/// exact file set and their `.rb`-stripped names, which is what that
/// expression is written to reproduce. Only the block SHAPE is
/// checked: a single bare `draw(...)` statement, so a block that does
/// anything else is ledgered by name rather than silently trusted to
/// mean the same thing.
fn ingest_glob_draw_each(
    call: &ruby_prism::CallNode<'_>,
    pattern: &str,
    file: &str,
    cx: &Ctx<'_>,
) -> IngestResult<Vec<RouteSpec>> {
    let Some(block) = call.block().and_then(|b| b.as_block_node()) else {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: "unsupported routes DSL: `Dir.glob(...).each` without a block".into(),
        });
    };
    let is_bare_draw = block.body().is_some_and(|body| {
        let stmts = flatten_statements(body);
        stmts.len() == 1
            && stmts[0]
                .as_call_node()
                .is_some_and(|c| c.receiver().is_none() && constant_id_str(&c.name()) == "draw")
    });
    if !is_bare_draw {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: "unsupported routes DSL: `Dir.glob(...).each` block body is not a bare `draw(...)` call".into(),
        });
    }

    let mut matched: Vec<&String> =
        cx.draws.keys().filter(|key| glob_matches(pattern, &format!("{key}.rb"))).collect();
    matched.sort();

    let mut entries = Vec::with_capacity(matched.len());
    for key in matched {
        let (source, path) = &cx.draws[key];
        entries.push(RouteSpec::Scope {
            path: None,
            module: None,
            as_prefix: None,
            defaults: IndexMap::new(),
            nest: false,
            suppress_helpers: false, mount: false, within: ResourceScope::Nested,
            entries: ingest_routes_file_entries(source, path, cx)?,
        });
    }
    Ok(entries)
}

/// Match `candidate` (a `/`-separated relative path) against a glob
/// `pattern` supporting only `*` (any run of non-`/` characters, within
/// one path segment) and `**` (zero or more whole path segments) — the
/// two segment kinds `Dir.glob` actually uses in this idiom. No other
/// glob metacharacter (`?`, `{a,b}`, character classes, …) is
/// recognized.
fn glob_matches(pattern: &str, candidate: &str) -> bool {
    let pat: Vec<&str> = pattern.split('/').collect();
    let cand: Vec<&str> = candidate.split('/').collect();
    glob_match_segments(&pat, &cand)
}

fn glob_match_segments(pat: &[&str], cand: &[&str]) -> bool {
    match pat.first() {
        None => cand.is_empty(),
        Some(&"**") => {
            glob_match_segments(&pat[1..], cand)
                || matches!(cand.split_first(), Some((_, rest)) if glob_match_segments(pat, rest))
        }
        Some(seg) => match cand.split_first() {
            Some((first, rest)) => segment_matches(seg, first) && glob_match_segments(&pat[1..], rest),
            None => false,
        },
    }
}

/// Match one path segment against a single-segment glob pattern whose
/// only metacharacter is `*` (any run of characters — segments are
/// already split on `/`, so it cannot cross a segment boundary).
fn segment_matches(pattern: &str, s: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == s;
    }
    let Some(rest) = s.strip_prefix(parts[0]) else { return false };
    let mut rest = rest;
    for mid in &parts[1..parts.len() - 1] {
        match rest.find(mid) {
            Some(idx) => rest = &rest[idx + mid.len()..],
            None => return false,
        }
    }
    let last = parts[parts.len() - 1];
    rest.len() >= last.len() && rest.ends_with(last)
}

/// Raw regex-pattern source of a `/.../ ` literal value node — the text
/// between the delimiters, verbatim (escapes like `\/` preserved so it
/// drops straight back into a Ruby regex literal), None for non-regex
/// values. Used for `constraints:` param restrictions (#67).
/// The regex source of a constraint written as plain text, which Rails
/// matches exactly and case-sensitively. Only letters, digits, `_` and
/// `-`, which are their own regex source: Rails never matches a String
/// requirement holding a `.` (its router splits segments there), and
/// other punctuation is left to a regex literal.
fn plain_literal_source(text: &str) -> Option<String> {
    (!text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .then(|| text.to_string())
}

fn regex_source(node: &Node<'_>) -> Option<String> {
    let r = node.as_regular_expression_node()?;
    Some(String::from_utf8_lossy(r.content_loc().as_slice()).into_owned())
}

/// `true` when a `constraints:` regex literal carries a modifier
/// (`/i`, `/x`, `/m`) that `regex_source`'s raw-source text can't
/// express on its own. Rails applies the modifier when it matches a
/// request; the segment-pattern compiler `lower::routes` hands the
/// source to (`compile_seg_patterns`) only ever matches
/// case-sensitively, so lowering `/[a-z]+/i`'s source without the
/// modifier would silently accept a different set of paths than Rails
/// does (#857/#1087). Full modifier support is a follow-up.
fn regex_has_unsupported_modifiers(node: &Node<'_>) -> bool {
    node.as_regular_expression_node()
        .is_some_and(|r| r.is_ignore_case() || r.is_extended() || r.is_multi_line())
}

fn ingest_explicit_route(
    call: &ruby_prism::CallNode<'_>,
    method: HttpMethod,
    file: &str,
    parent: Option<&str>,
    cx: &Ctx<'_>,
) -> IngestResult<Option<RouteSpec>> {
    let Some(args_node) = call.arguments() else {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: "verb route without arguments".into(),
        });
    };
    let span = super::util::node_span(&call.as_node(), file);
    let mut path: Option<String> = None;
    let mut to: Option<String> = None;
    let mut to_is_unsupported: Option<&'static str> = None;
    let mut rack_endpoint_source: Option<String> = None;
    let mut redirect_target: Option<(String, u16, bool)> = None;
    let mut as_name: Option<Symbol> = None;
    let mut action_kwarg: Option<String> = None;
    let mut controller_kwarg: Option<String> = None;
    let mut defaults_format: Option<String> = None;
    let mut request_defaults = IndexMap::new();
    // The INLINE spelling of `member do … end` / `collection do … end`.
    // Rails accepts both, and campfire writes `delete :clear, on:
    // :collection`; only the block form was recognized, so the route was
    // nested as `/searches/:search_id/clear` (named `search_clear`)
    // where Rails serves `/searches/clear` (named `clear_searches`).
    let mut on_scope: Option<ResourceScope> = None;
    let mut constraints: IndexMap<Symbol, String> = IndexMap::new();
    let mut route_keys: HashSet<Symbol> = HashSet::default();
    let mut route_defaults: HashSet<Symbol> = HashSet::default();
    let mut bare: IndexMap<Symbol, String> = IndexMap::new();
    let mut action_symbol = false;
    // `get :token, path: "auth-token"`: the URL segment of a symbol verb.
    let mut path_kwarg: Option<String> = None;

    for arg in args_node.arguments().iter() {
        if let Some(s) = rstring(&arg) {
            // Positional string arg — the path: `get "/p", to: "c#a"`.
            if path.is_none() {
                path = Some(s);
            }
        } else if arg.as_interpolated_string_node().is_some() && path.is_none() {
            // Not left pathless: that drew the route at its scope's own path, where forem's
            // `get "/#{ENV.fetch(…)}/:placement_area"` took every `/:username/:slug`.
            return Err(IngestError::Unsupported {
                file: file.into(),
                message: format!("{} route path is not a literal string", format!("{method:?}").to_lowercase()),
            });
        } else if let Some(s) = rsymbol(&arg).filter(|_| path.is_none() && to.is_none()) {
            // Positional SYMBOL arg (literal `:doff` or a Symbol bound by a route loop) —
            // the same shortcut in the other spelling: `member do get :doff end` is identical
            // to `get "doff"` in Rails, and lobsters' hats routes use it exclusively.
            // Guarded on `to.is_none()` so a symbol appearing after a target can't be mistaken for one.
            path = Some(s);
            action_symbol = true;
        } else if let Some(kh) = arg.as_keyword_hash_node() {
            // Two shapes share KeywordHashNode here:
            //   1. Modern kwargs hash: `get "/p", to: "c#a", as: :n` —
            //      path is the prior positional, this hash is all kwargs.
            //   2. Hashrocket-style routing: `get "/p" => "c#a", :as => :n`
            //      — the FIRST entry's key is a String (the path) and
            //      its value is the target string. Subsequent entries
            //      are kwargs (Symbol-keyed).
            for el in kh.elements().iter() {
                let Some(assoc) = el.as_assoc_node() else { continue };
                let key_node = assoc.key();
                let value = &assoc.value();

                // String-keyed entry → path → target pair (hashrocket
                // form). Only consume the first such entry as path.
                if key_node.as_interpolated_string_node().is_some() && path.is_none() && rstring(&key_node).is_none() {
                    return Err(IngestError::Unsupported {
                        file: file.into(),
                        message: format!("{} route path is not a literal string", format!("{method:?}").to_lowercase()),
                    });
                }
                if let Some(key_str) = rstring(&key_node).filter(|_| key_node.as_symbol_node().is_none()) {
                    if path.is_none() {
                        path = Some(key_str);
                        // Rails' `map_match`: a Symbol names the action, a String with no `#` the controller.
                        if let Some(action) = rsymbol(value) {
                            action_kwarg = Some(action);
                        } else if let Some(v) = rstring(value) {
                            if v.contains('#') { to = Some(v) } else { controller_kwarg = Some(v) }
                        } else {
                            // `get "/p" => redirect("/q")` — the
                            // hashrocket spelling of the same literal
                            // redirect the kwarg form takes below.
                            match redirect_literal(value) {
                                Some(r) => redirect_target = Some(r),
                                None => {
                                    to_is_unsupported = Some(unmodeled_endpoint_kind(value));
                                    if let Some(lam) = value.as_lambda_node() {
                                        rack_endpoint_source = rack_lambda_source_if_closed(&lam);
                                    }
                                }
                            }
                        }
                        continue;
                    }
                }

                // Symbol-keyed entry → standard kwarg.
                let Some(key_sym) = symbol_value(&key_node) else { continue };
                match key_sym.as_str() {
                    "to" => {
                        if let Some(v) = rstring(value) {
                            to = Some(v);
                        } else if let Some(r) = redirect_literal(value) {
                            redirect_target = Some(r);
                        } else {
                            // A redirect this subset cannot serve (a block
                            // whose value is not a string, or an options
                            // form that rebuilds the host): its helper is
                            // kept, its dispatch refused below.
                            to_is_unsupported = Some(unmodeled_endpoint_kind(value));
                            if let Some(lam) = value.as_lambda_node() {
                                rack_endpoint_source = rack_lambda_source_if_closed(&lam);
                            }
                        }
                    }
                    // `:as` accepts either a symbol (`as: :user`) or a
                    // string (`:as => "user"`); lobsters uses the string
                    // form throughout. Without the string fallback the name
                    // was dropped and the helper fell back to the action
                    // name (`show_path` for `user_path`), leaving every
                    // `user_path`/`tag_path`/… call unresolved.
                    "as" => {
                        as_name = rsymbol(value)
                            .map(Symbol::from)
                            .or_else(|| rstring(value).map(Symbol::from))
                            // `as: nil` / `as: false`: Rails names the route
                            // nothing at all. The empty name carries that.
                            .or_else(|| {
                                (value.as_nil_node().is_some() || value.as_false_node().is_some())
                                    .then(|| Symbol::from(""))
                            });
                    }
                    "on" => {
                        on_scope = match symbol_value(value).as_deref() {
                            Some("member") => Some(ResourceScope::Member),
                            Some("collection") => Some(ResourceScope::Collection),
                            Some("new") => Some(ResourceScope::New),
                            _ => None,
                        };
                    }
                    // `post "suggest", :action => "submit_suggestions"` —
                    // the action override for a resource-scoped shortcut.
                    "action" => action_kwarg = rname(value),
                    "path" => path_kwarg = rstring(value),
                    // `match :graphql, controller: "one/graphql", action:
                    // :query, via: :post` — the target spelled as two
                    // options where `to: "one/graphql#query"` is one.
                    "controller" => controller_kwarg = rname(value),
                    // `via:` picks the verbs of a `match`; read by
                    // `expand_match_via` once the entry is built. Other
                    // string-value options become routing constraints.
                    "via" => {}
                    "defaults" => {
                        if let Some(defaults) = value.as_hash_node() {
                            for entry in defaults.elements().iter() {
                                if let Some(pair) = entry.as_assoc_node() && let Some(key) = symbol_value(&pair.key()) {
                                    if key == "format" { defaults_format = rname(&pair.value()); }
                                    else if let Some(value) = route_default_literal(&pair.value()) {
                                        request_defaults.insert(Symbol::from(key), (value, super::util::node_span(&entry, file)));
                                    }
                                }
                            }
                        }
                    }
                    // `constraints: { id: /\d+/, tag: /[^,.\/]+/ }` —
                    // per-param regex restrictions (#67). Shared
                    // fail-closed reader with `resources`/`resource`
                    // and the `constraints(...) do` block form (#1087).
                    "constraints" => {
                        if let Some(h) = value.as_hash_node() {
                            let ctx = format!(
                                "route {:?}",
                                path.as_deref().unwrap_or("?")
                            );
                            constraints.extend(read_param_regex_constraints(
                                h.elements().iter(),
                                file,
                                &ctx,
                            )?);
                        }
                    }
                    // `format: "rss"` is a requirement and the forced
                    // format both (`/rss.json` is a 404, `/rss` answers
                    // rss); `format: false` refuses any extension;
                    // `format: :json` does neither in Rails, so it stays
                    // as ignored as before.
                    "format" => {
                        if let Some(v) = string_value(value) {
                            let Some(src) = plain_literal_source(&v) else {
                                return Err(IngestError::Unsupported {
                                    file: file.into(),
                                    message: format!("route {:?} format: {v:?} is not a plain format name", path.as_deref().unwrap_or("?")),
                                });
                            };
                            constraints.insert(Symbol::from(crate::dialect::FORMAT_REQUIREMENT), src);
                            constraints.insert(Symbol::from(crate::dialect::FORMAT_DISABLED), "false".to_string());
                            constraints.insert(Symbol::from("format"), v);
                        } else if let Some(b) = bool_value(value) {
                            if b {
                                return Err(IngestError::Unsupported {
                                    file: file.into(),
                                    message: format!(
                                        "route {:?} format: true (an extension the request must carry) is not modeled",
                                        path.as_deref().unwrap_or("?")
                                    ),
                                });
                            }
                            constraints.insert(Symbol::from(crate::dialect::FORMAT_DISABLED), "true".to_string());
                            constraints.insert(Symbol::from(crate::lower::routes::FORMAT_OPTION_GIVEN), String::new());
                        } else if value.as_nil_node().is_none() {
                            // Not nil: Rails' `map_match` takes the scope's format for a nil one as for an absent one.
                            // Any other supported explicit `format:` (e.g. `:json`, `/json/`) re-enables format over an enclosing `format: false`.
                            constraints.insert(Symbol::from(crate::dialect::FORMAT_DISABLED), "false".to_string());
                            constraints.insert(Symbol::from(crate::lower::routes::FORMAT_OPTION_GIVEN), String::new());
                        }
                    }
                    // `get "login" => "static#show", :id => "login"`: Rails' `normalize_defaults` takes every option that is not a Regexp as a default.
                    other if !route_reserved_option(other) && let Some(literal) = route_default_literal(value) => {
                        route_defaults.insert(Symbol::from(other));
                        request_defaults.insert(Symbol::from(other), (literal, super::util::node_span(&el, file)));
                    }
                    other if value.as_regular_expression_node().is_some() && !route_reserved_option(other) && !asks_request(other) => {
                        let sym = Symbol::from(other);
                        route_keys.insert(sym.clone());
                        if let Some(rx) = read_param_regex_constraints(std::iter::once(el), file, &format!("route {:?}", path.as_deref().unwrap_or("?")))?.shift_remove(&sym) {
                            bare.insert(sym, rx);
                        }
                    }
                    other => {
                        if value.as_regular_expression_node().is_some() || !route_reserved_option(other) { route_keys.insert(Symbol::from(other)); }
                        if let Some(v) = string_value(value) { constraints.insert(Symbol::from(other), v); }
                    }
                }
            }
        }
    }

    if let Some(format) = defaults_format {
        constraints.insert(Symbol::from("format"), format);
    }

    // A symbol verb with `path:` keeps the symbol as its action and name
    // (`post :render_x, path: "x"` is `render_x`) and takes the option as
    // its URL segment; a string verb ignores the option, as Rails does.
    // Not `as:` a canonical action's symbol: Rails names the route by it as it names a bare symbol verb, so on a member or collection it adds nothing (devise's `post :create, path: "sign_in"` is `user_session`).
    if let (true, Some(segment), Some(symbol)) = (action_symbol, path_kwarg, path.clone()) {
        action_kwarg = action_kwarg.or_else(|| Some(symbol.replace('-', "_")));
        path = Some(format!("/{}", segment.trim_start_matches('/')));
        let targeted = to.is_some() || redirect_target.is_some() || to_is_unsupported.is_some();
        if targeted || action_kwarg.as_deref() != Some(symbol.replace('-', "_").as_str()) || !matches!(symbol.as_str(), "index" | "create" | "new" | "show" | "update" | "destroy") {
            as_name = as_name.or_else(|| Some(Symbol::from(symbol.replace('-', "_").as_str())));
            action_symbol = false;
        }
    }

    // `scope controller: :x do get :y end` — the scope's controller is the
    // default for a verb that names no target of its own.
    if to.is_none() && controller_kwarg.is_none() {
        controller_kwarg = cx.scope_controller.borrow().clone();
    }
    // The route's own `constraints:` over what it writes bare.
    for (key, rx) in bare {
        constraints.entry(key).or_insert(rx);
    }
    if matches!(constant_id_str(&call.name()), "get" | "post" | "put" | "patch" | "delete" | "match") { constraints = cx.apply_scope_constraints(constraints, &route_keys, &route_defaults); }

    if let Some((location, status, keep_query)) = redirect_target {
        // Served by a synthesized action rather than dropped: the app
        // gets the 301 it asked for, and no emitter learns a new route
        // kind for it.
        let path = path.clone().unwrap_or_else(|| "/".to_string());
        let action = if keep_query {
            redirect_sink::push_keeping_query(&path, location, status)
        } else {
            redirect_sink::push(&path, location, status)
        };
        return Ok(Some(RouteSpec::Explicit { span, defaults: request_defaults,
            method,
            path,
            controller: ClassId(Symbol::from(REDIRECT_CONTROLLER)),
            action,
            as_name,
            constraints,
            // `on: :member` / `on: :collection` still decide the path.
            // Nested is the default a bare verb inside `resources` gets.
            scope: on_scope.unwrap_or(ResourceScope::Nested),
            action_symbol,
        }));
    }
    if let Some(kind) = to_is_unsupported {
        // Not dispatched, but Rails still names the route: keep it as an
        // unmodeled-endpoint route so its URL helper exists, and record the
        // gap by name (a drop nobody can see is how #82's `root to:
        // redirect(...)` went unnoticed). A route without a path has no
        // helper to keep and stays dropped, with the same ledger line.
        // The located diagnostic is the route call's; a path-less route
        // has no helper to keep and is only recorded.
        if path.is_none() {
            super::survey::record(&IngestError::Unsupported {
                file: file.into(),
                message: format!("route dropped: a {kind} with no path"),
            });
        }
        let Some(path) = path else { return Ok(None) };
        refuse_unmodeled_endpoint(call, file, cx, &method, &path, kind);
        if let Some(src) = rack_endpoint_source {
            constraints.insert(Symbol::from(crate::dialect::RACK_ENDPOINT_SOURCE), src);
        }
        return Ok(Some(RouteSpec::Explicit { span, defaults: request_defaults,
            method,
            path,
            controller: ClassId(Symbol::from(UNMODELED_ENDPOINT_CONTROLLER)),
            action: Symbol::from(kind),
            as_name,
            constraints,
            scope: on_scope.unwrap_or(ResourceScope::Nested),
            action_symbol: false,
        }));
    }

    let (controller, action) = match to.as_deref().and_then(|s| s.split_once('#')) {
        Some((c, a)) => (c.to_string(), a.to_string()),
        None if controller_kwarg.is_some() => {
            // `controller:` names the class and `action:` the method;
            // without an `action:` Rails takes the path's last segment.
            let Some(p) = path.as_deref() else { return Ok(None) };
            let stem = p.trim_matches('/').rsplit('/').next().unwrap_or("").replace('-', "_");
            let action = action_kwarg.or((!stem.is_empty()).then_some(stem));
            let Some(action) = action else { return Ok(None) };
            (controller_kwarg.unwrap_or_default(), action)
        }
        None => {
            // No `to:` and no hashrocket target — a resource-scoped
            // shortcut (`get "suggest"` / `post "suggest", :action =>
            // "submit_suggestions"` inside `resources :stories do`).
            // Controller comes from the enclosing resources block; the
            // action is the `:action` kwarg, else the path stem. The
            // flattener nests the path under `/:<parent>_id` and names
            // the helper `<singular>_<stem>` (`story_suggest_path`).
            // Outside a resources block there's nothing to infer from
            // (a rare typo shape) — keep the silent drop.
            let Some(parent) = parent else {
                // Outside a resource, Rails reads the target off the path:
                // `get "token"` in `namespace :reportify` is
                // `reportify#token` (the scope's module is the controller),
                // and `get "orders/show"` is the shorthand `orders#show`.
                let Some(p) = path.clone() else { return Ok(None) };
                let bare = p.strip_suffix("(.:format)").unwrap_or(&p);
                let word = |s: &str| {
                    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                };
                let tr = |s: &str| s.replace('-', "_");
                let shorthand = bare.trim_start_matches('/');
                let (controller, action) = match shorthand.rsplit_once('/') {
                    Some((controller, action))
                        if word(action)
                            && controller.split('/').all(word)
                            && action_kwarg.is_none() =>
                    {
                        (controller_class_name(&tr(controller)), tr(action))
                    }
                    _ => {
                        let action = match action_kwarg {
                            Some(action) => action,
                            None if word(shorthand) => tr(shorthand),
                            None => return Ok(None),
                        };
                        (MODULE_CONTROLLER.to_string(), action)
                    }
                };
                return Ok(Some(RouteSpec::Explicit { span, defaults: request_defaults,
                    method,
                    path: p,
                    controller: ClassId(Symbol::from(controller)),
                    action: Symbol::from(action),
                    as_name,
                    constraints,
                    scope: on_scope.unwrap_or(ResourceScope::Nested),
                    action_symbol: action_symbol,
                }));
            };
            let Some(p) = path.as_deref() else {
                return Ok(None);
            };
            // An explicit `action:` names the target outright, so the
            // path may be any shape (`get "attachment_url/:key", action:
            // :attachment_url` in a `member` block).
            if let Some(action) = action_kwarg {
                (parent.to_string(), action)
            } else {
                let stem = p.trim_matches('/').to_string();
                if stem.is_empty() || stem.contains('/') || stem.contains(':') {
                    return Ok(None);
                }
                // As written, leading slash or not: Rails takes `get "show"`
                // on a member for the resource's own `show`, and `get
                // "/show"` for a new action beside it (`show_note`).
                path = Some(if p.starts_with('/') { format!("/{stem}") } else { stem.clone() });
                (parent.to_string(), stem.replace('-', "_"))
            }
        }
    };

    Ok(Some(RouteSpec::Explicit { span, defaults: request_defaults,
        method,
        path: path.unwrap_or_default(),
        controller: ClassId(Symbol::from(controller_class_name(&controller))),
        action: Symbol::from(action),
        as_name,
        constraints,
        // The inline `on:` kwarg wins; otherwise Nested is the default
        // and a `member do`/`collection do` wrapper (handled in
        // `ingest_route_body`) overwrites it on the returned entry.
        scope: on_scope.unwrap_or(ResourceScope::Nested),
        action_symbol,
    }))
}

/// Return the source text of an inline Rack lambda endpoint only when it has
/// no free local-variable reads capturing enclosing `routes.rb` bindings
/// (which are unavailable inside `RouteTable.rack_endpoint`).
fn rack_lambda_source_if_closed(lam: &ruby_prism::LambdaNode<'_>) -> Option<String> {
    struct Checker {
        bound: Vec<String>,
        has_free: bool,
    }
    impl<'pr> ruby_prism::Visit<'pr> for Checker {
        fn visit_local_variable_write_node(&mut self, node: &ruby_prism::LocalVariableWriteNode<'pr>) {
            ruby_prism::visit_local_variable_write_node(self, node);
            let name = constant_id_str(&node.name()).to_string();
            if !self.bound.contains(&name) {
                self.bound.push(name);
            }
        }
        fn visit_block_node(&mut self, node: &ruby_prism::BlockNode<'pr>) {
            let mark = self.bound.len();
            for local in &node.locals() {
                let name = constant_id_str(&local).to_string();
                if !self.bound.contains(&name) {
                    self.bound.push(name);
                }
            }
            ruby_prism::visit_block_node(self, node);
            self.bound.truncate(mark);
        }
        fn visit_lambda_node(&mut self, node: &ruby_prism::LambdaNode<'pr>) {
            let mark = self.bound.len();
            for local in &node.locals() {
                let name = constant_id_str(&local).to_string();
                if !self.bound.contains(&name) {
                    self.bound.push(name);
                }
            }
            ruby_prism::visit_lambda_node(self, node);
            self.bound.truncate(mark);
        }
        fn visit_local_variable_read_node(&mut self, node: &ruby_prism::LocalVariableReadNode<'pr>) {
            let name = constant_id_str(&node.name());
            if !self.bound.iter().any(|b| b == name) {
                self.has_free = true;
            }
        }
    }
    let mut checker = Checker { bound: Vec::new(), has_free: false };
    for local in &lam.locals() {
        let name = constant_id_str(&local).to_string();
        if !checker.bound.contains(&name) {
            checker.bound.push(name);
        }
    }
    if let Some(parameters) = lam.parameters() {
        ruby_prism::Visit::visit(&mut checker, &parameters);
    }
    if let Some(body) = lam.body() {
        ruby_prism::Visit::visit(&mut checker, &body);
    }
    if checker.has_free {
        return None;
    }
    std::str::from_utf8(lam.location().as_slice()).ok().map(str::to_string)
}

fn ingest_root_route(
    call: &ruby_prism::CallNode<'_>,
    file: &str,
    cx: &Ctx<'_>,
) -> IngestResult<Option<RouteSpec>> {
    // Two forms:
    //   1. `root "c#a"` — single positional string arg.
    //   2. `root to: "c#a", as: "root"` — kwargs hash (modern or
    //      hashrocket `:to =>` style; both produce KeywordHashNode).
    // Any non-string `to:` (`root to: redirect("/scan")`, a lambda) is
    // the same drop as an explicit verb's `to: redirect(...)`: the
    // route is not modeled, so it is skipped with a ledger line. It
    // used to come back as a Root with an EMPTY target, which the
    // flattener turned into `Route.new("GET", "/", :, :index)` — the
    // one file in the tree that failed `ruby -c`, and the entry point
    // (#82).
    let span = super::util::node_span(&call.as_node(), file);
    let mut target: Option<String> = None;
    let mut redirect_target: Option<(String, u16, bool)> = None;
    let mut unmodeled: Option<&'static str> = None;
    let mut rack_endpoint_source: Option<String> = None;
    let mut action_kwarg: Option<String> = None;
    let mut controller_kwarg: Option<String> = None;
    let mut as_name: Option<Symbol> = None;
    let mut constraints: IndexMap<Symbol, String> = IndexMap::new();
    let mut format_disabled: Option<&str> = None;
    if let Some(args_node) = call.arguments() {
        for arg in args_node.arguments().iter() {
            if let Some(s) = rstring(&arg) {
                if target.is_none() {
                    target = Some(s);
                }
            } else if let Some(kh) = arg.as_keyword_hash_node() {
                for el in kh.elements().iter() {
                    let Some(assoc) = el.as_assoc_node() else { continue };
                    let Some(key_sym) = symbol_value(&assoc.key()) else { continue };
                    match key_sym.as_str() {
                        "to" => {
                            if let Some(v) = rstring(&assoc.value()) {
                                target = Some(v);
                            } else if let Some(r) = redirect_literal(&assoc.value()) {
                                redirect_target = Some(r);
                            } else {
                                unmodeled = Some(unmodeled_endpoint_kind(&assoc.value()));
                                if let Some(lam) = assoc.value().as_lambda_node() {
                                    rack_endpoint_source = rack_lambda_source_if_closed(&lam);
                                }
                            }
                        }
                        // `root action: "index", via: "get"` inside a
                        // `scope controller: …`: the scope names the class.
                        "action" => action_kwarg = rname(&assoc.value()),
                        "controller" => controller_kwarg = rname(&assoc.value()),
                        "as" => {
                            as_name = symbol_or_string_value(&assoc.value())
                                .map(|s| Symbol::from(s.as_str()));
                        }
                        "constraints" => {
                            if let Some(h) = assoc.value().as_hash_node() {
                                constraints.extend(read_param_regex_constraints(
                                    h.elements().iter(),
                                    file,
                                    "root",
                                )?);
                            }
                        }
                        "format" => {
                            let v = assoc.value();
                            if v.as_false_node().is_some() {
                                format_disabled = Some("true");
                            } else if v.as_true_node().is_some() || v.as_regular_expression_node().is_some() {
                                format_disabled = Some("false");
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    constraints = cx.apply_scope_constraints(constraints, &HashSet::default(), &HashSet::default());
    if let Some(disabled) = format_disabled {
        constraints.insert(
            Symbol::from(crate::dialect::FORMAT_DISABLED),
            disabled.to_string(),
        );
    }
    if let Some(redirect) = redirect_target {
        // `root to: redirect("/scan")` — served by a synthesized action
        // rather than dropped, so the emitted app answers `/` the way
        // Rails does (#82 recorded the drop; this lowers it).
        let (location, status, keep_query) = redirect;
        let action = if keep_query {
            redirect_sink::push_keeping_query("/", location, status)
        } else {
            redirect_sink::push("/", location, status)
        };
        return Ok(Some(RouteSpec::Explicit { span, defaults: IndexMap::new(),
            method: HttpMethod::Get,
            path: "/".to_string(),
            controller: ClassId(Symbol::from(REDIRECT_CONTROLLER)),
            action,
            as_name: Some(as_name.unwrap_or_else(|| Symbol::from("root"))),
            constraints,
            scope: ResourceScope::default(),
            action_symbol: false,
        }));
    }
    if target.is_none() && unmodeled.is_none() {
        let controller = controller_kwarg.or_else(|| cx.scope_controller.borrow().clone());
        match (action_kwarg, controller) {
            (Some(action), Some(controller)) => target = Some(format!("{controller}#{action}")),
            // `namespace :search do root action: "new", via: "get" end`:
            // no controller of its own, so Rails takes the scope's module
            // (`search#new`), as for a bare verb.
            (Some(action), None) => {
                return Ok(Some(RouteSpec::Explicit { span, defaults: IndexMap::new(),
                    method: HttpMethod::Get,
                    path: "/".to_string(),
                    controller: ClassId(Symbol::from(MODULE_CONTROLLER)),
                    action: Symbol::from(action),
                    as_name: Some(as_name.unwrap_or_else(|| Symbol::from("root"))),
                    constraints,
                    scope: ResourceScope::default(),
                    action_symbol: false,
                }));
            }
            _ => {}
        }
    }
    if let Some(kind) = unmodeled {
        // `root to: ->(env) { … }`: no controller action to dispatch, but
        // Rails still names it `root`, so the helper is kept (see
        // [`UNMODELED_ENDPOINT_CONTROLLER`]).
        refuse_unmodeled_endpoint(call, file, cx, &HttpMethod::Get, "/", kind);
        if let Some(src) = rack_endpoint_source {
            constraints.insert(Symbol::from(crate::dialect::RACK_ENDPOINT_SOURCE), src);
        }
        return Ok(Some(RouteSpec::Explicit { span, defaults: IndexMap::new(),
            method: HttpMethod::Get,
            path: "/".to_string(),
            controller: ClassId(Symbol::from(UNMODELED_ENDPOINT_CONTROLLER)),
            action: Symbol::from(kind),
            as_name: Some(as_name.unwrap_or_else(|| Symbol::from("root"))),
            constraints,
            scope: ResourceScope::default(),
            action_symbol: false,
        }));
    }
    match target {
        Some(target) if !target.is_empty() => Ok(Some(RouteSpec::Root {
            target,
            as_name,
            constraints,
            span,
        })),
        // Same contract as `mount` and the explicit verbs' redirect
        // drop: not an error, but never silent.
        _ => {
            super::survey::record(&IngestError::Unsupported {
                file: file.into(),
                message: "route dropped: `root` with a non-string target \
                          (`to: redirect(...)` is not modeled)"
                    .into(),
            });
            Ok(None)
        }
    }
}

/// `resources :a, :b, only: :index do … end` draws each name, with the options and the block.
fn ingest_each_resource(call: &ruby_prism::CallNode<'_>, file: &str, cx: &Ctx<'_>, singular: bool) -> IngestResult<RouteSpec> {
    let names = call.arguments().map_or(0, |args| args.arguments().iter().take_while(|arg| arg.as_keyword_hash_node().is_none()).count());
    if names < 2 {
        return ingest_resources_route(call, file, cx, singular, 0);
    }
    Ok(RouteSpec::Scope {
        path: None,
        module: None,
        as_prefix: None,
        defaults: IndexMap::new(),
        nest: false,
        suppress_helpers: false, mount: false,
        within: ResourceScope::Nested,
        entries: (0..names).map(|nth| ingest_resources_route(call, file, cx, singular, nth)).collect::<IngestResult<_>>()?,
    })
}

fn ingest_resources_route(
    call: &ruby_prism::CallNode<'_>,
    file: &str,
    cx: &Ctx<'_>,
    singular: bool,
    nth: usize,
) -> IngestResult<RouteSpec> {
    let Some(args_node) = call.arguments() else {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: "resources call without a name".into(),
        });
    };
    let all_args = args_node.arguments();
    let first = all_args.iter().nth(nth).ok_or_else(|| IngestError::Unsupported {
        file: file.into(),
        message: "resources call without a name".into(),
    })?;
    // `resources "tours"` is `resources :tours` — Rails `to_sym`s the
    // name (#85).
    let name_str = rname(&first).ok_or_else(|| IngestError::Unsupported {
        file: file.into(),
        message: "resources name must be a symbol or string".into(),
    })?;
    let name = Symbol::from(name_str.as_str());

    let mut only: Vec<Symbol> = Vec::new();
    let mut except: Vec<Symbol> = Vec::new();
    let mut as_name: Option<Symbol> = None;
    let mut controller: Option<String> = None;
    let mut to_action: Option<Symbol> = None;
    let mut module: Option<String> = None;
    let mut param: Option<Symbol> = None;
    let mut path: Option<String> = None;
    let mut concern_names: Vec<String> = Vec::new();
    let mut only_none = false;
    // `constraints: { id: /.../ }` — read the same way
    // `ingest_explicit_route` reads it (#857), so a member/nested route
    // this resource generates carries the same per-param regex Rails
    // applies to every route with that segment. Merged into `nested`
    // and into this node's own `constraints` field below, once the
    // block body has been ingested.
    let mut constraints: IndexMap<Symbol, String> = IndexMap::new();
    let mut format_disabled: Option<&str> = None;
    let mut required_formats: Option<String> = None;
    let mut path_names: IndexMap<Symbol, String> = cx.path_names.borrow().clone();
    let mut shallow: Option<bool> = None;
    let mut keys: HashSet<Symbol> = HashSet::default();
    let mut bare: IndexMap<Symbol, String> = IndexMap::new();
    let mut filtered = false;
    let mut asks_both: Option<Symbol> = None;
    for arg in all_args.iter() {
        let Some(kh) = arg.as_keyword_hash_node() else { continue };
        for el in kh.elements().iter() {
            let Some(assoc) = el.as_assoc_node() else { continue };
            let Some(key) = symbol_value(&assoc.key()) else { continue };
            let value = assoc.value();
            match key.as_str() {
                // An `only:`/`except:` that is written but does not
                // parse to a literal list (a constant, a method call)
                // must NOT come back empty: the expander reads an
                // empty `only` as "all seven actions", which is the
                // opposite of what a restriction means (#85).
                "only" | "except" => {
                    filtered = true;
                    let list = symbol_list_value(&value);
                    let empty_literal =
                        value.as_array_node().is_some_and(|a| a.elements().iter().next().is_none());
                    // `resources :users, only: [] do … end` is how an app
                    // nests routes under a parent with no routes of its
                    // own. The expander reads an empty `only` as "all
                    // seven", so an empty literal becomes an `except:` of
                    // every action. `except: []` restricts nothing. Ruby
                    // keeps the last of duplicate keys, so each `only:` or
                    // `except:` replaces the earlier value of the same key.
                    if empty_literal {
                        if key.as_str() == "only" {
                            only_none = true;
                        } else {
                            except.clear();
                        }
                        continue;
                    }
                    if list.is_empty() {
                        return Err(IngestError::Unsupported {
                            file: file.into(),
                            message: format!(
                                "resources :{name_str} `{key}:` is not a literal list of actions"
                            ),
                        });
                    }
                    if key.as_str() == "only" {
                        only = list;
                        only_none = false;
                    } else {
                        except = list;
                    }
                }
                // `as:` renames the HELPERS, not the path — lobsters'
                // `namespace :mod { resources :mails, as: "mod_mails" }`
                // is `/mod/mails` served by `mod_mod_mails_path`. Dropping
                // it named those helpers `mod_mails_path`, which both
                // missed every call site and collided with the top-level
                // `resources :mod_mails`.
                "as" => as_name = rname(&value).map(|s| Symbol::from(s.as_str())),
                // `controller:` moves the CLASS and nothing else — the
                // path still comes from the resource name and so do the
                // helpers. campfire's bot API is `resources :messages,
                // controller: "messages/by_bots"`, and dropping this
                // pointed five routes at `MessagesController`, which
                // answers them with the human HTML flow.
                "controller" => controller = rname(&value),
                "to" => {
                    let target = rstring(&value).and_then(|to| to.split_once('#').map(|(c, a)| (c.to_string(), a.to_string())));
                    let Some((to_controller, action)) = target else {
                        return Err(IngestError::Unsupported {
                            file: file.into(),
                            message: format!("resources :{name_str} `to:` is not a literal \"controller#action\""),
                        });
                    };
                    controller = Some(to_controller);
                    to_action = Some(Symbol::from(action));
                }
                "module" => {
                    module = Some(rname(&value).ok_or_else(|| IngestError::Unsupported {
                        file: file.into(),
                        message: format!("resources :{name_str} `module:` is not a literal string or symbol"),
                    })?);
                }
                // `param: :task_id` renames the MEMBER SEGMENT: the
                // path binds `:task_id` and the controller reads
                // `params[:task_id]`. Dropped, the path bound `:id`
                // and the lowered action read nil (#84).
                "param" => {
                    param = rname(&value).map(|s| Symbol::from(s.as_str()));
                    if let Some(name) = param.as_ref().filter(|p| crate::lower::route_guards::REQUEST_KEYS.contains(&p.as_str())) {
                        asks_both = Some(name.clone());
                    }
                }
                // `path: "components"` renames the URL SEGMENT and nothing
                // else (`/components`, still `parts_path` and
                // `PartsController`). Rails strips the slashes, so
                // `path: "/components"` is the same segment.
                "path" => {
                    let Some(raw) = rname(&value) else {
                        return Err(IngestError::Unsupported {
                            file: file.into(),
                            message: format!(
                                "resources :{name_str} `path:` is not a literal string or symbol"
                            ),
                        });
                    };
                    // A glob or an optional group adds a variant the flattener does not
                    // expand for a resource; a plain `:name` segment is a param of each route.
                    if raw.contains(['*', '(']) {
                        return Err(IngestError::Unsupported {
                            file: file.into(),
                            message: format!(
                                "resources :{name_str} `path: {raw:?}` has a glob or optional segment"
                            ),
                        });
                    }
                    // `path: ""` / `path: "/"` mounts the resource at its
                    // scope's root (`GET /` is `index`, `/:id` is
                    // `show`, a collection route `/ping`): an empty
                    // segment, which the flattener leaves out of the
                    // path. The helpers still come from the name.
                    let segment = raw.trim_matches('/');
                    path = Some(segment.to_string());
                }
                // `concerns: :c` / `concerns: [:a, :b]` replays those
                // concerns inside the resource's scope, after its block.
                "concerns" => {
                    concern_names = match value.as_array_node() {
                        Some(a) => a.elements().iter().filter_map(|e| rname(&e)).collect(),
                        None => rname(&value).into_iter().collect(),
                    };
                }
                // `constraints: { id: /[A-Z]{2}\d+/ }` — per-param regex
                // restriction (#857). Shared fail-closed reader with
                // the explicit-route kwarg and the block form (#1087).
                "constraints" => {
                    if let Some(h) = value.as_hash_node() {
                        let ctx = format!("resources :{name_str}");
                        constraints.extend(read_param_regex_constraints(
                            h.elements().iter(),
                            file,
                            &ctx,
                        )?);
                    }
                }
                "format" => {
                    if value.as_false_node().is_some() {
                        format_disabled = Some("true");
                    } else if value.as_true_node().is_some() || value.as_regular_expression_node().is_some() {
                        format_disabled = Some("false");
                        required_formats = regex_source(&value).filter(|src| src.split('|').all(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_alphanumeric())));
                    }
                }
                // `path_names: { new: "sign_up" }` renames the segment of an action, the block's own (`get :cancel`) among them.
                "path_names" => {
                    let Some(h) = value.as_hash_node() else {
                        return Err(IngestError::Unsupported { file: file.into(), message: format!("resources :{name_str} `path_names:` is not a literal Hash") });
                    };
                    for element in h.elements().iter() {
                        let pair = element.as_assoc_node().and_then(|a| Some((symbol_or_string_value(&a.key())?, symbol_or_string_value(&a.value())?)));
                        let Some((action, named)) = pair else {
                            return Err(IngestError::Unsupported { file: file.into(), message: format!("resources :{name_str} `path_names:` entry is not a literal name") });
                        };
                        path_names.insert(Symbol::from(action.as_str()), named.trim_matches('/').to_string());
                    }
                }
                "shallow" => {
                    shallow = match bool_value(&value) {
                        Some(on) => Some(on),
                        None if value.as_nil_node().is_some() => None,
                        None => return Err(IngestError::Unsupported { file: file.into(), message: format!("resources :{name_str} `shallow:` is not a literal `true` or `false`") }),
                    }
                }
                "shallow_path" | "shallow_prefix" => cx.shallow_options.borrow_mut().push(super::util::node_span(&el, file)),
                // Rails takes an option that is no resource option for one of the scope around it, where a Regexp is a
                // requirement.
                other if value.as_regular_expression_node().is_some() => {
                    keys.insert(Symbol::from(other));
                    bare.extend(read_param_regex_constraints(std::iter::once(el), file, &format!("resources :{name_str}"))?);
                }
                _ => {}
            }
        }
    }

    constraints.extend(bare);
    // Rails asks the request for it on the routes without the member segment.
    if asks_both.is_some_and(|name| constraints.contains_key(&name)) {
        route_refusal(&call.as_node(), file, cx, "route constraint", "its key is both the resource's `param:` and a request attribute: the collection's routes do not ask the request for it");
    }
    constraints = cx.apply_scope_constraints(constraints, &keys, &HashSet::default());
    // `except: []` takes the resource out of a scope's `only:`: it draws every action, whatever is around it.
    if filtered && !only_none && only.is_empty() && except.is_empty() {
        only = ALL_RESOURCE_ACTIONS.iter().copied().map(Symbol::from).collect();
    }
    // `id: /.+?/, format: /json|xml/`: the lazy id stops at one of the formats asked for, and at no other extension.
    if let Some(formats) = required_formats {
        let id = param.clone().unwrap_or_else(|| Symbol::from("id"));
        if let Some(rx) = constraints.get_mut(&id).filter(|rx| rx.as_str() == ".+?") {
            *rx = format!(".+?(?={}|/|$)", formats.split('|').map(|f| format!("\\.{f}")).collect::<Vec<_>>().join("|"));
        }
    }
    if let Some(disabled) = format_disabled {
        constraints.insert(
            Symbol::from(crate::dialect::FORMAT_DISABLED),
            disabled.to_string(),
        );
    }

    if only_none {
        only.clear();
        except = ALL_RESOURCE_ACTIONS.iter().copied()
            .into_iter()
            .map(Symbol::from)
            .collect();
    }

    // A verb in the block with no `to:` (`member { get :download }`)
    // dispatches to the resource's controller: `controller:` when given,
    // as Rails routes it, else the resource name — pluralized for a
    // singular `resource :profile`, whose routes all go to
    // `ProfilesController` (Rails 8.1.4: `preview_profile GET
    // /profile/preview profiles#preview`), as the lowering already does
    // for the resource's own actions. Not an enclosing `scope
    // controller:`, which the resource's block does not inherit.
    let block_controller = match controller.as_deref() {
        Some(c) => c.to_string(),
        None if singular => crate::naming::pluralize_snake(name_str.as_str()),
        None => name_str.clone(),
    };
    // `concerns:` expands into the same block, so its verbs do not inherit
    // the enclosing `scope controller:` either.
    let mut nested = cx.with_scope_constraints(None, || cx.with_scope_controller(None, || -> IngestResult<Vec<RouteSpec>> {
        let mut nested = block_entries(call, file, Some(block_controller.as_str()), cx)?;
        if !concern_names.is_empty() {
            let none = eval::RVal::Hash(Vec::new());
            nested.extend(cx.with_mount_scope(cx.mount_scope_depth.get() + 1, || {
                run_concerns(&concern_names, &none, file, Some(block_controller.as_str()), cx)
            })?);
        }
        Ok(nested)
    }))?;
    // Push the inline `constraints:` kwarg down into every `member do`/
    // `collection do` route and nested resource this call's block
    // flattens to — the same merge an enclosing `constraints(...) do
    // … end` block already runs on ITS `nested` (merge_outer_constraints
    // above). Without this, `resources :x, constraints: { id: /.../ }
    // do member { ... } end` reads the option (above) but never reaches
    // the member route it was meant to narrow (#857).
    merge_outer_constraints(&mut nested, &constraints);
    if !singular {
        constrain_nested_param(as_name.as_ref().unwrap_or(&name), param.as_ref(), &constraints, &mut nested);
    }

    if shallow == Some(true) {
        cx.shallow_used.set(true);
    }
    let resource = RouteSpec::Resources {
        name,
        only,
        except,
        nested,
        singular,
        as_name,
        controller,
        action: to_action,
        param,
        path,
        constraints,
        path_names,
        shallow,
    };
    Ok(match module {
        Some(module) => RouteSpec::Scope {
            path: None,
            module: Some(module),
            as_prefix: None,
            defaults: IndexMap::new(),
            nest: false,
            suppress_helpers: false, mount: false,
            within: ResourceScope::Nested,
            entries: vec![resource],
        },
        None => resource,
    })
}

/// `"c"` / `"admin/c"` → `CController` / `Admin::CController`.
pub(super) fn controller_class_name(short: &str) -> String {
    let mut s = short
        .split('/')
        .map(camelize)
        .collect::<Vec<_>>()
        .join("::");
    s.push_str("Controller");
    s
}

/// Every action `resources`/`resource` can generate a route for.
const ALL_RESOURCE_ACTIONS: [&str; 7] =
    ["index", "show", "new", "create", "edit", "update", "destroy"];

#[cfg(test)]
mod lazy_helper_source_tests {
    use super::*;
    use std::cell::Cell;

    fn engine_source(class: &str, namespace: &str, action: &str) -> EngineRouteSource {
        let source = format!(
            "{class}.routes.draw do\n  get \"/{action}\", to: \"{action}#index\", as: :{action}\nend\n"
        );
        EngineRouteSource {
            source: source.into_bytes(),
            file: format!("vendor/{}/config/routes.rb", namespace.to_lowercase()),
            namespace: namespace.to_string(),
            app_root: format!("vendor/{}/app", namespace.to_lowercase()),
        }
    }

    fn eligible_engines() -> HashMap<String, EngineRouteSource> {
        HashMap::from_iter([
            (
                "Catalog::Engine".to_string(),
                engine_source("Catalog::Engine", "Catalog", "products"),
            ),
            (
                "Billing::Engine".to_string(),
                engine_source("Billing::Engine", "Billing", "items"),
            ),
        ])
    }

    fn ingest_with_loader(
        source: &str,
        engines: &HashMap<String, EngineRouteSource>,
        helper_sources: &OnceCell<Vec<RouteHelperSource>>,
        load_helper_sources: &dyn Fn() -> Vec<RouteHelperSource>,
    ) -> RouteTable {
        ingest_routes_with_engines(
            source.as_bytes(),
            "config/routes.rb",
            &HashMap::default(),
            &HashSet::default(),
            engines,
            &HashMap::default(),
            &RackAppTargets::default(),
            helper_sources,
            load_helper_sources,
        )
        .expect("route input is supported by the parser")
    }

    #[test]
    fn helper_sources_stay_unloaded_without_an_accepted_mount() {
        super::super::sources::reset();
        let engines = eligible_engines();
        let loads = Cell::new(0);
        let loader = || {
            loads.set(loads.get() + 1);
            Vec::new()
        };
        let helper_sources = OnceCell::new();
        let routes = ingest_with_loader(
            "Rails.application.routes.draw do\n  get \"/home\", to: \"home#index\"\nend\n",
            &engines,
            &helper_sources,
            &loader,
        );
        assert_eq!(loads.get(), 0, "unmounted eligible engines must not scan sources");
        assert!(helper_sources.get().is_none());
        assert!(routes.diagnostics.is_empty());

        // An unsupported mount still reports its existing located diagnostic,
        // but it must not trigger the helper scan before admission succeeds.
        super::super::sources::reset();
        let helper_sources = OnceCell::new();
        let routes = ingest_with_loader(
            "Rails.application.routes.draw do\n  get \"/home\", to: \"home#index\"\n  mount Catalog::Engine, at: ENV.fetch(\"MOUNT_PATH\")\nend\n",
            &engines,
            &helper_sources,
            &loader,
        );
        assert_eq!(loads.get(), 0, "unsupported mounts must not scan sources");
        assert!(helper_sources.get().is_none());
        let diagnostic = routes
            .diagnostics
            .iter()
            .find(|diagnostic| {
                diagnostic.message.contains("route mount")
                    && diagnostic.message.contains("dynamic mount paths")
            })
            .expect("unsupported dynamic mount diagnostic is retained");
        let route_file_id = super::super::sources::file_id("config/routes.rb");
        assert_ne!(route_file_id.0, 0, "mount source must be registered");
        assert_eq!(diagnostic.span.file, route_file_id);
        assert_eq!(
            super::super::sources::line_at("config/routes.rb", diagnostic.span.start as usize),
            Some(3),
            "mount diagnostic keeps its original source location"
        );
        assert!(!routes.entries.is_empty(), "the sibling host route is retained");
    }

    #[test]
    fn accepted_mounts_share_one_helper_snapshot_and_keep_source_spans() {
        super::super::sources::reset();

        let engines = eligible_engines();
        let loads = Cell::new(0);
        let loader = || {
            loads.set(loads.get() + 1);
            let original =
                "catalog.products_path\ncatalog_path\nbilling.items_path\nbilling_path\n";
            vec![RouteHelperSource {
                source: original.as_bytes().to_vec(),
                original: original.to_string(),
                file: "app/controllers/route_helpers.rb".to_string(),
                engine_class: None,
                erb_map: None,
            }]
        };
        let helper_sources = OnceCell::new();
        let routes = ingest_with_loader(
            "Rails.application.routes.draw do\n  mount Catalog::Engine, at: \"/catalog\"\n  mount Billing::Engine, at: \"/billing\"\nend\n",
            &engines,
            &helper_sources,
            &loader,
        );

        assert_eq!(
            loads.get(),
            1,
            "accepted mounts must reuse the collected snapshot"
        );
        assert!(helper_sources.get().is_some());
        assert_eq!(
            routes.diagnostics.len(),
            2,
            "the host's mounted helpers stay diagnosed; its proxy calls are rewritten"
        );
        let helper_file_id = super::super::sources::file_id("app/controllers/route_helpers.rb");
        assert_ne!(helper_file_id.0, 0, "diagnostic source must be registered");
        assert!(routes.diagnostics.iter().all(|diagnostic| {
            diagnostic.message.contains("engine helper proxies are not composed")
                && diagnostic.span.file == helper_file_id
        }));
        let mut diagnostic_lines: Vec<_> = routes
            .diagnostics
            .iter()
            .map(|diagnostic| {
                super::super::sources::line_at(
                    "app/controllers/route_helpers.rb",
                    diagnostic.span.start as usize,
                )
                .expect("helper source span maps to a registered line")
            })
            .collect();
        diagnostic_lines.sort_unstable();
        assert_eq!(diagnostic_lines, vec![2, 4]);
    }
}
