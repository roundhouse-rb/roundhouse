//! An engine's config namespace copied onto a module at boot, as
//! mission_control-jobs 1.1.0's engine does:
//!
//! ```ruby
//! config.before_initialize do
//!   config.mission_control.jobs.each do |key, value|
//!     MissionControl::Jobs.public_send("#{key}=", value)
//!   end
//! end
//! ```
//!
//! The host sets the namespace in its `Rails::Application` body
//! (`config.mission_control.jobs.base_controller_class = "JobsModController"`).
//! Each such literal write is the module's setter at boot: it joins the
//! boot program ahead of the host's initializers, as `before_initialize`
//! runs before `load_config_initializers`, and leaves the ledger.
//!
//! The value is fixed before any class loads, so a superclass read from
//! it (`class ApplicationController < MissionControl::Jobs.base_controller_class.constantize`)
//! names a constant: the host's string, else the module's
//! `mattr_accessor …, default: "<name>"` ([`folded_superclass`]). A key the
//! source mentions anywhere else (an environment file, an initializer, the
//! engine itself, a conditional) has no single value, and folds nothing.
//!
//! The engine's `before_initialize` blocks are also run here, over what is
//! known by then: the modules' `mattr` defaults, the host's config and its
//! `config.active_job.queue_adapter` (`Boot`). A branch whose condition
//! that settles is one boot never takes ([`dead_spans`]): mission_control-jobs
//! prepends its Resque extension only `if MissionControl::Jobs.adapters.include?(:resque)`,
//! after filling the adapters from the queue adapter. A condition it
//! cannot settle keeps both branches, and the dead branches stop counting
//! as a use (`unreached_gem_modules`).
//!
//! The engine's `before_initialize`, `initializer` and `after_initialize`
//! blocks are then replayed into the boot program, in Rails' order
//! (`Replayer`): what boot does not take left out, a settled `if` reduced
//! to the branch it runs, a write to a forwarded config key made on the
//! module the forwarder copies it to, the host's adapter for
//! `config.active_job.queue_adapter`, and `app.credentials` /
//! `app.class.module_parent.name` read off the host. `Klass.include M` /
//! `Klass.prepend M` on an adapter class becomes the reopen that mixes
//! `M` in (`carry_boot_mixin`). `ActiveJob::QueueAdapters.lookup(name).new`
//! becomes a `case` over the adapters the app can run (async and the one
//! it configures), raising the `NameError` Rails' constant lookup does for
//! any other name. An initializer whose load hooks `on_load_reopen`
//! carries is not replayed. A block that reads anything else of `config`
//! or the app is not replayed and stays on the ledger.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use ruby_prism::Node;

use crate::app::App;
use crate::det::{HashMap, HashSet};
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::Symbol;
use crate::span::Span;
use crate::vfs::Vfs;

use super::prism_api::PrismLocation;
use super::util::{constant_id_str, constant_path_of, find_all_classes_with_scope, flatten_statements};

const APPLICATION: &str = "config/application.rb";

/// `config.<path>.each { |k, v| <module>.public_send("#{k}=", v) }` in an engine.
#[derive(Clone, Debug)]
struct Forwarder {
    path: Vec<String>,
    module: String,
    lib: PathBuf,
}

/// `config.<path>.<attr> = <value>` in the host's application body.
#[derive(Clone, Debug)]
struct Setting {
    module: String,
    attr: String,
    value: Expr,
    string: Option<String>,
    start: u32,
}

#[derive(Default)]
struct State {
    settings: Vec<Setting>,
    superclasses: HashMap<(String, String), String>,
    dead: Vec<(String, u32, u32)>,
    quiet: Vec<(String, u32, u32)>,
    namespaces: Vec<Vec<String>>,
    /// Every `config.<ns> = ActiveSupport::OrderedOptions.new` declared in a `Rails::Engine` body.
    declared_namespaces: Vec<Vec<String>>,
    replays: Vec<Replay>,
    /// `initializer`s whose only work is adding an engine's directories to the asset paths, and those directories.
    asset_initializers: Vec<(String, u32)>,
    asset_dirs: Vec<PathBuf>,
    importmaps: Vec<EngineImportmap>,
}

/// An engine's `before_initialize` / `after_initialize` block, read into
/// the statements boot runs for it (`Replayer`).
#[derive(Clone, Debug)]
struct Replay {
    file: String,
    start: u32,
    phase: Phase,
    statements: Vec<Expr>,
}

/// When boot runs a replayed block, in Rails' order.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    BeforeInitialize,
    Initializer,
    AfterInitialize,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// Reads the forwarders under `libs` and the host's writes to them; the
/// rest of this file answers from what it found.
pub(super) fn prepare<V: Vfs + ?Sized>(vfs: &V, dir: &Path, libs: &[PathBuf]) {
    let mut state = State::default();
    let forwarders = forwarders(vfs, libs);
    if !forwarders.is_empty() {
        state.settings = host_settings(vfs, dir, &forwarders);
        state.superclasses = superclasses(vfs, dir, &forwarders, &state.settings);
    }
    let settled = dead_branches(vfs, dir, libs, &forwarders);
    state.dead = settled.dead;
    state.quiet = settled.quiet;
    state.replays = settled.replays;
    state.asset_initializers = settled.asset_initializers;
    state.asset_dirs = settled.asset_dirs;
    state.importmaps = settled.importmaps;
    state.namespaces = forwarders.iter().map(|f| f.path.clone()).collect();
    state.declared_namespaces = declared_namespaces(vfs, libs);
    STATE.with(|s| *s.borrow_mut() = state);
}

/// The constant a `<module>.<attr>.constantize` superclass names at load.
pub(super) fn folded_superclass(node: &Node<'_>) -> Option<Vec<String>> {
    let call = node.as_call_node()?;
    if constant_id_str(&call.name()) != "constantize" || call.arguments().is_some() || call.block().is_some() {
        return None;
    }
    let reader = call.receiver()?.as_call_node()?;
    if reader.arguments().is_some() || reader.block().is_some() {
        return None;
    }
    let module = constant_path_of(&reader.receiver()?)?.join("::");
    let attr = constant_id_str(&reader.name()).to_string();
    let name = STATE.with(|s| s.borrow().superclasses.get(&(module, attr)).cloned())?;
    Some(name.trim_start_matches("::").split("::").map(str::to_string).collect())
}

/// The branches of the engines' `before_initialize` that boot does not take, by file path.
pub(super) fn dead_spans() -> Vec<(String, u32, u32)> {
    STATE.with(|s| s.borrow().dead.clone())
}

/// How the initializer ledger should take a statement of an engine's
/// class body that this file accounts for.
pub(super) enum EngineStatement {
    Consumed(&'static str),
    Inert(&'static str),
}

/// An engine class body statement this file reads or settles: a block
/// only a `rails` command runs, the declaration of a config namespace the
/// engine copies onto a module, an initializer of load-hook mixins the
/// ingest carries, or an initializer whose every branch boot does not take.
pub(super) fn engine_statement(node: &Node<'_>, path: &str) -> Option<EngineStatement> {
    let call = node.as_call_node();
    if let Some(call) = &call
        && call.receiver().is_none()
        && call.block().is_some()
        && matches!(constant_id_str(&call.name()).as_ref(), "rake_tasks" | "console" | "generators" | "runner")
    {
        return Some(EngineStatement::Inert("a block only a `rails` command (rake, console, generators, runner) runs, never the app"));
    }
    if declares_namespace(node) {
        return Some(EngineStatement::Consumed("config namespace the engine copies onto a module (engine_config)"));
    }
    let start = node.location().start_offset() as u32;
    if STATE.with(|s| s.borrow().asset_initializers.iter().any(|(file, at)| *at == start && (file == path || file.ends_with(&format!("/{path}"))))) {
        return Some(EngineStatement::Consumed("the engine's directories added to Propshaft's asset paths (engine_config)"));
    }
    if STATE.with(|s| s.borrow().replays.iter().any(|r| r.start == start && (r.file == path || r.file.ends_with(&format!("/{path}"))))) {
        return Some(EngineStatement::Consumed("a boot block replayed into the boot program (engine_config)"));
    }
    let call = call?;
    if call.receiver().is_some() || constant_id_str(&call.name()) != "initializer" {
        return None;
    }
    let body = call.block().and_then(|b| b.as_block_node()).and_then(|b| b.body());
    if body.is_some_and(|b| super::on_load_reopen::carries_all(b, path)) {
        return Some(EngineStatement::Consumed("load-hook mixins (on_load_reopen)"));
    }
    let start = node.location().start_offset() as u32;
    let quiet = STATE.with(|s| {
        s.borrow().quiet.iter().any(|(file, at, _)| *at == start && (file == path || file.ends_with(&format!("/{path}"))))
    });
    quiet.then_some(EngineStatement::Consumed("an initializer whose every branch boot does not take (engine_config)"))
}

/// `config.<ns> = ActiveSupport::OrderedOptions.new` (possibly `unless
/// config.try(:<ns>)`) for a namespace a forwarder copies.
fn declares_namespace(node: &Node<'_>) -> bool {
    declared_namespace_path(node)
        .is_some_and(|path| STATE.with(|s| s.borrow().namespaces.iter().any(|ns| ns.starts_with(&path))))
}

/// The path `<ns>` of `config.<ns> = ActiveSupport::OrderedOptions.new`
/// (possibly guarded by `unless config.try(:<ns>)`), or `None`.
fn declared_namespace_path(node: &Node<'_>) -> Option<Vec<String>> {
    let call = if let Some(n) = node.as_unless_node() {
        let stmts: Vec<Node<'_>> = n.statements().map(|s| s.body().iter().collect()).unwrap_or_default();
        if n.else_clause().is_some() {
            return None;
        }
        match stmts.as_slice() {
            [only] => return declared_namespace_path(only),
            _ => return None,
        }
    } else {
        node.as_call_node()?
    };
    let attr = constant_id_str(&call.name()).strip_suffix('=').map(str::to_string)?;
    let mut path = call.receiver().and_then(|r| config_chain(&r))?;
    path.push(attr);
    let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
    let options = matches!(args.as_slice(), [value] if value.as_call_node().is_some_and(|c| {
        constant_id_str(&c.name()) == "new"
            && c.arguments().is_none()
            && c.receiver().and_then(|r| constant_path_of(&r)).is_some_and(|p| p == ["ActiveSupport", "OrderedOptions"])
    }));
    options.then_some(path)
}

/// Every `config.<ns> = ActiveSupport::OrderedOptions.new` declared in a `Rails::Engine` or `Rails::Railtie` class body.
fn declared_namespaces<V: Vfs + ?Sized>(vfs: &V, libs: &[PathBuf]) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = Vec::new();
    for lib in libs {
        if !vfs.is_dir(lib) {
            continue;
        }
        let Ok(files) = super::app::read_rb_files(vfs, lib) else { continue };
        for file in files {
            let Ok(source) = vfs.read(&file) else { continue };
            if !(contains(&source, b"Engine") || contains(&source, b"Railtie")) || !contains(&source, b"OrderedOptions") {
                continue;
            }
            let parsed = super::prism::parse_silent(&source);
            for (_, class) in find_all_classes_with_scope(&parsed.node()) {
                let is_engine_or_railtie = class
                    .superclass()
                    .and_then(|s| constant_path_of(&s))
                    .is_some_and(|p| p == ["Rails", "Engine"] || p == ["Rails", "Railtie"]);
                let Some(body) = class.body().filter(|_| is_engine_or_railtie) else { continue };
                for stmt in flatten_statements(body) {
                    if let Some(path) = declared_namespace_path(&stmt) {
                        out.push(path);
                    }
                }
            }
        }
    }
    out.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
    out.dedup();
    out
}

/// `["foo", "bar"]` for `Rails.application.config.foo.bar` (or `Rails.configuration.foo.bar`).
fn rails_app_config_chain(expr: &Expr) -> Option<Vec<String>> {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*expr.node else {
        return None;
    };
    if !args.is_empty() {
        return None;
    }
    let name = method.as_str();
    if name == "configuration" {
        if let ExprNode::Const { path } = &*recv.node
            && path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).eq(["Rails"])
        {
            return Some(Vec::new());
        }
    }
    if name == "config" {
        if let ExprNode::Send { recv: Some(rails), method: app_m, args: app_args, block: None, .. } = &*recv.node
            && app_m.as_str() == "application"
            && app_args.is_empty()
            && let ExprNode::Const { path } = &*rails.node
            && path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).eq(["Rails"])
        {
            return Some(Vec::new());
        }
    }
    let mut parent = rails_app_config_chain(recv)?;
    parent.push(name.to_string());
    Some(parent)
}

fn collect_referenced_app_config_chains(expr: &Expr, out: &mut Vec<Vec<String>>) {
    match &*expr.node {
        ExprNode::Assign { target: LValue::Attr { recv, name }, .. }
        | ExprNode::OpAssign { target: LValue::Attr { recv, name }, .. } => {
            if let Some(mut chain) = rails_app_config_chain(recv) {
                chain.push(name.as_str().to_string());
                out.push(chain);
            }
        }
        ExprNode::Send { recv: Some(recv), method, .. } => {
            if let Some(mut chain) = rails_app_config_chain(recv) {
                let seg = method.as_str().trim_end_matches('=');
                if !seg.is_empty() {
                    chain.push(seg.to_string());
                }
                out.push(chain);
            }
        }
        _ => {}
    }
    expr.node.for_each_child(&mut |child| collect_referenced_app_config_chains(child, out));
}

/// Builds `Rails.application.config.<path> = ActiveSupport::OrderedOptions.new`.
fn init_ordered_options_stmt(path: &[String]) -> Option<Expr> {
    let (last, parents) = path.split_last()?;
    let span = Span::synthetic();
    let mut rails = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Rails")] });
    rails.decisions |= crate::expr::GENERATED_CONST_REF;
    let application = Expr::new(
        span,
        ExprNode::Send { recv: Some(rails), method: Symbol::from("application"), args: Vec::new(), block: None, parenthesized: false },
    );
    let mut recv = Expr::new(
        span,
        ExprNode::Send { recv: Some(application), method: Symbol::from("config"), args: Vec::new(), block: None, parenthesized: false },
    );
    for seg in parents {
        recv = Expr::new(
            span,
            ExprNode::Send { recv: Some(recv), method: Symbol::from(seg.as_str()), args: Vec::new(), block: None, parenthesized: false },
        );
    }
    let mut ordered_options = Expr::new(
        span,
        ExprNode::Const { path: vec![Symbol::from("ActiveSupport"), Symbol::from("OrderedOptions")] },
    );
    ordered_options.decisions |= crate::expr::GENERATED_CONST_REF;
    let value = Expr::new(
        span,
        ExprNode::Send { recv: Some(ordered_options), method: Symbol::from("new"), args: Vec::new(), block: None, parenthesized: false },
    );
    Some(Expr::new(
        span,
        ExprNode::Send { recv: Some(recv), method: Symbol::from(format!("{last}=")), args: vec![value], block: None, parenthesized: false },
    ))
}

/// Puts the host's settings at the head of the boot program; returns the
/// ledger keys of the statements it carried.
pub(super) fn carry(app: &mut App, dir: &Path) -> super::boot_program::Taken {
    let (settings, declared) = STATE.with(|s| {
        let s = s.borrow();
        (s.settings.clone(), s.declared_namespaces.clone())
    });
    let file = super::sources::file_id(&dir.join(APPLICATION).display().to_string());
    let mut taken = super::boot_program::Taken::default();
    let mut statements = Vec::new();
    // Rails' order: engine class bodies run before the host's application
    // settings and initializers. Initialize engine-declared OrderedOptions
    // buckets referenced by boot statements so initializers can assign into
    // `Rails.application.config.<ns>` without hitting NoMethodError.
    let replays = STATE.with(|s| s.borrow().replays.clone());
    let phase = |p: Phase| replays.iter().filter(move |r| r.phase == p).flat_map(|r| r.statements.clone());
    let mut before: Vec<Expr> = phase(Phase::BeforeInitialize).chain(phase(Phase::Initializer)).collect();
    let after: Vec<Expr> = phase(Phase::AfterInitialize).collect();
    let extra_boot: Vec<Expr> = before.iter().chain(after.iter()).cloned().collect();
    before.retain(|statement| !carry_boot_mixin(app, statement) && !extends_the_route_dsl(app, statement, &extra_boot));
    if !declared.is_empty() {
        let mut referenced: Vec<Vec<String>> = Vec::new();
        for stmt in app.boot_program.iter().chain(before.iter()).chain(after.iter()) {
            collect_referenced_app_config_chains(stmt, &mut referenced);
        }
        let mut initialized: HashSet<Vec<String>> = HashSet::default();
        for path in &declared {
            let parent_ready = path.len() == 1 || initialized.contains(&path[..path.len() - 1]);
            if parent_ready
                && referenced.iter().any(|r| r.starts_with(path))
                && let Some(init_stmt) = init_ordered_options_stmt(path)
            {
                statements.push(init_stmt);
                initialized.insert(path.clone());
            }
        }
    }
    for setting in settings {
        let span = Span { file, start: setting.start, end: setting.value.span.end };
        let mut recv = Expr::new(span, ExprNode::Const { path: setting.module.split("::").map(Symbol::from).collect() });
        // Not resolved from the source at its span: that span is the host's `config.…` write, which never names the module.
        recv.decisions |= crate::expr::GENERATED_CONST_REF;
        // Not an `Assign` to an attribute: ingest spells `M.x = v` as the call of `x=`, which is what types the writer's parameter.
        let write = ExprNode::Send { recv: Some(recv), method: Symbol::from(format!("{}=", setting.attr)), args: vec![setting.value], block: None, parenthesized: false };
        statements.push(Expr::new(span, write));
        taken.insert((APPLICATION.to_string(), setting.start));
    }
    // Rails' order: the host's config, then every engine's `before_initialize`, the initializers, and `after_initialize` last.
    statements.extend(before);
    app.boot_program.splice(0..0, statements);
    app.boot_program.extend(after);
    taken
}

fn forwarders<V: Vfs + ?Sized>(vfs: &V, libs: &[PathBuf]) -> Vec<Forwarder> {
    let mut out = Vec::new();
    for lib in libs {
        if !vfs.is_dir(lib) {
            continue;
        }
        let Ok(files) = super::app::read_rb_files(vfs, lib) else { continue };
        for file in files {
            let Ok(source) = vfs.read(&file) else { continue };
            if !contains(&source, b"Engine") || !contains(&source, b"send(\"#{") {
                continue;
            }
            let parsed = super::prism::parse_silent(&source);
            for (_, class) in find_all_classes_with_scope(&parsed.node()) {
                let is_engine = class
                    .superclass()
                    .and_then(|s| constant_path_of(&s))
                    .is_some_and(|p| p == ["Rails", "Engine"]);
                let Some(body) = class.body().filter(|_| is_engine) else { continue };
                for stmt in flatten_statements(body) {
                    let Some(hook) = config_hook(&stmt, "before_initialize") else { continue };
                    for inner in hook {
                        if let Some((path, module)) = forwarder(&inner) {
                            out.push(Forwarder { path, module, lib: lib.clone() });
                        }
                    }
                }
            }
        }
    }
    out
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// The statements of `config.<hook> do … end`.
fn config_hook<'pr>(node: &Node<'pr>, hook: &str) -> Option<Vec<Node<'pr>>> {
    let call = node.as_call_node()?;
    if constant_id_str(&call.name()) != hook || config_chain(&call.receiver()?)? != Vec::<String>::new() {
        return None;
    }
    let block = call.block()?.as_block_node()?;
    Some(block.body().map(|b| flatten_statements(b)).unwrap_or_default())
}

/// Whether a condition is true whatever runs: literals compared, and `||` with such a side.
pub(super) fn folds_true(cond: &Expr) -> bool {
    settles(cond) == Some(true)
}

/// Whether `cond` is settled true or false where it is written: literals, number comparisons, `||` and `&&` of them.
pub(super) fn settles(cond: &Expr) -> Option<bool> {
    fn number(e: &Expr) -> Option<f64> {
        match &*e.node {
            ExprNode::Lit { value: Literal::Int { value } } => Some(*value as f64),
            ExprNode::Lit { value: Literal::Float { value } } => Some(*value),
            ExprNode::Send { recv: Some(r), method, args, block: None, .. } if method.as_str() == "to_f" && args.is_empty() => match &*r.node {
                ExprNode::Lit { value: Literal::Str { value } } => {
                    let digits: String = value.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
                    // Not a mantissa an exponent or a digit separator follows (`"1.2e-2".to_f`, `"1_0".to_f`), which Ruby reads whole.
                    if value[digits.len()..].starts_with(['e', 'E', '_']) {
                        return None;
                    }
                    let digits = match digits.match_indices('.').nth(1) {
                        Some((second, _)) => digits[..second].to_string(),
                        None => digits,
                    };
                    digits.parse().ok()
                }
                _ => number(r),
            },
            _ => None,
        }
    }
    // Not a condition that calls anything (`Boot.prepare! || true`): settling it would drop the call.
    fn pure(e: &Expr) -> bool {
        match &*e.node {
            ExprNode::Lit { .. } => true,
            ExprNode::BoolOp { left, right, .. } => pure(left) && pure(right),
            ExprNode::Send { recv: Some(r), method, args, block: None, .. } => {
                matches!(method.as_str(), "to_f" | "to_i" | ">=" | ">" | "<=" | "<" | "==" | "!") && pure(r) && args.iter().all(pure)
            }
            _ => false,
        }
    }
    if !pure(cond) {
        return None;
    }
    match &*cond.node {
        ExprNode::Lit { value: Literal::Bool { value } } => Some(*value),
        // Not from the right alone: Ruby runs the left operand first, which an unsettled one may raise in.
        ExprNode::BoolOp { op, left, right, .. } => match (op, settles(left)?) {
            (crate::expr::BoolOpKind::Or, true) => Some(true),
            (crate::expr::BoolOpKind::And, false) => Some(false),
            _ => settles(right),
        },
        ExprNode::Send { recv: Some(l), method, args, block: None, .. } if args.len() == 1 => {
            // Not through f64 for two Integers: past 2**53 two of them convert to one float.
            if let (ExprNode::Lit { value: Literal::Int { value: a } }, ExprNode::Lit { value: Literal::Int { value: b } }) = (&*l.node, &*args[0].node) {
                return match method.as_str() {
                    ">=" => Some(a >= b),
                    ">" => Some(a > b),
                    "<=" => Some(a <= b),
                    "<" => Some(a < b),
                    "==" => Some(a == b),
                    _ => None,
                };
            }
            let (Some(a), Some(b)) = (number(l), number(&args[0])) else { return None };
            match method.as_str() {
                ">=" => Some(a >= b),
                ">" => Some(a > b),
                "<=" => Some(a <= b),
                "<" => Some(a < b),
                "==" => Some(a == b),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The statements of `ActiveSupport.on_load(:after_initialize) do … end`.
fn after_initialize_load_hook<'pr>(node: &Node<'pr>) -> Option<Vec<Node<'pr>>> {
    let call = node.as_call_node()?;
    if constant_id_str(&call.name()) != "on_load" || constant_path_of(&call.receiver()?)? != ["ActiveSupport"] {
        return None;
    }
    let args: Vec<Node<'pr>> = call.arguments()?.arguments().iter().collect();
    let [hook] = args.as_slice() else { return None };
    if hook.as_symbol_node().map(|s| s.unescaped().to_vec()).as_deref() != Some(b"after_initialize") {
        return None;
    }
    let block = call.block()?.as_block_node()?;
    if block.parameters().is_some() {
        return None;
    }
    Some(block.body().map(|b| flatten_statements(b)).unwrap_or_default())
}

/// `[]` for `config`, `["a", "b"]` for `config.a.b`.
fn config_chain(node: &Node<'_>) -> Option<Vec<String>> {
    let call = node.as_call_node()?;
    if call.arguments().is_some() || call.block().is_some() {
        return None;
    }
    let name = constant_id_str(&call.name()).to_string();
    match call.receiver() {
        None => (name == "config").then(Vec::new),
        Some(receiver) => {
            let mut path = config_chain(&receiver)?;
            path.push(name);
            Some(path)
        }
    }
}

fn forwarder(node: &Node<'_>) -> Option<(Vec<String>, String)> {
    let call = node.as_call_node()?;
    if constant_id_str(&call.name()) != "each" || call.arguments().is_some() {
        return None;
    }
    let path = config_chain(&call.receiver()?).filter(|p| !p.is_empty())?;
    let block = call.block()?.as_block_node()?;
    let params = block.parameters()?.as_block_parameters_node()?.parameters()?;
    let names: Vec<String> = params
        .requireds()
        .iter()
        .filter_map(|p| p.as_required_parameter_node().map(|p| constant_id_str(&p.name()).to_string()))
        .collect();
    let [key, value] = names.as_slice() else { return None };
    let [send] = flatten_statements(block.body()?).try_into().ok()?;
    let send = send.as_call_node()?;
    if !matches!(constant_id_str(&send.name()), "public_send" | "send") {
        return None;
    }
    let module = constant_path_of(&send.receiver()?)?.join("::");
    let args: Vec<Node<'_>> = send.arguments()?.arguments().iter().collect();
    let [setter, passed] = args.as_slice() else { return None };
    let is_local = |n: &Node<'_>, name: &str| {
        n.as_local_variable_read_node().is_some_and(|r| constant_id_str(&r.name()) == name)
    };
    if !is_local(passed, value) {
        return None;
    }
    let parts: Vec<Node<'_>> = setter.as_interpolated_string_node()?.parts().iter().collect();
    let [embedded, suffix] = parts.as_slice() else { return None };
    let stmts: Vec<Node<'_>> = embedded.as_embedded_statements_node()?.statements()?.body().iter().collect();
    let [only] = stmts.as_slice() else { return None };
    if !is_local(only, key) || suffix.as_string_node()?.unescaped() != b"=" {
        return None;
    }
    Some((path, module))
}

fn host_settings<V: Vfs + ?Sized>(vfs: &V, dir: &Path, forwarders: &[Forwarder]) -> Vec<Setting> {
    let file = dir.join(APPLICATION);
    let Ok(source) = vfs.read(&file) else { return Vec::new() };
    let file_name = file.display().to_string();
    let parsed = super::prism::parse_silent(&source);
    let mut out = Vec::new();
    for (_, class) in find_all_classes_with_scope(&parsed.node()) {
        let is_application = class
            .superclass()
            .and_then(|s| constant_path_of(&s))
            .is_some_and(|p| p == ["Rails", "Application"]);
        let Some(body) = class.body().filter(|_| is_application) else { continue };
        for stmt in flatten_statements(body) {
            let Some(call) = stmt.as_call_node() else { continue };
            let name = constant_id_str(&call.name());
            let Some(attr) = name.strip_suffix('=').filter(|a| !a.is_empty() && !a.ends_with(['=', '!', '<', '>'])) else {
                continue;
            };
            let Some(path) = call.receiver().and_then(|r| config_chain(&r)) else { continue };
            let Some(fw) = forwarders.iter().find(|f| f.path == path) else { continue };
            let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
            let [value] = args.as_slice() else { continue };
            if !literal(value) {
                continue;
            }
            let (read, _) = super::prism::scope(|| super::expr::ingest_expr(value, &file_name));
            let Ok(expr) = read else { continue };
            let string = value.as_string_node().map(|s| String::from_utf8_lossy(s.unescaped()).into_owned());
            out.push(Setting {
                module: fw.module.clone(),
                attr: attr.to_string(),
                value: expr,
                string,
                start: stmt.location().start_offset() as u32,
            });
        }
    }
    out
}

// Not any expression: the write moves ahead of the initializers, where a constant or call it names may not be defined yet.
fn literal(node: &Node<'_>) -> bool {
    node.as_string_node().is_some()
        || node.as_symbol_node().is_some()
        || node.as_true_node().is_some()
        || node.as_false_node().is_some()
        || node.as_nil_node().is_some()
        || node.as_integer_node().is_some()
        || node.as_float_node().is_some()
}

/// `(module, attr)` to the class name its value is when classes load.
fn superclasses<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    forwarders: &[Forwarder],
    settings: &[Setting],
) -> HashMap<(String, String), String> {
    let mut sources: Vec<Vec<u8>> = Vec::new();
    for sub in ["config/environments", "config/initializers"] {
        let root = dir.join(sub);
        if vfs.is_dir(&root) {
            for file in super::app::read_rb_files(vfs, &root).unwrap_or_default() {
                sources.extend(vfs.read(&file).ok());
            }
        }
    }
    let application = vfs.read(&dir.join(APPLICATION)).unwrap_or_default();
    let mut out = HashMap::default();
    let mut seen: HashSet<(String, PathBuf)> = HashSet::default();
    for fw in forwarders {
        if !seen.insert((fw.module.clone(), fw.lib.clone())) {
            continue;
        }
        let lib_files = super::app::read_rb_files(vfs, &fw.lib).unwrap_or_default();
        let lib_sources: Vec<Vec<u8>> = lib_files.iter().filter_map(|f| vfs.read(f).ok()).collect();
        let defaults = string_defaults(&lib_sources, &fw.module);
        let mut attrs: Vec<String> = defaults.iter().map(|(a, _)| a.clone()).collect();
        attrs.extend(settings.iter().filter(|s| s.module == fw.module).map(|s| s.attr.clone()));
        attrs.sort();
        attrs.dedup();
        for attr in attrs {
            let written: Vec<&Setting> = settings.iter().filter(|s| s.module == fw.module && s.attr == attr).collect();
            let config_key = format!("{}.{attr}", fw.path.join("."));
            let module_key = format!("{}.{attr}", fw.module);
            let elsewhere = sources.iter().chain(lib_sources.iter()).any(|t| mentions(t, &config_key) + mentions(t, &module_key) > 0)
                || mentions(&application, &module_key) > 0
                || mentions(&application, &config_key) != written.len();
            let value = match written.as_slice() {
                [] => defaults.iter().find(|(a, _)| *a == attr).map(|(_, d)| d.clone()),
                [only] => only.string.clone(),
                _ => None,
            };
            if let Some(value) = value.filter(|_| !elsewhere) {
                out.insert((fw.module.clone(), attr), value);
            }
        }
    }
    out
}

/// Occurrences of `key` not followed by an identifier character.
fn mentions(text: &[u8], key: &str) -> usize {
    let key = key.as_bytes();
    text.windows(key.len())
        .enumerate()
        .filter(|(i, w)| {
            *w == key
                && !text.get(i + key.len()).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
                && !(*i > 0 && (text[i - 1].is_ascii_alphanumeric() || text[i - 1] == b'_' || text[i - 1] == b':'))
        })
        .count()
}

/// `mattr_accessor :attr, default: "<string>"` directly in `module`'s body.
fn string_defaults(sources: &[Vec<u8>], module: &str) -> Vec<(String, String)> {
    defaults(sources, module)
        .into_iter()
        .filter_map(|(attr, value)| match value {
            Val::Str(s) => Some((attr, s)),
            _ => None,
        })
        .collect()
}

/// `mattr_accessor :attr, default: <value>` directly in `module`'s body.
fn defaults(sources: &[Vec<u8>], module: &str) -> Vec<(String, Val)> {
    let mut out = Vec::new();
    for source in sources {
        let parsed = super::prism::parse_silent(source);
        let mut stack = Vec::new();
        modules(&parsed.node(), &mut stack, module, &mut out);
    }
    out
}

fn modules(node: &Node<'_>, stack: &mut Vec<String>, wanted: &str, out: &mut Vec<(String, Val)>) {
    if let Some(program) = node.as_program_node() {
        for stmt in program.statements().body().iter() {
            modules(&stmt, stack, wanted, out);
        }
        return;
    }
    let Some(m) = node.as_module_node() else { return };
    let Some(name) = constant_path_of(&m.constant_path()) else { return };
    let depth = stack.len();
    stack.extend(name);
    if let Some(body) = m.body() {
        let here = stack.join("::") == wanted;
        for stmt in flatten_statements(body) {
            if here {
                out.extend(mattr_default(&stmt));
            }
            modules(&stmt, stack, wanted, out);
        }
    }
    stack.truncate(depth);
}

fn mattr_default(node: &Node<'_>) -> Vec<(String, Val)> {
    let Some(call) = node.as_call_node() else { return Vec::new() };
    if call.receiver().is_some() || !matches!(constant_id_str(&call.name()), "mattr_accessor" | "cattr_accessor" | "mattr_reader" | "cattr_reader") {
        return Vec::new();
    }
    let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
    let mut names = Vec::new();
    let mut default = Val::Nil;
    for arg in &args {
        if let Some(sym) = arg.as_symbol_node() {
            names.push(String::from_utf8_lossy(sym.unescaped()).into_owned());
        } else if let Some(hash) = arg.as_keyword_hash_node() {
            for element in hash.elements().iter() {
                let Some(pair) = element.as_assoc_node() else { continue };
                if pair.key().as_symbol_node().is_some_and(|k| k.unescaped() == b"default") {
                    default = literal_val(&pair.value());
                }
            }
        }
    }
    names.into_iter().map(|n| (n, default.clone())).collect()
}

/// What the evaluation of an engine's `before_initialize` knows of a value.
#[derive(Clone, Debug, PartialEq)]
enum Val {
    Nil,
    Bool(bool),
    Int(i64),
    Str(String),
    Sym(String),
    /// A `Set` whose every member is known.
    Set(Vec<Val>),
    Unknown,
}

impl Val {
    fn truthy(&self) -> Option<bool> {
        match self {
            Val::Nil | Val::Bool(false) => Some(false),
            Val::Unknown => None,
            _ => Some(true),
        }
    }
}

fn literal_val(node: &Node<'_>) -> Val {
    if let Some(s) = node.as_string_node() {
        return Val::Str(String::from_utf8_lossy(s.unescaped()).into_owned());
    }
    if let Some(s) = node.as_symbol_node() {
        return Val::Sym(String::from_utf8_lossy(s.unescaped()).into_owned());
    }
    if node.as_true_node().is_some() {
        return Val::Bool(true);
    }
    if node.as_false_node().is_some() {
        return Val::Bool(false);
    }
    if node.as_nil_node().is_some() {
        return Val::Nil;
    }
    if let Some(i) = node.as_integer_node() {
        return String::from_utf8_lossy(i.location().as_slice()).replace('_', "").parse().map(Val::Int).unwrap_or(Val::Unknown);
    }
    // `Set.new` with nothing in it: the empty Set mission_control-jobs starts its adapters from.
    if let Some(call) = node.as_call_node()
        && constant_id_str(&call.name()) == "new"
        && call.arguments().is_none()
        && call.block().is_none()
        && call.receiver().and_then(|r| constant_path_of(&r)).is_some_and(|p| p == ["Set"])
    {
        return Val::Set(Vec::new());
    }
    Val::Unknown
}

/// `before_initialize` run with what is known at that point of boot: the
/// modules' `mattr` defaults, the host's config and its queue adapter.
struct Boot<'a> {
    file: String,
    modules: HashMap<(String, String), Val>,
    config: HashMap<Vec<String>, Val>,
    namespaces: &'a [Forwarder],
    queue_adapter: Val,
    /// The host's `config.<key>` as an initializer's `app.config.<key>` reads it.
    app_config: HashMap<String, Val>,
    /// The name an `initializer` block gives the app (`do |app|`).
    app: Option<String>,
    dead: Vec<(String, u32, u32)>,
    /// The `if`s whose condition boot settles true: their statements always run.
    live: Vec<(String, u32)>,
    /// Statements run that are not a settled `if`/`unless`.
    effects: usize,
    /// An opaque statement ran: an unset namespace key no longer reads as nil.
    config_opaque: bool,
}

/// Whether a block's statements leave it at a `next`: never, always, or on some path only.
#[derive(Clone, Copy, PartialEq)]
enum Exit {
    Stays,
    Leaves,
    May,
}

struct GuardedNext<'pr> {
    predicate: Node<'pr>,
    unless: bool,
}

/// `next if cond` / `next unless cond`, with nothing else in the branch.
fn guarded_next<'pr>(node: &Node<'pr>) -> Option<GuardedNext<'pr>> {
    let only_next = |stmts: Option<ruby_prism::StatementsNode<'pr>>| {
        stmts.is_some_and(|s| {
            let body: Vec<_> = s.body().iter().collect();
            matches!(body.as_slice(), [n] if n.as_next_node().is_some_and(|n| n.arguments().is_none()))
        })
    };
    if let Some(n) = node.as_if_node() {
        return (n.subsequent().is_none() && only_next(n.statements())).then(|| GuardedNext { predicate: n.predicate(), unless: false });
    }
    let n = node.as_unless_node()?;
    (n.else_clause().is_none() && only_next(n.statements())).then(|| GuardedNext { predicate: n.predicate(), unless: true })
}

impl Boot<'_> {
    // Not every statement after a `next`: the replay leaves the block there, so what follows writes nothing, or only
    // on the path where `next if cond`'s condition is false.
    fn statements(&mut self, nodes: &[Node<'_>]) -> Exit {
        for (at, node) in nodes.iter().enumerate() {
            if node.as_next_node().is_some_and(|n| n.arguments().is_none()) {
                return Exit::Leaves;
            }
            let exit = match guarded_next(node) {
                Some(guard) => match self.value(&guard.predicate).truthy().map(|truthy| truthy != guard.unless) {
                    Some(true) => Exit::Leaves,
                    Some(false) => Exit::Stays,
                    None => Exit::May,
                },
                None => self.statement(node),
            };
            match exit {
                Exit::Stays => {}
                Exit::Leaves => return Exit::Leaves,
                Exit::May => {
                    self.on_one_path(&nodes[at + 1..]);
                    return Exit::May;
                }
            }
        }
        Exit::Stays
    }

    /// What `rest` writes when it runs on only one path: no longer known.
    fn on_one_path(&mut self, rest: &[Node<'_>]) {
        let before = (self.modules.clone(), self.config.clone());
        self.statements(rest);
        let module_keys: Vec<(String, String)> = self.modules.keys().cloned().collect();
        for k in module_keys {
            if self.modules.get(&k) != before.0.get(&k) {
                self.modules.insert(k, Val::Unknown);
            }
        }
        let config_keys: Vec<Vec<String>> = self.config.keys().cloned().collect();
        for k in config_keys {
            if self.config.get(&k) != before.1.get(&k) {
                self.config.insert(k, Val::Unknown);
            }
        }
    }

    fn branch(&mut self, node: Option<Node<'_>>) -> Exit {
        let Some(node) = node else { return Exit::Stays };
        let stmts: Vec<Node<'_>> = match node.as_statements_node() {
            Some(s) => s.body().iter().collect(),
            None => node.as_else_node().and_then(|e| e.statements()).map(|s| s.body().iter().collect()).unwrap_or_else(|| vec![node]),
        };
        self.statements(&stmts)
    }

    fn kill(&mut self, node: Option<Node<'_>>) {
        if let Some(node) = node {
            let loc = node.location();
            self.dead.push((self.file.clone(), loc.start_offset() as u32, loc.end_offset() as u32));
        }
    }

    /// Both branches may run: what either writes is no longer known.
    fn either(&mut self, a: Option<Node<'_>>, b: Option<Node<'_>>) -> Exit {
        let before = (self.modules.clone(), self.config.clone());
        let exit_a = self.branch(a);
        let after_a = (std::mem::replace(&mut self.modules, before.0.clone()), std::mem::replace(&mut self.config, before.1.clone()));
        let exit_b = self.branch(b);
        // Not only the keys `a` wrote: one only `b` wrote holds `b`'s value though `b` may not have run.
        let module_keys: Vec<(String, String)> = after_a.0.keys().chain(self.modules.keys()).cloned().collect();
        for k in module_keys {
            if self.modules.get(&k) != after_a.0.get(&k) {
                self.modules.insert(k, Val::Unknown);
            }
        }
        let config_keys: Vec<Vec<String>> = after_a.1.keys().chain(self.config.keys()).cloned().collect();
        for k in config_keys {
            if self.config.get(&k) != after_a.1.get(&k) {
                self.config.insert(k, Val::Unknown);
            }
        }
        match (exit_a, exit_b) {
            (Exit::Stays, Exit::Stays) => Exit::Stays,
            (Exit::Leaves, Exit::Leaves) => Exit::Leaves,
            _ => Exit::May,
        }
    }

    /// A statement this evaluator does not model, which may write what it
    /// tracks: everything it tracks is unknown after it.
    fn opaque(&mut self, node: &Node<'_>) {
        let modules: Vec<String> = self.modules.keys().map(|(m, _)| m.clone()).collect();
        if !touches(node, &modules) {
            return;
        }
        for v in self.modules.values_mut() {
            *v = Val::Unknown;
        }
        for v in self.config.values_mut() {
            *v = Val::Unknown;
        }
        self.queue_adapter = Val::Unknown;
        // A config key not set yet reads as nil from the namespace; after this it may not.
        self.config_opaque = true;
    }

    // Not a statement that runs on: an `if` whose branch holds a `next` leaves the block there (`Exit`), and what follows
    // writes nothing, or only on the path that stays.
    fn statement(&mut self, node: &Node<'_>) -> Exit {
        if node.as_if_node().is_none() && node.as_unless_node().is_none() {
            self.effects += 1;
        }
        if let Some(n) = node.as_if_node() {
            let then = n.statements().map(|s| s.as_node());
            let other = n.subsequent();
            return match self.value(&n.predicate()).truthy() {
                Some(true) => {
                    self.live.push((self.file.clone(), node.location().start_offset() as u32));
                    self.kill(other);
                    self.branch(then)
                }
                Some(false) => {
                    self.kill(then);
                    self.branch(other)
                }
                None => self.either(then, other),
            };
        }
        if let Some(n) = node.as_unless_node() {
            let then = n.statements().map(|s| s.as_node());
            let other = n.else_clause().map(|e| e.as_node());
            return match self.value(&n.predicate()).truthy() {
                Some(false) => {
                    self.kill(other);
                    self.branch(then)
                }
                Some(true) => {
                    self.kill(then);
                    self.branch(other)
                }
                None => self.either(then, other),
            };
        }
        self.plain(node);
        Exit::Stays
    }

    fn plain(&mut self, node: &Node<'_>) {
        if let Some(w) = node.as_call_or_write_node() {
            if let Some(path) = w.receiver().and_then(|r| config_chain(&r)) {
                let mut key = path;
                key.push(constant_id_str(&w.read_name()).to_string());
                let current = self.config_value(&key);
                let next = match current.truthy() {
                    Some(true) => current,
                    Some(false) => self.value(&w.value()),
                    None => Val::Unknown,
                };
                self.config.insert(key, next);
            } else {
                self.opaque(node);
            }
            return;
        }
        let Some(call) = node.as_call_node() else {
            self.opaque(node);
            return;
        };
        let name = constant_id_str(&call.name()).to_string();
        let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        if let Some((path, module)) = forwarder(node) {
            if self.namespaces.iter().any(|f| f.path == path && f.module == module) {
                let copied: Vec<(String, Val)> = self
                    .config
                    .iter()
                    .filter(|(k, _)| k.len() == path.len() + 1 && k.starts_with(&path))
                    .map(|(k, v)| (k[path.len()].clone(), v.clone()))
                    .collect();
                for (attr, value) in copied {
                    self.modules.insert((module.clone(), attr), value);
                }
                return;
            }
        }
        let Some(receiver) = call.receiver() else {
            self.opaque(node);
            return;
        };
        if let Some(setter) = name.strip_suffix('=').filter(|n| !n.is_empty() && args.len() == 1) {
            let value = self.value(&args[0]);
            if let Some(module) = constant_path_of(&receiver) {
                self.modules.insert((module.join("::"), setter.to_string()), value);
            } else if let Some(mut path) = config_chain(&receiver) {
                path.push(setter.to_string());
                self.config.insert(path, value);
            } else {
                self.opaque(node);
            }
            return;
        }
        let Some(key) = self.module_reader(&receiver).filter(|_| call.block().is_none()) else {
            self.opaque(node);
            return;
        };
        let current = self.modules.get(&key).cloned().unwrap_or(Val::Unknown);
        let next = match (name.as_str(), current, args.as_slice()) {
            ("<<" | "add", Val::Set(mut members), [member]) => match self.value(member) {
                Val::Unknown => Val::Unknown,
                member => {
                    if !members.contains(&member) {
                        members.push(member);
                    }
                    Val::Set(members)
                }
            },
            (name, current, _) if !name.ends_with('!') && !matches!(name, "<<" | "add" | "push" | "concat" | "clear" | "delete" | "replace" | "merge" | "update") => current,
            _ => Val::Unknown,
        };
        self.modules.insert(key, next);
    }

    /// `(module, attr)` for `Module.attr`.
    fn module_reader(&self, node: &Node<'_>) -> Option<(String, String)> {
        let call = node.as_call_node()?;
        if call.arguments().is_some() || call.block().is_some() {
            return None;
        }
        let module = constant_path_of(&call.receiver()?)?.join("::");
        Some((module, constant_id_str(&call.name()).to_string()))
    }

    fn config_value(&self, path: &[String]) -> Val {
        if path == ["active_job", "queue_adapter"] {
            return self.queue_adapter.clone();
        }
        if let Some(v) = self.config.get(path) {
            return v.clone();
        }
        // An unset key of a namespace the engine made an OrderedOptions reads as nil.
        if !self.config_opaque && self.namespaces.iter().any(|f| path.len() == f.path.len() + 1 && path.starts_with(&f.path)) {
            return Val::Nil;
        }
        Val::Unknown
    }

    /// `["api_only"]` for `app.config.api_only`, `app` the initializer's block parameter.
    fn app_config_path(&self, node: &Node<'_>) -> Option<Vec<String>> {
        fn chain(node: &Node<'_>, app: &str) -> Option<Vec<String>> {
            if let Some(read) = node.as_local_variable_read_node() {
                return (constant_id_str(&read.name()) == app).then(Vec::new);
            }
            let call = node.as_call_node()?;
            if call.arguments().is_some() || call.block().is_some() {
                return None;
            }
            let mut names = chain(&call.receiver()?, app)?;
            names.push(constant_id_str(&call.name()).to_string());
            Some(names)
        }
        let names = chain(node, self.app.as_deref()?)?;
        (names.first().map(String::as_str) == Some("config")).then(|| names[1..].to_vec())
    }

    fn value(&self, node: &Node<'_>) -> Val {
        if let Some(path) = self.app_config_path(node) {
            return match path.as_slice() {
                [key] => self.app_config.get(key).cloned().unwrap_or(Val::Unknown),
                _ => Val::Unknown,
            };
        }
        if let Some(p) = node.as_parentheses_node() {
            let stmts: Vec<Node<'_>> = p.body().and_then(|b| b.as_statements_node()).map(|s| s.body().iter().collect()).unwrap_or_default();
            return match stmts.as_slice() {
                [only] => self.value(only),
                _ => Val::Unknown,
            };
        }
        if let Some(or) = node.as_or_node() {
            let left = self.value(&or.left());
            return match left.truthy() {
                Some(true) => left,
                Some(false) => self.value(&or.right()),
                None => Val::Unknown,
            };
        }
        if let Some(and) = node.as_and_node() {
            let left = self.value(&and.left());
            return match left.truthy() {
                Some(false) => left,
                Some(true) => self.value(&and.right()),
                None => Val::Unknown,
            };
        }
        let literal = literal_val(node);
        if literal != Val::Unknown {
            return literal;
        }
        let Some(call) = node.as_call_node() else { return Val::Unknown };
        if let Some(path) = config_chain(node).filter(|p| !p.is_empty()) {
            return self.config_value(&path);
        }
        if let Some(key) = self.module_reader(node) {
            return self.modules.get(&key).cloned().unwrap_or(Val::Unknown);
        }
        let name = constant_id_str(&call.name());
        let Some(receiver) = call.receiver() else { return Val::Unknown };
        let recv = self.value(&receiver);
        let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        match (name, &recv, args.as_slice()) {
            ("!", _, []) => recv.truthy().map(|b| Val::Bool(!b)).unwrap_or(Val::Unknown),
            ("nil?", _, []) if recv != Val::Unknown => Val::Bool(recv == Val::Nil),
            ("empty?", Val::Set(members), []) => Val::Bool(members.is_empty()),
            ("empty?", Val::Str(s), []) => Val::Bool(s.is_empty()),
            ("include?", Val::Set(members), [member]) => match self.value(member) {
                Val::Unknown => Val::Unknown,
                member => Val::Bool(members.contains(&member)),
            },
            _ => Val::Unknown,
        }
    }
}

/// `config.active_job.queue_adapter` as `before_initialize` reads it: set
/// in `config/application.rb`, then the production environment file,
/// which both load before it runs; `Nil` when neither sets it.
fn host_queue_adapter<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> Val {
    let mut value = Val::Nil;
    for file in [APPLICATION, "config/environments/production.rb"] {
        let Ok(source) = vfs.read(&dir.join(file)) else { continue };
        let parsed = super::prism::parse_silent(&source);
        struct Writes(Vec<Val>);
        impl<'pr> ruby_prism::Visit<'pr> for Writes {
            fn visit_call_node(&mut self, call: &ruby_prism::CallNode<'pr>) {
                let is_write = constant_id_str(&call.name()) == "queue_adapter="
                    && call.receiver().and_then(|r| config_chain(&r).or_else(|| app_config_chain(&r))).is_some_and(|p| p == ["active_job"]);
                if is_write {
                    let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
                    self.0.push(match args.as_slice() {
                        [value] => literal_val(value),
                        _ => Val::Unknown,
                    });
                }
                ruby_prism::visit_call_node(self, call);
            }
        }
        let mut writes = Writes(Vec::new());
        ruby_prism::Visit::visit(&mut writes, &parsed.node());
        if let Some(last) = writes.0.pop() {
            // Not the last write alone: one under a condition may be the one that ran.
            value = if writes.0.iter().all(|w| *w == last) { last } else { Val::Unknown };
        }
    }
    value
}

/// `["active_job"]` for `Rails.application.config.active_job`.
fn app_config_chain(node: &Node<'_>) -> Option<Vec<String>> {
    let call = node.as_call_node()?;
    let receiver = call.receiver()?;
    let inner = receiver.as_call_node()?;
    if constant_id_str(&inner.name()) != "config" {
        return None;
    }
    let app = inner.receiver()?.as_call_node()?;
    let rails = app.receiver().and_then(|r| constant_path_of(&r))?;
    (constant_id_str(&app.name()) == "application" && rails == ["Rails"]).then(|| vec![constant_id_str(&call.name()).to_string()])
}

/// Whether `node` names one of `modules` or the engine's `config`, the
/// only ways a statement reaches what the evaluator tracks.
fn touches(node: &Node<'_>, modules: &[String]) -> bool {
    struct Finder<'a> {
        modules: &'a [String],
        found: bool,
    }
    impl<'pr> ruby_prism::Visit<'pr> for Finder<'_> {
        fn visit_constant_path_node(&mut self, node: &ruby_prism::ConstantPathNode<'pr>) {
            if constant_path_of(&node.as_node()).is_some_and(|p| self.modules.contains(&p.join("::"))) {
                self.found = true;
            }
            ruby_prism::visit_constant_path_node(self, node);
        }
        fn visit_constant_read_node(&mut self, node: &ruby_prism::ConstantReadNode<'pr>) {
            if self.modules.iter().any(|m| m == constant_id_str(&node.name()).as_ref() as &str) {
                self.found = true;
            }
        }
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            if node.receiver().is_none() && constant_id_str(&node.name()) == "config" {
                self.found = true;
            }
            ruby_prism::visit_call_node(self, node);
        }
    }
    let mut finder = Finder { modules, found: false };
    ruby_prism::Visit::visit(&mut finder, node);
    finder.found
}

/// The host's single-key `config.<key> = <literal>` writes, as boot has
/// them once the environment file has loaded: the `Rails::Application`
/// body, then `config/environments/production.rb`, over Rails' defaults
/// for the keys an engine's initializer reads.
fn host_app_config<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> HashMap<String, Val> {
    let mut out: HashMap<String, Val> = HashMap::default();
    out.insert("api_only".to_string(), Val::Bool(false));
    for file in [APPLICATION, "config/environments/production.rb"] {
        let Ok(source) = vfs.read(&dir.join(file)) else { continue };
        let parsed = super::prism::parse_silent(&source);
        struct Writes(Vec<(String, Val)>);
        impl<'pr> ruby_prism::Visit<'pr> for Writes {
            fn visit_call_node(&mut self, call: &ruby_prism::CallNode<'pr>) {
                let name = constant_id_str(&call.name());
                if let Some(key) = name.strip_suffix('=').filter(|k| !k.is_empty() && !k.ends_with(['=', '!', '<', '>']))
                    && call.receiver().and_then(|r| config_chain(&r)).is_some_and(|p| p.is_empty())
                {
                    let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
                    self.0.push((key.to_string(), args.first().map(literal_val).unwrap_or(Val::Unknown)));
                }
                ruby_prism::visit_call_node(self, call);
            }
        }
        let mut writes = Writes(Vec::new());
        ruby_prism::Visit::visit(&mut writes, &parsed.node());
        let mut seen: HashMap<String, Val> = HashMap::default();
        for (key, value) in writes.0 {
            // Not the last write alone: one under a condition may be the one that ran.
            let merged = match seen.get(&key) {
                Some(prev) if *prev != value => Val::Unknown,
                _ => value,
            };
            seen.insert(key, merged);
        }
        out.extend(seen);
    }
    out
}

/// What each engine's boot blocks settle: the spans of the branches its
/// `before_initialize` and `initializer` blocks do not take, and the
/// `initializer` calls whose blocks run nothing at all.
struct Settled {
    dead: Vec<(String, u32, u32)>,
    quiet: Vec<(String, u32, u32)>,
    replays: Vec<Replay>,
    asset_initializers: Vec<(String, u32)>,
    asset_dirs: Vec<PathBuf>,
    importmaps: Vec<EngineImportmap>,
}

/// An engine's own import map, drawn from its `config/importmap.rb` onto
/// `<module>.importmap` (`importmap_initializer`).
#[derive(Clone, Debug)]
pub(super) struct EngineImportmap {
    pub(super) module: String,
    pub(super) file: PathBuf,
    pub(super) root: PathBuf,
    pub(super) engine: Vec<String>,
}

fn dead_branches<V: Vfs + ?Sized>(vfs: &V, dir: &Path, libs: &[PathBuf], forwarders: &[Forwarder]) -> Settled {
    let queue_adapter = host_queue_adapter(vfs, dir);
    let app_config = host_app_config(vfs, dir);
    let mut config: HashMap<Vec<String>, Val> = HashMap::default();
    if let Ok(source) = vfs.read(&dir.join(APPLICATION)) {
        let parsed = super::prism::parse_silent(&source);
        for (_, class) in find_all_classes_with_scope(&parsed.node()) {
            let is_application = class.superclass().and_then(|s| constant_path_of(&s)).is_some_and(|p| p == ["Rails", "Application"]);
            let Some(body) = class.body().filter(|_| is_application) else { continue };
            for stmt in flatten_statements(body) {
                let Some(call) = stmt.as_call_node() else { continue };
                let name = constant_id_str(&call.name());
                let Some(attr) = name.strip_suffix('=').filter(|a| !a.is_empty()) else { continue };
                let Some(mut path) = call.receiver().and_then(|r| config_chain(&r)) else { continue };
                if !forwarders.iter().any(|f| f.path == path) {
                    continue;
                }
                let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
                path.push(attr.to_string());
                config.insert(path, args.first().map(literal_val).unwrap_or(Val::Unknown));
            }
        }
    }
    let mut settled = Settled { dead: Vec::new(), quiet: Vec::new(), replays: Vec::new(), asset_initializers: Vec::new(), asset_dirs: Vec::new(), importmaps: Vec::new() };
    // importmap-rails sweeps its cache only in development and test, unless the app's own config says otherwise.
    let sweeps = [APPLICATION, "config/environments/production.rb"]
        .iter()
        .any(|f| vfs.read_to_string(&dir.join(f)).is_ok_and(|t| t.contains("sweep_cache")));
    let propshaft = vfs
        .read_to_string(&dir.join("Gemfile.lock"))
        .ok()
        .is_some_and(|text| crate::gems::Lockfile::parse(&text).has("propshaft"));
    let app_module = host_app_module(vfs, dir);
    for lib in libs {
        if !vfs.is_dir(lib) {
            continue;
        }
        for file in super::app::read_rb_files(vfs, lib).unwrap_or_default() {
            let Ok(source) = vfs.read(&file) else { continue };
            if !contains(&source, b"Engine") || !(contains(&source, b"before_initialize") || contains(&source, b"initializer")) {
                continue;
            }
            let lib_sources: Vec<Vec<u8>> = super::app::read_rb_files(vfs, lib).unwrap_or_default().iter().filter_map(|f| vfs.read(f).ok()).collect();
            let parsed = super::prism::parse_silent(&source);
            for (scope, class) in find_all_classes_with_scope(&parsed.node()) {
                let is_engine = class.superclass().and_then(|s| constant_path_of(&s)).is_some_and(|p| p == ["Rails", "Engine"]);
                let Some(body) = class.body().filter(|_| is_engine) else { continue };
                let hooks = flatten_statements(class.body().unwrap());
                let engine_path: Vec<String> = scope.iter().cloned().chain(constant_path_of(&class.constant_path()).unwrap_or_default()).collect();
                let mut modules = HashMap::default();
                for fw in forwarders.iter().filter(|f| f.lib == *lib) {
                    for (attr, value) in defaults(&lib_sources, &fw.module) {
                        modules.insert((fw.module.clone(), attr), value);
                    }
                }
                let mut boot = Boot {
                    file: file.display().to_string(),
                    modules,
                    config: config.clone(),
                    namespaces: forwarders,
                    queue_adapter: queue_adapter.clone(),
                    app_config: app_config.clone(),
                    app: None,
                    dead: Vec::new(),
                    live: Vec::new(),
                    effects: 0,
                    config_opaque: false,
                };
                let statements = flatten_statements(body);
                // Not a use: a block only a `rails` command runs (rake, console, generators, runner) names what the app never loads.
                for stmt in &statements {
                    if let Some(call) = stmt.as_call_node()
                        && call.receiver().is_none()
                        && call.block().is_some()
                        && matches!(constant_id_str(&call.name()).as_ref(), "rake_tasks" | "console" | "generators" | "runner")
                    {
                        let loc = stmt.location();
                        boot.dead.push((boot.file.clone(), loc.start_offset() as u32, loc.end_offset() as u32));
                    }
                }
                // Not source order: Rails runs every `before_initialize` before the engine's initializers.
                for stmt in &statements {
                    if let Some(hook) = config_hook(stmt, "before_initialize") {
                        boot.app = None;
                        boot.statements(&hook);
                    }
                }
                for stmt in statements {
                    if let Some((app, hook)) = initializer_block(&stmt) {
                        boot.app = app;
                        let before = boot.effects;
                        boot.statements(&hook);
                        if boot.effects == before {
                            let loc = stmt.location();
                            settled.quiet.push((boot.file.clone(), loc.start_offset() as u32, loc.end_offset() as u32));
                        }
                    }
                }
                let replayer = Replayer {
                    file: boot.file.clone(),
                    dead: &boot.dead,
                    live: &boot.live,
                    forwarders: forwarders.iter().filter(|f| f.lib == *lib).collect(),
                    host_keys: &config,
                    queue_adapter: &queue_adapter,
                    app: None,
                    app_module: app_module.as_deref(),
                };
                for stmt in hooks {
                    let start = stmt.location().start_offset() as u32;
                    let (phase, hook, app) = if let Some(hook) = config_hook(&stmt, "before_initialize") {
                        (Phase::BeforeInitialize, hook, None)
                    } else if let Some(hook) = config_hook(&stmt, "after_initialize") {
                        (Phase::AfterInitialize, hook, hook_param(&stmt))
                    } else if let Some((app, hook)) = initializer_block(&stmt)
                        && let [only] = hook.as_slice()
                        && let Some(inner) = after_initialize_load_hook(only)
                    {
                        // An initializer whose body is only `ActiveSupport.on_load(:after_initialize) do … end`: the block
                        // runs once the app has initialized, as `config.after_initialize`'s does.
                        (Phase::AfterInitialize, inner, app)
                    } else if let Some((app, hook)) = initializer_block(&stmt) {
                        // Not one the ledger already takes: a quiet one runs nothing, and a load hook's mixins are carried.
                        if settled.quiet.iter().any(|(f, at, _)| *f == boot.file && *at == start) {
                            continue;
                        }
                        // Not replayed: `on_load_reopen` carries its mixins onto the hooked classes, as the hook runs them.
                        if stmt
                            .as_call_node()
                            .and_then(|c| c.block())
                            .and_then(|b| b.as_block_node())
                            .and_then(|b| b.body())
                            .is_some_and(|b| super::on_load_reopen::carries_all(b, &boot.file))
                        {
                            continue;
                        }
                        if let Some(root) = lib.parent()
                            && let Some((module, file)) = importmap_initializer(&hook, app.as_deref(), &sweeps)
                        {
                            settled.asset_initializers.push((boot.file.clone(), start));
                            settled.importmaps.push(EngineImportmap { module, file: root.join(file), root: root.to_path_buf(), engine: engine_path.clone() });
                            continue;
                        }
                        if propshaft
                            && let Some(root) = lib.parent()
                            && let Some(dirs) = asset_path_initializer(&hook, app.as_deref())
                        {
                            settled.asset_initializers.push((boot.file.clone(), start));
                            settled.asset_dirs.extend(dirs.into_iter().map(|d| root.join(d)));
                            continue;
                        }
                        (Phase::Initializer, hook, app)
                    } else {
                        continue;
                    };
                    // Not a source gem's: a call with a position there is judged as the app's own.
                    if super::absence_guards::source_gem_name(&boot.file).is_none() {
                        super::sources::register(&boot.file, &String::from_utf8_lossy(&source));
                    }
                    let replayer = Replayer { app, ..replayer.clone() };
                    if let Some(mut statements) = replayer.block(&hook) {
                        statements.iter_mut().for_each(unlocate_constants);
                        settled.replays.push(Replay { file: boot.file.clone(), start, phase, statements });
                    }
                }
                settled.dead.extend(boot.dead);
            }
        }
    }
    settled
}

// Not given the file its calls have: a constant with a position is looked up in the source index, where the replay's own are not written.
fn unlocate_constants(e: &mut Expr) {
    if matches!(&*e.node, ExprNode::Const { .. }) {
        e.span.file = crate::span::FileId(0);
    }
    e.node.for_each_child_mut(&mut unlocate_constants);
}

/// `Klass.include M` / `Klass.prepend M` run at boot, carried as the
/// reopen `class Klass; include M; end` writes: the class's own surface
/// then has `M`'s methods, as the analysis and every emit read it. A
/// `prepend` is the same mixin while the class defines none of `M`'s
/// methods, which holds for the adapter classes engines extend (Rails'
/// `SolidQueueAdapter` defines the enqueue side, mission_control-jobs'
/// `SolidQueueExt` the inspection side).
fn carry_boot_mixin(app: &mut App, statement: &Expr) -> bool {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*statement.node else { return false };
    if !matches!(method.as_str(), "include" | "prepend") || args.is_empty() {
        return false;
    }
    let ExprNode::Const { path } = &*recv.node else { return false };
    let mixins: Option<Vec<crate::ident::ClassId>> = args
        .iter()
        .map(|a| match &*a.node {
            ExprNode::Const { path } => Some(crate::ident::ClassId(Symbol::from(path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::").as_str()))),
            _ => None,
        })
        .collect();
    let Some(mixins) = mixins else { return false };
    let name = crate::ident::ClassId(Symbol::from(path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::").as_str()));
    // Not a module the app carries no body of: an `include` of nothing the tree defines would fail where the reopen loads.
    if !mixins.iter().all(|m| app.library_classes.iter().any(|lc| lc.name == *m && lc.is_module)) {
        return false;
    }
    if prepend_overlaps(app, &name, &mixins) && method.as_str() == "prepend" {
        return false;
    }
    match app.library_classes.iter_mut().find(|lc| lc.name == name) {
        Some(lc) => {
            for m in mixins {
                crate::dialect::include_statements::appended(&mut lc.include_statements, &lc.include_spans, lc.includes.len(), statement.span);
                lc.includes.push(m);
                lc.include_spans.push(statement.span);
            }
        }
        None => {
            if !BOOT_MIXIN_CLASSES.contains(&name.0.as_str()) {
                return false;
            }
            let count = mixins.len();
            app.library_classes.push(crate::dialect::LibraryClass {
                parent_span: statement.span,
                includes: mixins,
                include_spans: vec![statement.span; count],
                ..crate::dialect::LibraryClass::new(name)
            });
        }
    }
    true
}

/// The runtime classes a boot mixin may reopen: the ones the runtime defines with no method an extension overrides.
const BOOT_MIXIN_CLASSES: &[&str] = &["ActiveJob::QueueAdapters::AsyncAdapter", "ActiveJob::QueueAdapters::SolidQueueAdapter"];

/// Whether the app's own reopen of `name` defines a method one of `mixins` does: then `prepend` is not `include`.
fn prepend_overlaps(app: &App, name: &crate::ident::ClassId, mixins: &[crate::ident::ClassId]) -> bool {
    let Some(own) = app.library_classes.iter().find(|lc| lc.name == *name) else { return false };
    mixins.iter().any(|m| {
        app.library_classes
            .iter()
            .find(|lc| lc.name == *m)
            .is_some_and(|module| module.methods.iter().any(|mm| own.methods.iter().any(|om| om.name == mm.name && om.receiver == mm.receiver)))
    })
}

/// The engines' own import maps (`App::engine_importmaps`).
pub(super) fn importmaps() -> Vec<EngineImportmap> {
    STATE.with(|s| s.borrow().importmaps.clone())
}

/// `M.importmap.draw(root.join("config/importmap.rb"))`, beside the cache
/// sweeper importmap-rails installs only where it sweeps (development and
/// test, `sweeps` when the app's config says otherwise): the module and
/// the file, relative to the engine's root.
fn importmap_initializer(statements: &[Node<'_>], app: Option<&str>, sweeps: &bool) -> Option<(String, String)> {
    let app = app?;
    let mut drawn = None;
    for stmt in statements {
        if let Some(call) = stmt.as_call_node()
            && constant_id_str(&call.name()) == "draw"
            && drawn.is_none()
        {
            let importmap = call.receiver()?.as_call_node()?;
            if constant_id_str(&importmap.name()) != "importmap" || importmap.arguments().is_some() {
                return None;
            }
            let module = constant_path_of(&importmap.receiver()?)?.join("::");
            let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
            let [arg] = args.as_slice() else { return None };
            let join = arg.as_call_node()?;
            let root = join.receiver()?.as_call_node()?;
            if constant_id_str(&join.name()) != "join" || constant_id_str(&root.name()) != "root" || root.receiver().is_some() {
                return None;
            }
            let parts: Vec<Node<'_>> = join.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
            let [part] = parts.as_slice() else { return None };
            let rel = String::from_utf8_lossy(part.as_string_node()?.unescaped()).into_owned();
            if rel.contains("..") || rel.starts_with('/') {
                return None;
            }
            drawn = Some((module, rel));
            continue;
        }
        // `if app.config.importmap.sweep_cache && …`: importmap-rails' default leaves it false in production.
        if let Some(n) = stmt.as_if_node()
            && !*sweeps
            && n.subsequent().is_none()
            && reads_sweep_cache(&n.predicate(), app)
        {
            continue;
        }
        return None;
    }
    drawn
}

fn reads_sweep_cache(node: &Node<'_>, app: &str) -> bool {
    let and_left = node.as_and_node().map(|a| a.left());
    let Some(sweep) = and_left.as_ref().unwrap_or(node).as_call_node() else { return false };
    let Some(importmap) = sweep.receiver().and_then(|r| r.as_call_node()) else { return false };
    let Some(config) = importmap.receiver().and_then(|r| r.as_call_node()) else { return false };
    constant_id_str(&sweep.name()) == "sweep_cache"
        && constant_id_str(&importmap.name()) == "importmap"
        && constant_id_str(&config.name()) == "config"
        && config.receiver().and_then(|r| r.as_local_variable_read_node()).is_some_and(|r| constant_id_str(&r.name()) == app)
}

/// The engine directories Propshaft serves beside the app's (`propshaft::ingest`).
pub(super) fn asset_dirs() -> Vec<PathBuf> {
    STATE.with(|s| s.borrow().asset_dirs.clone())
}

/// An initializer that only adds the engine's own directories to the
/// asset paths: `app.config.assets.paths << root.join("app/javascript")`,
/// beside a `precompile +=`, which Propshaft never reads (it serves every
/// file on its paths). Their relative paths.
fn asset_path_initializer(statements: &[Node<'_>], app: Option<&str>) -> Option<Vec<String>> {
    let app = app?;
    let is_app_assets = |node: &Node<'_>, last: &str| -> bool {
        let Some(call) = node.as_call_node() else { return false };
        if constant_id_str(&call.name()) != last {
            return false;
        }
        let Some(assets) = call.receiver().and_then(|r| r.as_call_node()) else { return false };
        let Some(config) = assets.receiver().and_then(|r| r.as_call_node()) else { return false };
        constant_id_str(&assets.name()) == "assets"
            && constant_id_str(&config.name()) == "config"
            && config.receiver().and_then(|r| r.as_local_variable_read_node()).is_some_and(|r| constant_id_str(&r.name()) == app)
    };
    let mut dirs = Vec::new();
    for stmt in statements {
        if let Some(call) = stmt.as_call_node()
            && constant_id_str(&call.name()) == "<<"
            && call.receiver().is_some_and(|r| is_app_assets(&r, "paths"))
        {
            let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
            let [arg] = args.as_slice() else { return None };
            let join = arg.as_call_node()?;
            let root = join.receiver()?.as_call_node()?;
            if constant_id_str(&join.name()) != "join" || constant_id_str(&root.name()) != "root" || root.receiver().is_some() {
                return None;
            }
            let parts: Vec<Node<'_>> = join.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
            let [part] = parts.as_slice() else { return None };
            let rel = String::from_utf8_lossy(part.as_string_node()?.unescaped()).into_owned();
            if rel.contains("..") || rel.starts_with('/') {
                return None;
            }
            dirs.push(rel);
            continue;
        }
        if let Some(w) = stmt.as_call_operator_write_node()
            && constant_id_str(&w.read_name()) == "precompile"
            && w.receiver().is_some_and(|r| {
                r.as_call_node().is_some_and(|assets| {
                    constant_id_str(&assets.name()) == "assets"
                        && assets.receiver().and_then(|c| c.as_call_node()).is_some_and(|config| {
                            constant_id_str(&config.name()) == "config"
                                && config.receiver().and_then(|r| r.as_local_variable_read_node()).is_some_and(|r| constant_id_str(&r.name()) == app)
                        })
                })
            })
        {
            continue;
        }
        return None;
    }
    (!dirs.is_empty()).then_some(dirs)
}

/// The block parameter of `config.after_initialize do |app| … end`.
fn hook_param(node: &Node<'_>) -> Option<String> {
    let block = node.as_call_node()?.block()?.as_block_node()?;
    let params = block.parameters()?.as_block_parameters_node()?.parameters()?;
    let first = params.requireds().iter().next()?;
    Some(constant_id_str(&first.as_required_parameter_node()?.name()).to_string())
}

/// The module the host's `Rails::Application` sits in (`app.class.module_parent.name`).
fn host_app_module<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> Option<String> {
    let source = vfs.read(&dir.join(APPLICATION)).ok()?;
    let parsed = super::prism::parse_silent(&source);
    find_all_classes_with_scope(&parsed.node()).into_iter().find_map(|(scope, class)| {
        let is_application = class.superclass().and_then(|s| constant_path_of(&s)).is_some_and(|p| p == ["Rails", "Application"]);
        (is_application && !scope.is_empty()).then(|| scope.join("::"))
    })
}

/// An engine boot block read as what boot runs: the branches boot never
/// takes left out, a write to a forwarded config key made on the module
/// the forwarder copies it to (the forwarder itself then copies nothing
/// more), `config.active_job.queue_adapter` the host's adapter, and the
/// app's module name for `app.class.module_parent.name`. A block with
/// anything else it reads of `config` or the app is not replayed.
#[derive(Clone)]
struct Replayer<'a> {
    file: String,
    dead: &'a [(String, u32, u32)],
    live: &'a [(String, u32)],
    forwarders: Vec<&'a Forwarder>,
    host_keys: &'a HashMap<Vec<String>, Val>,
    queue_adapter: &'a Val,
    app: Option<String>,
    app_module: Option<&'a str>,
}

impl Replayer<'_> {
    fn block(&self, nodes: &[Node<'_>]) -> Option<Vec<Expr>> {
        let mut out = Vec::new();
        for (at, node) in nodes.iter().enumerate() {
            let expr = super::expr::ingest_expr(node, &self.file).ok()?;
            let Some(expr) = self.statement(expr)? else { continue };
            // A `next` the replay settled already (`next if true`): nothing after it runs.
            if matches!(&*expr.node, ExprNode::Next { value: None }) {
                return Some(out);
            }
            // An initializer block's `next if cond` leaves the block: the statements after it run only when `cond` is
            // false. Not replayed as written, where a top-level `next` is no Ruby.
            // Either way round: `next unless cond` is read as `if cond then nil else next`.
            let is_next = |e: &Expr| matches!(&*e.node, ExprNode::Next { value: None });
            let is_nil = |e: &Expr| matches!(&*e.node, ExprNode::Lit { value: crate::expr::Literal::Nil });
            if let ExprNode::If { cond, then_branch, else_branch } = &*expr.node
                && ((is_next(then_branch) && is_nil(else_branch)) || (is_nil(then_branch) && is_next(else_branch)))
            {
                let leaves_when_true = is_next(then_branch);
                // Not kept when the condition is already settled true (`Rails.version.to_f >= 6.1`, read as the
                // runtime's version): nothing after it ever runs, or, for `unless`, all of it does.
                if folds_true(cond) {
                    if leaves_when_true {
                        return Some(out);
                    }
                    continue;
                }
                let rest = self.block(&nodes[at + 1..])?;
                let rest = Expr::new(expr.span, ExprNode::Seq { exprs: rest });
                let nil = Expr::new(expr.span, ExprNode::Lit { value: crate::expr::Literal::Nil });
                let (then_branch, else_branch) = if leaves_when_true { (nil, rest) } else { (rest, nil) };
                out.push(Expr::new(expr.span, ExprNode::If { cond: cond.clone(), then_branch, else_branch }));
                return Some(out);
            }
            out.push(expr);
        }
        Some(out)
    }

    fn dead(&self, span: Span) -> bool {
        span.end > span.start
            && span.file == super::sources::file_id(&self.file)
            && self.dead.iter().any(|(file, start, end)| *file == self.file && *start <= span.start && span.end <= *end)
    }

    fn forwarded(&self, chain: &[String]) -> Option<&Forwarder> {
        self.forwarders.iter().copied().find(|f| chain.len() == f.path.len() + 1 && chain.starts_with(&f.path))
    }

    fn module_write(&self, span: Span, module: &str, attr: &Symbol, value: Expr) -> Expr {
        let mut recv = Expr::new(span, ExprNode::Const { path: module.split("::").map(Symbol::from).collect() });
        // Not resolved from the source at its span: that span is the engine's `config.…` write, which never names the module.
        recv.decisions |= crate::expr::GENERATED_CONST_REF;
        Expr::new(span, ExprNode::Send { recv: Some(recv), method: Symbol::from(format!("{}=", attr.as_str())), args: vec![value], block: None, parenthesized: false })
    }

    /// `None` when the statement cannot be replayed; `Some(None)` when boot runs nothing for it.
    fn statement(&self, expr: Expr) -> Option<Option<Expr>> {
        if self.dead(expr.span) {
            return Some(None);
        }
        let span = expr.span;
        match *expr.node {
            ExprNode::Seq { exprs } => {
                let mut kept = Vec::new();
                for e in exprs {
                    kept.extend(self.statement(e)?);
                }
                Some(Some(Expr::new(span, ExprNode::Seq { exprs: kept })))
            }
            ExprNode::If { cond, then_branch, else_branch } => {
                if span.file == super::sources::file_id(&self.file) && self.live.iter().any(|(f, at)| *f == self.file && *at == span.start) {
                    return self.statement(then_branch);
                }
                if self.dead(then_branch.span) {
                    return self.statement(else_branch);
                }
                if self.dead(else_branch.span) {
                    return self.statement(then_branch);
                }
                let cond = self.value(cond)?;
                let nil = || Expr::new(span, ExprNode::Seq { exprs: Vec::new() });
                let then_branch = self.statement(then_branch)?.unwrap_or_else(nil);
                let else_branch = self.statement(else_branch)?.unwrap_or_else(nil);
                Some(Some(Expr::new(span, ExprNode::If { cond, then_branch, else_branch })))
            }
            // The forwarder: each write above already went to the module.
            ExprNode::Send { recv: Some(ref recv), ref method, block: Some(_), .. }
                if method.as_str() == "each" && expr_config_chain(recv).is_some_and(|c| self.forwarders.iter().any(|f| f.path == c)) =>
            {
                Some(None)
            }
            ExprNode::OpAssign { target: LValue::Attr { ref recv, ref name }, op: crate::expr::OpAssignOp::OrOr, ref value }
                if expr_config_chain(recv).is_some() =>
            {
                let mut chain = expr_config_chain(recv)?;
                chain.push(name.as_str().to_string());
                let fw = self.forwarded(&chain)?;
                // Not `||=` on the module: the key is unset unless the host set it, so the engine's value is what the forwarder copies.
                if self.host_keys.contains_key(&chain) {
                    return Some(None);
                }
                Some(Some(self.module_write(span, &fw.module, name, self.value(value.clone())?)))
            }
            ExprNode::Send { recv: Some(ref recv), ref method, ref args, block: None, .. }
                if args.len() == 1 && method.as_str().ends_with('=') && expr_config_chain(recv).is_some() =>
            {
                let name = Symbol::from(method.as_str().trim_end_matches('='));
                let mut chain = expr_config_chain(recv)?;
                chain.push(name.as_str().to_string());
                let fw = self.forwarded(&chain)?;
                Some(Some(self.module_write(span, &fw.module, &name, self.value(args[0].clone())?)))
            }
            ExprNode::Assign { target: LValue::Attr { ref recv, ref name }, ref value } if expr_config_chain(recv).is_some() => {
                let mut chain = expr_config_chain(recv)?;
                chain.push(name.as_str().to_string());
                let fw = self.forwarded(&chain)?;
                Some(Some(self.module_write(span, &fw.module, name, self.value(value.clone())?)))
            }
            _ => self.value(expr).map(Some),
        }
    }

    /// The expression with the host's adapter and app module written in; `None` for any other read of `config` or the app.
    fn value(&self, mut expr: Expr) -> Option<Expr> {
        if let Some(name) = adapter_lookup_new(&expr) {
            let name = self.value(name.clone())?;
            return self.adapter_instance(name, expr.span);
        }
        if let Some(chain) = expr_config_chain(&expr) {
            if chain != ["active_job", "queue_adapter"] {
                return None;
            }
            let value = match self.queue_adapter {
                Val::Sym(s) => Literal::Sym { value: Symbol::from(s.as_str()) },
                Val::Nil => Literal::Nil,
                _ => return None,
            };
            return Some(Expr::new(expr.span, ExprNode::Lit { value }));
        }
        if let Some(app) = &self.app {
            if is_app_module_name(&expr, app) {
                let module = self.app_module?;
                return Some(Expr::new(expr.span, ExprNode::Lit { value: Literal::Str { value: module.to_string() } }));
            }
            if is_app_reader(&expr, app, "credentials") {
                let rails = Expr::new(expr.span, ExprNode::Const { path: vec![Symbol::from("Rails")] });
                let application = Expr::new(expr.span, ExprNode::Send { recv: Some(rails), method: Symbol::from("application"), args: Vec::new(), block: None, parenthesized: false });
                return Some(Expr::new(expr.span, ExprNode::Send { recv: Some(application), method: Symbol::from("credentials"), args: Vec::new(), block: None, parenthesized: false }));
            }
            if matches!(&*expr.node, ExprNode::Var { name, .. } if name.as_str() == app) {
                return None;
            }
        }
        // The application handed on as an argument (Devise's `SecretKeyFinder.new(app)`) is `Rails.application`; one
        // read as a receiver stays refused, as boot does not model what the app answers.
        let mut expr = expr;
        if let Some(app) = &self.app
            && let ExprNode::Send { args, .. } = &mut *expr.node
        {
            for arg in args.iter_mut() {
                if matches!(&*arg.node, ExprNode::Var { name, .. } if name.as_str() == app) {
                    let rails = Expr::new(arg.span, ExprNode::Const { path: vec![Symbol::from("Rails")] });
                    *arg = Expr::new(arg.span, ExprNode::Send { recv: Some(rails), method: Symbol::from("application"), args: Vec::new(), block: None, parenthesized: false });
                }
            }
        }
        let mut ok = true;
        expr.node.for_each_child_mut(&mut |child| {
            if ok {
                match self.value(child.clone()) {
                    Some(v) => *child = v,
                    None => ok = false,
                }
            }
        });
        ok.then_some(expr)
    }
}

impl Replayer<'_> {
    /// Rails' `QueueAdapters.lookup(name).new` reads the constant `"#{name.camelize}Adapter"`; the
    /// adapters this app can run are async and the one it configures, and any other name is the
    /// `NameError` that constant lookup raises.
    fn adapter_instance(&self, name: Expr, span: crate::span::Span) -> Option<Expr> {
        let mut adapters = vec![("async", "AsyncAdapter")];
        match self.queue_adapter {
            Val::Nil => {}
            Val::Sym(s) if s == "async" => {}
            Val::Sym(s) if s == "solid_queue" => adapters.push(("solid_queue", "SolidQueueAdapter")),
            _ => return None,
        }
        let sym = |s: &str| Symbol::from(s);
        let send = |recv: Option<Expr>, method: &str, args: Vec<Expr>| {
            Expr::new(span, ExprNode::Send { recv, method: sym(method), args, block: None, parenthesized: true })
        };
        let scrutinee = send(Some(name.clone()), "to_s", Vec::new());
        let mut arms: Vec<crate::expr::Arm> = adapters
            .into_iter()
            .map(|(key, class)| crate::expr::Arm {
                pattern: crate::expr::Pattern::Lit { value: Literal::Str { value: key.to_string() } },
                guard: None,
                body: send(Some(Expr::new(span, ExprNode::Const { path: vec![sym("ActiveJob"), sym("QueueAdapters"), sym(class)] })), "new", Vec::new()),
            })
            .collect();
        let message = Expr::new(
            span,
            ExprNode::StringInterp {
                parts: vec![
                    crate::expr::InterpPart::Text { value: "uninitialized constant ActiveJob::QueueAdapters::".to_string() },
                    crate::expr::InterpPart::Expr { expr: send(Some(send(Some(name), "to_s", Vec::new())), "camelize", Vec::new()) },
                    crate::expr::InterpPart::Text { value: "Adapter".to_string() },
                ],
            },
        );
        let error = send(Some(Expr::new(span, ExprNode::Const { path: vec![sym("NameError")] })), "new", vec![message]);
        arms.push(crate::expr::Arm { pattern: crate::expr::Pattern::Wildcard, guard: None, body: Expr::new(span, ExprNode::Raise { value: error }) });
        Some(Expr::new(span, ExprNode::Case { scrutinee, arms }))
    }
}

/// The `name` of `ActiveJob::QueueAdapters.lookup(name).new`.
fn adapter_lookup_new(expr: &Expr) -> Option<&Expr> {
    let ExprNode::Send { recv: Some(lookup), method, args, block: None, .. } = &*expr.node else { return None };
    if method.as_str() != "new" || !args.is_empty() {
        return None;
    }
    let ExprNode::Send { recv: Some(adapters), method, args, block: None, .. } = &*lookup.node else { return None };
    let ExprNode::Const { path } = &*adapters.node else { return None };
    let path: Vec<&str> = path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect();
    (method.as_str() == "lookup" && path == ["ActiveJob", "QueueAdapters"] && args.len() == 1).then(|| &args[0])
}

/// `[]` for `config`, `["a", "b"]` for `config.a.b`, as ingested.
fn expr_config_chain(expr: &Expr) -> Option<Vec<String>> {
    let ExprNode::Send { recv, method, args, block: None, .. } = &*expr.node else { return None };
    if !args.is_empty() {
        return None;
    }
    match recv {
        None => (method.as_str() == "config").then(Vec::new),
        Some(r) => {
            let mut chain = expr_config_chain(r)?;
            chain.push(method.as_str().to_string());
            Some(chain)
        }
    }
}

/// `app.<reader>`.
fn is_app_reader(expr: &Expr, app: &str, reader: &str) -> bool {
    matches!(&*expr.node, ExprNode::Send { recv: Some(r), method, args, block: None, .. }
        if method.as_str() == reader && args.is_empty() && matches!(&*r.node, ExprNode::Var { name, .. } if name.as_str() == app))
}

/// `app.class.module_parent.name`.
fn is_app_module_name(expr: &Expr, app: &str) -> bool {
    let mut names = Vec::new();
    let mut cur = expr;
    loop {
        match &*cur.node {
            ExprNode::Send { recv: Some(r), method, args, block: None, .. } if args.is_empty() => {
                names.push(method.as_str().to_string());
                cur = r;
            }
            ExprNode::Var { name, .. } if name.as_str() == app => break,
            _ => return false,
        }
    }
    names == ["name", "module_parent", "class"]
}

/// `Doorkeeper::Rails::Routes.install!`, a gem class method that mixes its helpers into Rails' route DSL
/// (`ActionDispatch::Routing::Mapper.include Doorkeeper::Rails::Routes::Helper`): the route table drew those helpers'
/// routes at transpile time (`gem_routes`), so there is nothing left for it to do at boot.
fn extends_the_route_dsl(app: &App, statement: &Expr, extra_boot: &[Expr]) -> bool {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*statement.node else { return false };
    let ExprNode::Const { path } = &*recv.node else { return false };
    if !args.is_empty() {
        return false;
    }
    let owner = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
    let mapper = |e: &Expr| {
        matches!(&*e.node, ExprNode::Const { path } if path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).eq(["ActionDispatch", "Routing", "Mapper"]))
    };
    // Not a body that also does anything else, which dropping the call would drop too. Its other statements may only run
    // more of the same over a registry (Doorkeeper's `registered_routes.each(&:install!)`, its extensions' routers).
    fn only_mixes_in<'a>(app: &'a App, owner: &str, body: &'a Expr, extra_boot: &'a [Expr], mapper: &dyn Fn(&Expr) -> bool, seen: &mut Vec<*const Expr>) -> bool {
        let statements: &[Expr] = match &*body.node {
            ExprNode::Seq { exprs } => exprs,
            _ => std::slice::from_ref(body),
        };
        !statements.is_empty()
            && statements.iter().all(|e| match &*e.node {
                // Not with a module a call makes (`include(register_helper)`), or a block it is handed (`&record_boot`),
                // which may do more than answer it.
                ExprNode::Send { recv: Some(r), method, args, block: None, .. } if mapper(r) => match method.as_str() {
                    "include" | "prepend" => !args.is_empty() && args.iter().all(|a| matches!(&*a.node, ExprNode::Const { .. })),
                    // Not any send: only one that names the mixin itself (`send(:include, Helper)`).
                    "send" | "__send__" => match args.split_first() {
                        Some((first, modules)) => {
                            matches!(&*first.node, ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if matches!(value.as_str(), "include" | "prepend"))
                                && !modules.is_empty()
                                && modules.iter().all(|a| matches!(&*a.node, ExprNode::Const { .. }))
                        }
                        None => false,
                    },
                    _ => false,
                },
                ExprNode::Send { recv: Some(_), method, args, block: None, .. } if method.as_str() == "each" && args.is_empty() => false,
                ExprNode::Send { recv: Some(registry), method, args, block: Some(block), .. } if method.as_str() == "each" && args.is_empty() => {
                    // Not over a receiver that may do more than answer the registry it holds.
                    if !reads_a_registry(app, registry) {
                        return false;
                    }
                    let Some(name) = symbol_to_proc(block) else { return false };
                    // When we can prove the exact set of class constants ever inserted into
                    // `registry` (often empty when no extension registers routes), check only
                    // those classes' singleton `name` methods. Otherwise fall back to scanning
                    // every library class method (both class and instance) conservatively.
                    if let Some(proven_classes) = proven_registry_classes(app, owner, registry, e as *const Expr, extra_boot) {
                        proven_classes.iter().all(|cls| {
                            let defs: Vec<_> = app
                                .library_classes
                                .iter()
                                .filter(|c| c.name.0.as_str() == cls.as_str())
                                .flat_map(|c| c.methods.iter())
                                .filter(|m| m.receiver == crate::dialect::MethodReceiver::Class && m.name.as_str() == name)
                                .collect();
                            !defs.is_empty()
                                && defs.into_iter().all(|m| {
                                    let at: *const Expr = &m.body;
                                    if seen.contains(&at) {
                                        return true;
                                    }
                                    seen.push(at);
                                    m.params.is_empty() && only_mixes_in(app, cls, &m.body, extra_boot, mapper, seen)
                                })
                        })
                    } else {
                        // Each definition of the name is read, the outer one too; only one already being read counts as
                        // proven, as a cycle.
                        app.library_classes.iter().flat_map(|c| c.methods.iter()).filter(|m| m.name.as_str() == name).all(|m| {
                            let at: *const Expr = &m.body;
                            if seen.contains(&at) {
                                return true;
                            }
                            seen.push(at);
                            m.params.is_empty() && only_mixes_in(app, owner, &m.body, extra_boot, mapper, seen)
                        })
                    }
                }
                _ => false,
            })
    }
    // Every definition of the name, not one: a later `def` of it is the one Ruby runs.
    let definitions: Vec<_> = app
        .library_classes
        .iter()
        .filter(|c| c.name.0.as_str() == owner)
        .flat_map(|c| c.methods.iter())
        .filter(|m| m.receiver == crate::dialect::MethodReceiver::Class && m.name == *method)
        .collect();
    // Not one with parameters: a default runs with the call (`def self.install!(marker = setup)`).
    if definitions.iter().any(|m| !m.params.is_empty()) {
        return false;
    }
    !definitions.is_empty() && definitions.iter().all(|m| only_mixes_in(app, &owner, &m.body, extra_boot, &mapper, &mut vec![&m.body as *const Expr]))
}

/// Prove the exact set of class/module constants that can ever be stored in
/// `owner`'s registry `registry` (e.g. `Doorkeeper::Rails::Routes.registered_routes`).
/// Returns `Some(classes)` only when every mutation or alias of the registry's
/// backing ivar and reader across the entire app is accounted for and every
/// inserted entry is a constant naming a known class/module. Returns `None`
/// whenever any dynamic write or unknown escape could populate the registry
/// with an arbitrary class or instance.
fn proven_registry_classes(
    app: &App,
    owner: &str,
    registry: &Expr,
    current_each: *const Expr,
    extra_boot: &[Expr],
) -> Option<crate::det::HashSet<String>> {
    let ExprNode::Send { recv: None, method: reader_sym, args, block: None, .. } = &*registry.node else {
        return None;
    };
    if !args.is_empty() {
        return None;
    }
    let reader_name = reader_sym.as_str();

    let known_classes: crate::det::HashSet<&str> = app.library_classes.iter().map(|c| c.name.0.as_str()).collect();
    let extended_modules = collect_extended_modules(app, owner, &known_classes)?;

    // Collect the backing ivar name(s) from `owner`'s class-side reader definition(s),
    // including instance methods of modules `owner` `extend`s (e.g. `Doorkeeper::Rails::Routes::Registry`).
    let mut ivars: crate::det::HashSet<String> = crate::det::HashSet::default();
    let mut reader_bodies: Vec<*const Expr> = Vec::new();
    for c in &app.library_classes {
        let want_receiver = if c.name.0.as_str() == owner {
            crate::dialect::MethodReceiver::Class
        } else if extended_modules.contains(c.name.0.as_str()) {
            crate::dialect::MethodReceiver::Instance
        } else {
            continue;
        };
        for m in c.methods.iter().filter(|m| m.receiver == want_receiver && m.name.as_str() == reader_name) {
            reader_bodies.push(&m.body as *const Expr);
            collect_registry_ivars(&m.body, &mut ivars);
        }
    }
    if reader_bodies.is_empty() || ivars.is_empty() {
        return None;
    }

    // Identify 1-hop delegating registration methods on `owner` (or its `extend`ed modules), such as:
    // `def self.register_routes(*routes); registered_routes.concat(routes); end`
    // or `def register_routes(routes); raise ... if ...; LOCK.synchronize { registered_routes << routes }; end`.
    let mut delegating_registrars: crate::det::HashSet<String> = crate::det::HashSet::default();
    let mut registrar_bodies: Vec<*const Expr> = Vec::new();
    for c in &app.library_classes {
        let want_receiver = if c.name.0.as_str() == owner {
            crate::dialect::MethodReceiver::Class
        } else if extended_modules.contains(c.name.0.as_str()) {
            crate::dialect::MethodReceiver::Instance
        } else {
            continue;
        };
        for m in c.methods.iter().filter(|m| m.receiver == want_receiver) {
            if reader_bodies.contains(&(&m.body as *const Expr)) {
                continue;
            }
            if is_param_forwarding_registrar(m, reader_name, &ivars) {
                delegating_registrars.insert(m.name.as_str().to_string());
                registrar_bodies.push(&m.body as *const Expr);
            }
        }
    }

    let owner_segs: Vec<&str> = owner.split("::").collect();
    let ctx = RegistryScanCtx {
        owner,
        owner_segs: &owner_segs,
        reader_name,
        ivars: &ivars,
        delegating_registrars: &delegating_registrars,
        known_classes: &known_classes,
        current_each,
    };
    let mut state = RegistryScanState {
        proven: crate::det::HashSet::default(),
        sound: true,
        owner_escaped: false,
        saw_dynamic_reflection: false,
    };

    let mut scan_expr = |expr: &Expr, scope: &LexicalScope, in_owner: bool, in_boot: bool, value_used: bool| {
        if !state.sound {
            return;
        }
        scan_registry_usage(expr, &ctx, scope, in_owner, in_boot, value_used, false, &mut state);
    };

    for c in &app.library_classes {
        let name = c.name.0.as_str();
        let scope = LexicalScope::for_library_class(c);
        let in_owner = name == owner || extended_modules.contains(name);
        for m in &c.methods {
            for p in &m.params {
                if let Some(def) = &p.default {
                    scan_expr(def, &scope, in_owner, false, true);
                }
            }
            let ptr = &m.body as *const Expr;
            if reader_bodies.contains(&ptr) || registrar_bodies.contains(&ptr) {
                continue;
            }
            scan_expr(&m.body, &scope, in_owner, false, true);
        }
        for e in c.calls() {
            scan_expr(e, &scope, in_owner, false, false);
        }
        for e in c.ran.variables() {
            scan_expr(e, &scope, in_owner, false, true);
        }
        for (_, e) in &c.constants {
            scan_expr(e, &scope, in_owner, false, true);
        }
    }
    for model in &app.models {
        let scope = LexicalScope::for_name_only(model.name.0.as_str());
        for item in &model.body {
            match item {
                crate::dialect::ModelBodyItem::Method { method, .. } => {
                    for p in &method.params {
                        if let Some(def) = &p.default {
                            scan_expr(def, &scope, false, false, true);
                        }
                    }
                    scan_expr(&method.body, &scope, false, false, true);
                }
                crate::dialect::ModelBodyItem::Scope { scope: model_scope, .. } => {
                    for p in &model_scope.params {
                        if let Some(def) = &p.default {
                            scan_expr(def, &scope, false, false, true);
                        }
                    }
                    scan_expr(&model_scope.body, &scope, false, false, true);
                }
                crate::dialect::ModelBodyItem::Unknown { expr, .. } => scan_expr(expr, &scope, false, false, false),
                _ => {}
            }
        }
    }
    for ctrl in &app.controllers {
        let scope = LexicalScope::for_name_only(ctrl.name.0.as_str());
        for item in &ctrl.body {
            match item {
                crate::dialect::ControllerBodyItem::Action { action, .. } => {
                    for (_, def) in &action.opt_params {
                        scan_expr(def, &scope, false, false, true);
                    }
                    for (_, def) in &action.kw_params {
                        if let Some(def) = def {
                            scan_expr(def, &scope, false, false, true);
                        }
                    }
                    scan_expr(&action.body, &scope, false, false, true);
                }
                crate::dialect::ControllerBodyItem::ClassMethod { method, .. } => {
                    for p in &method.params {
                        if let Some(def) = &p.default {
                            scan_expr(def, &scope, false, false, true);
                        }
                    }
                    scan_expr(&method.body, &scope, false, false, true);
                }
                crate::dialect::ControllerBodyItem::ClassIvarInit { expr, .. } => scan_expr(expr, &scope, false, false, true),
                crate::dialect::ControllerBodyItem::Unknown { expr, .. } => scan_expr(expr, &scope, false, false, false),
                _ => {}
            }
        }
    }
    let top_level = LexicalScope::top_level();
    for fp in &app.file_programs {
        for item in &fp.items {
            if let crate::app::ProgramItem::Statement(e) = item {
                scan_expr(e, &top_level, false, true, false);
            }
        }
    }
    for e in &app.boot_program {
        scan_expr(e, &top_level, false, true, false);
    }
    for e in extra_boot {
        scan_expr(e, &top_level, false, true, false);
    }
    if let Some(seeds) = &app.seeds {
        scan_expr(seeds, &top_level, false, true, false);
    }

    if state.saw_dynamic_reflection && state.owner_escaped {
        state.sound = false;
    }

    state.sound.then_some(state.proven)
}

enum LexicalScope {
    /// Exact Ruby lexical nesting (outermost first, innermost last), e.g.
    /// `["Demo", "Demo::Caller"]` for `module Demo; class Caller`, or
    /// `["Demo::Caller"]` for compact `class Demo::Caller`, or `[]` at top level.
    Exact(Vec<String>),
    /// Full constant name when opened lexical segments are unavailable (models,
    /// controllers, or repeated-segment names): the innermost scope is opened,
    /// and any intermediate prefix match declines the proof conservatively.
    UnknownNesting(String),
}

impl LexicalScope {
    fn top_level() -> Self {
        Self::Exact(Vec::new())
    }

    fn for_library_class(lc: &crate::dialect::LibraryClass) -> Self {
        let full = lc.name.0.as_str().trim_start_matches("::");
        if full.is_empty() {
            return Self::top_level();
        }
        let segs: Vec<&str> = full.split("::").collect();
        if segs.len() == 1 {
            return Self::Exact(vec![full.to_string()]);
        }
        let mut distinct = crate::det::HashSet::default();
        if segs.iter().any(|s| !distinct.insert(*s)) {
            return Self::UnknownNesting(full.to_string());
        }
        let mut opened = Vec::with_capacity(segs.len());
        for i in 1..segs.len() {
            if !lc.unopened_name_segments.iter().any(|u| u.as_str() == segs[i]) {
                opened.push(segs[..i].join("::"));
            }
        }
        opened.push(full.to_string());
        Self::Exact(opened)
    }

    fn for_name_only(name: &str) -> Self {
        let full = name.trim_start_matches("::");
        if full.is_empty() {
            Self::top_level()
        } else if !full.contains("::") {
            Self::Exact(vec![full.to_string()])
        } else {
            Self::UnknownNesting(full.to_string())
        }
    }
}

fn resolve_const_in_scope(
    scope: &LexicalScope,
    path: &[crate::ident::Symbol],
    known_classes: &crate::det::HashSet<&str>,
) -> Option<String> {
    let rooted = path.first().is_some_and(|s| s.as_str().is_empty() || s.as_str().starts_with("::"));
    let rel = path
        .iter()
        .map(|s| s.as_str().trim_start_matches("::"))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("::");
    if rel.is_empty() {
        return None;
    }
    if rooted {
        return known_classes.contains(rel.as_str()).then_some(rel);
    }
    match scope {
        LexicalScope::Exact(nesting) => {
            for prefix in nesting.iter().rev() {
                let candidate = format!("{prefix}::{rel}");
                if known_classes.contains(candidate.as_str()) {
                    return Some(candidate);
                }
            }
            known_classes.contains(rel.as_str()).then_some(rel)
        }
        LexicalScope::UnknownNesting(full) => {
            let innermost = format!("{full}::{rel}");
            if known_classes.contains(innermost.as_str()) {
                return Some(innermost);
            }
            let segs: Vec<&str> = full.split("::").collect();
            for i in 1..segs.len() {
                let candidate = format!("{}::{rel}", segs[..i].join("::"));
                if known_classes.contains(candidate.as_str()) {
                    return None;
                }
            }
            known_classes.contains(rel.as_str()).then_some(rel)
        }
    }
}

fn collect_extended_modules(
    app: &App,
    owner: &str,
    known_classes: &crate::det::HashSet<&str>,
) -> Option<crate::det::HashSet<String>> {
    let mut extended: crate::det::HashSet<String> = crate::det::HashSet::default();
    let mut queue: Vec<String> = Vec::new();
    for c in app.library_classes.iter().filter(|c| c.name.0.as_str() == owner) {
        let c_scope = LexicalScope::for_library_class(c);
        for call in c.calls() {
            let ExprNode::Send { recv: None, method, args, block: None, .. } = &*call.node else {
                continue;
            };
            if method.as_str() != "extend" {
                continue;
            }
            for arg in args {
                let ExprNode::Const { path } = &*arg.node else {
                    return None;
                };
                if let Some(resolved) = resolve_const_in_scope(&c_scope, path, known_classes)
                    && extended.insert(resolved.clone())
                {
                    queue.push(resolved);
                }
            }
        }
    }
    while let Some(mod_name) = queue.pop() {
        for c in app.library_classes.iter().filter(|c| c.name.0.as_str() == mod_name.as_str()) {
            for inc in &c.includes {
                let name = inc.0.as_str().trim_start_matches("::");
                if known_classes.contains(name) && extended.insert(name.to_string()) {
                    queue.push(name.to_string());
                }
            }
        }
    }
    Some(extended)
}

fn collect_registry_ivars(expr: &Expr, out: &mut crate::det::HashSet<String>) {
    match &*expr.node {
        ExprNode::Ivar { name } => {
            out.insert(name.as_str().to_string());
        }
        ExprNode::OpAssign { target: crate::expr::LValue::Ivar { name }, .. } => {
            out.insert(name.as_str().to_string());
        }
        _ => {}
    }
    expr.node.for_each_child(&mut |child| collect_registry_ivars(child, out));
}

fn mentions_registry_or_reflection(
    expr: &Expr,
    reader_name: &str,
    ivars: &crate::det::HashSet<String>,
) -> bool {
    match &*expr.node {
        ExprNode::Ivar { name } if ivars.contains(name.as_str()) => return true,
        ExprNode::Assign { .. } | ExprNode::OpAssign { .. } => {
            return true;
        }
        ExprNode::Send { method, .. }
            if method.as_str() == reader_name
                || matches!(
                    method.as_str(),
                    "send" | "__send__" | "public_send" | "instance_variable_get" | "instance_variable_set"
                ) =>
        {
            return true;
        }
        _ => {}
    }
    let mut found = false;
    expr.node.for_each_child(&mut |child| {
        if !found && mentions_registry_or_reflection(child, reader_name, ivars) {
            found = true;
        }
    });
    found
}

fn is_pure_raise_guard(
    expr: &Expr,
    reader_name: &str,
    ivars: &crate::det::HashSet<String>,
) -> bool {
    let ExprNode::If { then_branch, else_branch, .. } = &*expr.node else {
        return false;
    };
    let is_raise = |e: &Expr| {
        matches!(&*e.node, ExprNode::Send { recv: None, method, .. } if matches!(method.as_str(), "raise" | "fail"))
    };
    let is_nil = |e: &Expr| matches!(&*e.node, ExprNode::Lit { value: Literal::Nil });
    ((is_raise(then_branch) && is_nil(else_branch)) || (is_nil(then_branch) && is_raise(else_branch)))
        && !mentions_registry_or_reflection(expr, reader_name, ivars)
}

fn is_registry_push_stmt(
    stmt: &Expr,
    reader_name: &str,
    ivars: &crate::det::HashSet<String>,
    param_names: &crate::det::HashSet<&str>,
) -> bool {
    let stmt = match &*stmt.node {
        ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
        _ => stmt,
    };
    // Allow `LOCK.synchronize { registered_routes << routes }`.
    if let ExprNode::Send { recv: Some(lock), method, args, block: Some(block), .. } = &*stmt.node
        && method.as_str() == "synchronize"
        && args.is_empty()
        && matches!(&*lock.node, ExprNode::Const { .. })
        && let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. } = &*block.node
        && params.is_empty()
        && extra_params.is_empty()
    {
        return is_registry_push_stmt(body, reader_name, ivars, param_names);
    }
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*stmt.node else {
        return false;
    };
    if !matches!(method.as_str(), "<<" | "push" | "add" | "append" | "concat" | "merge" | "unshift") {
        return false;
    }
    let targets_registry = match &*recv.node {
        ExprNode::Ivar { name } => ivars.contains(name.as_str()),
        ExprNode::Send { recv: None, method, args, block: None, .. } => {
            method.as_str() == reader_name && args.is_empty()
        }
        _ => false,
    };
    targets_registry
        && !args.is_empty()
        && args.iter().all(|a| matches!(&*a.node, ExprNode::Var { name, .. } if param_names.contains(name.as_str())))
}

fn is_param_forwarding_registrar(
    m: &crate::dialect::MethodDef,
    reader_name: &str,
    ivars: &crate::det::HashSet<String>,
) -> bool {
    if m.params.is_empty() {
        return false;
    }
    // Not a registrar with default parameters: an omitted call-site argument would insert
    // the default class without any call site naming it.
    if m.params.iter().any(|p| p.default.is_some()) {
        return false;
    }
    let param_names: crate::det::HashSet<&str> = m.params.iter().map(|p| p.name.as_str()).collect();
    let stmts: &[Expr] = match &*m.body.node {
        ExprNode::Seq { exprs } => exprs,
        _ => std::slice::from_ref(&m.body),
    };
    let mut saw_push = false;
    !stmts.is_empty()
        && stmts.iter().all(|stmt| {
            if is_registry_push_stmt(stmt, reader_name, ivars, &param_names) {
                saw_push = true;
                true
            } else {
                is_pure_raise_guard(stmt, reader_name, ivars)
            }
        })
        && saw_push
}

fn const_class_name<'a>(
    expr: &Expr,
    scope: &LexicalScope,
    known_classes: &crate::det::HashSet<&'a str>,
) -> Option<String> {
    let ExprNode::Const { path } = &*expr.node else { return None };
    resolve_const_in_scope(scope, path, known_classes)
}

struct RegistryScanCtx<'a> {
    owner: &'a str,
    owner_segs: &'a [&'a str],
    reader_name: &'a str,
    ivars: &'a crate::det::HashSet<String>,
    delegating_registrars: &'a crate::det::HashSet<String>,
    known_classes: &'a crate::det::HashSet<&'a str>,
    current_each: *const Expr,
}

struct RegistryScanState {
    proven: crate::det::HashSet<String>,
    sound: bool,
    owner_escaped: bool,
    saw_dynamic_reflection: bool,
}

fn const_path_matches_owner(path: &[crate::ident::Symbol], owner_segs: &[&str]) -> bool {
    let segs: Vec<&str> = path
        .iter()
        .map(|s| s.as_str().trim_start_matches("::"))
        .filter(|s| !s.is_empty())
        .collect();
    !segs.is_empty() && segs.len() <= owner_segs.len() && owner_segs.ends_with(&segs)
}

fn is_reflective_method(name: &str) -> bool {
    matches!(
        name,
        "send"
            | "__send__"
            | "public_send"
            | "instance_variable_get"
            | "instance_variable_set"
            | "method"
            | "public_method"
    )
}

fn is_eval_method(name: &str) -> bool {
    matches!(
        name,
        "class_eval" | "module_eval" | "instance_eval" | "class_exec" | "module_exec" | "instance_exec"
    )
}

fn scan_registry_usage(
    expr: &Expr,
    ctx: &RegistryScanCtx<'_>,
    scope: &LexicalScope,
    in_owner: bool,
    in_boot: bool,
    value_used: bool,
    as_send_recv: bool,
    state: &mut RegistryScanState,
) {
    if !state.sound {
        return;
    }
    let is_registry_ref = |e: &Expr| -> bool {
        match &*e.node {
            ExprNode::Ivar { name } if in_owner => ctx.ivars.contains(name.as_str()),
            ExprNode::Send { method, args, block: None, .. } => {
                method.as_str() == ctx.reader_name && args.is_empty()
            }
            _ => false,
        }
    };
    match &*expr.node {
        ExprNode::Seq { exprs } => {
            if let Some((last, init)) = exprs.split_last() {
                for stmt in init {
                    scan_registry_usage(stmt, ctx, scope, in_owner, in_boot, false, false, state);
                }
                scan_registry_usage(last, ctx, scope, in_owner, in_boot, value_used, false, state);
            }
            return;
        }
        ExprNode::If { cond, then_branch, else_branch } => {
            scan_registry_usage(cond, ctx, scope, in_owner, in_boot, true, false, state);
            scan_registry_usage(then_branch, ctx, scope, in_owner, in_boot, value_used, false, state);
            scan_registry_usage(else_branch, ctx, scope, in_owner, in_boot, value_used, false, state);
            return;
        }
        ExprNode::While { cond, body, .. } => {
            scan_registry_usage(cond, ctx, scope, in_owner, in_boot, true, false, state);
            scan_registry_usage(body, ctx, scope, in_owner, in_boot, false, false, state);
            return;
        }
        ExprNode::BeginRescue { body, rescues, else_branch, ensure, .. } => {
            let body_used = if else_branch.is_some() { false } else { value_used };
            scan_registry_usage(body, ctx, scope, in_owner, in_boot, body_used, false, state);
            for r in rescues {
                for cls in &r.classes {
                    scan_registry_usage(cls, ctx, scope, in_owner, in_boot, true, false, state);
                }
                scan_registry_usage(&r.body, ctx, scope, in_owner, in_boot, value_used, false, state);
            }
            if let Some(el) = else_branch {
                scan_registry_usage(el, ctx, scope, in_owner, in_boot, value_used, false, state);
            }
            if let Some(en) = ensure {
                scan_registry_usage(en, ctx, scope, in_owner, in_boot, false, false, state);
            }
            return;
        }
        ExprNode::RescueModifier { expr: inner, fallback } => {
            scan_registry_usage(inner, ctx, scope, in_owner, in_boot, value_used, false, state);
            scan_registry_usage(fallback, ctx, scope, in_owner, in_boot, value_used, false, state);
            return;
        }
        ExprNode::Const { path } if !as_send_recv && const_path_matches_owner(path, ctx.owner_segs) => {
            state.owner_escaped = true;
            return;
        }
        ExprNode::MethodRef { recv, name } => {
            if name.as_str() == ctx.reader_name
                || ctx.delegating_registrars.contains(name.as_str())
                || is_reflective_method(name.as_str())
                || is_eval_method(name.as_str())
            {
                state.sound = false;
                return;
            }
            if let Some(r) = recv {
                scan_registry_usage(r, ctx, scope, in_owner, in_boot, true, true, state);
            }
            return;
        }
        // Allowed: `registered_routes.each(&:...)` when its return value cannot escape
        // (or is the installer `each` statement currently under proof).
        ExprNode::Send { recv: Some(r), method, args, block: Some(blk), .. }
            if is_registry_ref(r) && method.as_str() == "each" && args.is_empty() && symbol_to_proc(blk).is_some() =>
        {
            if value_used && !std::ptr::eq(expr, ctx.current_each) {
                state.sound = false;
                return;
            }
            if let ExprNode::Send { recv: Some(reader_recv), .. } = &*r.node {
                scan_registry_usage(reader_recv, ctx, scope, in_owner, in_boot, true, true, state);
            }
            return;
        }
        // Allowed: pushing known class constants directly into the registry when the
        // returned collection is not captured or chained further.
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if is_registry_ref(r) && matches!(method.as_str(), "<<" | "push" | "add" | "append" | "unshift") =>
        {
            if value_used || args.is_empty() {
                state.sound = false;
                return;
            }
            if let ExprNode::Send { recv: Some(reader_recv), .. } = &*r.node {
                scan_registry_usage(reader_recv, ctx, scope, in_owner, in_boot, true, true, state);
                if !state.sound {
                    return;
                }
            }
            for arg in args {
                if let Some(cls) = const_class_name(arg, scope, ctx.known_classes) {
                    state.proven.insert(cls);
                } else {
                    state.sound = false;
                    return;
                }
            }
            return;
        }
        // Allowed: calling a proven delegating registrar with known class constants
        // when its return value is not captured or chained further.
        ExprNode::Send { recv, method, args, block: None, .. }
            if ctx.delegating_registrars.contains(method.as_str()) =>
        {
            if value_used {
                state.sound = false;
                return;
            }
            if let Some(r) = recv {
                scan_registry_usage(r, ctx, scope, in_owner, in_boot, true, true, state);
                if !state.sound {
                    return;
                }
            }
            for arg in args {
                if let Some(cls) = const_class_name(arg, scope, ctx.known_classes) {
                    state.proven.insert(cls);
                } else {
                    state.sound = false;
                    return;
                }
            }
            return;
        }
        // Any other call to the reader, registrar, reflective dispatch, or *_eval/*_exec.
        ExprNode::Send { recv, method, args, block, .. } => {
            if method.as_str() == ctx.reader_name || ctx.delegating_registrars.contains(method.as_str()) {
                state.sound = false;
                return;
            }
            if matches!(method.as_str(), "const_get" | "constantize" | "safe_constantize") {
                let tail = ctx.owner_segs.last().copied().unwrap_or("");
                let mentions_tail = |e: &Expr| match &*e.node {
                    ExprNode::Lit { value: Literal::Str { value } } => value.contains(tail),
                    ExprNode::Lit { value: Literal::Sym { value } } => value.as_str().contains(tail),
                    _ => true,
                };
                if recv.as_ref().is_some_and(|r| mentions_tail(r)) || args.iter().any(mentions_tail) {
                    state.owner_escaped = true;
                }
            }
            let targets_owner = match recv {
                None => in_owner,
                Some(r) => match &*r.node {
                    ExprNode::SelfRef => in_owner,
                    ExprNode::Const { path } => const_path_matches_owner(path, ctx.owner_segs),
                    _ => false,
                },
            };
            if is_reflective_method(method.as_str()) {
                let first_lit = args.first().and_then(|arg| match &*arg.node {
                    ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str()),
                    ExprNode::Lit { value: Literal::Str { value } } => Some(value.as_str()),
                    _ => None,
                });
                if let Some(s) = first_lit {
                    let stripped = s.strip_prefix('@').unwrap_or(s);
                    if s == ctx.reader_name
                        || ctx.ivars.contains(stripped)
                        || ctx.ivars.contains(s)
                        || ctx.delegating_registrars.contains(s)
                        || is_reflective_method(s)
                        || is_eval_method(s)
                    {
                        state.sound = false;
                        return;
                    }
                } else {
                    if in_boot || targets_owner {
                        state.sound = false;
                        return;
                    }
                    state.saw_dynamic_reflection = true;
                }
            }
            let eval_call = is_eval_method(method.as_str());
            if eval_call && !args.is_empty() && matches!(method.as_str(), "class_eval" | "module_eval" | "instance_eval") {
                if in_boot || targets_owner {
                    state.sound = false;
                    return;
                }
                state.saw_dynamic_reflection = true;
            }
            if let Some(r) = recv {
                scan_registry_usage(r, ctx, scope, in_owner, in_boot, true, true, state);
            }
            for arg in args {
                scan_registry_usage(arg, ctx, scope, in_owner, in_boot, true, false, state);
            }
            if let Some(b) = block {
                if eval_call {
                    let non_owner_const = recv.as_ref().is_some_and(|r| {
                        matches!(&*r.node, ExprNode::Const { path } if !const_path_matches_owner(path, ctx.owner_segs))
                    });
                    if targets_owner || (in_boot && !non_owner_const) {
                        scan_registry_usage(b, ctx, scope, true, in_boot, true, false, state);
                    } else {
                        if !non_owner_const && mentions_registry_or_reflection(b, ctx.reader_name, ctx.ivars) {
                            state.saw_dynamic_reflection = true;
                        }
                        scan_registry_usage(b, ctx, scope, in_owner, in_boot, true, false, state);
                    }
                } else {
                    scan_registry_usage(b, ctx, scope, in_owner, in_boot, true, false, state);
                }
            }
            return;
        }
        ExprNode::Ivar { name } if in_owner && ctx.ivars.contains(name.as_str()) => {
            state.sound = false;
            return;
        }
        ExprNode::Assign { target: crate::expr::LValue::Ivar { name }, .. }
        | ExprNode::OpAssign { target: crate::expr::LValue::Ivar { name }, .. }
            if in_owner && ctx.ivars.contains(name.as_str()) =>
        {
            state.sound = false;
            return;
        }
        _ => {}
    }
    expr.node.for_each_child(&mut |child| {
        scan_registry_usage(child, ctx, scope, in_owner, in_boot, true, false, state);
    });
}

/// Whether `recv` only reads a registry an instance variable holds: a reader whose every definition answers `@x`, or
/// `@x ||= <a new collection>`, maybe under a lock's `synchronize` (Doorkeeper's `registered_routes`).
fn reads_a_registry(app: &App, recv: &Expr) -> bool {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*recv.node else { return false };
    if !args.is_empty() {
        return false;
    }
    // Not any literal or constructor: an element (`[register_router]`) or a collection class of the gem's may do more.
    fn fresh(value: &Expr) -> bool {
        match &*value.node {
            ExprNode::Array { elements, .. } => elements.is_empty(),
            ExprNode::Hash { entries, .. } => entries.is_empty(),
            ExprNode::Send { recv: Some(r), method, args, block: None, .. } => {
                method.as_str() == "new"
                    && args.is_empty()
                    && matches!(&*r.node, ExprNode::Const { path } if path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).eq(["Set"])
                        || path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).eq(["Array"])
                        || path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).eq(["Hash"]))
            }
            _ => false,
        }
    }
    fn only_reads(e: &Expr) -> bool {
        let e = match &*e.node {
            ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
            _ => e,
        };
        match &*e.node {
            ExprNode::Ivar { .. } => true,
            ExprNode::OpAssign { target: crate::expr::LValue::Ivar { .. }, value, .. } => fresh(value),
            ExprNode::Send { recv: Some(lock), method, args, block: Some(block), .. }
                if method.as_str() == "synchronize" && args.is_empty() && matches!(&*lock.node, ExprNode::Const { .. }) =>
            {
                // Not a block with parameters: a default runs before the read.
                matches!(&*block.node, ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. }
                    if params.is_empty() && extra_params.is_empty() && only_reads(body))
            }
            _ => false,
        }
    }
    let readers: Vec<_> = app.library_classes.iter().flat_map(|c| c.methods.iter()).filter(|m| m.name == *method).collect();
    !readers.is_empty() && readers.iter().all(|m| m.params.is_empty() && only_reads(&m.body))
}

/// `m` of a `&:m` block, which ingest writes as `{ |x| x.m }`.
fn symbol_to_proc(block: &Expr) -> Option<&str> {
    // Not a block with more parameters than the one: an optional one's default runs on every element.
    let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. } = &*block.node else { return None };
    if !extra_params.is_empty() {
        return None;
    }
    let [param] = params.as_slice() else { return None };
    match &*body.node {
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if args.is_empty() && matches!(&*r.node, ExprNode::Var { name, .. } if name == param) =>
        {
            Some(method.as_str())
        }
        _ => None,
    }
}

/// `initializer "name" do |app| … end`: the block's app parameter and statements.
fn initializer_block<'pr>(node: &Node<'pr>) -> Option<(Option<String>, Vec<Node<'pr>>)> {
    let call = node.as_call_node()?;
    if call.receiver().is_some() || constant_id_str(&call.name()) != "initializer" {
        return None;
    }
    let block = call.block()?.as_block_node()?;
    let app = block
        .parameters()
        .and_then(|p| p.as_block_parameters_node())
        .and_then(|p| p.parameters())
        .and_then(|p| p.requireds().iter().next())
        .and_then(|p| p.as_required_parameter_node().map(|p| constant_id_str(&p.name()).to_string()));
    Some((app, block.body().map(|b| flatten_statements(b)).unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmp(l: Expr, op: &str, r: Expr) -> Expr {
        let node = ExprNode::Send { recv: Some(l), method: Symbol::from(op), args: vec![r], block: None, parenthesized: false };
        Expr::new(crate::span::Span::synthetic(), node)
    }
    fn int(v: i64) -> Expr {
        Expr::new(crate::span::Span::synthetic(), ExprNode::Lit { value: Literal::Int { value: v } })
    }
    fn and(left: Expr, right: Expr) -> Expr {
        let node = ExprNode::BoolOp { op: crate::expr::BoolOpKind::And, surface: Default::default(), left, right };
        Expr::new(crate::span::Span::synthetic(), node)
    }

    #[test]
    fn integers_past_two_to_the_53_compare_exactly() {
        assert_eq!(settles(&cmp(int(9007199254740993), ">", int(9007199254740992))), Some(true));
    }

    #[test]
    fn a_false_right_operand_does_not_settle_an_unsettled_left_one() {
        let float = Expr::new(crate::span::Span::synthetic(), ExprNode::Lit { value: Literal::Float { value: 1.0 } });
        let unsettled = cmp(int(8), "<", Expr::new(crate::span::Span::synthetic(), ExprNode::Lit { value: Literal::Str { value: "3".into() } }));
        assert_eq!(settles(&and(unsettled, cmp(int(1), ">", int(2)))), None);
        assert_eq!(settles(&and(cmp(int(8), ">=", int(3)), cmp(float, "<", int(2)))), Some(true));
    }

    fn dead_after(source: &str) -> usize {
        let parsed = super::super::prism::parse_silent(source.as_bytes());
        let root = parsed.node();
        let program = root.as_program_node().unwrap();
        let nodes: Vec<Node<'_>> = program.statements().body().iter().collect();
        let mut modules = HashMap::default();
        modules.insert(("Relay".to_string(), "adapters".to_string()), Val::Set(Vec::new()));
        modules.insert(("Relay".to_string(), "flag".to_string()), Val::Bool(false));
        let mut boot = Boot {
            file: "engine.rb".to_string(),
            modules,
            config: HashMap::default(),
            namespaces: &[],
            queue_adapter: Val::Nil,
            app_config: HashMap::default(),
            app: None,
            dead: Vec::new(),
            live: Vec::new(),
            effects: 0,
            config_opaque: false,
        };
        boot.statements(&nodes);
        boot.dead.len()
    }

    #[test]
    fn a_set_member_added_by_name_settles_a_later_branch() {
        assert_eq!(dead_after("Relay.adapters << :solid_queue\nif Relay.adapters.include?(:resque)\n  a\nend\n"), 1);
    }

    #[test]
    fn a_write_in_one_branch_of_an_unsettled_if_settles_nothing_after_it() {
        assert_eq!(dead_after("if Relay.other\nelse\n  Relay.flag = true\nend\nif Relay.flag\n  a\nelse\n  b\nend\n"), 0);
    }

    #[test]
    fn a_statement_it_cannot_follow_unsettles_what_it_names() {
        assert_eq!(dead_after("[:resque].each { |a| Relay.adapters << a }\nif Relay.adapters.include?(:resque)\n  a\nend\n"), 0);
    }

    #[test]
    fn a_key_is_a_whole_word() {
        assert_eq!(mentions(b"Jobs.base = 1\nJobs.base_x = 2\nX::Jobs.base\n", "Jobs.base"), 1);
    }

    fn parse_boot_stmts(src: &str) -> Vec<Expr> {
        let mut classes = crate::ingest::ingest_library_classes(
            format!("module BootProbe\n  def self.run\n{src}\n  end\nend\n").as_bytes(),
            "boot_probe.rb",
        )
        .expect("parse boot probe");
        let body = classes.remove(0).methods.remove(0).body;
        match *body.node {
            ExprNode::Seq { exprs } => exprs,
            _ => vec![body],
        }
    }

    fn base_registry_app(extra_lib: &str, boot_src: &str) -> (App, Expr) {
        let lib = format!(
            r#"
module Demo
  module Helper; end
  module Good
    def self.install!
      ActionDispatch::Routing::Mapper.include(Demo::Helper)
    end
  end
  module Bad
    def self.install!
      setup_state!
    end
  end
  module Registry
    LOCK = Mutex.new
    def registered_routes
      LOCK.synchronize {{ @registered_routes ||= Set.new }}
    end
    def register_routes(router)
      LOCK.synchronize {{ registered_routes << router }}
    end
  end
  class Routes
    extend Registry
    def self.install!
      ActionDispatch::Routing::Mapper.send(:include, Demo::Helper)
      registered_routes.each(&:install!)
    end
  end
end
{extra_lib}
"#
        );
        let mut app = App::default();
        app.library_classes = crate::ingest::ingest_library_classes(lib.as_bytes(), "demo.rb").expect("ingest demo");
        app.boot_program = parse_boot_stmts(boot_src);
        let call = parse_boot_stmts("Demo::Routes.install!").remove(0);
        (app, call)
    }

    #[test]
    fn registry_proof_handles_extended_registry_and_ignores_unrelated_model_reflection() {
        let (app, call) = base_registry_app(
            "class Unrelated\n  def read(col)\n    public_send(col)\n  end\nend\n",
            "Demo::Routes.register_routes(Demo::Good)\n",
        );
        assert!(extends_the_route_dsl(&app, &call, &[]));
    }

    #[test]
    fn registry_proof_rejects_default_param_registrar_and_default_mutation() {
        let (app_default_reg, call) = base_registry_app(
            "module Demo\n  module Registry\n    def register_default(router = Demo::Bad)\n      registered_routes << router\n    end\n  end\nend\n",
            "Demo::Routes.register_default\n",
        );
        assert!(!extends_the_route_dsl(&app_default_reg, &call, &[]));

        let (app_default_mut, call2) = base_registry_app(
            "class Sneaky\n  def run(x = (Demo::Routes.registered_routes << Demo::Bad))\n    x\n  end\nend\n",
            "",
        );
        assert!(!extends_the_route_dsl(&app_default_mut, &call2, &[]));
    }

    #[test]
    fn registry_proof_rejects_chained_mutation_return_escapes() {
        let (app1, call1) = base_registry_app("", "Demo::Routes.register_routes(Demo::Good) << Demo::Bad\n");
        assert!(!extends_the_route_dsl(&app1, &call1, &[]));

        let (app2, call2) = base_registry_app("", "(Demo::Routes.registered_routes << Demo::Good) << Demo::Bad\n");
        assert!(!extends_the_route_dsl(&app2, &call2, &[]));
    }

    #[test]
    fn registry_proof_rejects_non_literal_reflective_target() {
        let (app, call) = base_registry_app("", "name = :register_routes\nDemo::Routes.public_send(name, Demo::Bad)\n");
        assert!(!extends_the_route_dsl(&app, &call, &[]));
    }

    #[test]
    fn registry_proof_rejects_bound_method_reader_receiver_side_effects_lexical_shadow_and_class_eval() {
        let (app_method, call1) = base_registry_app("", "Demo::Routes.method(:register_routes).call(Demo::Bad)\n");
        assert!(!extends_the_route_dsl(&app_method, &call1, &[]));

        let (app_recv, call2) = base_registry_app(
            "",
            "(Demo::Routes.register_routes(Demo::Bad); Demo::Routes).registered_routes << Demo::Good\n",
        );
        assert!(!extends_the_route_dsl(&app_recv, &call2, &[]));

        let (app_shadow, call3) = base_registry_app(
            r#"
module Bad
  def self.install!
    ActionDispatch::Routing::Mapper.include(Demo::Helper)
  end
end
module Demo
  class Caller
    def self.reg
      Demo::Routes.register_routes(Bad)
      nil
    end
  end
end
"#,
            "",
        );
        assert!(!extends_the_route_dsl(&app_shadow, &call3, &[]));

        let (app_eval, call4) = base_registry_app(
            "class HelperEval\n  def self.run\n    Demo::Routes.class_eval { @registered_routes = [Demo::Bad] }\n  end\nend\n",
            "",
        );
        assert!(!extends_the_route_dsl(&app_eval, &call4, &[]));
    }

    #[test]
    fn engine_declared_ordered_options_bucket_initializes_when_referenced_in_boot_program() {
        let engine_src = "module AuditTool\n  class Engine < ::Rails::Engine\n    config.audit_tool = ActiveSupport::OrderedOptions.new\n    config.unused_bucket = ActiveSupport::OrderedOptions.new\n  end\nend\n";
        let railtie_src = "module MetricsTool\n  class Railtie < ::Rails::Railtie\n    config.metrics_tool = ActiveSupport::OrderedOptions.new\n  end\nend\n";
        let tree: std::collections::HashMap<PathBuf, Vec<u8>> = [
            ("db/schema.rb", "ActiveRecord::Schema.define do\nend\n"),
            ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\nend\n"),
            ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
            ("vendor/audit_tool/lib/audit_tool/engine.rb", engine_src),
            ("vendor/metrics_tool/lib/metrics_tool/railtie.rb", railtie_src),
            (
                "config/initializers/audit_tool.rb",
                "Rails.application.config.audit_tool.enabled = true\nRails.configuration.metrics_tool.sample = 1\n",
            ),
        ]
        .into_iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
        let vfs = crate::vfs::MapVfs::new(tree);
        let libs = vec![PathBuf::from("vendor/audit_tool/lib"), PathBuf::from("vendor/metrics_tool/lib")];
        prepare(&vfs, Path::new(""), &libs);
        let mut app = App::default();
        let (init_expr, _) = super::super::prism::scope(|| {
            super::super::expr::ingest_ruby_program(
                "Rails.application.config.audit_tool.enabled = true\nRails.configuration.metrics_tool.sample = 1\n",
                "config/initializers/audit_tool.rb",
            )
        });
        app.boot_program.push(init_expr.expect("ingest init"));
        carry(&mut app, Path::new(""));
        STATE.with(|s| *s.borrow_mut() = State::default());
        assert_eq!(app.boot_program.len(), 3, "only the referenced engine/railtie buckets should be prepended");
        let methods: Vec<&str> = app.boot_program[..2]
            .iter()
            .map(|stmt| match &*stmt.node {
                ExprNode::Send { method, args, .. } => {
                    assert_eq!(args.len(), 1);
                    method.as_str()
                }
                other => panic!("expected OrderedOptions init send, got {other:?}"),
            })
            .collect();
        assert_eq!(methods, vec!["audit_tool=", "metrics_tool="]);
    }

    #[test]
    fn registry_proof_handles_model_scopes_compact_lexical_nesting_and_class_eval_scope() {
        // 1. Model scope body registering a bad router must be scanned.
        let (mut app_scope, call_scope) = base_registry_app("", "");
        let model_src = "class Widget < ApplicationRecord\n  scope :register_extension, -> {\n    Demo::Routes.register_routes(Demo::Bad)\n    all\n  }\nend\n";
        let model = crate::ingest::model::ingest_model(
            model_src.as_bytes(),
            "app/models/widget.rb",
            &app_scope.schema,
            &Default::default(),
        )
        .unwrap()
        .unwrap();
        app_scope.models.push(model);
        assert!(!extends_the_route_dsl(&app_scope, &call_scope, &[]));

        // 2. Compact `class Demo::Caller` selects `::Bad`, NOT `Demo::Bad`.
        let compact_src = r#"
module Bad
  def self.install!
    @initialized = true
  end
end
module Demo
  module GoodOnly
    def self.install!
      ActionDispatch::Routing::Mapper.include(Demo::Helper)
    end
  end
end
class Demo::Caller
  def self.register
    Demo::Routes.register_routes(Bad)
    nil
  end
end
"#;
        let (mut app_compact, call_compact) = base_registry_app(compact_src, "");
        // Make Demo::Bad benign so only selecting ::Bad fails the proof.
        let benign_methods = app_compact
            .library_classes
            .iter()
            .find(|x| x.name.0.as_str() == "Demo::GoodOnly")
            .unwrap()
            .methods
            .clone();
        for c in &mut app_compact.library_classes {
            if c.name.0.as_str() == "Demo::Bad" {
                c.methods = benign_methods.clone();
            }
        }
        assert!(!extends_the_route_dsl(&app_compact, &call_compact, &[]));

        // 3. `Demo::Routes.class_eval` changes `self` (in_owner) without changing lexical scope.
        let eval_scope_src = r#"
module Demo
  class Routes
    module Bad
      def self.install!
        ActionDispatch::Routing::Mapper.include(Demo::Helper)
      end
    end
  end
end
class HelperEval
  module Bad
    def self.install!
      @initialized = true
    end
  end
  def self.run
    Demo::Routes.class_eval do
      registered_routes << Bad
      nil
    end
  end
end
"#;
        let (app_eval_scope, call_eval_scope) = base_registry_app(eval_scope_src, "");
        assert!(!extends_the_route_dsl(&app_eval_scope, &call_eval_scope, &[]));
    }
}
