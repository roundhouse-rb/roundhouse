//! Whole-app orchestrator: walks a Rails app directory, calls the
//! per-domain ingesters, and assembles an `App`. Also owns the small
//! DSLs that don't warrant their own submodule — `config/importmap.rb`
//! and the `.rb` / `.yml` / `.erb` file walkers.
//!
//! All filesystem access goes through the [`Vfs`] trait so that the
//! ingest pipeline drives both the on-disk Rails app (CLI) and an
//! in-memory tree (wasm transpile entry point). [`ingest_app`] is the
//! convenience wrapper for the disk case.

use std::cell::OnceCell;
use crate::det::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use ruby_prism::Node;

use crate::App;
use crate::ClassId;
use crate::Symbol;
use crate::dialect::{LibraryClass, MethodReceiver, TestModule};
use crate::vfs::{FsVfs, MapVfs, Vfs};

use super::controller::ingest_controller;
use super::expr::ingest_ruby_program;
use super::fixture::ingest_fixture_file;
use super::jbuilder::ingest_jbuilder;
use super::library_class::{
    ClassKind, ConcernClassMethodSpans, ConcernEnumDecl, classify_class_file,
    ingest_concern_class_method_spans, ingest_concern_filters,
    ingest_concern_included_redefs, ingest_concern_model_items_with_constants,
    ingest_helper_method_names, ingest_library_classes, ingest_nested_library_classes,
    ingest_rails_application_singleton_methods,
};
use super::model::ingest_model_with_enum_constants;
use super::routes::{EngineRouteSource, RouteHelperSource, ingest_route_file, merge_route_files};
use super::schema::{
    ingest_migration_with_generated_expression_dialect, ingest_schema_with_generated_expression_dialect,
};
use super::structure_sql::ingest_structure_sql;
use super::test::{ingest_test_bases, ingest_test_files};
use super::view::{ViewEngine, ingest_template};
use super::survey::{self, unwrap_or_record};
use super::{IngestError, IngestResult};

use crate::ingest::prism_api::PrismLocation;
/// Read a file's bytes for one of the per-file walks below (ERB,
/// jbuilder, models, controllers, migrations, `structure.sql`, routes
/// split files, …). An unreadable file — the shape that matters in
/// practice is a symlink whose target is absent (Procore's
/// `app/views/shared/_princess_footer.pdf.erb` points into a
/// `components/` package that can be missing from a given checkout) —
/// used to propagate through the walk's `?` and abort the ENTIRE app
/// ingest over one bad file. In survey mode this records a `file not
/// readable` gap and returns `None` so the caller skips just that
/// file, the same as any other per-file gap; in strict mode it still
/// propagates — that is what strict mode is for.
fn read_or_ledger<V: Vfs + ?Sized>(vfs: &V, path: &Path) -> IngestResult<Option<Vec<u8>>> {
    unwrap_or_record(vfs.read(path).map_err(|e| IngestError::Unsupported {
        file: path.display().to_string(),
        message: format!("file not readable: {e} ({})", path.display()),
    }))
}

/// String-reading twin of [`read_or_ledger`] — same ledger-or-propagate
/// behavior, for the ERB/jbuilder/rbs walks that read UTF-8 text
/// directly rather than raw bytes.
fn read_to_string_or_ledger<V: Vfs + ?Sized>(vfs: &V, path: &Path) -> IngestResult<Option<String>> {
    unwrap_or_record(vfs.read_to_string(path).map_err(|e| IngestError::Unsupported {
        file: path.display().to_string(),
        message: format!("file not readable: {e} ({})", path.display()),
    }))
}

/// Ingest an entire Rails app directory from disk.
///
/// A root that is not a directory is an error, not an empty app: the
/// walker reads whatever `read_dir` yields, and for a missing path that
/// is nothing — every model, controller and view "absent" with no
/// diagnostic to say why. The `check` binary guards its own argument;
/// this guard covers every other caller (the LSP and MCP servers, the
/// test suites against a fixture that has not been generated).
pub fn ingest_app(dir: &Path) -> IngestResult<App> {
    if !dir.is_dir() {
        return Err(IngestError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("{} is not a directory", dir.display()),
        )));
    }
    // Absolute lockfile remotes must resolve identically whether the CLI
    // names this app by a relative path or an absolute one.
    let dir = dir.canonicalize()?;
    if let Some(patches) = crate::observed_shapes::installed() {
        return ingest_app_with_vfs(&crate::observed_shapes::ObservedVfs { inner: &FsVfs::new(), patches: &patches }, &dir);
    }
    ingest_app_with_vfs(&FsVfs::new(), &dir)
}

/// Ingest a Rails app from an in-memory `path → bytes` tree. Path keys
/// are interpreted relative to a virtual root (typically a single
/// segment like `app/`); the tree itself defines the root layout, so
/// callers usually pass `Path::new("")` for `root`.
pub fn ingest_app_from_tree(tree: crate::vfs::FileTree) -> IngestResult<App> {
    ingest_app_with_vfs(&MapVfs::new(tree), Path::new(""))
}

/// The actual whole-app walker. Generic over [`Vfs`] so it can read
/// from disk or from an in-memory map without code duplication.
/// What `inflections.rb` ingest does with one expression: the single
/// definition of which `inflect.<m>(…)` calls the app's inflections carry,
/// shared with the initializer ledger so the two cannot drift.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum InflectEffect {
    /// Not a call on the block parameter `inflect`.
    NotInflect,
    /// An `inflect.<m>` call no rule reads (`human`, `clear`, a wrong arity).
    Ignored,
    /// Carried into `AppInflections`.
    Carried,
    /// A `plural`/`singular` regex rule: counted, reported as one survey gap.
    RegexRule,
}

/// Apply `e` to `out` when it is an `inflect.<m>(…)` call, and say what happened.
pub(super) fn apply_inflect_send(
    e: &crate::expr::Expr,
    out: &mut crate::naming::AppInflections,
) -> InflectEffect {
    use crate::expr::{Expr, ExprNode, Literal};
    fn strings(e: &Expr, out: &mut Vec<String>) {
        match &*e.node {
            ExprNode::Lit { value: Literal::Str { value } } => out.push(value.clone()),
            ExprNode::Lit { value: Literal::Sym { value } } => out.push(value.as_str().to_string()),
            ExprNode::Array { elements, .. } => elements.iter().for_each(|x| strings(x, out)),
            _ => {}
        }
    }
    let ExprNode::Send { recv: Some(recv), method, args, .. } = &*e.node else {
        return InflectEffect::NotInflect;
    };
    if !matches!(&*recv.node, ExprNode::Var { name, .. } if name.as_str() == "inflect") {
        return InflectEffect::NotInflect;
    }
    let mut words = Vec::new();
    args.iter().for_each(|a| strings(a, &mut words));
    match method.as_str() {
        "irregular" if words.len() == 2 => {
            out.irregular.push((words[0].clone(), words[1].clone()));
        }
        "uncountable" => out.uncountable.extend(words),
        "acronym" => out.acronym.extend(words),
        // The string form carries; a regex rule cannot.
        "singular" if words.len() == 2 && args.len() == 2 => {
            out.singular.push((words[0].clone(), words[1].clone()));
        }
        "plural" if words.len() == 2 && args.len() == 2 => {
            out.plural.push((words[0].clone(), words[1].clone()));
        }
        "plural" | "singular" => {
            out.regex_rules += 1;
            return InflectEffect::RegexRule;
        }
        _ => return InflectEffect::Ignored,
    }
    InflectEffect::Carried
}

/// `config/initializers/inflections.rb` → the app's inflection
/// declarations: the `inflect.irregular` / `uncountable` / `acronym`
/// calls inside the `ActiveSupport::Inflector.inflections(:en) do
/// |inflect| … end` block, with literal arguments. `inflect.plural` /
/// `inflect.singular` take regexes the port cannot carry; they are
/// counted and, under survey mode, reported as a gap rather than
/// silently dropped. Any parse trouble yields the defaults — the
/// initializer is optional and often all comments.
pub fn ingest_inflections<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> crate::naming::AppInflections {
    use crate::expr::Expr;
    let path = dir.join("config/initializers/inflections.rb");
    let mut out = crate::naming::AppInflections::default();
    let Ok(source) = vfs.read_to_string(&path) else { return out };
    let file = path.to_string_lossy().into_owned();
    let Ok(program) = super::expr::ingest_ruby_program(&source, &file) else { return out };

    fn walk(e: &Expr, out: &mut crate::naming::AppInflections) {
        apply_inflect_send(e, out);
        e.node.for_each_child(&mut |c| walk(c, out));
    }
    walk(&program, &mut out);
    if out.regex_rules > 0 {
        survey::record(&IngestError::Unsupported {
            file: file.clone(),
            message: format!(
                "{} inflect.plural/singular regex rule(s) not applied — only irregular, uncountable and acronym declarations are read",
                out.regex_rules
            ),
        });
    }
    out
}

/// Does Ruby source `text` read the top-level constant `name` as code: a
/// bare `X`, a rooted `::X`, or the `X` that starts a path `X::Y`?
fn names_root_constant(text: &str, name: &str) -> bool {
    struct Reads<'n> {
        name: &'n str,
        found: bool,
    }
    impl<'pr> ruby_prism::Visit<'pr> for Reads<'_> {
        fn visit_constant_read_node(&mut self, node: &ruby_prism::ConstantReadNode<'pr>) {
            self.found |= super::util::constant_id_str(&node.name()) == self.name;
        }
        fn visit_constant_path_node(&mut self, node: &ruby_prism::ConstantPathNode<'pr>) {
            if node.parent().is_none() {
                self.found |= node.name().is_some_and(|id| super::util::constant_id_str(&id) == self.name);
            }
            ruby_prism::visit_constant_path_node(self, node);
        }
        // A `module X` / `class X` declaration names X without reading it
        // (`module Shops` around an app model reopens the namespace): only
        // a namespace path it nests under (`class A::X` reads A) is a read.
        fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
            if let Some(parent) = node.constant_path().as_constant_path_node().and_then(|p| p.parent()) {
                self.visit(&parent);
            }
            if let Some(body) = node.body() {
                self.visit(&body);
            }
        }
        fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
            if let Some(parent) = node.constant_path().as_constant_path_node().and_then(|p| p.parent()) {
                self.visit(&parent);
            }
            if let Some(superclass) = node.superclass() {
                self.visit(&superclass);
            }
            if let Some(body) = node.body() {
                self.visit(&body);
            }
        }
    }
    let parsed = super::prism::parse_silent(text.as_bytes());
    let mut reads = Reads { name, found: false };
    ruby_prism::Visit::visit(&mut reads, &parsed.node());
    reads.found
}

/// Top-level namespaces the framework defines before any app file loads.
pub(super) const FRAMEWORK_ROOTS: &[&str] = &[
    "Rails", "ActiveRecord", "ActiveSupport", "ActiveModel", "ActiveJob",
    "ActiveStorage", "ActionController", "ActionDispatch", "ActionView",
    "ActionMailer", "ActionMailbox", "ActionCable", "ActionText", "Rack",
];

/// A module or class an initializer defines at the top level, kept
/// when the app's own code names it and nothing else defines it, and
/// the classes nested in it (`SiteSettings::Hosts`) with it.
///
/// Rails runs every initializer at boot, so a constant defined there
/// is as live as one in `app/`. Lobsters' `telebugs.rb` is the shape:
/// `module Telebugs` with no-op `user`/`context`/`message` (reopened to
/// forward to Sentry only when credentials exist — that reopen sits
/// inside an `if` and is not a top-level definition), called from
/// `authenticate_user` on every signed-in request. Dropping it made
/// each of those requests a NameError.
///
/// The reference test keeps what an initializer defines for the
/// framework's own use (lobsters' `SneakWrapperIntoPath`, prepended
/// into `rails dbconsole`) out of the tree. Core classes and framework
/// roots are never taken from here: a top-level definition of one is a
/// reopen of something the runtime already provides.
///
/// A reopen of a class or module a gem compiled from source declares
/// (`class Rack::Attack` / `class Request` adding the methods the app's
/// throttles call) is kept whatever its name, beside the gem's opening:
/// Bundler loads the gem before Rails runs the initializer, so the class
/// holds both, and a method both define is the initializer's. The emit
/// writes the openings into one file, the gem's first.
///
/// A `Const.class_eval do … end` of `def`s on such a name
/// (`library_class::class_eval_openings`) is the same opening and is kept
/// the same way, as a module when the gem declares one. Its statement is
/// returned, so the initializer ledger stops reporting it as having no
/// effect; one on any other name is left on the ledger. One inside a
/// `to_prepare` block comes after every initializer's top-level openings,
/// where Rails runs it, a `config.to_prepare` one after a reloader's.
fn keep_initializer_defined(
    app: &mut App,
    dir: &Path,
    sources: &[crate::span::SourceFile],
    gem_mounts: &[PathBuf],
    candidates: Vec<LibraryClass>,
    class_evals: Vec<((String, u32), super::library_class::ClassEvalOpening)>,
    callback_constants: &std::collections::HashSet<String>,
) -> Vec<(String, u32)> {
    const CORE: &[&str] = &[
        "Object", "BasicObject", "Kernel", "Module", "Class", "Comparable",
        "Enumerable", "Integer", "Float", "Numeric", "String", "Symbol",
        "Array", "Hash", "NilClass", "TrueClass", "FalseClass", "Time",
        "Date", "DateTime", "Range", "Regexp", "Proc", "Struct", "Exception",
        "StandardError",
    ];
    let root = dir.display().to_string();
    let root = root.trim_end_matches('/');
    let referenced = |name: &str| {
        // A carried after_initialize body runs at boot, so what it names is live.
        callback_constants.contains(name) || sources.iter().any(|f| {
            let rel = f.path.strip_prefix(root).unwrap_or(&f.path).trim_start_matches('/');
            if !(rel.starts_with("app/") || rel.starts_with("lib/") || rel == "config/puma.rb" || rel == "config/sitemap.rb") {
                return false;
            }
            // In Ruby, a comment or a string naming it is not a reference.
            if rel.ends_with(".rb") {
                return f.text.contains(name) && names_root_constant(&f.text, name);
            }
            // A template is not Ruby to parse, so its text is matched.
            f.text.match_indices(name).any(|(i, _)| {
                let head = &f.text[..i];
                let rooted = head.strip_suffix("::").is_some_and(|h| {
                    !h.chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_' || c == ':')
                });
                let before = head.chars().next_back();
                let after = f.text[i + name.len()..].chars().next();
                // Not only `X.` / `X::`: forem reads `ApplicationConfig["KEY"]`.
                (rooted || !before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == ':'))
                    && !after.is_some_and(|c| c.is_alphanumeric() || c == '_')
            })
        })
    };
    let from_gem = |lc: &LibraryClass| {
        opening_file(lc, sources).is_some_and(|file| gem_mounts.iter().any(|mount| Path::new(file).starts_with(mount)))
    };
    let gem_declared: HashMap<String, bool> =
        app.library_classes.iter().filter(|c| from_gem(c)).map(|c| (c.name.0.as_str().to_string(), c.is_module)).collect();
    // The names a gem's class or module defines in itself or in a gem
    // superclass or included module: their constants and nested classes,
    // the gem's or an initializer reopen's. A block reading one of them
    // bare reads the top level's in Ruby, which the kept opening, looking
    // through its ancestors, would not.
    let gem_owns_itself = |owner: &str, name: &str| {
        let nested = format!("{owner}::{name}");
        let reopens = candidates.iter().filter(|c| gem_declared.contains_key(c.name.0.as_str()));
        app.library_classes.iter().filter(|c| from_gem(c)).chain(reopens).any(|c| {
            (c.name.0.as_str() == owner && c.constants.iter().any(|(n, _)| n.as_str() == name))
                || c.name.0.as_str() == nested
        })
    };
    // Every name the gem declares, with the namespaces its nested names
    // open: a class holding only a nested module is no opening of its own.
    let gem_namespaces: crate::det::HashSet<String> = gem_declared
        .keys()
        .flat_map(|name| name.match_indices("::").map(|(at, _)| name[..at].to_string()).chain([name.clone()]))
        .collect();
    let gem_owned = |owner: &str, name: &str| {
        let mut pending = vec![owner.to_string()];
        let mut seen: crate::det::HashSet<String> = crate::det::HashSet::default();
        while let Some(current) = pending.pop() {
            if !seen.insert(current.clone()) {
                continue;
            }
            if gem_owns_itself(&current, name) {
                return true;
            }
            for opening in app.library_classes.iter().filter(|c| from_gem(c) && c.name.0.as_str() == current) {
                for ancestor in opening.parent.iter().chain(&opening.includes) {
                    // A bare ancestor is looked up from the opening's namespaces outward.
                    let written = ancestor.0.as_str().trim_start_matches("::");
                    let mut scopes: Vec<&str> = current.match_indices("::").map(|(at, _)| &current[..at]).collect();
                    scopes.reverse();
                    let found = if ancestor.0.as_str().starts_with("::") {
                        None
                    } else {
                        scopes.iter().map(|scope| format!("{scope}::{written}")).find(|n| gem_namespaces.contains(n))
                    };
                    pending.push(found.unwrap_or_else(|| written.to_string()));
                }
            }
        }
        false
    };
    // Where each kept reopen of a gem's name runs: its initializer, which
    // Rails runs in sorted order, and its place in that file. A later one
    // stands over an earlier one, a `class_eval` block or not.
    let at = |lc: &LibraryClass| {
        lc.source_span().and_then(|span| {
            let file = sources.get((span.file.0 as usize).checked_sub(1)?)?;
            Some((super::sources::relative_path(&file.path), span.start))
        })
    };
    // A `to_prepare` block runs after every initializer file, so its
    // openings sort after every top-level one, and a `config.to_prepare`
    // block's after a `reloader.to_prepare` block's (`Phase`'s order).
    let mut gem_reopens: Vec<((super::view_paths::Phase, Option<(String, u32)>), LibraryClass)> = Vec::new();
    let mut taken = Vec::new();
    // What the kept blocks' methods read: a helper the initializer defines
    // for them is live, whether or not the app names it.
    let mut read_by_kept: crate::det::HashSet<String> = crate::det::HashSet::default();
    for (statement, eval) in class_evals {
        let mut lc = eval.opening;
        let Some(&is_module) = gem_declared.get(lc.name.0.as_str()) else { continue };
        if eval.bare_constants.iter().any(|name| gem_owned(lc.name.0.as_str(), name)) {
            continue;
        }
        lc.is_module = is_module;
        read_by_kept.extend(eval.bare_constants);
        read_by_kept.extend(eval.rooted_constants);
        gem_reopens.push(((eval.phase, Some(statement.clone())), lc));
        taken.push(statement);
    }
    let mut rest = Vec::new();
    for lc in candidates {
        if gem_declared.contains_key(lc.name.0.as_str()) {
            // Kept whatever the app names, so what it reads is live too.
            read_by_kept.extend(opening_constant_reads(&lc, sources));
            gem_reopens.push(((super::view_paths::Phase::Boot, at(&lc)), lc));
        } else {
            rest.push(lc);
        }
    }
    // A reopen whose place is unknown (one holding only nested classes)
    // goes first, in its order: the sort is stable.
    gem_reopens.sort_by(|(a, _), (b, _)| a.cmp(b));
    app.library_classes.extend(gem_reopens.into_iter().map(|(_, lc)| lc));
    let initializer_roots = initializer_declared_roots(sources, root);
    let eligible: Vec<LibraryClass> = rest
        .into_iter()
        .filter(|lc| {
            let name = lc.name.0.as_str();
            let owned = |n: &str| {
                app.library_classes.iter().any(|c| c.name.0.as_str() == n)
                    || app.models.iter().any(|m| m.name.0.as_str() == n)
                    || app.controllers.iter().any(|c| c.name.0.as_str() == n)
            };
            if FRAMEWORK_ROOTS.contains(&name) || CORE.contains(&name) || owned(name) {
                return false;
            }
            // A nested name is the initializer's only under a root it opens itself (`module SiteSettings`): under a
            // gem's (`module WebPush::PersistentRequest`) or the app's own namespace it is a reopen of theirs.
            let prefixes: Vec<&str> = name.match_indices("::").map(|(at, _)| &name[..at]).collect();
            prefixes.first().is_none_or(|root| {
                initializer_roots.contains(*root) && !CORE.contains(root) && !FRAMEWORK_ROOTS.contains(root)
            }) && !prefixes.iter().any(|p| owned(p))
        })
        .collect();
    // A kept definition's methods can call another the initializer
    // defines (`LabelHelper.tag` calling `TagSource.tag`): what each kept
    // one reads is live too, until nothing more is.
    let mut kept = vec![false; eligible.len()];
    loop {
        let mut grew = false;
        for (at, lc) in eligible.iter().enumerate() {
            let name = lc.name.0.as_str();
            // A nested class loads with its root namespace's initializer, so it is live when the root is.
            let live = |n: &str| referenced(n) || read_by_kept.contains(n);
            let root = name.split("::").next().unwrap_or(name);
            if kept[at] || !(live(name) || (root != name && live(root))) {
                continue;
            }
            kept[at] = true;
            grew = true;
            read_by_kept.extend(opening_constant_reads(lc, sources));
            // A kept nested class needs the namespaces it sits in, whose constants its bare reads find.
            read_by_kept.extend(name.match_indices("::").map(|(at, _)| name[..at].to_string()));
        }
        if !grew {
            break;
        }
    }
    app.library_classes.extend(eligible.into_iter().zip(kept).filter(|(_, kept)| *kept).map(|(lc, _)| lc));
    taken
}

/// The top-level modules and classes an initializer opens by a bare or rooted name (`module SiteSettings`,
/// `module ::SiteSettings`), not through a path
/// (`module WebPush::PersistentRequest` opens `WebPush`'s, which something else defines).
fn initializer_declared_roots(sources: &[crate::span::SourceFile], root: &str) -> crate::det::HashSet<String> {
    let mut out = crate::det::HashSet::default();
    for f in sources {
        let rel = f.path.strip_prefix(root).unwrap_or(&f.path).trim_start_matches('/');
        if !(rel.starts_with("config/initializers/") && rel.ends_with(".rb")) {
            continue;
        }
        let parsed = super::prism::parse_silent(f.text.as_bytes());
        let Some(program) = parsed.node().as_program_node() else { continue };
        for stmt in program.statements().body().iter() {
            let path = if let Some(m) = stmt.as_module_node() {
                m.constant_path()
            } else if let Some(c) = stmt.as_class_node() {
                c.constant_path()
            } else {
                continue;
            };
            if let Some(read) = path.as_constant_read_node() {
                out.insert(super::util::constant_id_str(&read.name()).to_string());
            } else if let Some(rooted) = path.as_constant_path_node().filter(|p| p.parent().is_none())
                && let Some(name) = rooted.name()
            {
                out.insert(super::util::constant_id_str(&name).to_string());
            }
        }
    }
    out
}

/// The constants an opening reads, bare or rooted: its superclass and the
/// modules it includes, which Ruby resolves when the opening runs, and,
/// from their source text, its methods' bodies and parameter defaults,
/// its constants' values, its class ivars' initializers and the
/// body-level calls it keeps as written (`extend TagSource`).
fn opening_constant_reads(lc: &LibraryClass, sources: &[crate::span::SourceFile]) -> Vec<String> {
    let mut out: Vec<String> = lc.parent.iter().chain(&lc.includes).map(|named| named.0.as_str().trim_start_matches("::").to_string()).collect();
    let spans = lc
        .methods
        .iter()
        .flat_map(|method| {
            std::iter::once(method.body.span).chain(method.params.iter().filter_map(|p| p.default.as_ref().map(|d| d.span)))
        })
        .chain(lc.constants.iter().map(|(_, value)| value.span))
        .chain(lc.class_ivar_initializers.iter().map(|value| value.span))
        // A body-level call the opening keeps as written, such as
        // `extend TagSource`, reads its arguments when the class loads.
        .chain(lc.unknown_calls.iter().map(|call| call.span));
    for span in spans {
        if span.is_synthetic() {
            continue;
        }
        let Some(file) = (span.file.0 as usize).checked_sub(1).and_then(|at| sources.get(at)) else { continue };
        let Some(text) = file.text.get(span.start as usize..span.end as usize) else { continue };
        let parsed = ruby_prism::parse(text.as_bytes());
        let (bare, rooted) = super::library_class::constant_reads(&parsed.node());
        out.extend(bare);
        out.extend(rooted);
    }
    out
}

/// The file an opening was read from (`LibraryClass::source_span`).
fn opening_file<'s>(lc: &LibraryClass, sources: &'s [crate::span::SourceFile]) -> Option<&'s str> {
    let span = lc.source_span()?;
    sources.get((span.file.0 as usize).checked_sub(1)?).map(|f| f.path.as_str())
}

/// Every opening of the program's library classes in load order, as far as
/// the splices need it: a source gem's openings first, as Bundler loads the
/// gem before the app's code runs, then the rest as read. The order within
/// each group is kept. From the App's sources: the registry is drained by
/// the time the splices run. It takes those two fields rather than the App,
/// so a splice can change the App's other fields while it reads them.
fn openings_gem_first<'a>(library_classes: &'a [LibraryClass], sources: &[crate::span::SourceFile]) -> Vec<&'a LibraryClass> {
    let from_source_gem =
        |lc: &LibraryClass| opening_file(lc, sources).is_some_and(super::absence_guards::is_source_gem_path);
    let mut openings: Vec<&LibraryClass> = library_classes.iter().collect();
    openings.sort_by_key(|lc| !from_source_gem(lc));
    openings
}

/// Admission is based on the callable retained from app source, not a target's
/// spelling. Inherited, reopened, macro-defined and instance-only endpoints
/// cannot establish that the mounted constant itself implements Rack's call.
///
/// The candidates and the app and boot sources' writes are the same for
/// every route file, so they are read once; `RackAppScan::targets` adds
/// each route file's own writes.
fn literal_rack_apps(app: &App, dir: &Path, boot_sources: impl FnOnce() -> Vec<Vec<u8>>) -> RackAppScan {
    use crate::dialect::{MethodReceiver, MethodVisibility};
    let mut counts: HashMap<ClassId, usize> = HashMap::default();
    for class in &app.library_classes {
        *counts.entry(class.name.clone()).or_default() += 1;
    }
    let mut candidates: HashSet<String> = app.library_classes.iter().filter_map(|class| {
        if counts.get(&class.name) != Some(&1)
            || class.origin.is_some()
            || class.parent.is_some()
            || !class.includes.is_empty()
            || !class.unknown_calls.is_empty()
            || !class.conditional_definitions.is_empty()
        {
            return None;
        }
        let calls: Vec<_> = class.methods.iter().filter(|method| {
            method.name.as_str() == "call" && method.receiver == MethodReceiver::Class
        }).collect();
        let [method] = calls.as_slice() else { return None };
        let [param] = method.params.as_slice() else { return None };
        if method.visibility != MethodVisibility::Public
            || method.unsupported_formals.is_some()
            || method.block_param.is_some()
            || param.default.is_some()
            || param.keyword || param.rest || param.forwarding
            || param.from_keyword || param.from_kwrest
        {
            return None;
        }
        let file = super::sources::path_of(method.name_span.file)?;
        let relative = Path::new(&file).strip_prefix(dir).ok()?;
        if !(relative.starts_with("app") || relative.starts_with("lib")) {
            return None;
        }
        // The general method IR records any explicit receiver as Class. That
        // alone cannot distinguish `def self.call` from `def Other.call`, or
        // the class's singleton from another object's singleton.
        let text = super::sources::text_of(&file)?;
        if !owns_rack_call(&text, class.name.0.as_str(), method.name_span.start) {
            return None;
        }
        Some(class.name.0.as_str().to_string())
    }).collect();
    if candidates.is_empty() {
        return RackAppScan::default();
    }
    // Method ownership is not binding ownership: file-level and qualified
    // writes can replace the constant after its class declaration. Inspect
    // the real source, before file-level expressions are attached to classes.
    let mut writes = RackBindingWrites::default();
    for file in super::sources::snapshot() {
        let path = Path::new(&file.path);
        if path.starts_with(dir) && path.extension().is_some_and(|ext| ext == "rb") {
            writes.read(file.text.as_bytes());
        }
    }
    for source in boot_sources() {
        writes.read(&source);
    }
    RackAppScan { candidates, writes }
}

#[derive(Default)]
struct RackAppScan {
    candidates: HashSet<String>,
    writes: RackBindingWrites,
}

impl RackAppScan {
    fn targets(&self, route_sources: &[Vec<u8>]) -> super::routes::RackAppTargets {
        if self.candidates.is_empty() {
            return super::routes::RackAppTargets::default();
        }
        let mut writes = self.writes.clone();
        for source in route_sources {
            writes.read(source);
        }
        let mut candidates = self.candidates.clone();
        let mut rebound = HashSet::default();
        candidates.retain(|name| {
            let binding = super::routes::RackAppTargets::binding_name(name);
            let reassigned = writes.names.iter().any(|written| {
                [name.as_str(), binding].iter().any(|name| {
                    *name == written.as_str() || name.strip_prefix(written.as_str()).is_some_and(|rest| rest.starts_with("::"))
                })
            });
            if reassigned { rebound.insert(binding.to_string()); }
            !writes.unknown && !reassigned
        });
        super::routes::RackAppTargets { callable: candidates, rebound }
    }
}

#[derive(Default, Clone)]
struct RackBindingWrites {
    namespace: Vec<String>,
    names: HashSet<String>,
    unknown: bool,
}

impl RackBindingWrites {
    fn literal_path(node: &Node<'_>) -> Option<Vec<String>> {
        if node.as_constant_path_node().is_some_and(|path| super::util::constant_path_has_value_parent(&path)) {
            None
        } else {
            super::util::constant_path_of(node)
        }
    }

    fn read(&mut self, source: &[u8]) {
        let parsed = ruby_prism::parse(source);
        self.unknown |= parsed.errors().next().is_some();
        ruby_prism::Visit::visit(self, &parsed.node());
    }

    fn record(&mut self, parts: Vec<String>, absolute: bool, qualified: bool) {
        if absolute {
            self.record_binding(parts.join("::"));
        } else if qualified {
            // The first component of a qualified write can resolve through
            // any lexical owner. Refuse every possible binding it can replace.
            for length in 0..=self.namespace.len() {
                let mut path = self.namespace[..length].to_vec();
                path.extend(parts.clone());
                self.record_binding(path.join("::"));
            }
        } else {
            let mut path = self.namespace.clone();
            path.extend(parts);
            self.record_binding(path.join("::"));
        }
    }

    fn record_binding(&mut self, name: String) {
        // Retain both possibilities when lexical Object lookup is ambiguous.
        // The canonical form covers Object::A, ::Object::A and Object::Object::A,
        // including writes to an ancestor namespace of a mounted constant.
        self.names.insert(super::routes::RackAppTargets::binding_name(&name).to_string());
        self.names.insert(name);
    }
}

impl RackBindingWrites {
    fn binding(&mut self, node: &Node<'_>) {
        let name = node.as_constant_write_node().map(|w| w.name())
            .or_else(|| node.as_constant_and_write_node().map(|w| w.name()))
            .or_else(|| node.as_constant_or_write_node().map(|w| w.name()))
            .or_else(|| node.as_constant_operator_write_node().map(|w| w.name()))
            .or_else(|| node.as_constant_target_node().map(|w| w.name()));
        if let Some(name) = name {
            self.record(vec![super::util::constant_id_str(&name).to_string()], false, false);
        }
        let target = node.as_constant_path_write_node().map(|w| w.target())
            .or_else(|| node.as_constant_path_and_write_node().map(|w| w.target()))
            .or_else(|| node.as_constant_path_or_write_node().map(|w| w.target()))
            .or_else(|| node.as_constant_path_operator_write_node().map(|w| w.target()));
        if let Some(target) = target {
            if super::util::constant_path_has_value_parent(&target) {
                self.unknown = true;
            } else if let Some(parts) = Self::literal_path(&target.as_node()) {
                self.record(parts, target.location().as_slice().starts_with(b"::"), true);
            } else {
                self.unknown = true;
            }
        }
        if let Some(target) = node.as_constant_path_target_node() {
            let mut parts = match target.parent() {
                Some(parent) => Self::literal_path(&parent),
                None => Some(Vec::new()),
            };
            if let (Some(parts), Some(name)) = (&mut parts, target.name()) {
                parts.push(super::util::constant_id_str(&name).to_string());
                self.record(parts.clone(), target.location().as_slice().starts_with(b"::"), true);
            } else { self.unknown = true; }
        }
        if let Some(call) = node.as_call_node()
            && matches!(super::util::constant_id_str(&call.name()).as_ref(), "const_set" | "remove_const")
        {
            let name = call.arguments().and_then(|args| args.arguments().iter().next())
                .and_then(|arg| super::util::symbol_value(&arg).or_else(|| super::util::string_value(&arg)));
            if let Some(name) = name {
                match call.receiver() {
                    None => self.record(vec![name], false, false),
                    Some(receiver) if receiver.as_self_node().is_some() => self.record(vec![name], false, false),
                    Some(receiver) => {
                        if let Some(mut owner) = Self::literal_path(&receiver) {
                            if owner == ["Object"] { owner.clear(); }
                            owner.push(name);
                            self.record(owner, receiver.location().as_slice().starts_with(b"::"), true);
                        } else { self.unknown = true; }
                    }
                }
            } else { self.unknown = true; }
        }
    }
}

impl RackBindingWrites {
    fn declaration(&mut self, path: Node<'_>, body: Option<Node<'_>>) {
        let Some(parts) = Self::literal_path(&path) else { self.unknown = true; return };
        let outer = self.namespace.clone();
        if path.location().as_slice().starts_with(b"::") { self.namespace.clear(); }
        self.namespace.extend(parts);
        if let Some(body) = body { ruby_prism::Visit::visit(self, &body); }
        self.namespace = outer;
    }
}

impl<'pr> ruby_prism::Visit<'pr> for RackBindingWrites {
    fn visit_branch_node_enter(&mut self, node: Node<'pr>) { self.binding(&node); }
    fn visit_leaf_node_enter(&mut self, node: Node<'pr>) { self.binding(&node); }

    fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
        // Namespace and superclass expressions execute outside the new body.
        self.visit(&node.constant_path());
        if let Some(parent) = node.superclass() { self.visit(&parent); }
        self.declaration(node.constant_path(), node.body());
    }

    fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
        self.visit(&node.constant_path());
        self.declaration(node.constant_path(), node.body());
    }
}

fn owns_rack_call(source: &str, target: &str, start: u32) -> bool {
    fn visit(node: Node<'_>, namespace: &[String], singleton: bool, target: &str, start: u32) -> bool {
        if let Some(def) = node.as_def_node() {
            return namespace.join("::") == target
                && def.name().as_slice() == b"call"
                && def.name_loc().start_offset() as u32 == start
                && match def.receiver() {
                    Some(receiver) => !singleton && receiver.as_self_node().is_some(),
                    None => singleton,
                };
        }
        if let Some(class) = node.as_class_node() {
            if singleton { return false; }
            let path = class.constant_path();
            let Some(parts) = super::util::constant_path_of(&path) else { return false };
            let mut scope = if path.location().as_slice().starts_with(b"::") { Vec::new() } else { namespace.to_vec() };
            scope.extend(parts);
            return class.body().is_some_and(|body| visit(body, &scope, false, target, start));
        }
        if let Some(module) = node.as_module_node() {
            if singleton { return false; }
            let path = module.constant_path();
            let Some(parts) = super::util::constant_path_of(&path) else { return false };
            let mut scope = if path.location().as_slice().starts_with(b"::") { Vec::new() } else { namespace.to_vec() };
            scope.extend(parts);
            return module.body().is_some_and(|body| visit(body, &scope, false, target, start));
        }
        if let Some(class) = node.as_singleton_class_node() {
            return !singleton && class.expression().as_self_node().is_some()
                && class.body().is_some_and(|body| visit(body, namespace, true, target, start));
        }
        if let Some(program) = node.as_program_node() {
            return program.statements().body().iter().any(|node| visit(node, namespace, singleton, target, start));
        }
        if let Some(statements) = node.as_statements_node() {
            return statements.body().iter().any(|node| visit(node, namespace, singleton, target, start));
        }
        false
    }
    let parsed = ruby_prism::parse(source.as_bytes());
    parsed.errors().next().is_none() && visit(parsed.node(), &[], false, target, start)
}

pub fn ingest_app_with_vfs<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> IngestResult<App> {
    super::model::reset_deferred_state_machines();
    // Front-end dispatch: a rack app with no config/routes.rb whose
    // app.rb subclasses Roda takes the Roda + Sequel walker (issue
    // #67); everything else is a Rails-convention tree.
    if super::roda_app::is_roda_app(vfs, dir) {
        return super::roda_app::ingest_roda_app_with_vfs(vfs, dir);
    }
    // Again with the installed gems the code needs from source, until no
    // new one appears: a gem brought in can need another (typeid's uuid7).
    let mut auto: Vec<String> = Vec::new();
    loop {
        let marks = (super::survey::mark(), super::prism::mark());
        let mut app = match ingest_rails_app(vfs, dir, &auto) {
            Ok(app) => app,
            Err(err) => {
                let site = super::error_site::of(&err);
                let source = match &err {
                    IngestError::Unsupported { file, .. } => super::sources::text_of(file), _ => None,
                };
                let strict = super::prism::mark();
                // Not the strict pass's first refusal as the answer: it can be a gem's DSL (`devise_for`) that only the gem's source, which this pass has not read yet, defines.
                let more: Vec<String> = super::concern_accessors::not_deferring(|| super::survey::surveying(|| {
                    ingest_rails_app(vfs, dir, &auto).map(|app| super::auto_source_gems::candidates(&app, vfs, dir)).unwrap_or_default()
                }))
                .into_iter()
                .filter(|g| !auto.contains(g))
                .collect();
                if more.is_empty() || auto.len() >= 32 {
                    super::prism::rewind(strict);
                    if let (Some(source), IngestError::Unsupported { file, .. }) = (source, &err) {
                        super::sources::register(file, &source);
                    }
                    if let Some((start, end)) = site { super::error_site::note(&err, start, end); }
                    return Err(err);
                }
                super::prism::rewind(marks.1);
                auto.extend(more);
                continue;
            }
        };
        let (more, extensions) = super::auto_source_gems::candidates_with_extensions(&app, vfs, dir);
        let more: Vec<String> = more.into_iter().filter(|g| !auto.contains(g)).collect();
        if more.is_empty() || auto.len() >= 32 {
            if let Some(lock) = app.gem_lock.as_ref() {
                let roots = crate::i18n::gems::gem_roots(vfs, dir);
                for gem in &extensions {
                    let Some(version) = lock.version_of(gem) else { continue };
                    if let Some(installed) = crate::i18n::gems::installed_gem(vfs, &roots, gem, version) {
                        super::extension_gem_surface::read(vfs, &installed, gem, &mut app.gem_boundary);
                    }
                }
            }
            app.extension_gems = extensions;
            app.auto_source_gems = auto.into_iter().filter(|g| app.gem_lock.as_ref().is_some_and(|l| l.source.contains(g))).collect();
            super::recurring_commands::apply(&mut app, vfs, dir)?;
            add_route_guards(&mut app);
            return Ok(app);
        }
        // Not the superseded pass's parse errors and survey gaps as well: the next pass reports them again.
        super::survey::rewind(marks.0);
        super::prism::rewind(marks.1);
        auto.extend(more);
    }
}

/// The request constraints the Ruby-family router asks, as `RoundhouseRouteGuards` methods typed against the request.
fn add_route_guards(app: &mut App) {
    let Some((class, rbs)) = crate::lower::route_guards::guard_class(&app.routes.entries) else { return };
    let Ok(signatures) = crate::rbs::parse_app_signatures(&rbs) else { return };
    for (owner, methods) in signatures {
        app.rbs_signatures.entry(owner).or_default().extend(methods);
    }
    app.library_classes.push(class);
}

fn ingest_rails_app<V: Vfs + ?Sized>(vfs: &V, dir: &Path, auto_source_gems: &[String]) -> IngestResult<App> {
    // Not left from an earlier ingest in this process: the hoists are checked against this app's modules.
    super::library_class::included_hoist_conflicts(&[]);
    super::configured_superclass::reset();
    super::sources::reset();
    super::library_class::reset_conditional_constants();
    super::each_validator::reset();
    let _source_root = super::sources::set_root(dir);
    let _frameworks = super::util::loading_frameworks(
        vfs.read_to_string(&dir.join("config/application.rb"))
            .ok()
            .and_then(|source| crate::lower::defined_const_fold::loaded_frameworks(&source))
            .unwrap_or_default(),
    );
    let config = roundhouse_config(vfs, dir)?;
    let extensions = project_extensions(vfs, dir, &config)?;
    if let Some(mode) = config.spinel.int_overflow.as_deref()
        && !matches!(mode, "raise" | "wrap" | "promote")
    {
        return Err(IngestError::Parse {
            file: dir.join("roundhouse.yml").display().to_string(),
            message: format!("spinel.int_overflow must be raise, wrap or promote, not {mode:?}"),
        });
    }
    let spinel_int_overflow = config.spinel.int_overflow.clone().filter(|mode| mode != "raise");
    let lock = vfs.read_to_string(&dir.join("Gemfile.lock")).ok().map(|text| {
        let mut lock = crate::gems::Lockfile::parse(&text);
        if let Ok(gemfile) = vfs.read_to_string(&dir.join("Gemfile")) {
            lock.gemfile_requires = crate::gems::gemfile_requires(&gemfile);
        }
        lock
    });
    let mut source_gems = super::source_gems::resolve(vfs, dir, lock.as_ref(), &extensions.source_gems)
        .map_err(|message| IngestError::Parse { file: dir.join("roundhouse.yml").display().to_string(), message })?;
    // The queue's records: on solid_queue the compiler runs the jobs, but the records Rails keeps of them are
    // solid_queue's own models, read from its installed source over a separate or primary queue schema.
    // Not every app on solid_queue: only one whose code (or a gem it carries) names solid_queue's classes reads its records.
    // The file the test environment's primary names with `schema_dump:`, resolved once for the
    // queue check below and the schema read; a form that isn't read is refused.
    let named_schema = super::database_yml::named_schema(vfs, dir);
    let solid_queue_models = (effective_queue_adapter(vfs, dir).as_deref() == Some("solid_queue")
        && names_solid_queue(vfs, dir, &source_gems)
        && (vfs.exists(&dir.join("db/queue_schema.rb")) || primary_schema_has_queue(vfs, dir, named_schema.primary.as_ref())))
        .then(|| super::source_gems::framework_models(vfs, dir, lock.as_ref(), "solid_queue"))
        .flatten();
    let solid_queue_root = solid_queue_models.as_ref().and_then(|gem| gem.mount.strip_prefix(dir).ok().map(|m| m.join("app")));
    source_gems.extend(solid_queue_models);
    // Not fatal for an automatic one: the gem stays a reported boundary, as it was.
    let mut auto_sourced: Vec<String> = Vec::new();
    for gem in auto_source_gems {
        if let Ok(mut resolved) = super::source_gems::resolve(vfs, dir, lock.as_ref(), std::slice::from_ref(gem)) {
            resolved.iter_mut().for_each(|g| g.spinel_only = true);
            source_gems.append(&mut resolved);
            auto_sourced.push(gem.clone());
        }
    }
    // One walk of an unchanging tree: remember what each path answered.
    let cached_vfs = crate::vfs::CachedVfs::new(vfs);
    let framework_libs = super::source_gems::framework_libs(vfs, dir, lock.as_ref());
    let mount_vfs = super::source_gems::MountVfs { inner: &cached_vfs, gems: &source_gems, framework_libs: &framework_libs };
    let mut path_gems = path_gem_dirs(&mount_vfs, dir);
    path_gems.extend(source_gems.iter().map(|gem| gem.mount.clone()));
    let source_vfs = PathGemVfs::new(&mount_vfs, dir, &path_gems);
    let factory_vfs = super::module_factory::expand(&source_vfs, dir);
    let vfs = &factory_vfs;
    let engine_config_libs: Vec<PathBuf> = std::iter::once(dir.join("lib")).chain(path_gems.iter().map(|gem| gem.join("lib"))).collect();
    // Before the mounts are admitted: the ledger that admits one reads what this settles.
    super::engine_config::prepare(vfs, dir, &engine_config_libs);
    super::on_load_reopen::reset();
    let (engine_routes, engine_refusals) = engine_route_sources(vfs, dir, &path_gems, lock.as_ref());
    super::engine_helpers::prepare(&engine_routes);
    let additional_test_paths = additional_test_paths(dir, &config)?;
    validate_additional_test_paths(vfs, dir, &additional_test_paths)?;
    let mut roots = app_roots(vfs, dir, &path_gems);
    roots.extend(solid_queue_root.clone());
    super::define_method_loop::prepare(vfs, &roots.iter().map(|root| dir.join(root)).chain(engine_config_libs.iter().cloned()).collect::<Vec<_>>());
    // The app's inflections come first: everything after this that
    // turns `:leaves` into a class name or `Leaf` into a table name
    // consults them, the autoload paths below included. A missing
    // initializer leaves Rails' defaults.
    crate::naming::install_app_inflections(ingest_inflections(vfs, dir));
    // Before any pass reads the app: a file at the autoload path of a constant a source gem defines never loads.
    let hidden_vfs = super::gem_shadowed_files::HiddenVfs {
        inner: vfs,
        hidden: super::gem_shadowed_files::shadowed(vfs, dir, &roots, &source_gems),
    };
    let vfs = &hidden_vfs;
    let lib_ignores: Vec<String> = vfs
        .read(&dir.join("config/application.rb"))
        .ok()
        .map(|s| extract_autoload_lib_ignores(&s))
        .unwrap_or_default()
        .into_iter()
        .filter(|ignored| !lib_dir_is_explicitly_required(vfs, dir, ignored))
        .collect();
    // Helper-source scanning reads and compiles a second copy of app sources.
    // Defer it until an engine mount is accepted and needs proxy diagnostics;
    // the same snapshot serves every accepted mount in this route set.
    let helper_sources = OnceCell::new();
    let load_helper_sources = || {
        route_helper_sources(
            vfs,
            dir,
            &path_gems,
            &engine_routes,
            &roots,
            &additional_test_paths,
            &lib_ignores,
        )
    };
    let mut app = App::new();
    app.extensions = extensions;
    app.spinel_int_overflow = spinel_int_overflow;
    // Not a framework gem's models (solid_queue's): only a gem compiled for the app runs its Railtie here.
    let gem_libs: Vec<PathBuf> = source_gems.iter().map(|gem| gem.mount.join("lib")).collect();
    let stack = super::railtie_middleware::read(vfs, dir, &gem_libs);
    let stacked_application_uses = stack.application_taken;
    let middleware_loops = stack.loops;
    let env_writes_by_class = stack.env_writes_by_class;
    (app.gem_middlewares, app.gem_middleware_blocks, app.rack_env_writes, app.app_outermost_middlewares, app.gem_middleware_refusals) =
        (stack.classes, stack.blocks, stack.env_writes, stack.outermost, stack.diags);
    // `enum` columns declared inside a concern's `included do`, keyed by
    // the module. Local rather than a field on `App`: they exist only
    // until the splice folds them into each including model's own
    // `enums` table, and nothing downstream reads them by module.
    let mut concern_enums: Vec<(crate::ident::ClassId, Vec<ConcernEnumDecl>)> = Vec::new();

    // The lockfile is not a source: it never enters the analysis. It
    // is carried so the census and the unknown-gem attribution can
    // read it beside the diagnostics.
    let lock_path = dir.join("Gemfile.lock");
    super::library_class::set_actionview_major(None);
    if vfs.exists(&lock_path) {
        if let Ok(text) = vfs.read_to_string(&lock_path) {
            let mut lock = crate::gems::Lockfile::parse(&text);
            if let Ok(gemfile) = vfs.read_to_string(&dir.join("Gemfile")) {
                lock.gemfile_requires = crate::gems::gemfile_requires(&gemfile);
            }
            lock.source = app.extensions.source_gems.clone();
            lock.source.extend(auto_sourced.iter().cloned());
            // A Rails engine the app depends on (a gem that depends on railties, rails-settings-cached): requiring it
            // loads Rails, which no emitted tree carries, so it reads as a `rails_dependent` fact would say.
            for gem in &lock.dependencies {
                let sourced = lock.version_of(gem).is_some_and(|v| {
                    let dir = format!("{gem}-{v}");
                    source_gems.iter().any(|g| g.mount.file_name().is_some_and(|n| n == dir.as_str()))
                });
                if crate::gems::fate_of(gem) == crate::gems::GemFate::Unknown
                    && !sourced
                    && !lock.source.contains(gem)
                    && !lock.is_in_repo(gem)
                    && !app.extensions.is_rails_dependent(gem)
                    && lock.reaches(gem, "railties")
                {
                    app.extensions.rails_dependent.push(crate::extensions::RailsDependentGem {
                        gem: gem.clone(),
                        why: "it depends on railties".to_string(),
                        inferred: true,
                    });
                }
            }
            app.gem_lock = Some(lock);
            if let Some(lock) = &app.gem_lock {
                let version = lock.specs.iter().find(|(n, _)| n == "actionview").or_else(|| lock.specs.iter().find(|(n, _)| n == "rails"));
                super::library_class::set_actionview_major(version.and_then(|(_, v)| v.split('.').next()?.parse().ok()));
                app.gem_boundary = super::rbi::load_gem_boundary(vfs, dir, lock, &app.extensions);
            }
        }
    }

    if let Ok(entries) = vfs.read_dir(&dir.join("config/environments")) {
        let mut envs: Vec<String> = entries
            .iter()
            .filter(|p| p.extension().is_some_and(|e| e == "rb"))
            .filter(|p| vfs.read_to_string(p).is_ok_and(|text| sets_assume_ssl(&text)))
            .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().to_string()))
            .collect();
        envs.sort();
        app.assume_ssl_envs = envs;
    }

    // `db/migrate*/*.rb`, in filename order across every migrate directory.
    // A long-lived app sometimes splits old migrations into `db/migrate-YYYY`
    // siblings of `db/migrate` (Procore's `db/migrate-2010` … `db/migrate-2023`).
    // Sorted by filename alone (not full path) since Rails' timestamp prefix is
    // what makes the order chronological; the directory a file happens to live
    // in does not.
    let mut migrate_dirs: Vec<PathBuf> = Vec::new();
    let default_migrate_dir = dir.join("db/migrate");
    if vfs.is_dir(&default_migrate_dir) {
        migrate_dirs.push(default_migrate_dir);
    }
    let db_dir = dir.join("db");
    if vfs.is_dir(&db_dir) {
        for entry in vfs.read_dir(&db_dir)? {
            let is_sibling_migrate_dir = vfs.is_dir(&entry)
                && entry
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("migrate-"));
            if is_sibling_migrate_dir {
                migrate_dirs.push(entry);
            }
        }
    }
    let mut migration_files: Vec<PathBuf> = Vec::new();
    for migrate_dir in &migrate_dirs {
        migration_files.extend(read_rb_files(vfs, migrate_dir)?);
    }
    // Not by name alone: Rails orders by the numeric version, and `10_add_slug.rb` sorts before `2_create_posts.rb`.
    let version = |p: &PathBuf| -> u128 {
        let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        name.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0)
    };
    migration_files.sort_by(|a, b| version(a).cmp(&version(b)).then_with(|| a.file_name().cmp(&b.file_name())));
    // Each migration as `rails db:migrate` runs it, whatever the schema
    // source below: an emitted app's `db:migrate` applies the ones a
    // database has not seen. Folded into a scratch schema of their own, so
    // one the fold cannot follow is recorded as not renderable rather than
    // failing an app whose schema.rb never needed it.
    let mut migration_sources: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    for entry in migration_files {
        let Some(source) = read_or_ledger(vfs, &entry)? else { continue };
        migration_sources.push((entry, source));
    }
    {
        let mut scratch = super::schema::MigrationFold::default();
        for (entry, source) in &migration_sources {
            app.migrations.push(super::schema::record_migration(
                source,
                &entry.display().to_string(),
                &mut scratch,
            ));
        }
    }

    let schema_path = dir.join("db/schema.rb");
    let structure_path = dir.join("db/structure.sql");
    let expression_dialect = schema_expression_dialect(vfs, dir);
    let mut schema_file = None;
    // A refused `schema_dump:` leaves the schema empty.
    if let Some(named) = &named_schema.primary {
        if let Ok((path, sql)) = named
            && let Some(source) = read_or_ledger(vfs, path)?
        {
            let file = path.display().to_string();
            let schema = if *sql {
                ingest_structure_sql(&source, &file)
            } else {
                ingest_schema_with_generated_expression_dialect(&source, &file, expression_dialect)
            };
            if let Some(schema) = unwrap_or_record(schema)? {
                app.schema = schema;
                schema_file = (!*sql).then(|| path.strip_prefix(dir).unwrap_or(path).to_string_lossy().into_owned());
            }
        }
    } else if vfs.exists(&schema_path) {
        if let Some(source) = read_or_ledger(vfs, &schema_path)? {
            if let Some(schema) =
                unwrap_or_record(ingest_schema_with_generated_expression_dialect(&source, &schema_path.display().to_string(), expression_dialect))?
            {
                app.schema = schema;
                schema_file = Some("db/schema.rb".to_string());
            }
            // Rails records the migrations up to `define(version: ...)` as
            // applied when it loads schema.rb; newer ones stay pending
            let loaded = schema_rb_version(&source);
            for m in &mut app.migrations {
                m.in_schema = matches!((loaded, m.version.parse::<u128>()), (Some(v), Ok(mv)) if mv <= v);
            }
        }
    } else if vfs.exists(&structure_path) {
        // `config.active_record.schema_format = :sql` apps (Postgres,
        // typically) never write schema.rb — `rails db:schema:dump`
        // writes a raw `pg_dump` DDL dump instead. Same canonical-
        // snapshot role, just SQL instead of the Rails DSL.
        if let Some(source) = read_or_ledger(vfs, &structure_path)? {
            if let Some(schema) = unwrap_or_record(ingest_structure_sql(
                &source,
                &structure_path.display().to_string(),
            ))? {
                app.schema = schema;
            }
            // structure.sql ends with the versions it was dumped at
            // (`INSERT INTO "schema_migrations" (version) VALUES (...)`)
            let dumped = structure_sql_versions(&String::from_utf8_lossy(&source));
            for m in &mut app.migrations {
                m.in_schema = dumped.contains(&m.version);
            }
        }
    } else {
        // No schema.rb or structure.sql (never migrated locally,
        // gitignored, or a migrations-only app) — recover the same
        // column facts by folding every migration (above: every
        // migrate directory, in filename order). schema.rb /
        // structure.sql stay canonical when either exists: they're the
        // already-folded form.
        if !migrate_dirs.is_empty() {
            let mut schema = crate::schema::Schema::default();
            for (entry, source) in &migration_sources {
                unwrap_or_record(ingest_migration_with_generated_expression_dialect(
                    source,
                    &entry.display().to_string(),
                    &mut schema,
                    expression_dialect,
                ))?;
            }
            app.schema = schema;
            // the fold is every migration's end state
            for m in &mut app.migrations {
                m.in_schema = true;
            }
        }
    }
    app.schema.expression_dialect = expression_dialect;
    // Not its own database: the runtime opens only the primary, so solid_queue's tables join it.
    // Only a file read and joined here drops its "not carried" warning.
    let mut queue_joined = false;
    if solid_queue_root.is_some() && vfs.exists(&dir.join("db/queue_schema.rb")) {
        let queue_schema = dir.join("db/queue_schema.rb");
        if let Some(source) = read_or_ledger(vfs, &queue_schema)? {
            if let Some(queue) = unwrap_or_record(ingest_schema_with_generated_expression_dialect(&source, &queue_schema.display().to_string(), expression_dialect))? {
                queue_joined = true;
                for (name, table) in queue.tables {
                    app.schema.tables.entry(name).or_insert(table);
                }
            }
        }
    }

    // Packwerk packages and in-repository engines share the root app's passes.
    app.app_roots = roots.iter().map(|r| r.display().to_string()).collect();
    // A namespace's `table_name_prefix` has to be known BEFORE the model
    // it prefixes is ingested, and file order does not guarantee that
    // (`push/subscription.rb` may be read before `push.rb`). One cheap
    // pre-pass over the same files, so the fact is complete when the
    // models loop starts.
    // Hoisted above the models pre-pass: the base set below has to
    // cover BOTH trees before either is classified, and the support
    // roots need this to be enumerated.
    let ignored_lib_file = |entry: &Path| {
        entry.strip_prefix(dir.join("lib")).is_ok_and(|rel| {
            rel.components().next().is_some_and(|c| {
                lib_ignores.iter().any(|ig| c.as_os_str() == ig.as_str())
            })
        })
    };

    let mut table_prefixes = super::model::TablePrefixes::default();
    // Action Text engine `isolate_namespace` → `action_text_` prefix.
    // Writebook's Markdown model lives under `module ActionText` without
    // an app-declared `table_name_prefix`, but its schema table is
    // `action_text_markdowns` (not `markdowns`). Seed the framework
    // prefix so ordinary model ingest matches the gem.
    table_prefixes.insert("ActionText".to_string(), "action_text_".to_string());
    // solid_queue's engine `isolate_namespace SolidQueue`, which its models' tables are named under; the engine itself is not mounted.
    if solid_queue_root.is_some() {
        table_prefixes.insert("SolidQueue".to_string(), "solid_queue_".to_string());
    }
    // An app engine's own `isolate_namespace` (in its `lib/`): a prefix
    // the module's declared `table_name_prefix` overrides.
    let mut isolated_prefixes = super::model::TablePrefixes::default();
    // Each class's own `self.table_name_prefix =`, for the models that
    // inherit it from an abstract base.
    let mut class_prefixes = super::model::TablePrefixes::default();
    // Qualified enum arrays can live in a later file (e.g. a service
    // module). Collect literal inputs before expanding any model DSL.
    let mut enum_constants = super::model::EnumConstants::default();
    let mut enum_input_files = crate::det::HashSet::default();
    // The same pre-pass answers a second question: which classes are
    // ActiveRecord bases. A model descending through the app's own
    // abstract base was classified a library class and lost its DSL,
    // and one file's AST cannot resolve that — the base is declared in
    // another file, possibly later.
    let mut model_bases = super::library_class::ModelBases::new();
    // A model subclass's own validations, placed once every class is read.
    let mut sti_validations = Vec::new();
    let mut base_pairs: Vec<super::library_class::BasePair> = Vec::new();
    for root in &roots {
        let models_dir = dir.join(root).join("models");
        if !vfs.is_dir(&models_dir) {
            continue;
        }
        for entry in read_rb_files(vfs, &models_dir)? {
            let Some(source) = read_or_ledger(vfs, &entry)? else { continue };
            table_prefixes
                .extend(super::model::ingest_table_name_prefixes(&source, &entry.display().to_string()));
            class_prefixes.extend(super::model::ingest_class_table_prefixes(&source, &entry.display().to_string()));
            model_bases.record(&source, &mut base_pairs);
            model_bases.record_tableless(&source);
            enum_constants.record(&source, &entry.display().to_string());
            enum_input_files.insert(entry);
        }
    }
    // An abstract base can live outside `app/models` too — in a
    // package under `lib/`, or in whatever the app adds to its
    // autoload paths. Collected before anything is classified, so a
    // model in either tree resolves against a base in either tree.
    for sub in support_roots(vfs, dir, &roots, &path_gems, &lib_ignores) {
        let support_dir = dir.join(sub.as_str());
        if !vfs.is_dir(&support_dir) {
            continue;
        }
        let Ok(entries) = read_rb_files(vfs, &support_dir) else { continue };
        for entry in entries {
            let Ok(source) = vfs.read(&entry) else { continue };
            table_prefixes.extend(super::model::ingest_table_name_prefixes(
                &source,
                &entry.display().to_string(),
            ));
            isolated_prefixes.extend(super::model::ingest_isolated_namespace_prefixes(&source, &entry.display().to_string()));
            class_prefixes.extend(super::model::ingest_class_table_prefixes(&source, &entry.display().to_string()));
            model_bases.record(&source, &mut base_pairs);
            if sub != "lib" || !ignored_lib_file(&entry) {
                enum_constants.record(&source, &entry.display().to_string());
                enum_input_files.insert(entry);
            }
        }
    }
    app.isolated_namespaces = isolated_prefixes.keys().cloned().collect();
    app.isolated_namespaces.sort();
    for (module, prefix) in isolated_prefixes {
        table_prefixes.entry(module).or_insert(prefix);
    }
    // What runs at boot, before models load and routes are drawn: a
    // constant an initializer appends to, replaces or reassigns has that
    // value when a validation or a constraint reads it, not the input's.
    let boot_files = boot_source_files(vfs, dir, &enum_input_files)?;
    for file in &boot_files {
        if let Some(text) = read_or_ledger(vfs, file)? {
            enum_constants.record_boot(&text, &file.display().to_string());
        }
    }
    enum_constants.finish();
    model_bases.resolve_abstract_bases(&enum_constants, &mut base_pairs);
    let base_prefixes = super::model::inherited_table_prefixes(&class_prefixes, &base_pairs);
    model_bases.close_over(&base_pairs);
    model_bases.close_over_tableless();
    for root in &roots {
        let models_dir = dir.join(root).join("models");
        if !vfs.is_dir(&models_dir) {
            continue;
        }
        for entry in read_rb_files(vfs, &models_dir)? {
            let Ok(source) = vfs.read(&entry) else { continue };
            model_bases.record_concrete(&source, &entry.display().to_string());
        }
    }
    for sub in support_roots(vfs, dir, &roots, &path_gems, &lib_ignores) {
        let support_dir = dir.join(sub.as_str());
        if !vfs.is_dir(&support_dir) {
            continue;
        }
        let Ok(entries) = read_rb_files(vfs, &support_dir) else { continue };
        for entry in entries {
            let Ok(source) = vfs.read(&entry) else { continue };
            model_bases.record_concrete(&source, &entry.display().to_string());
        }
    }
    model_bases.close_over_concrete();
    // The `ActiveSupport.on_load` blocks `config/initializers` registers for a
    // name a model fires with `run_load_hooks` run inside that model's class
    // body, so they are read before the models (`ingest::load_hooks`), and
    // kept until this ingest returns (the initializer ledger asks too).
    let _load_hooks = super::load_hooks::gather(vfs, dir)?;
    for root in &roots {
        let models_dir = dir.join(root).join("models");
        if !vfs.is_dir(&models_dir) {
            continue;
        }
        for entry in read_rb_files(vfs, &models_dir)? {
            let Some(source) = read_or_ledger(vfs, &entry)? else { continue };
            let path_str = entry.display().to_string();
            match classify_class_file(&source, &model_bases) {
                Some(ClassKind::Model) | None => {
                    if let Some(maybe_model) =
                        unwrap_or_record(ingest_model_with_enum_constants(
                            &source, &path_str, &app.schema, &table_prefixes, &base_prefixes, &enum_constants,
                            &model_bases,
                        ))?
                    {
                        if let Some(model) = maybe_model {
                            // Classes nested in the model's body are
                            // classes of their own — the model walk
                            // skips them, and the same library ingest
                            // that serves `app/services` registers them
                            // here, under the qualified name Ruby gives
                            // them.
                            let outer = model.name.clone();
                            app.models.push(model);
                            let nested = unwrap_or_record(ingest_nested_library_classes(&source, &path_str, outer.0.as_str()))?;
                            // A refusal survey mode records: the value classes
                            // the model walk left to that walk register alone.
                            if nested.is_none() {
                                app.library_classes.extend(super::library_class::ingest_model_value_classes(
                                    &source,
                                    &path_str,
                                    outer.0.as_str(),
                                ));
                            }
                            if let Some(mut classes) = nested {
                                append_marker_concerns(&mut classes, &source, &path_str);
                                let nested = nested_under(&source, &outer, classes);
                                let scan =
                                    ingest_concern_model_items_with_constants(
                                        &source, &path_str, &enum_constants,
                                    );
                                for (id, name) in ingest_concern_included_redefs(&source, &path_str) {
                                    app.concern_included_redefs.entry(id).or_default().push(name);
                                }
                                concern_enums.extend(
                                    append_concern_items(&mut app, scan, |id| {
                                        nested.iter().any(|class| class.name == *id)
                                    })
                                    .into_iter()
                                    .filter(|(id, _)| nested.iter().any(|class| class.name == *id)),
                                );
                                app.library_classes.extend(nested);
                            }
                        }
                    }
                }
                Some(ClassKind::LibraryClass) => {
                    // Plural ingest so a bare `module Foo` under
                    // app/models/ (e.g. InactiveUser — a namespace of
                    // `def self.x`) registers as a library class, not
                    // just PORO classes. The singular path uses
                    // find_first_class and would drop a module.
                    if let Some(mut classes) =
                        unwrap_or_record(super::library_class::ingest_app_library_classes(&source, &path_str))?
                    {
                        append_marker_concerns(&mut classes, &source, &path_str);
                        app.library_classes.extend(classes);
                        // After the file is registered, so the spans name it.
                        sti_validations.extend(super::sti_validations::harvest(&source, &path_str));
                        // Concern modules (app/models/concerns/…) also
                        // carry `included do` declarations that belong
                        // to every includer: filters (controller-side)
                        // and model DSL (associations/scopes).
                        record_concern_filters(&mut app, ingest_concern_filters(&source, &path_str), |_| true);
                        let scan =
                            ingest_concern_model_items_with_constants(
                                &source, &path_str, &enum_constants,
                            );
                        for (id, name) in ingest_concern_included_redefs(&source, &path_str) {
                            app.concern_included_redefs.entry(id).or_default().push(name);
                        }
                        concern_enums.extend(append_concern_items(&mut app, scan, |_| true));
                        app.view_visible_controller_methods
                            .extend(ingest_helper_method_names(&source));
                    }
                }
            }
        }
    }

    // Vendored / support classes under extras/ and lib/ (Markdowner,
    // Sponge, Utils, monkey-patches, …) plus helper modules under
    // app/helpers/ and mailers under app/mailers/. Ingest each as a
    // library class so dotted calls like `Markdowner.to_html`,
    // `TrafficHelper.novelty_logo`, or `PasswordReset.password_reset_link`
    // resolve instead of dispatching to "no known method". Helpers are
    // conventionally mixed into views as instance methods
    // (`include`-resolution into a view's self-type is a separate gap),
    // but the ones called as bare singletons declare `def self.x` /
    // `module_function`, which `ingest_library_classes` records as class
    // methods — exactly the call surface we need here. Mailers declare
    // their actions as plain instance `def`s but are *invoked* on the
    // class (`Mailer.action(...).deliver_now`); analyze re-exposes those
    // as class methods (see `with_adapter`'s mailer pass), using the
    // `ActionMailer::Base` parent link captured here.
    // extras/lib are the least Rails-conventional files in the tree (HTTP
    // clients, monkey-patches, refinements), so isolate per file: a parse or
    // unsupported-construct failure degrades that one file to "class not
    // registered" (references stay unknown, same as before) rather than
    // aborting the whole app ingest. We never propagate; in survey mode the
    // error is still recorded for scope estimation.
    // `app/lib` is Rails-autoloaded app code (Mastodon keeps ~100
    // service/lib classes there — ActivityPub::TagManager etc.);
    // without it every `SomeService.instance.method` chain dispatches
    // into nothing. The service-object layer (services/workers/
    // serializers/policies/validators/presenters) is the same deal at
    // larger scale: Mastodon keeps ~450 plain-Ruby classes across those
    // six dirs, and every `FooService.new.call(…)` in a controller
    // dispatches into nothing until they register.
    // Rails loads lib/ subtrees per the app's declared
    // `config.autoload_lib(ignore: %w[...])` list — lobsters ignores
    // assets/custom_cops/tasks (the custom_cops are RuboCop cop classes
    // subclassing an unmodeled dev gem, never loaded at app runtime).
    // Honor the ignore list when walking lib/ so dev-tooling classes
    // don't register as app library classes (and don't end up in the
    // `app/models.rb` aggregator's eager-load set).
    // `config.autoload_lib(ignore: %w[…])` removes a directory from the
    // AUTOLOAD paths, which is NOT the same as removing it from the app.
    // campfire ignores `rails_ext` precisely BECAUSE it loads those
    // files itself, from an initializer — and dropping them lost
    // `String#all_emoji?`, which every message row calls. A subdir some
    // initializer explicitly requires is app code after all.
    // Support roots can nest: an engine at `lib/billing` puts
    // `lib/billing/app` and `lib/billing/lib` under the root `lib`.
    // A file in a layer of another app root belongs to that root's own
    // passes (its `models`/`controllers`/… walks, and one support root
    // per remaining layer), and a file two support roots both reach is
    // ingested by the first. A file directly in `lib/billing/app`, or
    // under its `assets`/`javascript`, has no pass of its own there and
    // stays with the walk that reached it.
    let in_nested_layer = |entry: &Path, root: &Path| {
        entry.strip_prefix(root).is_ok_and(|rel| {
            let mut components = rel.components();
            let layer = components.next();
            components.next().is_some()
                && !layer.is_some_and(|c| c.as_os_str() == "assets" || c.as_os_str() == "javascript")
        })
    };
    let nested_app_roots: Vec<PathBuf> = roots.iter().skip(1).map(|root| dir.join(root)).collect();
    let gem_libs: Vec<PathBuf> = path_gems.iter().map(|gem| gem.join("lib")).collect();
    app.boot_gem_entries = boot_gem_entries(vfs, dir, lock.as_ref(), &path_gems);
    let mut support_seen: crate::det::HashSet<PathBuf> = crate::det::HashSet::default();
    let boot_required = boot_required_files(vfs, dir);
    let before_rails = required_before_rails(vfs, dir);
    let mut support_batches: Vec<(String, PathBuf, Vec<PathBuf>)> = Vec::new();
    for sub in support_roots(vfs, dir, &roots, &path_gems, &lib_ignores) {
        let support_dir = dir.join(&sub);
        if !vfs.is_dir(&support_dir) {
            continue;
        }
        let Ok(entries) = read_rb_files(vfs, &support_dir) else { continue };
        support_batches.push((sub, support_dir, entries));
    }
    let mut app_files: Vec<PathBuf> = boot_required.clone();
    for root in &roots {
        let root = dir.join(root);
        let Ok(entries) = read_rb_files(vfs, &root) else { continue };
        app_files.extend(entries.into_iter().filter(|entry| {
            !entry.strip_prefix(&root).is_ok_and(|rel| {
                rel.components().next().is_some_and(|c| c.as_os_str() == "assets" || c.as_os_str() == "javascript")
            })
        }));
    }
    for (_, _, entries) in &support_batches {
        app_files.extend(entries.iter().filter(|entry| !ignored_lib_file(entry)).cloned());
    }
    let required_lib_files = required_ignored_lib_files(vfs, dir, app_files, &ignored_lib_file);
    // Last, so a file a support root already reached is ingested once.
    support_batches.push((
        String::new(),
        dir.to_path_buf(),
        boot_required.iter().chain(&required_lib_files).cloned().collect(),
    ));
    let mut held_aliases: Vec<super::inherited_alias::Held> = Vec::new();
    for (sub, support_dir, entries) in support_batches {
        let sub = sub.as_str();
        for entry in entries {
            if sub == "lib" && ignored_lib_file(&entry) {
                continue;
            }
            if nested_app_roots
                .iter()
                .any(|root| in_nested_layer(&entry, root) && !support_dir.starts_with(root))
            {
                continue;
            }
            if !support_seen.insert(entry.clone()) {
                continue;
            }
            let Ok(source) = vfs.read(&entry) else { continue };
            let path_str = entry.display().to_string();
            // Not with the frameworks loaded where `config/application.rb` requires the file above its `rails`
            // require: Ruby runs it before they load, so their constants decide no branch of it.
            let _before_rails = before_rails.contains(&entry).then(|| super::util::loading_frameworks(Vec::new()));
            // An ActiveRecord class is one wherever it lives. A
            // packwerk package under `lib/`, or an engine's models
            // reached through an autoload path, used to land here as
            // plain library classes and lose their associations,
            // validations and scopes — replayed by the ruby emitter,
            // dropped by a strict target.
            //
            // So is a gem's own ActiveModel class (`include
            // ActiveModel::Validations` with no superclass): no runtime
            // port defines the module to include, and the gem's
            // validations compile as a model's do, and so do an app `lib/`
            // class's of its own (maybe's `Money`); one under a framework
            // namespace keeps `lower::active_model_model`'s treatment (it
            // may reopen a framework class).
            //
            // Only an explicit `Model` classification routes this way.
            // `None` — a file with no class, a bare module — stays a
            // library class here, unlike under `app/models` where the
            // directory itself is the app saying what the file is.
            if super::library_class::has_active_record_base(&source, &model_bases)
                || (gem_libs.iter().any(|lib| entry.starts_with(lib)) && super::library_class::is_tableless_active_model(&source))
                || (sub == "lib" && super::library_class::is_app_tableless_active_model(&source))
            {
                match ingest_model_with_enum_constants(
                    &source, &path_str, &app.schema, &table_prefixes, &base_prefixes, &enum_constants,
                    &model_bases,
                ) {
                    Ok(Some(model)) => {
                        let outer = model.name.clone();
                        app.models.push(model);
                        let mut beside_names: Vec<crate::ident::ClassId> = Vec::new();
                        // A gem's file runs more than its declaration when
                        // it loads: a require written below the class runs
                        // after it (`file_program`), a model's file as any.
                        // An app `lib/` model file (maybe's `Money`) keeps
                        // the declarations beside it too.
                        if gem_libs.iter().any(|lib| entry.starts_with(lib)) || sub == "lib" {
                            let mut carried: crate::det::HashSet<String> = Default::default();
                            carried.insert(outer.0.as_str().to_string());
                            if let Ok(nested) = ingest_nested_library_classes(&source, &path_str, outer.0.as_str()) {
                                carried.extend(nested_under(&source, &outer, nested).iter().map(|c| c.name.0.as_str().to_string()));
                            }
                            // A declaration beside the model (`Helpers`
                            // beside `Node` in `module Tessera`) is the
                            // file's too, a library class as it was
                            // before the file became a model's, held and
                            // registered as one. A refused alias in it
                            // takes the file's program out with it, as
                            // the program would name the refused class.
                            let (beside, aliases) = super::inherited_alias::capturing(|| {
                                super::library_class::ingest_library_classes_beside(&source, &path_str, outer.0.as_str())
                            });
                            match beside {
                                Ok(beside) if !beside.is_empty() => {
                                    carried.extend(beside.iter().map(|c| c.name.0.as_str().to_string()));
                                    beside_names = beside.iter().map(|c| c.name.clone()).collect();
                                    let conditional: crate::det::HashSet<&crate::ident::ClassId> = beside
                                        .iter()
                                        .flat_map(|c| c.conditional_definitions.iter().flat_map(|d| d.declared_names()))
                                        .collect();
                                    let unconditional =
                                        beside_names.iter().filter(|name| !conditional.contains(name)).cloned().collect();
                                    app.library_class_files.push((path_str.clone(), unconditional));
                                    let start = app.library_classes.len();
                                    app.library_classes.extend(beside);
                                    if !aliases.is_empty() {
                                        held_aliases.push(super::inherited_alias::Held {
                                            path: path_str.clone(),
                                            classes: start..app.library_classes.len(),
                                            spans: aliases,
                                        });
                                    }
                                }
                                Ok(_) => {}
                                Err(err) => record_library_ingest_failure(&mut app, &path_str, &err),
                            }
                            let list_dir = |dir: &Path| -> Vec<(String, bool)> {
                                vfs.read_dir(dir)
                                    .map(|entries| {
                                        entries
                                            .into_iter()
                                            .filter_map(|e| Some((e.file_name()?.to_str()?.to_string(), vfs.is_dir(&e))))
                                            .collect()
                                    })
                                    .unwrap_or_default()
                            };
                            if let Some(program) = super::file_program::file_program(&source, &path_str, &carried, &list_dir) {
                                app.file_programs.push(program);
                            }
                        }
                        // Classes nested in the model's body are classes
                        // of their own, exactly as under `app/models` —
                        // and, same as there, the plain (non-nested)
                        // walk would re-walk the model's own class with
                        // none of its synthesized methods in scope, so
                        // an alias naming one (an enum predicate, say)
                        // would hard-fail here and drop every genuinely
                        // nested class in the file too. The value classes
                        // the model walk left to it are registered then
                        // on their own.
                        let nested = ingest_nested_library_classes(&source, &path_str, outer.0.as_str());
                        if nested.is_err() {
                            app.library_classes.extend(super::library_class::ingest_model_value_classes(
                                &source,
                                &path_str,
                                outer.0.as_str(),
                            ));
                        }
                        if let Ok(classes) = nested {
                            let nested = nested_under(&source, &outer, classes);
                            let scan =
                                ingest_concern_model_items_with_constants(
                                    &source, &path_str, &enum_constants,
                                );
                            for (id, name) in ingest_concern_included_redefs(&source, &path_str) {
                                app.concern_included_redefs.entry(id).or_default().push(name);
                            }
                            let own = |id: &crate::ident::ClassId| {
                                nested.iter().any(|class| class.name == *id) || beside_names.contains(id)
                            };
                            concern_enums.extend(
                                append_concern_items(&mut app, scan, |id| own(id))
                                    .into_iter()
                                    .filter(|(id, _)| own(id)),
                            );
                            app.library_classes.extend(nested);
                        }
                        super::on_load_reopen::ingest_on_load_reopens(&source, &path_str, &mut app);
                        // A concern declared beside the model carries its `included do` filters, as a library file's does.
                        let beside: crate::det::HashSet<crate::ident::ClassId> = beside_names.iter().cloned().collect();
                        record_concern_filters(&mut app, ingest_concern_filters(&source, &path_str), |id| beside.contains(id));
                        continue;
                    }
                    Ok(None) => {}
                    Err(err) => {
                        if survey::is_active() {
                            survey::record(&err);
                        }
                    }
                }
            }
            // A file of constants alone is carried only where Rails'
            // autoloader maps it to its constant: an app root's
            // directory, not `lib/`, a gem's lib or a boot-required file.
            let autoloaded = !sub.is_empty()
                && sub != "lib"
                && sub != "extras"
                && !gem_libs.iter().any(|lib| support_dir.starts_with(lib));
            let (ingested, mut aliases) = super::inherited_alias::capturing(|| {
                if autoloaded {
                    super::library_class::ingest_app_library_classes(&source, &path_str)
                } else {
                    ingest_library_classes(&source, &path_str)
                }
            });
            match ingested {
                Ok(mut classes) => {
                    append_marker_concerns(&mut classes, &source, &path_str);
                    // A gem's file runs more than its declarations when it
                    // loads (`file_program`).
                    if !gem_libs.iter().any(|lib| entry.starts_with(lib)) {
                        // An app file loads at boot; the gem files it
                        // requires load with it.
                        for feature in super::file_program::literal_requires(&source, &path_str) {
                            let file = if feature.ends_with(".rb") { feature } else { format!("{feature}.rb") };
                            let found = gem_libs.iter().map(|lib| lib.join(&file)).find(|path| vfs.exists(path));
                            if let Some(found) = found.map(|f| f.display().to_string()) {
                                if !app.boot_gem_entries.contains(&found) {
                                    app.boot_gem_entries.push(found);
                                }
                            }
                        }
                    }
                    // Not a gem's `lib/` alone: its `app/` holds them too (devise's `if defined?(ActionMailer)
                    // class Devise::Mailer …`), which no program loads but Rails' autoload.
                    let in_gem_app = path_gems.iter().any(|gem| entry.starts_with(gem.join("app")));
                    if in_gem_app && !gem_libs.iter().any(|lib| entry.starts_with(lib)) {
                        let (branched, branch_aliases) = super::inherited_alias::capturing(|| {
                            super::library_class::ingest_file_branch_classes(&source, &path_str)
                        });
                        for span in branch_aliases {
                            if !aliases.contains(&span) {
                                aliases.push(span);
                            }
                        }
                        if let Ok(branched) = branched {
                            let branched: Vec<_> = branched.into_iter().filter(|m| !classes.iter().any(|c| c.name == m.name)).collect();
                            classes.extend(branched);
                        }
                    }
                    if gem_libs.iter().any(|lib| entry.starts_with(lib)) {
                        let (branched, branch_aliases) = super::inherited_alias::capturing(|| {
                            super::library_class::ingest_file_branch_classes(&source, &path_str)
                        });
                        for span in branch_aliases {
                            if !aliases.contains(&span) {
                                aliases.push(span);
                            }
                        }
                        if let Ok(branched) = branched {
                            let branched: Vec<_> = branched.into_iter().filter(|m| !classes.iter().any(|c| c.name == m.name)).collect();
                            classes.extend(branched);
                        }
                        if let Ok(empty) = super::library_class::ingest_empty_modules(&source, &path_str) {
                            let empty: Vec<_> = empty.into_iter().filter(|m| !classes.iter().any(|c| c.name == m.name)).collect();
                            classes.extend(empty);
                        }
                        let carried: crate::det::HashSet<String> =
                            classes.iter().map(|c| c.name.0.as_str().to_string()).collect();
                        let list_dir = |dir: &Path| -> Vec<(String, bool)> {
                            vfs.read_dir(dir)
                                .map(|entries| {
                                    entries
                                        .into_iter()
                                        .filter_map(|e| {
                                            let name = e.file_name()?.to_str()?.to_string();
                                            Some((name, vfs.is_dir(&e)))
                                        })
                                        .collect()
                                })
                                .unwrap_or_default()
                        };
                        if let Some(program) = super::file_program::file_program(&source, &path_str, &carried, &list_dir) {
                            app.file_programs.push(program);
                        }
                    }
                    let conditional: crate::det::HashSet<&crate::ident::ClassId> =
                        classes.iter().flat_map(|c| c.conditional_definitions.iter().flat_map(|d| d.declared_names())).collect();
                    let unconditional =
                        classes.iter().map(|c| c.name.clone()).filter(|name| !conditional.contains(name)).collect();
                    app.library_class_files.push((path_str.clone(), unconditional));
                    let start = app.library_classes.len();
                    app.library_classes.extend(classes);
                    if !aliases.is_empty() {
                        held_aliases.push(super::inherited_alias::Held {
                            path: path_str.clone(),
                            classes: start..app.library_classes.len(),
                            spans: aliases,
                        });
                    }
                    // A Concern here runs its `included do` in whatever
                    // includes it, as one under app/*/concerns does: a
                    // controller gets its filters, a model its DSL.
                    record_concern_filters(&mut app, ingest_concern_filters(&source, &path_str), |_| true);
                    let scan =
                        ingest_concern_model_items_with_constants(&source, &path_str, &enum_constants);
                    for (id, name) in ingest_concern_included_redefs(&source, &path_str) {
                        app.concern_included_redefs.entry(id).or_default().push(name);
                    }
                    concern_enums.extend(append_concern_items(&mut app, scan, |_| true));
                }
                Err(err) => record_library_ingest_failure(&mut app, &path_str, &err),
            }
            // A reopen deferred behind `ActiveSupport.on_load` is
            // invisible to the class finder above (it skips blocks);
            // this reads the one shape that is carried and says so
            // for the rest.
            super::on_load_reopen::ingest_on_load_reopens(&source, &path_str, &mut app);
        }
    }

    super::inherited_alias::settle(&mut app, held_aliases);

    // `app/helpers/*.rb` — ingested as library classes like the support
    // dirs above, but ALSO registered in `helper_method_index` so the
    // ruby emit-path helper-lowering pass can resolve a bare `avatar_img(…)`
    // in a template to `ApplicationHelper.avatar_img(…)`. Rails mixes every
    // helper module into every view, so the index is the flat union of all
    // helper method names → their defining module (last-writer-wins, as
    // Rails' include order would resolve). Empty-module helpers (the blog's
    // `module ApplicationHelper; end`) contribute nothing, keeping the
    // registry — and every downstream consumer — a no-op for them.
    for root in &roots {
        let helpers_dir = dir.join(root).join("helpers");
        if !vfs.is_dir(&helpers_dir) {
            continue;
        }
        if let Ok(entries) = read_rb_files(vfs, &helpers_dir) {
            for entry in entries {
                let Ok(source) = vfs.read(&entry) else { continue };
                let path_str = entry.display().to_string();
                // Rails mixes in only the files whose NAME says helper:
                // `all_helpers_from_path` globs `**/*_helper.rb` and
                // nothing else. Everything else under app/helpers is
                // ordinary autoloaded app code that happens to live
                // there — campfire keeps `Messages::AttachmentPresentation`
                // (a PORO) and its `ContentFilters` classes here.
                //
                // Registering those cost twice over: the PORO's methods
                // entered the view surface, so a `render "messages/…"`
                // in a HELPER body bound to `AttachmentPresentation
                // .render` (arity 0, and not a partial render at all),
                // and index membership flattened the class into module
                // functions — `def self.initialize`, for a class whose
                // whole job is to hold two ivars.
                let is_helper_module = entry
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|stem| stem.ends_with("_helper"));
                match ingest_library_classes(&source, &path_str) {
                    Ok(mut classes) => {
                        append_marker_concerns(&mut classes, &source, &path_str);
                        if is_helper_module {
                            app.helper_modules.extend(classes.iter().map(|lc| lc.name.clone()));
                        }
                        for lc in classes.iter().filter(|_| is_helper_module) {
                            // Rails resolves a helper's `include`d
                            // modules into the same view surface —
                            // lobsters' ApplicationHelper includes
                            // TimeAgoInWords (lib/), whose
                            // time_ago_in_words SHADOWS the framework
                            // helper of the same name. Register the
                            // included module's methods under ITS id
                            // (the registry consult precedes the
                            // framework fallback in
                            // rewrite_helper_calls, preserving Rails'
                            // shadowing; index membership also puts
                            // the module in apply_helper_lowering's
                            // instance→module-function flip set).
                            // Include-target methods first so the
                            // helper's own defs win their names.
                            // lib/extras are ingested before helpers,
                            // so targets are already registered.
                            for inc in &lc.includes {
                                let Some(target) = app
                                    .library_classes
                                    .iter()
                                    .find(|c| c.name == *inc)
                                else {
                                    continue;
                                };
                                for m in &target.methods {
                                    app.helper_method_index
                                        .insert(m.name.clone(), target.name.clone());
                                }
                            }
                            for m in &lc.methods {
                                app.helper_method_index
                                    .insert(m.name.clone(), lc.name.clone());
                            }
                        }
                        app.library_classes.extend(classes);
                    }
                    Err(err) => {
                        if survey::is_active() {
                            survey::record(&err);
                        }
                    }
                }
            }
        }
    }

    // `config/application.rb` — the app's `Rails::Application` subclass
    // (`class Application < Rails::Application` inside the app module).
    // Its instance methods are app config (`read_only?`, `name`,
    // `domain`) reached at runtime as `Rails.application.<m>`. Reparent
    // onto `Rails::Application` itself: the runtime shim memoizes
    // `Rails::Application.new`, so a reopen makes the methods reachable
    // regardless of require order, and the app namespace (never
    // referenced at runtime) drops out. Same isolate-per-file tolerance
    // as extras/lib — the file carries Bundler/railtie noise that must
    // not abort ingest.
    // Rails' ParamsWrapper default (see `App::wrap_parameters_by_default`).
    app.wrap_parameters_by_default = read_wrap_parameters_by_default(vfs, dir);
    // Not for an app with no `config/application.rb`: the runtime's defaults are `load_defaults` 8.1's.
    app.hidden_field_autocomplete = vfs.exists(&dir.join("config/application.rb")) && !read_remove_hidden_field_autocomplete(vfs, dir);
    let commit_callbacks_reversed = vfs.exists(&dir.join("config/application.rb"))
        && !read_framework_default(vfs, dir, "active_record.run_after_transaction_callbacks_in_order_defined", 7.1);
    for model in &mut app.models {
        model.commit_callbacks_reversed = commit_callbacks_reversed;
    }
    app.active_job_retry_jitter = read_active_job_retry_jitter(vfs, dir);
    app.yjit = read_yjit(vfs, dir);
    // The ActiveJob queue adapter (see `App::queue_adapter`).
    app.queue_adapter = read_queue_adapter(vfs, dir);
    // Retain recurring declarations for payload refusal locations.
    let recurring = dir.join("config/recurring.yml");
    if let Ok(text) = vfs.read_to_string(&recurring) {
        super::sources::register(&recurring.display().to_string(), &text);
    }
    // Where Sidekiq pushes (see `App::sidekiq_redis`).
    let (sidekiq_redis, sidekiq_redis_refused) = read_sidekiq_redis(vfs, dir);
    app.sidekiq_redis = sidekiq_redis;
    // The worker's defaults (see `App::sidekiq_worker`).
    let (worker_defaults, worker_warnings) = super::sidekiq_yml::read(vfs, dir);
    app.sidekiq_worker = worker_defaults;
    // Its warnings, and cable.yml's, wait for ApplicationJob's adapter
    // below: they are said only to a tree that ends up on :sidekiq.
    let mut sidekiq_warnings = worker_warnings;
    // Broadcasts between processes (see `App::cable_redis`). On
    // :sidekiq, a production adapter other than redis keeps a job's
    // broadcasts in the worker, as Rails does with `async`: say so.
    // The warning for that waits for ApplicationJob's adapter, below.
    let (cable_adapter, cable_redis, cable_warnings) = super::cable_yml::read(vfs, dir);
    // `adapter: solid_cable`: its database file is resolved once
    // config/database.yml is read, below.
    let (cable_solid, cable_solid_warnings) = super::cable_yml::read_solid(vfs, dir);
    cable_solid_warnings.into_iter().for_each(warn_solid_cable);
    app.cable_redis = cable_redis;
    sidekiq_warnings.extend(cable_warnings);
    let app_config_path = dir.join("config/application.rb");
    if let Ok(source) = vfs.read(&app_config_path) {
        app.loaded_frameworks =
            crate::lower::defined_const_fold::loaded_frameworks(&String::from_utf8_lossy(&source));
        let file = app_config_path.display().to_string();
        // Two capture points: methods in the Application class body, and
        // the "site-wide settings" idiom — a top-level
        // `class << Rails.application ... end` block whose defs are the
        // real config surface (lobsters keeps read_only?/name/domain
        // there, outside the class body).
        let class_methods = match ingest_library_classes(&source, &file) {
            Ok(classes) => classes
                .into_iter()
                .find(|lc| {
                    lc.parent
                        .as_ref()
                        .map(|p| p.0.as_str() == "Rails::Application")
                        .unwrap_or(false)
                })
                .map(|lc| lc.methods)
                .unwrap_or_default(),
            Err(err) => {
                if survey::is_active() {
                    survey::record(&err);
                }
                Vec::new()
            }
        };
        let singleton_methods =
            match ingest_rails_application_singleton_methods(&source, &file) {
                Ok(methods) => methods,
                Err(err) => {
                    if survey::is_active() {
                        survey::record(&err);
                    }
                    Vec::new()
                }
            };
        let mut methods = class_methods;
        methods.extend(singleton_methods);
        // The per-key slots the lifted config readers memoize into —
        // see the config-assignment lift below.
        let mut constants: Vec<(crate::ident::Symbol, crate::expr::Expr)> = Vec::new();
        // `config.time_zone = "..."` — the one config-DSL assignment
        // the render layer is required to honor: Rails presents every
        // AR temporal value in this zone (lobsters runs Central).
        // Synthesized as a `config_time_zone` method on the
        // Application reopen; the boot makes it the runtime's default
        // zone (`ActiveSupport.set_default_zone`). Every other config.* line
        // remains railtie noise ingest deliberately does not model.
        if let Some(zone) = extract_config_time_zone(&source) {
            if let Ok(mut synth) = crate::runtime_src::parse_methods(&format!(
                "def config_time_zone\n  {zone:?}\nend\n"
            )) {
                methods.append(&mut synth);
            }
        }
        // `config.action_dispatch.show_exceptions` in the test environment:
        // whether a test request answers a mapped exception with its status
        // (the harness's `run_controller`) or raises it into the test.
        if let Ok(test_env) = vfs.read(&dir.join("config/environments/test.rb"))
            && let Some(method) = show_exceptions_method(&test_env, &dir.join("config/environments/test.rb").display().to_string())
            && let Ok(mut synth) = crate::runtime_src::parse_methods(&method)
        {
            methods.append(&mut synth);
        }
        // `config.content_security_policy do |policy| … end`. The
        // request copies this per call; nil (the runtime default) when
        // the initializer is absent or DISABLE_CONTENT_SECURITY_POLICY
        // is set. Sources are quoted here (`:self` → "'self'") because
        // the runtime setter stores the list it is given.
        if let Ok(init) = vfs.read(&dir.join("config/initializers/content_security_policy.rb")) {
            if let Some(method) = content_security_policy_method(&String::from_utf8_lossy(&init)) {
                if let Ok(mut synth) = crate::runtime_src::parse_methods(&method) {
                    methods.append(&mut synth);
                }
            }
            let path = dir.join("config/initializers/content_security_policy.rb").display().to_string();
            if let Some(nonce) = content_security_policy_nonce_methods(&init, &path)
                && let Ok(mut synth) = crate::runtime_src::parse_methods(&nonce)
            {
                methods.append(&mut synth);
            }
        }
        // The forgery check's verification strategy (Rails main's
        // Fetch Metadata rule; see `read_forgery_verification_strategy`).
        // Only a non-default answer is synthesized; the runtime default
        // in runtime/ruby/rails.rb is Rails' class default.
        if let Some(strategy) = read_forgery_verification_strategy(vfs, dir) {
            if let Ok(mut synth) = crate::runtime_src::parse_methods(&format!(
                "def forgery_protection_verification_strategy\n  {strategy:?}\nend\n"
            )) {
                methods.append(&mut synth);
            }
        }
        // Action Cable's handshake origin rule: `config.action_cable.
        // allowed_request_origins`, `allow_same_origin_as_host` and
        // `disable_request_forgery_protection`, per environment (see
        // `action_cable_config`). Only keys the app assigns are
        // synthesized; the runtime defaults in runtime/ruby/rails.rb
        // are Rails' own.
        // The app's own expressions are spliced in, so a parse failure
        // is the app's settings lost: refused rather than answered with
        // the permissive defaults.
        if let Some(cable) = super::action_cable_config::synthesize(vfs, dir)? {
            let mut synth = crate::runtime_src::parse_methods(&cable).map_err(|message| IngestError::Unsupported {
                file: "config/ (config.action_cable settings)".to_string(),
                message: format!("the app's Action Cable origin settings do not parse once synthesized: {message}"),
            })?;
            methods.append(&mut synth);
        }
        // JSON response configuration shares the environment/initializer replay.
        if let Some(json) = super::json_response_config::synthesize(vfs, dir)? {
            let mut synth = crate::runtime_src::parse_methods(&json).map_err(|message| IngestError::Unsupported {
                file: "config/ (JSON escaping settings)".to_string(), message,
            })?;
            methods.append(&mut synth);
        }
        // The headers `ActionDispatch::Static` puts on every `public/`
        // file (`config.public_file_server.headers`; see
        // `public_file_server_config`). Spliced like the cable settings,
        // and refused the same way when the effective value is not a
        // Hash the runtime can type.
        if let Some(headers) = super::public_file_server_config::synthesize(vfs, dir)? {
            let mut synth = crate::runtime_src::parse_methods(&headers).map_err(|message| IngestError::Unsupported {
                file: "config/ (config.public_file_server.headers)".to_string(),
                message: format!("the app's public file server headers do not parse once synthesized: {message}"),
            })?;
            methods.append(&mut synth);
        }
        // `config.action_controller.perform_caching` and
        // `page_cache_directory` (see `action_controller_caching_config`),
        // spliced and refused the same way.
        if let Some(caching) = super::action_controller_caching_config::synthesize(vfs, dir)? {
            let mut synth = crate::runtime_src::parse_methods(&caching).map_err(|message| IngestError::Unsupported {
                file: "config/ (config.action_controller caching settings)".to_string(),
                message: format!("the app's controller caching settings do not parse once synthesized: {message}"),
            })?;
            methods.append(&mut synth);
        }
        // Not refused when the replay can't read it (a comparison, say): only SolidQueue's clear reads it, and the adapter ingest already read stands in.
        let adapter = super::active_job_config::synthesize(vfs, dir).unwrap_or_else(|_| {
            Some(format!(
                "def active_job_queue_adapter\n  {:?}\nend\n",
                app.queue_adapter.as_deref().unwrap_or("async")
            ))
        });
        if let Some(adapter) = adapter {
            let mut synth = crate::runtime_src::parse_methods(&adapter).map_err(|message| IngestError::Unsupported {
                file: "config/ (config.active_job.queue_adapter)".to_string(),
                message: format!("the app's queue adapter setting does not parse once synthesized: {message}"),
            })?;
            methods.append(&mut synth);
        }
        // Session cookie name: application-derived default plus any
        // `config.session_store` declarations (see `session_config`).
        // Spliced like the cable / public-file-server settings. The
        // synthesizer reads the VFS itself so an initializer-only tree
        // (no `config/application.rb` body methods) still gets a key.
        if let Some(cookie) = super::session_config::synthesize(vfs, dir)? {
            let mut synth = crate::runtime_src::parse_methods(&cookie).map_err(|message| IngestError::Unsupported {
                file: "config/ (config.session_store)".to_string(),
                message,
            })?;
            methods.append(&mut synth);
        }
        // A helper that overrides ActionView's `token_tag` to answer ""
        // (campfire's ApplicationHelper: "Header-only forgery protection
        // needs no secret in forms or cached HTML"). Rails' form helpers
        // build their token field through it, so every form then has
        // none; synthesized as the runtime's switch for that. Another
        // body is not read.
        if app_helpers_blank_token_tag(vfs, dir) {
            if let Ok(mut synth) =
                crate::runtime_src::parse_methods("def token_fields_omitted\n  true\nend\n")
            {
                methods.append(&mut synth);
            }
        }
        // `GlobalID.app` — the first segment of every `gid://<app>/
        // <Model>/<id>` this runtime mints, and half of every turbo
        // stream name that names a record. globalid's railtie takes it
        // from the application's railtie name with every `_application`
        // removed, dasherized (`Campfire` -> "campfire", `MyApp` ->
        // "my-app", `Outer::HTMLApp` -> "outer-html-app",
        // `MyApplication` -> "my"), so a gid a real Rails
        // process minted for a multi-word app locates here too.
        // Synthesized as an override on the Application reopen, the
        // same shape as `session_cookie_key` above; the namespace itself
        // is dropped at ingest, so without this the name is gone by
        // emit time.
        if let Some(app_name) = super::session_config::application_global_id_app(&source) {
            if let Ok(mut synth) = crate::runtime_src::parse_methods(&format!(
                "def global_id_app\n  {app_name:?}\nend\n"
            )) {
                methods.append(&mut synth);
            }
        }
        // Active Storage initializer lifts — one walk of
        // `config/initializers` for the cluster that shares that
        // directory: variable_content_types trim, video_preview_arguments,
        // and previewers VideoPreviewer → replacement Const map.
        {
            let init_dir = dir.join("config/initializers");
            let mut excluded: Vec<String> = Vec::new();
            let mut video_args: Option<String> = None;
            let mut previewer_replacement: Option<String> = None;
            if vfs.is_dir(&init_dir) {
                for entry in read_rb_files(vfs, &init_dir)? {
                    if let Ok(bytes) = vfs.read(&entry) {
                        excluded.extend(extract_variable_content_type_exclusions(&bytes));
                        match extract_video_preview_arguments(&bytes) {
                            VideoPreviewArgsExtract::Value(a) => video_args = Some(a),
                            VideoPreviewArgsExtract::Unsupported => {
                                // A later computed assignment must not leave an
                                // earlier literal override in effect.
                                video_args = None;
                                survey::record(&IngestError::Unsupported {
                                    file: entry.display().to_string(),
                                    message: "config.active_storage.video_preview_arguments is not a string-literal concatenation; the emitted app keeps the framework default".to_string(),
                                });
                            }
                            VideoPreviewArgsExtract::Absent => {}
                        }
                        if let Some(name) = extract_video_previewer_replacement(&bytes) {
                            previewer_replacement = Some(name);
                        }
                    }
                }
            }
            if !excluded.is_empty() {
                let literal = excluded
                    .iter()
                    .map(|t| format!("{t:?}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                if let Ok(mut synth) = crate::runtime_src::parse_methods(&format!(
                    "def active_storage_excluded_content_types
  [{literal}]
end
"
                )) {
                    methods.append(&mut synth);
                }
            }
            // One Rails knob → one Application override. The vf filter
            // is peeled at `ActiveStorage.video_preview_vf_filter`.
            if let Some(arguments) = video_args {
                if let Ok(mut synth) = crate::runtime_src::parse_methods(&format!(
                    "def active_storage_video_preview_arguments
  {arguments:?}
end
"
                )) {
                    methods.append(&mut synth);
                }
            }
            if let Some(replacement) = previewer_replacement {
                if let Ok(mut synth) = crate::runtime_src::parse_methods(&format!(
                    "def active_storage_previewers
  [{replacement}]
end
"
                )) {
                    methods.append(&mut synth);
                }
            }
        }
        // `config.filter_parameters += [:passw, …]` — the keys Rails
        // masks in `request.filtered_parameters`. Application body
        // first, then the initializers in load order, as Rails runs
        // them. (Rails also copies the list into
        // `ActiveSupport.filter_parameters` for the event reporter; the
        // runtime's stays the reporter's own, as before.) Synthesized as
        // `config_filter_parameters` on the reopen, over the framework
        // default (`[]`) in runtime/ruby/rails.rb. A Regexp literal is
        // kept as written (ParameterFilter matches it against the key);
        // an interpolated Regexp, a Proc or a computed operand is not
        // read, and the survey names it.
        {
            let mut names: Vec<String> = Vec::new();
            let mut seen = false;
            let mut fold = |bytes: &[u8], file: &Path| {
                for line in extract_filter_parameters(bytes) {
                    match line {
                        FilterParametersLine::Literal { replace, filters: more } => {
                            seen = true;
                            if replace {
                                names.clear();
                            }
                            names.extend(more);
                        }
                        FilterParametersLine::Computed { replace } => {
                            // A computed `=` still replaces what came before
                            // it; only its own operand goes unread.
                            if replace {
                                seen = true;
                                names.clear();
                            }
                            survey::record(&IngestError::Unsupported {
                                file: file.display().to_string(),
                                message: "config.filter_parameters is not a list of Symbol, String or Regexp literals; request.filtered_parameters does not apply it".to_string(),
                            })
                        }
                    }
                }
            };
            fold(&source, &app_config_path);
            let init_dir = dir.join("config/initializers");
            if vfs.is_dir(&init_dir) {
                for entry in read_rb_files(vfs, &init_dir)? {
                    if let Ok(bytes) = vfs.read(&entry) {
                        fold(&bytes, &entry);
                    }
                }
            }
            if seen {
                let literal = names.join(", ");
                if let Ok(mut synth) = crate::runtime_src::parse_methods(&format!(
                    "def config_filter_parameters\n  [{literal}]\nend\n"
                )) {
                    methods.append(&mut synth);
                }
            }
        }
        // `Vips.block_untrusted(true)` / `Vips.block("<op>", true)` —
        // an initializer setting libvips' loader policy before any
        // upload is decoded (any app that stores user uploads; campfire
        // refuses every unfuzzed loader, and openslide by name). The
        // image processor applies it at load and wraps find_load so a
        // blocked loader is not selected (runtime/spinel/facades/
        // active_storage_processor_vips.rb). Synthesized as
        // `vips_block_untrusted` / `vips_blocked_operations` on the
        // reopen, over the framework defaults (false / []) in
        // runtime/ruby/rails.rb.
        {
            let init_dir = dir.join("config/initializers");
            let mut untrusted = false;
            let mut blocked: Vec<String> = Vec::new();
            if vfs.is_dir(&init_dir) {
                for entry in read_rb_files(vfs, &init_dir)? {
                    if let Ok(bytes) = vfs.read(&entry) {
                        let (u, mut b) = extract_vips_loader_policy(&bytes);
                        untrusted = untrusted || u;
                        blocked.append(&mut b);
                    }
                }
            }
            if untrusted {
                if let Ok(mut synth) =
                    crate::runtime_src::parse_methods("def vips_block_untrusted\n  true\nend\n")
                {
                    methods.append(&mut synth);
                }
            }
            if !blocked.is_empty() {
                let literal = blocked
                    .iter()
                    .map(|t| format!("{t:?}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                if let Ok(mut synth) = crate::runtime_src::parse_methods(&format!(
                    "def vips_blocked_operations\n  [{literal}]\nend\n"
                )) {
                    methods.append(&mut synth);
                }
            }
        }
        // Default page size for `Relation#page`. A `Kaminari.configure`
        // block's literal `default_per_page = N` is one input spelling;
        // synthesized as `default_per_page` on the reopen, over the
        // runtime default of 25 in runtime/ruby/rails.rb.
        {
            let init_dir = dir.join("config/initializers");
            let mut per_page: Option<u64> = None;
            if vfs.is_dir(&init_dir) {
                for entry in read_rb_files(vfs, &init_dir)? {
                    if let Ok(bytes) = vfs.read(&entry) {
                        let file = entry.display().to_string();
                        per_page = extract_default_per_page(&bytes, &file).or(per_page);
                    }
                }
            }
            if let Some(n) = per_page {
                if let Ok(mut synth) = crate::runtime_src::parse_methods(&format!(
                    "def default_per_page\n  {n}\nend\n"
                )) {
                    methods.append(&mut synth);
                }
            }
        }
        // App-defined config keys — `config.app_version = …` in
        // application.rb or an initializer, read back as
        // `Rails.application.config.app_version`. Rails' config object
        // takes arbitrary keys, so the assignment IS the definition;
        // each becomes a reader on this reopen and `lower::config_reader`
        // rewrites the reads. Framework keys are skipped: they either
        // already have a synthesized reader above (`time_zone`) or are
        // the railtie noise ingest deliberately does not model.
        {
            let mut sources: Vec<(String, Vec<u8>)> = vec![(
                dir.join("config/application.rb").display().to_string(),
                source.clone(),
            )];
            let init_dir = dir.join("config/initializers");
            if vfs.is_dir(&init_dir) {
                for entry in read_rb_files(vfs, &init_dir)? {
                    if let Ok(bytes) = vfs.read(&entry) {
                        sources.push((entry.display().to_string(), bytes));
                    }
                }
            }
            let mut assignments: Vec<(Vec<String>, String)> = Vec::new();
            for (path, bytes) in &sources {
                assignments.extend(extract_config_assignments(bytes, path));
            }
            // ONCE PER PROCESS. An initializer runs at boot, so the
            // value an assignment writes is built one time and every
            // read afterwards answers the same object. A reader that
            // re-evaluated the expression per call was faithful for the
            // `ENV.fetch` leaves that first drove this lift and wrong
            // for an object: campfire's `config.x.web_push_pool =
            // WebPush::Pool.new(…)` handed `Room::MessagePusher` a fresh
            // pool — and a fresh pair of thread pools — on every push,
            // and its suite, waiting on `completed_task_count` of the
            // pool it could see, never saw the tasks.
            //
            // Three methods per leaf. `<key>__build` is the expression
            // verbatim (app code; the analyzer types it, and
            // `lower::config_reader` reads the reader's type off it).
            // `<key>` builds once under the lock into a per-key slot and
            // answers it. `<key>=` is the write a test makes
            // (campfire's `test_helper` replaces the pool before every
            // test). The slot is a one-element Array constant, not an
            // ivar: `Rails.application` constructs its object per call,
            // so instance state would not survive two reads — and the
            // single-element-Array holder is the shape every stub slot
            // in the runtime already uses, typed by its push on spinel.
            let mut slots: Vec<(String, String)> = Vec::new();
            for (segments, value) in &assignments {
                let name = segments.join("_");
                if FRAMEWORK_CONFIG_KEYS.contains(&name.as_str())
                    || methods.iter().any(|m| m.name.as_str() == name)
                {
                    continue;
                }
                let slot = format!("{}_SLOT", name.to_uppercase());
                if let Ok(mut synth) = crate::runtime_src::parse_methods(&format!(
                    "def {name}__build\n  {value}\nend\n\
                     def {name}\n  slot = {slot}\n  CONFIG_LOCK.synchronize do\n    slot.push({name}__build) if slot.empty?\n  end\n  slot[0]\nend\n\
                     def {name}=(value)\n  CONFIG_LOCK.synchronize do\n    {slot}.clear\n    {slot}.push(value)\n  end\n  value\nend\n"
                )) {
                    methods.append(&mut synth);
                    slots.push((name, slot));
                }
            }
            if !slots.is_empty() {
                let mut src = String::from("CONFIG_LOCK = Mutex.new\n");
                for (_, slot) in &slots {
                    src.push_str(&format!("{slot} = []\n"));
                }
                if let Ok(mut synth) = crate::runtime_src::parse_module_constant_exprs(&src) {
                    constants.append(&mut synth);
                }
            }
            // AN INTERMEDIATE NODE IS READ AS A WHOLE, and until now
            // nothing answered it. `config.x.vapid.private_key = …`
            // lifted a reader for the LEAF; campfire then writes
            // `Rails.configuration.x.vapid.symbolize_keys` and asks for
            // the group. In Rails that is an `OrderedOptions` whose keys
            // are its leaves, so the honest reader is a symbol-keyed
            // Hash of exactly those.
            //
            // Only a prefix whose children are ALL leaves gets one. `x`
            // itself has both a leaf (`x.web_push_pool`) and a subtree
            // (`x.vapid.*`) under it, and a Hash naming half of what is
            // there would be worse than the gap — a read of `config.x`
            // stays unlifted and fails visibly, which is the rule the
            // framework keys already follow.
            {
                use std::collections::BTreeMap;
                let mut groups: BTreeMap<Vec<String>, Vec<String>> = BTreeMap::new();
                for (segments, _) in &assignments {
                    if segments.len() >= 2 {
                        groups
                            .entry(segments[..segments.len() - 1].to_vec())
                            .or_default()
                            .push(segments[segments.len() - 1].clone());
                    }
                }
                let prefixes: Vec<Vec<String>> = groups.keys().cloned().collect();
                for (prefix, leaves) in &groups {
                    let has_subgroup = prefixes
                        .iter()
                        .any(|p| p.len() > prefix.len() && p.starts_with(prefix));
                    if has_subgroup {
                        continue;
                    }
                    let name = prefix.join("_");
                    if FRAMEWORK_CONFIG_KEYS.contains(&name.as_str())
                        || methods.iter().any(|m| m.name.as_str() == name)
                    {
                        continue;
                    }
                    let pairs: Vec<String> = leaves
                        .iter()
                        .map(|leaf| format!("{leaf}: {name}_{leaf}"))
                        .collect();
                    if let Ok(mut synth) = crate::runtime_src::parse_methods(&format!(
                        "def {name}\n  {{ {} }}\nend\n",
                        pairs.join(", ")
                    )) {
                        methods.append(&mut synth);
                    }
                }
            }
        }
        if !methods.is_empty() {
            app.rails_application = Some(crate::dialect::LibraryClass {
                methods,
                constants,
                ..crate::ingest::rails_application_class()
            });
        }
    } else {
        // No `config/application.rb`: still lift a key from initializers /
        // env files onto a reopen, same method body the branch above uses.
        let mut source = super::session_config::synthesize(vfs, dir)?.unwrap_or_default();
        if let Some(json) = super::json_response_config::synthesize(vfs, dir)? {
            source.push_str(&json);
        }
        if !source.is_empty() {
            let methods = crate::runtime_src::parse_methods(&source).map_err(|message| {
                IngestError::Unsupported {
                    file: "config/ (session or JSON escaping settings)".to_string(),
                    message,
                }
            })?;
            app.rails_application = Some(crate::dialect::LibraryClass {
                methods,
                ..crate::ingest::rails_application_class()
            });
        }
    }

    // Top-level constants an initializer defines that are not mixins —
    // kept or dropped after every app file is read (see
    // `keep_initializer_defined`).
    let mut initializer_defined: Vec<LibraryClass> = Vec::new();
    // An initializer's top-level (or `to_prepare`) `Const.class_eval do … end` of `def`s,
    // by the statement it is (path, start): kept or left on the ledger
    // with `initializer_defined` (see `keep_initializer_defined`).
    let mut class_eval_openings: Vec<((String, u32), super::library_class::ClassEvalOpening)> = Vec::new();
    let mut rate_limit_stores = Vec::new();
    // `ActionController::Base.prepend_view_path …`, applied with the class
    // bodies' own once every class is read (see `view_paths`).
    let mut view_path_ops = Vec::new();

    // `Time::DATE_FORMATS[:name] = ->(t) { … }` in an initializer —
    // read independently of config/application.rb above, since an app
    // can define a format without any of that file's config surface.
    // The lambda becomes a one-parameter method so its body arrives as
    // ordinary ingested IR; `lower::time_current` inlines it at each
    // `to_fs(:name)` site.
    {
        let init_dir = dir.join("config/initializers");
        if vfs.is_dir(&init_dir) {
            for entry in read_rb_files(vfs, &init_dir)? {
                let Ok(bytes) = vfs.read(&entry) else { continue };
                let path_str = entry.display().to_string();
                for (name, source) in extract_time_formats(&bytes, &path_str) {
                    let format = match source {
                        TimeFormatSource::Strftime(format) => {
                            crate::app::TimeFormat::Strftime { format }
                        }
                        TimeFormatSource::Lambda { param, body } => {
                            let Ok(methods) = crate::runtime_src::parse_methods(&format!(
                                "def __time_format_{name}({param})\n  {body}\nend\n"
                            )) else {
                                continue;
                            };
                            let Some(method) = methods.into_iter().next() else { continue };
                            crate::app::TimeFormat::Lambda { method }
                        }
                    };
                    app.time_formats
                        .insert(crate::ident::Symbol::from(name.as_str()), format);
                }
                for name in extract_date_format_names(&bytes, &path_str) {
                    app.date_format_names.insert(crate::ident::Symbol::from(name.as_str()));
                }
                // Same directory, same read: `X.prepend Y` / `X.include
                // Y`. Recorded whether or not either constant is in the
                // tree — `lower::module_mixins` decides that, because it
                // runs after every class the tree will have exists.
                let mixins = extract_module_mixins(&bytes, &path_str);
                // A module the initializer DEFINES and mixes in, in the
                // same file: campfire's `WebPush::PersistentRequest`,
                // the SSRF guard its `web_push.rb` prepends onto the
                // gem's Request. No autoload path holds it, so without
                // this the mixin named a module nothing ingested and
                // was dropped with the guard. Only the mixed-in names
                // are kept here; the rest wait in `initializer_defined`
                // for the referenced-by-app test below.
                if let Ok(classes) = ingest_library_classes(&bytes, &path_str) {
                    for lc in classes {
                        if mixins.iter().any(|m| m.module.as_str() == lc.name.0.as_str()) {
                            app.library_classes.push(lc);
                        } else {
                            initializer_defined.push(lc);
                        }
                    }
                }
                if let Ok(openings) = super::library_class::class_eval_openings(&bytes, &path_str) {
                    let relative = super::sources::relative_path(&path_str);
                    class_eval_openings.extend(openings.into_iter().map(|opening| ((relative.clone(), opening.start), opening)));
                }
                rate_limit_stores.extend(super::rate_limit::initializer_stores(&bytes, &path_str));
                app.module_mixins.extend(mixins);
                view_path_ops.extend(super::view_paths::extract_initializer_view_paths(&bytes, &path_str));
                app.initializer_filters.extend(extract_initializer_filters(&bytes, &path_str));
                app.initializer_defs.extend(extract_initializer_defs(&bytes, &path_str));
                app.gem_package_settings.extend(super::gem_package_settings::extract(&bytes, &path_str));
                app.initializer_response_headers
                    .extend(extract_initializer_response_headers(&bytes, &path_str));
                if let Some(store) = extract_collection_cache_store(&bytes, &path_str) {
                    app.collection_cache_store = Some(store);
                }
                app.sql_functions
                    .extend(super::sql_functions::extract_sql_functions(&bytes, &path_str));
            }
        }
    }
    // `config/database.yml`'s `pragmas:`, run on each connection after
    // the Db shim's own (see `database_yml`).
    app.database_pragmas = super::database_yml::database_pragmas(vfs, dir);
    // Its pool size, the connections a test's threads can hold at once.
    app.database_pool_sizes = super::database_yml::database_pool_sizes(vfs, dir);
    // Its configurations, resolved at build time; registered as a source
    // so a refusal points into it. Before the source snapshot below.
    let database_yml = dir.join("config/database.yml");
    if let Ok(text) = vfs.read_to_string(&database_yml) {
        let file = super::sources::register(&database_yml.display().to_string(), &text);
        let configurations = super::database_yml::database_configurations(&text, file);
        app.databases = configurations.databases;
        app.database_refusals.extend(configurations.refusals);
        let joined = queue_joined.then_some("db/queue_schema.rb");
        app.database_refusals.extend(named_schema.refusals(file, joined));
    }
    app.cable_solid = cable_solid.and_then(|config| resolve_solid_cable(&app.databases, config));

    for root in &roots {
        let controllers_dir = dir.join(root).join("controllers");
        if !vfs.is_dir(&controllers_dir) {
            continue;
        }
        for entry in read_rb_files(vfs, &controllers_dir)? {
            let Some(source) = read_or_ledger(vfs, &entry)? else { continue };
            let path_str = entry.display().to_string();
            if let Some(maybe_controller) =
                unwrap_or_record(ingest_controller(&source, &path_str))?
            {
                if let Some(controller) = maybe_controller {
                    // `helper_method :x` exposes controller methods to
                    // templates. The ARG-PURE ones (no instance state)
                    // register like app-helper functions — the bare
                    // view call rewrites to `<Controller>.x(args)`
                    // against a class-side clone the controller
                    // lowering synthesizes. Registered before the
                    // app/helpers pass below, so a same-named helper-
                    // module function wins (its insert overwrites).
                    // Judged on the controller as written: the lowering
                    // clones from it once its concerns are spliced in,
                    // and `reconcile_controller_helper_methods` drops
                    // what that controller no longer clones.
                    for name in crate::lower::controller_to_library::controller_helper_method_names(
                        &controller,
                    ) {
                        app.helper_method_index.insert(name, controller.name.clone());
                    }
                    // `helper_method :platform` written directly in a
                    // controller class body — the concern spelling is
                    // picked up at the module branch below.
                    app.view_visible_controller_methods
                        .extend(ingest_helper_method_names(&source));
                    let outer = controller.name.clone();
                    app.controllers.push(controller);
                    // Same as the models above: a class nested in the
                    // controller's body is its own class, registered
                    // from this file by the library ingest.
                    if let Some(classes) =
                        unwrap_or_record(ingest_library_classes(&source, &path_str))?
                    {
                        app.library_classes.extend(nested_under(&source, &outer, classes));
                    }
                    // A concern nested in the controller, here or in a
                    // `cache_controller/versioning.rb` opening, declares
                    // its `included do` filters as one in the concerns
                    // folder does (the branch below). Nested is lexical,
                    // as for its classes: a rooted `module ::AccessRules`
                    // in the body is one too.
                    let prefix = format!("{}::", outer.0.as_str());
                    let inside = super::util::declared_inside(&super::prism::parse_silent(&source).node(), outer.0.as_str());
                    record_concern_filters(&mut app, ingest_concern_filters(&source, &path_str), |id| {
                        id.0.as_str().starts_with(&prefix) || inside.contains(id.0.as_str())
                    });
                } else {
                    // Not a controller file: a module-only concern under
                    // app/controllers/concerns/, a mixin like
                    // `Authorization`, or a concern whose only classes
                    // are Sorbet value objects (nested `T::Struct`).
                    // Ingest as library classes so methods register and
                    // `include X` dispatch (ClassInfo.includes) can
                    // resolve into them, and capture `included do`
                    // filter declarations for every includer's chain.
                    if let Some(mut classes) =
                        unwrap_or_record(ingest_library_classes(&source, &path_str))?
                    {
                        append_marker_concerns(&mut classes, &source, &path_str);
                        app.library_classes.extend(classes);
                        record_concern_filters(&mut app, ingest_concern_filters(&source, &path_str), |_| true);
                        let scan =
                            ingest_concern_model_items_with_constants(
                                &source, &path_str, &enum_constants,
                            );
                        for (id, name) in ingest_concern_included_redefs(&source, &path_str) {
                            app.concern_included_redefs.entry(id).or_default().push(name);
                        }
                        concern_enums.extend(append_concern_items(&mut app, scan, |_| true));
                        app.view_visible_controller_methods
                            .extend(ingest_helper_method_names(&source));
                    }
                }
            }
        }
    }
    rename_colliding_struct_bases(&mut app, &initializer_defined);

    let mut model_files = Vec::new();
    for root in &roots {
        let models_dir = dir.join(root).join("models");
        if vfs.is_dir(&models_dir) {
            model_files.extend(read_rb_files(vfs, &models_dir)?);
        }
    }
    app.generated_helper_methods =
        super::generated_helpers::ingest_generated_helpers(&app, vfs, dir, &model_files);

    // The route files Rails loads into the application's route set: the
    // app's `config/routes.rb`, then each in-repo engine's own. An engine
    // draws into the app (`Rails.application.routes.draw`), so its named
    // routes are the app's helpers: an app can keep none in its own
    // `config/routes.rb` and draw every route from its components'.
    // Rails unshifts each engine's file onto the reloader's paths in
    // initializer order and the app's last, so the app's file leads and
    // the engines follow in reverse load order.
    //
    // UNMEASURED: the engines' load order. Rails defines them in the
    // order `config/application.rb`'s requires reach them; that walk is
    // not modeled here, so the engines are taken sorted by directory.
    let mut engine_dirs: Vec<PathBuf> = path_gems
        .iter()
        .filter(|gem| !source_gems.iter().any(|source| source.mount == **gem))
        .filter(|gem| declares_rails_engine(vfs, &gem.join("lib")))
        .cloned()
        .collect();
    engine_dirs.sort();
    let mut route_roots: Vec<PathBuf> = Vec::new();
    if vfs.exists(&dir.join("config/routes.rb")) {
        route_roots.push(dir.to_path_buf());
    }
    route_roots.extend(
        engine_dirs
            .iter()
            .rev()
            .filter(|engine| vfs.exists(&engine.join("config/routes.rb")))
            .cloned(),
    );
    if !route_roots.is_empty() {
        let block_wrappers = mapper_extension_block_methods(&app, vfs, dir, &engine_dirs);
        super::routes::set_gem_dsl(super::gem_routes::mapper_methods(&app));
        // The constants the route files read, folded from their owners
        // as a model body's are, for `constraints:` values. A route
        // names a controller's constant as often as a model's, so its
        // table also takes the controllers, which the enum inputs above
        // leave out on purpose (a controller is not a model's input).
        let mut route_inputs = super::model::EnumConstants::default();
        let mut route_files: Vec<PathBuf> = enum_input_files.iter().cloned().collect();
        for root in &roots {
            let controllers_dir = dir.join(root).join("controllers");
            if vfs.is_dir(&controllers_dir) {
                route_files.extend(read_rb_files(vfs, &controllers_dir)?);
            }
        }
        // A controller can also be an autoload input (an app that adds
        // `app/controllers/concerns` to its autoload paths); recorded
        // twice, its constants would count as written twice and fold
        // nowhere.
        route_files.sort();
        route_files.dedup();
        for file in &route_files {
            if let Ok(text) = vfs.read(file) {
                route_inputs.record_again(&text, &file.display().to_string());
            }
        }
        for file in &boot_files {
            if let Some(text) = read_or_ledger(vfs, file)? {
                route_inputs.record_boot(&text, &file.display().to_string());
            }
        }
        route_inputs.finish();
        let mut drawn = Vec::new();
        let rack_scan = literal_rack_apps(&app, dir, || {
            boot_files.iter().filter_map(|file| vfs.read(file).ok()).collect()
        });
        for root in &route_roots {
            let routes_path = root.join("config/routes.rb");
            let Some(source) = read_or_ledger(vfs, &routes_path)? else { continue };
            // `draw(:name)` split files — Rails loads
            // `config/routes/<name>.rb` into the same DSL context, and
            // Mastodon-class apps keep most of their route table there.
            // Keyed by the path RELATIVE TO `config/routes/`, without the
            // `.rb` extension — `draw('financials/financials_erp_routes')`
            // passes that whole relative path as the name, and keying by
            // bare file stem alone (dropping the `financials/` prefix) left
            // every subdirectory-nested draw unresolved (Procore has 34).
            // `ingest_draw_route`'s `resolve_draw_name` still falls back to
            // the bare stem when it is unambiguous, for `draw(:name)` calls
            // written against a flat `config/routes/` layout.
            let mut draw_files: HashMap<String, (Vec<u8>, String)> = HashMap::default();
            let routes_dir = root.join("config/routes");
            if vfs.is_dir(&routes_dir) {
                for entry in read_rb_files(vfs, &routes_dir)? {
                    let Some(rel) = entry.strip_prefix(&routes_dir).ok().and_then(|p| p.to_str())
                    else {
                        continue;
                    };
                    let key = rel.trim_end_matches(".rb").replace('\\', "/");
                    let Some(split_source) = read_or_ledger(vfs, &entry)? else { continue };
                    draw_files.insert(key, (split_source, entry.display().to_string()));
                }
            }
            let route_consts = route_file_constants(
                std::iter::once(&source).chain(draw_files.values().map(|(s, _)| s)),
                &route_inputs,
                &routes_path.display().to_string(),
            );
            let file_routes = super::routes::with_route_constants(route_consts, || {
                let route_sources: Vec<_> = std::iter::once(source.clone())
                    .chain(draw_files.values().map(|(text, _)| text.clone()))
                    .collect();
                let rack_apps = rack_scan.targets(&route_sources);
                ingest_route_file(
                    root == dir,
                    &source,
                    &routes_path.display().to_string(),
                    &draw_files,
                    &block_wrappers,
                    &engine_routes,
                    &engine_refusals,
                    &rack_apps,
                    &helper_sources,
                    &load_helper_sources,
                )
            });
            let main_at = drawn.len();
            if let Some(file_routes) = unwrap_or_record(file_routes)? {
                drawn.push(file_routes);
            }
            // `config.paths["config/routes.rb"].concat(Dir[…])` in the
            // app's own application.rb: Rails' routes reloader loads each
            // listed file in the path's order, config/routes.rb among them,
            // every one a `draw` of its own appending to the same route set.
            if root != dir {
                continue;
            }
            let Some(application) = vfs.read(&dir.join("config/application.rb")).ok() else { continue };
            let configured = configured_route_paths(&application);
            let mut prepended = 0;
            let mut configured_sources: Vec<Vec<u8>> = vec![source.clone()];
            for (pattern, before_main) in configured.prepend.iter().map(|p| (p, true)).chain(configured.append.iter().map(|p| (p, false))) {
                for extra in resolve_route_glob(vfs, dir, pattern)? {
                    let Some(extra_source) = read_or_ledger(vfs, &extra)? else { continue };
                    let extra_path = extra.display().to_string();
                    // Not main and this file alone: an earlier configured file may rebind the constant this one mounts.
                    configured_sources.push(extra_source.clone());
                    // Not this file's constants alone: the files loaded before it, config/routes.rb's too, defined theirs on Object.
                    let earlier = std::iter::once(&source).chain(draw_files.values().map(|(s, _)| s));
                    let extra_routes = super::routes::with_route_constants(route_file_constants(std::iter::once(&extra_source).chain(earlier), &route_inputs, &extra_path), || {
                        let rack_apps = rack_scan.targets(&configured_sources);
                        ingest_route_file(
                            true,
                            &extra_source,
                            &extra_path,
                            &draw_files,
                            &block_wrappers,
                            &engine_routes,
                            &engine_refusals,
                            &rack_apps,
                            &helper_sources,
                            &load_helper_sources,
                        )
                    });
                    if let Some(extra_routes) = unwrap_or_record(extra_routes)? {
                        if before_main {
                            drawn.insert(main_at + prepended, extra_routes);
                            prepended += 1;
                        } else {
                            drawn.push(extra_routes);
                        }
                    }
                }
            }
        }
        if !drawn.is_empty() {
            let routes = merge_route_files(drawn);
            // `to: redirect("/x")` routes point at actions nobody
            // wrote, so write them: one controller, one action per
            // redirect, each a `redirect_to <literal>, status: …`. It
            // is the shape an app uses by hand for the same thing, and
            // it keeps the redirect out of every emitter's route kind.
            if !routes.redirects.is_empty() {
                app.controllers.push(synthesize_redirect_controller(&routes.redirects));
                // The inherited runtime calls this helper, outside app call-site inference.
                let signatures = crate::rbs::parse_app_signatures(
                    "class RoundhouseRedirectsController\n  def same_host_location: (String location) -> String\nend\n",
                ).expect("routing redirect policy signature parses");
                for (owner, methods) in signatures {
                    app.rbs_signatures.entry(owner).or_default().extend(methods);
                }
            }
            app.routes = routes;
            synthesize_rails_health_controller(&mut app);
        }
    }

    // Host templates take precedence, as in Rails. Other roots are
    // sorted by path; their relative order is not Rails engine load order.
    // A template an earlier root has under the same name and format shadows a later
    // root's: `app/views/layouts/application.html.erb` is what renders,
    // and an engine's copy of it never does. Keyed on name and format,
    // not the file, so an `.erb` override shadows a `.haml` original;
    // another FORMAT of the same name is a different template and stays.
    // Only across roots — within one, nothing changes. The roots are each
    // class's view paths, which start as these and which the app can
    // prepend to, append to or replace (`view_paths`).
    let view_lookup = super::view_paths::ViewLookup::new(
        &app,
        roots.iter().map(|root| root.join("views")).collect(),
        &view_path_ops,
    );
    let mut walked: Vec<super::view_paths::WalkedRoot> = Vec::new();
    let mut ingested: HashMap<PathBuf, crate::dialect::View> = HashMap::default();
    let mut lone_segments = Vec::new();
    for root in view_lookup.roots() {
        let views_dir = dir.join(root);
        if !vfs.is_dir(&views_dir) {
            continue;
        }
        // A view path inside one already walked (`app/views/themes/next`
        // in `app/views`) holds files that walk read: the same files, not a
        // second read of them.
        if let Some(outer) = walked.iter().find(|w| views_dir.starts_with(&w.dir)) {
            let files = outer.files.iter().filter(|f| f.starts_with(&views_dir)).cloned().collect();
            walked.push(super::view_paths::WalkedRoot { root: root.clone(), dir: views_dir, files });
            continue;
        }
        let mut files = Vec::new();
        let (erb_files, lone) = read_view_templates(vfs, &views_dir)?;
        lone_segments.extend(lone);
        for (erb_path, engine) in erb_files {
            files.push(erb_path.clone());
            if ingested.contains_key(&erb_path) {
                continue;
            }
            let Some(source) = read_to_string_or_ledger(vfs, &erb_path)? else { continue };
            let rel = erb_path
                .strip_prefix(&views_dir)
                .map_err(|_| IngestError::Unsupported {
                    file: erb_path.display().to_string(),
                    message: "view path outside views dir".into(),
                })?;
            // A handler-less file is named as Rails' resolver sees it —
            // `pwa/service_worker.js` is `pwa/service_worker.js.raw` —
            // so name/format parse the same way every template's does.
            let raw_rel;
            let rel = if engine == ViewEngine::Raw && !rel.to_string_lossy().ends_with(".raw") {
                raw_rel = PathBuf::from(format!("{}.raw", rel.display()));
                raw_rel.as_path()
            } else {
                rel
            };
            if let Some(view) = unwrap_or_record(ingest_template(
                &source,
                rel,
                &erb_path.display().to_string(),
                engine.compile_fn(),
            ))? {
                ingested.insert(erb_path, view);
            }
        }

        let jbuilder_files = read_jbuilder_files(vfs, &views_dir)?;
        for jb_path in jbuilder_files {
            files.push(jb_path.clone());
            if ingested.contains_key(&jb_path) {
                continue;
            }
            let Some(source) = read_to_string_or_ledger(vfs, &jb_path)? else { continue };
            let rel = jb_path
                .strip_prefix(&views_dir)
                .map_err(|_| IngestError::Unsupported {
                    file: jb_path.display().to_string(),
                    message: "view path outside views dir".into(),
                })?;
            if let Some(view) = unwrap_or_record(ingest_jbuilder(
                &source,
                rel,
                &jb_path.display().to_string(),
            ))? {
                ingested.insert(jb_path, view);
            }
        }
        walked.push(super::view_paths::WalkedRoot { root: root.clone(), dir: views_dir, files });
    }
    app.views.extend(view_lookup.select(&app, dir, &walked, &ingested));

    // Shared test-support modules — `test/test_helpers/*.rb`, mixed
    // into every test case by the app's own `test/test_helper.rb`
    // (`include SessionTestHelper, MentionTestHelper, TurboTestHelper`).
    // Read BEFORE the test files so the splice below has them.
    //
    // Spliced rather than `include`d, the same call the model side made
    // (`splice_concerns_into_models`): a test class's `helpers` already
    // lower to ordinary instance methods on it, which is exactly what
    // the mixin means, and it needs nothing from a target's mixin
    // semantics.
    let shared_test_helpers = ingest_test_helper_modules(vfs, dir)?;
    // Test files: every Ruby file under the default roots and the
    // additional roots from `roundhouse.yml`, plus every file Rails'
    // own default glob runs (`test/integration/*_test.rb`, …).
    let mut test_roots: Vec<PathBuf> = DEFAULT_TEST_ROOTS.into_iter().map(PathBuf::from).collect();
    test_roots.extend(additional_test_paths);
    test_roots.sort();
    test_roots.dedup();

    let mut test_files = rails_default_test_files(vfs, dir)?;
    for root in test_roots {
        let tests_dir = dir.join(root);
        if !path_has_symlink_component(vfs, dir, &tests_dir) && vfs.is_dir(&tests_dir) {
            test_files.extend(read_test_rb_files(vfs, dir, &tests_dir)?);
        }
    }
    // The helper, the shared helper modules and the fixtures are read on
    // their own terms, above and below; a `test_paths` entry of `test`
    // must not read them a second time as test files.
    let helper_rb = dir.join("test/test_helper.rb");
    let (helpers_dir, support_dir, fixtures_dir) =
        (dir.join("test/test_helpers"), dir.join("test/support"), dir.join("test/fixtures"));
    test_files.retain(|f| {
        f != &helper_rb
            && !f.starts_with(&helpers_dir)
            && !f.starts_with(&fixtures_dir)
            && !(f.starts_with(&support_dir)
                && !f.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with("_test.rb")))
    });
    test_files.sort();
    test_files.dedup();

    // The rest of `test/test_helpers/` and `test/support/`: modules one test
    // class includes itself (or calls directly by constant name), plus any
    // top-level helper module defined directly in `test/test_helper.rb`.
    let included_test_helpers = ingest_included_test_helper_files(vfs, dir, &shared_test_helpers, &test_files)?;
    // The app-wide `setup` and `teardown` the same file declares — see
    // `ingest_test_case_setup` / `ingest_test_case_teardown`.
    let (test_case_setup, test_case_teardown): (Option<crate::expr::Expr>, Option<crate::expr::Expr>) = {
        let helper_rb = dir.join("test/test_helper.rb");
        if vfs.exists(&helper_rb) {
            match read_or_ledger(vfs, &helper_rb)? {
                Some(source) => {
                    let path_str = helper_rb.display().to_string();
                    let setup = unwrap_or_record(super::test::ingest_test_case_setup(&source, &path_str))?.flatten();
                    let teardown = unwrap_or_record(super::test::ingest_test_case_teardown(&source, &path_str))?.flatten();
                    (setup, teardown)
                }
                None => (None, None),
            }
        } else {
            (None, None)
        }
    };

    // The test helper Concerns: an `include` of one runs its `included`
    // block's statements on the including test class, and the ones the
    // helper mixes into every test case run on each of them.
    let test_concerns = {
        let mut files: Vec<PathBuf> = test_helper_dir_files(vfs, dir)?;
        files.extend(test_files.iter().cloned());
        let mut concerns = Vec::new();
        for f in files {
            let Some(source) = read_or_ledger(vfs, &f)? else { continue };
            let file = f.display().to_string();
            for name in super::test::concern_modules(&source, &file) {
                concerns.push(super::test::TestConcern { name, file: file.clone(), source: source.to_vec() });
            }
        }
        let case_wide = test_case_wide_includes(vfs, dir)?
            .iter()
            .map(|s| s.as_str().trim_start_matches("::").to_string())
            .collect();
        super::test::TestConcerns { concerns, case_wide, unharnessed: Vec::new(), harnessed: Vec::new() }
    };

    // Methods, constants, and nested classes the helper defines on Rails' own
    // test bases by reopening them (`class ActionDispatch::IntegrationTest;
    // def sign_in_as(user)`), spliced into each test class that descends from
    // the base reopened.
    let reopened_bases = reopened_test_base_methods(vfs, dir)?;

    // Test classes left out for a base the emitted harness lacks.
    let mut unharnessed: Vec<String> = Vec::new();
    // A test-case base the helper DEFINES (`class GemCompat::TestCase
    // < ActiveSupport::TestCase`), which the app's tests then subclass. A
    // reopen (`class ActiveSupport::TestCase` with no superclass) is the
    // helper configuring Rails' own base, not a class of the app's.
    if vfs.exists(&helper_rb) {
        if let Some(source) = read_or_ledger(vfs, &helper_rb)? {
            // In a scope of its own, so a base left out for its base is
            // known to the classes after it in the file.
            let bases = super::test::with_test_concerns(super::test::TestConcerns::default(), || {
                ingest_test_bases(&source, &helper_rb.display().to_string())
            });
            if let Some(tms) = unwrap_or_record(bases)? {
                for mut tm in tms.into_iter().filter(|tm| tm.parent.is_some()) {
                    if drop_unharnessed(&mut app, &tm, &helper_rb, &mut unharnessed) {
                        continue;
                    }
                    let modules: Vec<&LibraryClass> = app.library_classes.iter().chain(included_test_helpers.iter().flat_map(|(_, cs)| cs.iter())).collect();
                    let helpers = test_case_helpers(&tm, &app.test_modules, &reopened_bases.bases, &shared_test_helpers, &modules);
                    splice_test_helpers(&mut tm, &helpers);
                    carry_reopened_base_nested_classes(&mut tm, &app.test_modules, &reopened_bases.nested);
                    // The helper's other classes ride along, the reopened
                    // Rails bases among them: a module they include for
                    // every test case is spliced, not emitted, so the
                    // `include` would name nothing.
                    for ic in &mut tm.inner_classes {
                        let keep: Vec<bool> = ic.includes.iter().map(|i| !shared_test_helpers.iter().any(|lc| &lc.name == i)).collect();
                        let mut k = keep.iter();
                        ic.includes.retain(|_| *k.next().unwrap_or(&true));
                        if ic.include_spans.len() == keep.len() {
                            let mut k = keep.iter();
                            ic.include_spans.retain(|_| *k.next().unwrap_or(&true));
                        }
                        if ic.include_statements.len() == keep.len() {
                            let mut k = keep.iter();
                            ic.include_statements.retain(|_| *k.next().unwrap_or(&true));
                        }
                    }
                    app.test_modules.push(tm);
                }
            }
        }
    }

    // The RSpec files among them: a `*_spec.rb` whose top level is an
    // example group (a `*_spec.rb` holding a test class is read as
    // before). When there are any, RSpec's helper files are read once:
    // what they configure applies to every spec file.
    let is_spec = |f: &PathBuf| f.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with("_spec.rb"));
    let mut rspec_files: crate::det::HashSet<PathBuf> = crate::det::HashSet::default();
    for f in test_files.iter().filter(|f| is_spec(f)) {
        if let Ok(source) = vfs.read(f) {
            if super::spec::is_rspec_source(&source) {
                rspec_files.insert(f.clone());
            }
        }
    }
    let mut spec_config = super::spec::SpecConfig::default();
    if !rspec_files.is_empty() {
        // The helpers the run loads: `.rspec`'s `--require`s, then each spec's own `require`s. RSpec's
        // configuration is global, so a helper any selected spec loads configures every example.
        let mut entries: Vec<&'static str> = Vec::new();
        if let Ok(options) = vfs.read(&dir.join(".rspec")) {
            let options = String::from_utf8_lossy(&options);
            // RSpec skips comment lines and reads the rest shell-style: `--require "spec_helper"` names spec_helper.
            let tokens: Vec<String> = options
                .lines()
                .filter(|l| !l.trim_start().starts_with('#'))
                .flat_map(|l| l.split_whitespace().map(|w| w.trim_matches(|c| c == '"' || c == '\'').to_string()).collect::<Vec<_>>())
                .collect();
            let mut words = tokens.iter().map(String::as_str);
            while let Some(word) = words.next() {
                let required = match word.strip_prefix("--require=") {
                    Some(name) => Some(name),
                    None if word == "--require" || word == "-r" => words.next(),
                    None => None,
                };
                if let Some(name) = required.and_then(super::spec::helper_file_name) {
                    entries.push(name);
                }
            }
        }
        let mut specs: Vec<&PathBuf> = rspec_files.iter().collect();
        specs.sort();
        for f in specs {
            let Ok(source) = vfs.read(f) else { continue };
            for line in String::from_utf8_lossy(&source).lines() {
                let line = line.trim();
                let Some(rest) = line.strip_prefix("require_relative").or_else(|| line.strip_prefix("require")) else { continue };
                // The first quoted argument, whatever follows it (`require "rails_helper" # setup`).
                let rest = rest.trim().trim_start_matches('(');
                let Some(quote) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') else { continue };
                let Some(required) = rest[1..].split(quote).next() else { continue };
                if let Some(name) = super::spec::helper_file_name(required) {
                    entries.push(name);
                }
            }
        }
        let mut loaded: crate::det::HashSet<&'static str> = crate::det::HashSet::default();
        let mut support_loaded: crate::det::HashSet<PathBuf> = crate::det::HashSet::default();
        for entry in entries {
            load_spec_helper(vfs, dir, entry, &mut spec_config, &mut loaded, &mut support_loaded)?;
        }
        // Fixtures RSpec loads from a folder other than `test/fixtures`, which is all the emitted suite loads:
        // the examples would read other data, so they are left out.
        for path in std::mem::take(&mut spec_config.fixture_paths) {
            let folder = path.trim_start_matches("./").trim_end_matches('/');
            if folder == "test/fixtures" {
                continue;
            }
            let full = dir.join(folder);
            let holds_fixtures = vfs.is_dir(&full)
                && vfs.read_dir(&full).is_ok_and(|entries| entries.iter().any(|e| e.to_string_lossy().ends_with(".yml")));
            if holds_fixtures {
                spec_config.refuse_all(
                    &dir.join("spec/rails_helper.rb").display().to_string(),
                    &format!("`config.fixture_paths` naming `{folder}` (the emitted suite loads `test/fixtures`)"),
                )?;
            }
        }
        spec_config.finish(&dir.join("spec/rails_helper.rb").display().to_string())?;
    }

    for entry in test_files {
        // In an app with RSpec files, RSpec runs only `*_spec.rb` files;
        // the rest of its spec folder (support files, helpers) is read
        // above or not at all, never as a Minitest file.
        // Only the files RSpec's loader owns: its helpers and `spec/support`; a Minitest file there is still one.
        let rspec_owned = entry.strip_prefix(dir).is_ok_and(|rel| {
            rel == Path::new("spec/spec_helper.rb") || rel == Path::new("spec/rails_helper.rb") || rel.starts_with("spec/support")
        });
        if !rspec_files.is_empty() && rspec_owned {
            continue;
        }
        let Some(source) = read_or_ledger(vfs, &entry)? else { continue };
        // RSpec loads its own helper, never `test/test_helper.rb`, so
        // nothing from that file is spliced into a spec's modules.
        if rspec_files.contains(&entry) {
            if let Some(tms) = unwrap_or_record(super::spec::ingest_spec_files_with(
                &source,
                &entry.display().to_string(),
                &spec_config,
            ))? {
                for mut tm in tms {
                    // Names are unique within one spec file, but two files
                    // can give the same one (`article/comments_spec.rb` and
                    // `article_comments_spec.rb`). A taken name gets the next
                    // free number, as a repeated group does within a file.
                    let base = tm.name.0.as_str().to_string();
                    let mut n = 1;
                    while app.test_modules.iter().any(|t| t.name == tm.name) {
                        n += 1;
                        tm.name = crate::ident::ClassId(Symbol::from(format!("{base}{n}").as_str()));
                    }
                    app.test_modules.push(tm);
                }
            }
            continue;
        }
        let concerns = super::test::TestConcerns {
            unharnessed: unharnessed.clone(),
            harnessed: app.test_modules.iter().map(|tm| tm.name.0.as_str().to_string()).collect(),
            ..test_concerns.clone()
        };
        let ingested = super::test::with_test_concerns(concerns, || {
            ingest_test_files(&source, &entry.display().to_string())
        });
        if let Some(tms) = unwrap_or_record(ingested)? {
            for mut tm in tms {
                if drop_unharnessed(&mut app, &tm, &entry, &mut unharnessed) {
                    continue;
                }
                // A module every test case already includes, included
                // again: a no-op in Ruby, and spliced rather than
                // carried here, so the `include` would name nothing.
                tm.includes.retain(|i| !shared_test_helpers.iter().any(|lc| &lc.name == i));
                // The app-wide setup and teardown first: what they call is
                // reached, so the helper splice below copies it.
                if let Some(case_setup) = &test_case_setup {
                    splice_test_case_setup(&mut tm, case_setup);
                }
                if let Some(case_teardown) = &test_case_teardown {
                    super::test::wrap_teardown_blocks(&mut tm.helpers, &tm.name, case_teardown.clone());
                }
                // The modules the class includes itself next: their bodies
                // are reachability roots, and they answer ahead of its
                // superclass and the modules every test case includes, so
                // a name they define is not copied over from those.
                carry_included_test_helpers(&mut tm, &included_test_helpers);
                let modules: Vec<&LibraryClass> = app.library_classes.iter().chain(included_test_helpers.iter().flat_map(|(_, cs)| cs.iter())).collect();
                let helpers = test_case_helpers(&tm, &app.test_modules, &reopened_bases.bases, &shared_test_helpers, &modules);
                splice_test_helpers(&mut tm, &helpers);
                carry_included_test_helpers(&mut tm, &included_test_helpers);
                carry_reopened_base_nested_classes(&mut tm, &app.test_modules, &reopened_bases.nested);
                app.test_modules.push(tm);
            }
        }
    }

    // YAML fixtures — `test/fixtures/*.yml`. The file stem is conventionally
    // the table name (articles.yml → articles). Values are kept as strings;
    // emitters interpret per column type and resolve Rails fixture-reference
    // shorthand (`article: one` → id of the `one` fixture in articles).
    let fixtures_dir = dir.join("test/fixtures");
    if vfs.is_dir(&fixtures_dir) {
        for entry in read_yml_files(vfs, &fixtures_dir)? {
            let Some(source) = read_or_ledger(vfs, &entry)? else { continue };
            // ERB tags are lifted out and carried as expressions rather
            // than dropped — see `ingest::fixture`. A file whose ERB we
            // genuinely can't ingest still records a ledger line and is
            // skipped, via `unwrap_or_record`.
            if let Some(fixture) =
                unwrap_or_record(ingest_fixture_file(&source, &entry, &fixtures_dir))?
            {
                app.fixtures.push(fixture);
            }
        }
    }

    // `db/seeds.rb` — sample data loaded at startup. Ingested as a
    // top-level Ruby program (Seq of AR-create statements, usually
    // with an early-return guard). Analyzer types the body against
    // the model registry; TS emitter wraps it in
    // `async function run()` and main.ts invokes it if the DB is
    // fresh.
    let seeds_path = dir.join("db/seeds.rb");
    if vfs.exists(&seeds_path) {
        if let Some(source) = read_to_string_or_ledger(vfs, &seeds_path)? {
            if let Some(expr) =
                unwrap_or_record(ingest_ruby_program(&source, &seeds_path.display().to_string()))?
            {
                app.seeds = Some(expr);
            }
        }
    }

    // `config/sitemap.rb`, which sitemap_generator evaluates as text: compiled into its Interpreter.
    let sitemap_path = dir.join(super::sitemap_config::CONFIG);
    if app.gem_lock.as_ref().is_some_and(|l| l.has("sitemap_generator")) && vfs.exists(&sitemap_path) {
        if let Some(source) = read_to_string_or_ledger(vfs, &sitemap_path)? {
            super::sitemap_config::ingest(&mut app, &source, &sitemap_path.display().to_string());
        }
    }

    // `config/importmap.rb` — tiny DSL of `pin` + `pin_all_from`
    // calls. Evaluated at ingest time to build an explicit
    // name→path list; `pin_all_from` expands by walking the
    // referenced directory. Feeds the emitted
    // `javascript_importmap_tags` helper.
    let importmap_path = dir.join("config/importmap.rb");
    if vfs.exists(&importmap_path) {
        if let Some(source) = read_to_string_or_ledger(vfs, &importmap_path)? {
            if let Some(importmap) = unwrap_or_record(ingest_importmap(
                vfs,
                &source,
                dir,
                &importmap_path.display().to_string(),
            ))? {
                if !importmap.pins.is_empty() {
                    if let Some(method) = importmap_json_method(&importmap.pins) {
                        if let Some(rails_app) = app.rails_application.as_mut() {
                            if let Ok(mut synth) = crate::runtime_src::parse_methods(&method) {
                                rails_app.methods.append(&mut synth);
                            }
                        }
                    }
                    app.importmap = Some(importmap);
                }
            }
        }
    }

    // An engine's own import map, drawn at boot onto its module (`engine_config::importmap_initializer`).
    for engine in super::engine_config::importmaps() {
        let file = engine.file.display().to_string();
        let Ok(source) = vfs.read_to_string(&engine.file) else { continue };
        if let Some(importmap) = unwrap_or_record(ingest_importmap_of(vfs, &source, &engine.root, &file, Some(&engine.engine)))? {
            app.engine_importmaps.push((engine.module.clone(), importmap));
        }
    }
    super::puma_boot::install(&mut app, vfs, dir)?;

    app.vite_manifest = super::vite::read_manifest(vfs, dir);
    let vite_digest = app.vite_manifest.as_ref().map(|m| m.digest.clone());
    app.inertia = super::inertia::load_inertia_config(vfs, dir, vite_digest.as_deref())?;
    app.pagy = super::pagy::load_settings(vfs, dir)?;

    // An engine's initializers run at boot as the host's do, and the boot
    // program takes their top-level constant writes
    // (`boot_program::is_engine_initializer_constant`): the source index
    // has to see the files for a read of such a constant to resolve.
    for engine_dir in &path_gems {
        if !declares_rails_engine(vfs, &engine_dir.join("lib")) {
            continue;
        }
        let initializers = engine_dir.join("config/initializers");
        if !vfs.is_dir(&initializers) || path_has_symlink_component(vfs, engine_dir, &initializers) {
            continue;
        }
        for entry in read_rb_files(vfs, &initializers).unwrap_or_default() {
            if let Ok(text) = vfs.read_to_string(&entry) {
                super::sources::register(&entry.display().to_string(), &text);
            }
        }
    }

    // A component's sidecar template, whose `call` view_component_templates compiles after the drain.
    for template in component_templates(vfs, &dir.join("app/components")) {
        if let Ok(text) = vfs.read_to_string(&template) {
            super::sources::register(&template.display().to_string(), &text);
        }
    }

    // Every app source is registered by here. Rubydex resolves a
    // SNAPSHOT on another thread while the passes below run, and those
    // passes read the same snapshot. It is not the real `drain`: the
    // passes below re-ingest generated Ruby and look up the `FileId`s of
    // real files again, so the registry must stay live until they have
    // run. Draining here and letting the registry start over at
    // `FileId(1)` is how a synthesized parse failure once rendered
    // against an unrelated real file (see `ingest::sources`'s module
    // doc). The real drain runs after them, below.
    // after_initialize bodies, and the app files they require, are part of the
    // source walk; their reopens are applied at the end (`after_initialize::apply`).
    let callbacks = super::after_initialize::read_all(vfs, dir, &app.library_class_files)?;
    let sources = std::sync::Arc::new(super::sources::snapshot());
    let const_resolver =
        crate::analyze::ConstResolverTask::start(std::sync::Arc::clone(&sources));

    // Logical stylesheets — file stems of `.css` files found in
    // `app/assets/stylesheets/` and `app/assets/builds/`. Rails'
    // `stylesheet_link_tag :app` with Propshaft + tailwindcss-rails
    // emits one `<link>` per stylesheet in these dirs; we mirror
    // by emitting the name list here.
    let mut stylesheets: Vec<String> = Vec::new();
    for subdir in ["app/assets/stylesheets", "app/assets/builds"] {
        let css_dir = dir.join(subdir);
        if !vfs.is_dir(&css_dir) {
            continue;
        }
        let mut entries: Vec<PathBuf> = vfs
            .read_dir(&css_dir)?
            .into_iter()
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("css"))
            .collect();
        entries.sort();
        for entry in entries {
            if let Some(stem) = entry.file_stem().and_then(|s| s.to_str()) {
                if !stylesheets.iter().any(|s| s == stem) {
                    stylesheets.push(stem.to_string());
                }
            }
        }
    }
    // Propshaft's load path is wider than the app's two dirs: a GEM can
    // ship stylesheets, and the `:all` expansion links those too — ONLY
    // `:all`: `:app` is the app's own stylesheets, which is why real-blog
    // (`stylesheet_link_tag :app`) links no `trix.css` although its
    // bundle has the gem. So a layout must write `:all` before any gem's
    // stems join the list.
    // `action_text-trix` ships `trix.css`, which Rails links on every
    // Action Text app's pages; `lexxy` ships four (its engine adds its
    // `app/assets/stylesheets` to the path), and Rails links those on
    // campfire's since the Lexxy merge — alongside `trix.css`, whose gem
    // Action Text still depends on. The lockfile is the evidence a gem is
    // in the bundle; a tree without one falls back to Trix's importmap
    // pin (campfire before Lexxy: `pin "trix"`). Inserted in sorted
    // position by FILENAME, because the expansion sorts paths —
    // `lexxy-content.css` before `lexxy.css`, where the bare stems would
    // sort the other way — and skipped when the app carries its own
    // copy. The Makefile generator emits the copy-from-gem rule for each
    // (`apply_makefile_asset_list`).
    let pins_trix = app
        .importmap
        .iter()
        .flat_map(|m| &m.pins)
        .any(|p| p.name == "trix");
    let links_all = layouts_link_all_stylesheets(vfs, dir, &roots);
    for (gem, stems) in crate::gems::GEM_STYLESHEETS {
        if !links_all {
            continue;
        }
        let bundled = match app.gem_lock.as_ref() {
            Some(lock) => lock.has(gem) || (*gem == "action_text-trix" && pins_trix),
            None => *gem == "action_text-trix" && pins_trix,
        };
        if !bundled {
            continue;
        }
        for stem in *stems {
            if stylesheets.iter().any(|s| s == stem) {
                continue;
            }
            let file = format!("{stem}.css");
            let pos = stylesheets
                .iter()
                .position(|s| format!("{s}.css") > file)
                .unwrap_or(stylesheets.len());
            stylesheets.insert(pos, stem.to_string());
        }
    }
    app.stylesheets = stylesheets;

    // `config/locales/**/*.yml`, Rails' default I18n load path for the app.
    let locales_dir = dir.join("config/locales");
    let mut files = Vec::new();
    let mut stack = if vfs.is_dir(&locales_dir) { vec![locales_dir] } else { Vec::new() };
    while let Some(current) = stack.pop() {
        for entry in vfs.read_dir(&current)? {
            if vfs.is_dir(&entry) {
                stack.push(entry);
            } else if entry.extension().and_then(|s| s.to_str()) == Some("yml") {
                if let Some(source) = read_to_string_or_ledger(vfs, &entry)? {
                    let rel = entry.strip_prefix(dir).unwrap_or(&entry).display().to_string();
                    files.push((rel, source));
                }
            }
        }
    }
    let (mut gem_files, missing_gems) = match &app.gem_lock {
        Some(lock) => crate::i18n::gems::gem_locale_files(vfs, dir, lock, &path_gem_dirs(vfs, dir)),
        None => (Vec::new(), Vec::new()),
    };
    let application_rb = vfs.read_to_string(&dir.join("config/application.rb")).unwrap_or_default();
    let configured = application_rb.lines().map(str::trim).filter(|l| !l.starts_with('#')).find_map(available_locales_line).and_then(Result::ok);
    gem_files.retain(|(path, _)| crate::i18n::rails_i18n::loads(path, &application_rb, configured.as_deref()));
    for gem in missing_gems.iter().filter(|g| !g.starts_with("rails-i18n ") || crate::i18n::rails_i18n::enables(&application_rb, "locale")) {
        warn_i18n(format!("{gem} is in Gemfile.lock but installed in no gem root (BUNDLE_PATH, GEM_HOME, GEM_PATH): its locale files are not read, so a key only it defines answers as a missing translation"));
    }
    if let Some(version) = app.gem_lock.as_ref().and_then(|l| l.version_of("rails-i18n")) {
        if version != crate::i18n::rails_i18n::RULES_VERSION && crate::i18n::rails_i18n::enables(&application_rb, "pluralization") {
            warn_i18n(format!("rails-i18n {version}: plural rules are read as rails-i18n {}'s, which may differ from this version's", crate::i18n::rails_i18n::RULES_VERSION));
        }
    }
    let (mut catalog, problems) = crate::i18n::Catalog::load_with_gems(&default_locale(vfs, dir), &gem_files, &mut files);
    for (file, problem) in problems {
        survey::record(&IngestError::Unsupported { file, message: format!("locale file not loaded: {problem}") });
    }
    catalog.missing = missing_policy(vfs, dir);
    let (available, fallbacks, available_unknown) = locale_settings(vfs, dir, &catalog.locale, &files);
    catalog.load_locales(available, fallbacks, &gem_files, &mut files);
    catalog.available_unknown = available_unknown;
    catalog.field_error_proc = field_error_proc_file(vfs, dir);
    catalog.escape_js_separators = read_escape_js_separators(vfs, dir);
    catalog.plurals = plural_rules(vfs, dir, app.gem_lock.as_ref(), &catalog);
    catalog.freeze();
    // Shared, not copied, by the analyzer and the lowerings that read it:
    // on a large app the catalog is hundreds of megabytes.
    app.i18n = std::sync::Arc::new(catalog);
    crate::i18n::stamp_models(&mut app);
    // Now that the locales are known: `show.de.html.erb` is `show`'s text in `de`.
    // Unset, `available_locales` is every locale I18n's load path names:
    // the gems' files and Rails' own `en` besides the app's.
    let implicit = configured.is_none().then(|| {
        let mut locales = crate::i18n::Catalog::file_locales(&gem_files);
        locales.push("en".to_string());
        locales
    });
    skip_non_locale_segments(&mut app, &lone_segments, implicit.as_deref())?;
    super::locale_templates::merge(&mut app, implicit.as_deref());

    // `sig/**/*.rbs` — user-authored RBS sidecars for app code the
    // Rails conventions can't fully type on their own. Recursively
    // walk the sig dir, parse each file, merge into app.rbs_signatures
    // keyed by the declared class/module's fully-qualified name.
    let sig_dir = dir.join("sig");
    if vfs.is_dir(&sig_dir) {
        let mut stack = vec![sig_dir];
        while let Some(current) = stack.pop() {
            let mut entries: Vec<PathBuf> = vfs.read_dir(&current)?;
            entries.sort();
            for entry in entries {
                if vfs.is_dir(&entry) {
                    stack.push(entry);
                    continue;
                }
                if entry.extension().and_then(|s| s.to_str()) != Some("rbs") {
                    continue;
                }
                let Some(source) = read_to_string_or_ledger(vfs, &entry)? else { continue };
                let path_str = entry.display().to_string();
                let (parsed, spellings) = crate::rbs::collect_spellings(|| crate::rbs::parse_app_signatures(&source));
                let parsed = parsed.map_err(|message| {
                    IngestError::Parse {
                        file: path_str.clone(),
                        message,
                    }
                });
                if let Some(sigs) = unwrap_or_record(parsed)? {
                    let instance = crate::rbs::parse_unambiguous_instance_method_names(&source).unwrap_or_default();
                    for (class_id, methods) in sigs {
                        // This file's word on each method wins, so it also says which side it was declared on.
                        let sides = app.rbs_instance_methods.entry(class_id.clone()).or_default();
                        for name in methods.keys() {
                            if instance.get(&class_id).is_some_and(|names| names.contains(name)) {
                                sides.insert(name.clone());
                            } else {
                                sides.remove(name);
                            }
                        }
                        app.rbs_signatures
                            .entry(class_id)
                            .or_default()
                            .extend(methods);
                    }
                    for (class_id, methods) in spellings {
                        app.rbs_spellings.entry(class_id).or_default().extend(methods);
                    }
                }
                // The same file's `include`s. A gem's base class is
                // opaque to the tree, so its ancestry can only come
                // from here — and ancestry is what decides whether a
                // class-body `const` is the `T::Props` macro or an
                // unknown call to replay.
                if let Ok(includes) = crate::rbs::parse_app_includes(&source) {
                    for (class_id, modules) in includes {
                        app.rbs_includes.entry(class_id).or_default().extend(modules);
                    }
                }
            }
        }
    }

    // Façade typing contracts, merged the same way an app's own `sig/`
    // sidecars are. A façade's `.rbs` is written to describe the REAL
    // shapes consumers chain on, and until now it was applied only at
    // emit time — after inference had already run — so analysis never
    // saw it. That cost lobsters two C errors ten links downstream:
    // `OpenSSL::Random.random_bytes` typed untyped, which widened `str`
    // in `Utils.random_str`, which made `CandidateId#to_s` untyped,
    // which put a `def to_s: () -> untyped` in the program — and one of
    // those widens every poly `.to_s` (matz/spinel#4090).
    //
    // Signatures merge for EVERY target, not just the strict ones that
    // swap the bodies. The contract describes the true API (`to_html`
    // really does answer a String; `random_bytes` really does answer a
    // String), so it is correct where the real gem runs too — and
    // target-conditional inference would let the CRuby and spinel lanes
    // disagree about types, which is what dual-runtime parity forbids.
    for (class_id, methods) in crate::facades::signatures_for(&app) {
        app.rbs_signatures
            .entry(class_id)
            .or_default()
            .extend(methods);
    }

    // The app's own sorbet-runtime `sig` blocks, read from the trees
    // that hold its classes. Same table, same consumers as the `sig/`
    // sidecar above — and the sidecar wins where both declare a method,
    // because it is written for this analyzer while a `sig` is written
    // for Sorbet. A `sig` outside the grammar the reader models is
    // dropped whole and the method is inferred as before.
    let external_methods: HashSet<_> = app.rbs_signatures.iter()
        .flat_map(|(owner, methods)| methods.keys().map(move |name| (owner.clone(), name.clone()))).collect();
    for root in ["app", "lib"] {
        let tree = dir.join(root);
        if !vfs.is_dir(&tree) {
            continue;
        }
        let Ok(entries) = read_rb_files(vfs, &tree) else { continue };
        for entry in entries {
            let Ok(source) = vfs.read(&entry) else { continue };
            let ((signatures, abstracts), spellings) =
                crate::rbs::collect_spellings(|| super::sorbet_sig::ingest_sorbet_declarations(&source));
            drop_abstract_stubs(&mut app, &abstracts);
            for (class_id, methods) in &signatures {
                let declared = app.rbs_signatures.entry(class_id.clone()).or_default();
                for (name, ty) in methods {
                    declared.entry(name.clone()).or_insert_with(|| ty.clone());
                }
            }
            // Provenance follows definitions, even when the shared signature
            // table keeps an earlier seed. Sidecars and façades still win.
            for (class_id, methods) in spellings {
                for (name, mut spelled) in methods {
                    if external_methods.contains(&(class_id.clone(), name.clone())) { continue; }
                    let current = signatures.get(&class_id).and_then(|m| m.get(&name));
                    let selected = app.rbs_signatures.get(&class_id).and_then(|m| m.get(&name));
                    if selected.is_none() { continue; }
                    if current != selected { spelled.clear(); }
                    app.rbs_spellings.entry(class_id.clone()).or_default().insert(name, spelled);
                }
            }
        }
    }

    // The `sig/**/*.rbs` a gem compiled from source ships: a default, under everything the app declares itself (its
    // `sig/`, the façade contracts, its own `sig` blocks), so it is read last and only fills what is still vacant.
    read_source_gem_sigs(vfs, dir, &mut app);

    // The boot sources were observed before the folds; observing them
    // again would count each of their writes twice.
    let observed: crate::det::HashSet<PathBuf> =
        enum_input_files.iter().chain(boot_files.iter()).cloned().collect();
    enum_constants.validate_consumed_sources(&app, &sources, &observed)?;
    let gem_mounts: Vec<PathBuf> = source_gems.iter().map(|gem| gem.mount.clone()).collect();
    let callback_constants = super::after_initialize::named_constants(&callbacks);
    let class_evals_taken = keep_initializer_defined(&mut app, dir, &sources, &gem_mounts, initializer_defined, class_eval_openings, &callback_constants);
    // `self.queue_adapter =` on ApplicationJob (see `App::queue_adapter`).
    apply_application_job_queue_adapter(&mut app);
    // Solid Queue's recurring tasks (`recurring_schedule`), started by the
    // server once it drains jobs: synthesized onto the Application reopen
    // here, once the adapter has settled (every admitted ApplicationJob
    // read), as lowering's ledger reads it.
    {
        let recurring_job = app.library_classes.iter().any(|lc| lc.name.0.as_str() == "SolidQueue::RecurringJob");
        let sidekiq = app.queue_adapter.as_deref() == Some("sidekiq");
        if let Some(start) = super::recurring_schedule::synthesize(vfs, dir, recurring_job, sidekiq)? {
            let synth = crate::runtime_src::parse_methods(&start).map_err(|message| IngestError::Unsupported {
                file: "config/recurring.yml".to_string(),
                message: format!("the app's recurring tasks do not parse once synthesized: {message}"),
            })?;
            app.rails_application
                .get_or_insert_with(|| LibraryClass { ..crate::ingest::rails_application_class() })
                .methods
                .extend(synth);
        }
    }
    let const_resolver = crate::timings::phase("rubydex: wait", || const_resolver.finish());
    let (rate_limit_stores, rate_limit_store_values) = super::rate_limit::install_boot_stores(&mut app, rate_limit_stores, &const_resolver.for_sources(&sources), &sources);
    if app.queue_adapter.as_deref() == Some("sidekiq") {
        sidekiq_warnings.into_iter().for_each(warn_sidekiq);
        sidekiq_redis_refused.into_iter().for_each(refuse_sidekiq);
        require_sidekiq_redis_url(&app);
    } else {
        // Off :sidekiq the settings reach no client, so these stay
        // warnings, as the ignored keys are.
        sidekiq_redis_refused.into_iter().for_each(warn_sidekiq);
    }
    if app.queue_adapter.as_deref() == Some("sidekiq") && app.cable_redis.is_none() {
        warn_sidekiq(format!(
            "broadcasts from jobs run by `sidekiq` workers stay in the worker process: config/cable.yml's production adapter is {}, not redis",
            cable_adapter.map(|a| format!("`{a}`")).unwrap_or_else(|| "not set".to_string())
        ));
    }
    super::propshaft::ingest(vfs, dir, &mut app)?;
    // The after_initialize callbacks (read before the source snapshot):
    // applied once every library class exists, so a reopen finds its module.
    super::after_initialize::apply(&mut app, callbacks)?;
    // The ledger of boot statements no recognizer above read. A warning
    // per statement, in the ingest diagnostic channel; no `App` field.
    let app_namespaces: HashSet<String> = app
        .models
        .iter()
        .map(|m| m.name.0.as_str())
        .chain(app.library_classes.iter().map(|c| c.name.0.as_str()))
        .chain(app.controllers.iter().map(|c| c.name.0.as_str()))
        .map(|n| n.split("::").next().unwrap_or(n).to_string())
        .collect();
    let gem_lock = app.gem_lock.clone();
    let mut boot_taken = super::boot_program::build(vfs, dir, &path_gems, &mut app, gem_lock.as_ref(), &app_namespaces, &rate_limit_store_values)?;
    boot_taken.extend(super::engine_config::carry(&mut app, dir));
    boot_taken.extend(class_evals_taken);
    boot_taken.extend(stacked_application_uses.iter().map(|start| ("config/application.rb".to_string(), *start)));
    super::boot_program::apply_call_sites(&mut app);
    super::initializer_ledger::record(
        vfs,
        dir,
        &path_gems,
        &engine_routes.keys().cloned().collect::<HashSet<String>>(),
        app.gem_lock.as_ref(),
        &app_namespaces,
        &rate_limit_store_values,
        &boot_taken,
    );
    // Carrier provenance must not depend on where a module lives:
    // models, services, helpers and lib all use the same splice.
    let mut concern_class_method_spans = Vec::new();
    let mut framework_shadow_scopes = crate::det::HashSet::default();
    for source in sources.iter().filter(|source| source.path.ends_with(".rb")) {
        let (carriers, shadows) = ingest_concern_class_method_spans(source.text.as_bytes(), &source.path);
        concern_class_method_spans.extend(carriers);
        framework_shadow_scopes.extend(shadows);
    }
    // `concerning :Topic do … end` is a nested Concern module plus an
    // include of it: desugared before the splices read both. The `enum`s
    // its `included do` declares reach the model the same way a file's
    // concern does — resolved against the app-wide constant table, since
    // the block is lexically inside the model's class body.
    concern_enums.extend(super::concerning::expand(
        &mut app,
        &sources,
        &enum_constants,
        &mut concern_class_method_spans,
    ));
    app.plain_mixins = plain_mixins(&app, &concern_class_method_spans);
    // Not a module's own `class << self` defs: Ruby defines those on the module, whatever ingest also copies onto includers.
    app.concern_class_side_spans = concern_class_method_spans
        .iter()
        .flat_map(|c| c.methods.iter().copied().filter(|span| !c.own_singleton.contains(span)))
        .collect();
    // Registered source paths are prefixed with this (the fs walk
    // joins `dir`); map-VFS trees pass `""` and register app-relative.
    app.root = dir.display().to_string().trim_end_matches('/').to_string();

    // `app/models/post/summary.rb` often reopens `class Post` only to
    // hold `Post::Summary`. That reopen is a namespace, not a class of
    // its own: kept as a library class, it owns the file
    // `app/models/post.rb` and the emit writes it over the model. With
    // the reopen dropped, the nested class keeps its own file, as a
    // class nested in the model's own file does. This runs after every
    // walk, because `app/services` and `lib` can hold the same reopen,
    // and `lib` can hold the model.
    let model_names: crate::det::HashSet<&str> =
        app.models.iter().map(|m| m.name.0.as_str()).collect();
    app.library_classes.retain(|lc| {
        let bodiless = !lc.is_module
            && lc.parent.is_none()
            && lc.includes.is_empty()
            && lc.methods.is_empty()
            && lc.class_ivar_initializers.is_empty()
            && lc.constants.is_empty()
            && lc.unknown_calls.is_empty()
            && lc.origin.is_none();
        !(bodiless && model_names.contains(lc.name.0.as_str()))
    });
    // The same reopen for a controller: `cache_controller/fetching.rb`
    // opens `class CacheController` only to hold `CacheController::
    // Fetching`. Nested classes are not body items, so that opening has no
    // superclass and no body. Kept, it also writes the controller's file,
    // and emit reopens the controller without its superclass around each
    // nested class. One opening stays when nothing else declares the class.
    // An opening that carries anything stays, and `diagnose` refuses it.
    // That includes a computed superclass (`< choose_base()`): it has a
    // span but no name.
    let is_opening = |c: &crate::dialect::Controller| {
        c.parent.is_none()
            && c.parent_span.is_synthetic()
            && c.body.is_empty()
            && c.layout.is_inherit()
            && c.sibling_classes.is_empty()
    };
    let declared: HashSet<crate::ident::ClassId> =
        app.controllers.iter().filter(|c| !is_opening(c)).map(|c| c.name.clone()).collect();
    let mut kept = HashSet::default();
    app.controllers.retain(|c| {
        !is_opening(c) || (!declared.contains(&c.name) && kept.insert(c.name.clone()))
    });

    // A model's `begin include(X) rescue NameError end` becomes its
    // `include`s (or nothing), now that every module of the app is
    // known; before the qualification below, which reads them.
    // Before the include splices: an opening a top-level mixin made takes its kind from the declaration it reopens.
    super::top_level_mixins::settle(&mut app);
    super::platform_guards::mark(&mut app);
    super::guarded_include::splice_guarded_includes(&mut app);
    // Every superclass and mixin, as Rubydex resolved it, before the
    // concern splices and every later consumer look them up by ClassId.
    // A module-nested `class XController < BaseController` names
    // `Ns::BaseController`; `include Avatar` inside `class User` names
    // `User::Avatar`. The passes above leave both as written.
    for (span, err) in super::library_class::cross_file_data_rebindings(&app, &sources, &const_resolver.for_sources(&sources)) {
        super::error_site::note(&err, span.start as usize, span.end as usize);
        record_library_ingest_failure(&mut app, &sources[span.file.0 as usize - 1].path, &err);
    }
    super::written_names::resolve(&mut app, &sources, &const_resolver.for_sources(&sources));
    // After the names resolve and before the concern splices copy a module's methods onto its includers: a
    // library body's `Const.class_eval { def … }` defines on `Const` (#2519).
    super::const_class_eval::lift(&mut app, &sources, &const_resolver.for_sources(&sources));
    // Before the concern splices: what a `ClassMethods` body's call defines is copied onto the includers with the rest.
    for (owner, span) in super::configured_superclass::expand_load_time_definers(&mut app, &sources) {
        if let Some(carrier) = concern_class_method_spans.iter_mut().find(|c| c.owner == owner) {
            carrier.methods.push(span);
        }
        app.concern_class_side_spans.insert(span);
    }
    // After the definers: a hook the macro runs reads what they define (Validatable's `email_regexp`).
    super::configured_superclass::expand_model_mixin_macros(vfs, dir, &path_gems, &mut app);
    // Before the concern splices: they read `library_classes`, and this
    // turns `Current`'s metaprogrammed surface into real methods first.
    super::current_attributes::lower_current_attributes(&mut app);
    // `attribute :x, :type` under `include ActiveModel::Attributes` -> real
    // casting accessors, before anything reads the class's methods.
    super::active_model_attributes::lower_active_model_attributes(&mut app);
    // `def self.included(base); base.class_eval { include X }; end` mixes X
    // into every includer: written into each of them first, so the splices
    // below carry X's own block and class methods there.
    super::included_hook_includes::carry(&mut app);
    super::library_concern_items::splice(&mut app);
    super::thread_mattr::lower_thread_mattr(&mut app);
    // Alba declarations become ordinary property-reading methods before
    // inference; validate complete original resource bodies, not just IR.
    // A recorded refusal is not support. Strict mode still fails here.
    // Survey mode keeps the ledger entry and continues analysis.
    if let Err(err) = super::alba::lower_alba_resources(&mut app, &sources) {
        survey::continue_or_fail(err)?;
    }
    // `Dry::Struct` classes become plain readers and a constructor,
    // before anything reads their methods.
    super::dry_struct::lower_dry_structs(&mut app, &sources);
    // After the structs: an option typed with a struct builds the lowered one.
    super::dry_initializer::lower_dry_initializers(&mut app, &sources);
    // Contracts and schemas, whose messages are the app's own files too.
    // A load path is read only inside the app, as the other app-relative
    // paths are; `read_configs` refuses one that reaches out.
    super::dry_validation::lower_dry_validation(&mut app, &sources, &|path: &str| {
        let mut relative = PathBuf::new();
        for component in Path::new(path).components() {
            match component {
                Component::CurDir => {}
                Component::Normal(segment) => relative.push(segment),
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
            }
        }
        let full = dir.join(relative);
        if path_has_symlink_component(vfs, dir, &full) {
            return None;
        }
        vfs.read_to_string(&full).ok()
    })?;
    // After it: a contract result's `to_monad` is a Result.
    super::dry_monads::lower_dry_monads(&mut app, &sources)?;
    // Oj reads its mode from the initializers (`Oj.mimic_JSON`).
    {
        let init_dir = dir.join("config/initializers");
        let mut initializers = Vec::new();
        if vfs.is_dir(&init_dir) {
            for entry in read_rb_files(vfs, &init_dir)? {
                if let Ok(text) = vfs.read_to_string(&entry) {
                    initializers.push(text);
                }
            }
        }
        super::oj::lower_oj(&mut app, &sources, &initializers)?;
        super::multi_json::lower_multi_json(&mut app, &sources, &initializers)?;
    }
    super::dry_initializer::drop_type_constants(&mut app, &sources);
    // graphql-ruby object types: analyzer-only field methods, so
    // inference carries each type's record class down the schema.
    super::graphql_ruby::lower_graphql_types(&mut app);
    // Representable decorators: expanded into plain methods the same way;
    // survey mode ledgers an unsupported one and keeps going.
    super::representable::lower_representable_decorators(&mut app, &sources)?;
    // Phlex components: element calls rewritten into buffer appends the
    // same way; survey mode ledgers an unsupported one and keeps going.
    super::phlex::lower_components(&mut app, &sources)?;
    // ActiveModel::Serializer classes, the same way; their controllers'
    // `render json: x, serializer: S` sites call the expansion.
    // Before the serializers, so a copy's `each_serializer:` is a constant the array rewrite reads.
    super::class_arg_specialize::specialize(&mut app);
    super::active_model_serializer::lower_active_model_serializers(&mut app, &sources)?;
    super::active_model_serializer_08::lower(&mut app, &sources)?;
    // After it, not before: `Current`'s own `delegate` reads an
    // ATTRIBUTE's ivar, which that pass has the declarations for. What
    // reaches here is the general shape, whose target is a method.
    super::forwardable::lower_forwardable(&mut app);
    super::delegate::lower_delegates(&mut app, &const_resolver.for_sources(&sources));
    super::enumerable_many::add_many(&mut app);
    // `Other.include(M)` written in another body: `Other`'s include,
    // before the concern splices read the includes.
    super::external_include::carry(&mut app);
    // After the passes that make methods an alias may name, and before
    // the concern splices copy a class's methods into its includers.
    super::inherited_alias::resolve(&mut app);
    // Channels, before the concern splices for the same reason `Current`
    // is: this turns a class-body macro into real methods, and every
    // later pass reads methods.
    super::channel_callbacks::lower_channel_callbacks(&mut app);
    super::channel_callbacks::lower_channel_names(&mut app);
    super::on_load_reopen::apply_pending(&mut app);
    class_methods_includes(&mut app, &mut concern_class_method_spans);
    splice_concerns_into_models(&mut app, &concern_class_method_spans);
    splice_concern_class_methods_into_includers(&mut app, &concern_class_method_spans);
    // After both splices: a concern's `included do self.table_name = compute_…` and the class method it calls are the model's now.
    super::configured_superclass::fold_table_names(vfs, dir, &mut app);
    let owned_validate_calls = decline_owned_validate_calls(&mut app, &sources, &concern_class_method_spans, &const_resolver.for_sources(&sources));
    // After the splice, so a concern's DSL on a tableless parent reaches
    // its subclasses too; before the macros, which read the result.
    super::tableless_inheritance::inherit_tableless_parents(&mut app);
    super::tableless_inheritance::inherit_abstract_parent_validations(&mut app);
    for model in &mut app.models {
        crate::dialect::replace_validation_callbacks(&mut model.body);
    }
    super::sti_validations::apply(&mut app, sti_validations, &owned_validate_calls);
    // An app-owned macro, or a call with other unsupported options, did not
    // keep a validation. Report its scheduling fallback only if a callback
    // with that source span remains (including another concern includer).
    super::prism::retain(|diagnostic| {
        !matches!(&diagnostic.kind, crate::diagnostic::DiagnosticKind::IgnoredValidatorOption { validator, option, .. }
            if validator.as_str() == "validate" && option.as_str() == "prepend")
            || app.models.iter().any(|model| model.body.iter().any(|item|
                matches!(item, crate::dialect::ModelBodyItem::Validation { span, .. } if *span == diagnostic.span)))
    });
    super::acts_as_votable::expand_acts_as_votable(&mut app)?;
    // After the splice: `include Discard::Model` can arrive through a concern.
    super::discard::expand_discard_models(&mut app)?;
    // After the splice (a concern's `included do` can write it), before a concern's own `to_param` is copied in.
    super::to_param_macro::expand_to_param_macros(&mut app);
    // After the splice for the same reason; reads the initializers for an
    // `ActsAsTenant.configure` it does not model.
    {
        let init_dir = dir.join("config/initializers");
        let mut initializers = Vec::new();
        if app.gem_lock.as_ref().is_some_and(|l| l.has("acts_as_tenant")) && vfs.is_dir(&init_dir) {
            for entry in read_rb_files(vfs, &init_dir)? {
                if let Ok(text) = vfs.read_to_string(&entry) {
                    initializers.push((entry.display().to_string(), text));
                }
            }
        }
        super::acts_as_tenant::expand_acts_as_tenant(&mut app, &initializers)?;
    }
    // Before the macros: a macro's `extend Owner::ClassMethods` names the module this surfaces.
    super::referenced_carriers::surface_referenced_carriers(&mut app, &sources);
    super::conditional_permit::apply(&mut app);
    let hook_macros_called = super::class_macros::hook_macro_calls(&app);
    super::model_macros::expand_model_macros(&mut app, &sources)?;
    // After the concern-macro expansion: a concern's macros are that one's to expand or refuse.
    // The sources do not change between the two: one word index serves both.
    let mentions = super::class_macros::Mentions::new(&sources);
    super::class_macros::expand_class_macros(&mut app, &sources, &mentions);
    // After the macros: a configured object's readers and its builder's writers are methods by now.
    super::configured_superclass::fold(vfs, dir, &mut app);
    super::configured_superclass::fold_class_names(vfs, dir, &mut app);
    super::class_new_factory::expand_class_method_factories(&mut app, &const_resolver.for_sources(&sources));
    super::configured_superclass::fold_middleware_loops(vfs, dir, &mut app, middleware_loops, &env_writes_by_class);
    super::gem_routes::expand(vfs, dir, &path_gems, &mut app);
    super::class_macros::drop_expanded_hook_macros(&mut app, &hook_macros_called, &mentions);
    super::extend_splice::splice_load_hook_extended_calls(&mut app);
    super::model_callbacks::expand_model_callbacks(&mut app);
    // After the macros: an expanded `has_ancestry` is what writes the `extend`.
    super::extend_splice::splice_sole_extended_modules(&mut app);
    super::included_extend::splice_included_extends(&mut app);
    super::metal_actions::synthesize(&mut app);
    super::absence_guards::raise_undefined_capitalized_calls(&mut app);
    // Not asked at `absence_guards::mark`: by then a source gem's methods no longer resolve their file.
    let source_gem_code = super::absence_guards::source_gem_code(&app);
    super::column_accessors::rewrite_super(&mut app);
    // After the splice, so a class method a concern contributed gets
    // the same treatment as one written in the model.
    qualify_model_class_method_ar_calls(&mut app, &const_resolver.for_sources(&sources));
    // After the splice too: the inverse `has_many …, as: :owner` may be
    // declared in a concern's `included do`.
    resolve_namespaced_targets(&mut app);
    resolve_polymorphic_targets(&mut app);
    // After the splice too: the source association may come from a
    // concern on the through model.
    resolve_through_targets(&mut app);
    // `allow_browser` becomes a filter plus the method it runs, on the
    // concern (before the splice carries both to the includer) or on
    // the controller that called it directly.
    super::allow_browser::lower_allow_browser(&mut app);
    super::controller_csp::expand(&mut app);
    super::rate_limit::lower_rate_limit(&mut app, rate_limit_stores, &const_resolver.for_sources(&sources), &sources);
    // The concern that wraps the pagy gem's `pagy` in a bounds check.
    super::pagy::lower_pagy(&mut app)?;
    super::invisible_captcha::lower_invisible_captcha(&mut app);
    super::impersonates::lower_impersonates(&mut app);
    super::inertia::lower_inertia(&mut app);
    super::vite::lower_vite_tags(&mut app);
    super::form_partial_record::add(&mut app);
    super::yield_partials::specialize(&mut app);
    super::computed_partials::dispatch(&mut app);
    super::ivar_yield_helpers::splice(&mut app);
    super::gem_hooks::fold_faker_parse(&mut app);
    super::current_page::lower_current_page(&mut app);
    super::time_tag::lower_time_tags(&mut app);
    // The real drain, now that every pass re-ingesting synthesized
    // Ruby has run. A synthesized `"<label>"` re-ingest never takes a
    // slot (`sources::register` refuses a label starting with `<`), so
    // this is the same real-file list that Rubydex indexes, and its
    // answers use these `FileId`s.
    app.sources = super::sources::drain();
    super::sources::assert_snapshot_matches(&sources, &app.sources);
    app.source_index_required = !app.sources.is_empty();
    drop(sources);
    carry_included_block_includes_into_controllers(&mut app);
    refuse_unread_concern_filters(&app)?;
    drop_modelled_included_hooks(&mut app);
    let splice_resolver = const_resolver.for_sources(&app.sources);
    splice_concerns_into_controllers(&mut app, &splice_resolver);
    // After the splice: each controller's copy of a concern's body names that controller's model.
    super::controller_name_constants::fold(&mut app);
    // After the splice: a concern's filter list, named by its constant, reads as the list.
    super::params_filter_constants::fold(&mut app);
    // After the splice: a concern's filter reads the key as the controller's own body does.
    crate::lower::primary_key_send::rewrite_guarded(&mut app);
    // After the splice: an action a concern provides is not implicit.
    synthesize_template_only_actions(&mut app);
    // After the splice: a macro has to resolve against the concern's
    // class-side methods, and its expansion joins the same filter chain.
    super::class_configuration::expand(&mut app, &concern_class_method_spans, &framework_shadow_scopes)?;
    super::class_attribute::expand(&mut app, &concern_class_method_spans, &framework_shadow_scopes);
    super::controller_class_methods::splice(&mut app, &concern_class_method_spans);
    expand_class_body_macros(&mut app)?;
    // After the splice: a guard constant may live on an ancestor or arrive with a concern.
    super::caches_page::expand(&mut app);
    // After the splice and the macros: a concern's action, or one a macro synthesizes, gates its permit too.
    super::conditional_permit::apply(&mut app);
    // The same idea one base over: `const` / `prop` under a class
    // whose ancestry a sidecar says reaches `T::Props` IS the
    // `T::Struct` macro, and gets expanded rather than replayed. It
    // runs here because the sidecars are read above and the AST is
    // gone by then — a base's ancestry is the one thing the tree
    // cannot see for itself.
    super::library_class::expand_props_bases(&mut app);
    // After both: the chain is complete, so a repeated declaration can
    // find the one it replaces.
    dedup_repeated_filters(&mut app);
    // After everything that consumes a class-body call: what is still
    // an unrecognized macro is reported, not dropped in silence.
    report_unrecognized_controller_macros(&app);
    // After every library class exists: the additions name constants
    // (campfire's `ContentFilters::EDITOR_FORMATTING_ATTRIBUTES`) that
    // are resolved to their literal here.
    // Before the folds below read constants: a conditional write settlement drops must not be the value they take.
    super::library_class::settle_conditional_constants(&mut app.library_classes);
    app.content_helper_allowed_attributes = content_helper_attribute_additions(vfs, dir, &app);
    app.content_helper_allowed_tags = content_helper_tag_additions(vfs, dir, &app);
    fold_concern_enums_into_models(&mut app, &concern_enums);
    // Include each base's Concern maps, and retain a child's own maps
    // (direct or Concern-declared) before filling inherited columns.
    inherit_enums(&mut app.models);
    super::column_attribute_defaults::apply(&mut app);
    // Last: needs every model's complete `enums` table, including the
    // columns an included concern declared.
    map_enum_labels(&mut app);
    // Last of all: `has_rich_text` / `has_markdown` can arrive through a
    // concern's `included do`, so the declaration scan has to run after
    // the splices — and the ActionText record models have to be in
    // `app.models` before anything downstream enumerates models.
    crate::lower::rich_text::synthesize_record_model(&mut app);
    crate::lower::plain_text_attr::synthesize_record_model(&mut app);
    crate::lower::attachment_model::synthesize_attachment_model(&mut app);
    // Second chance for `on_load(:active_storage_attachment)` includes
    // whose target was only synthesized above; then splice ONLY those
    // models so `has_many_attached` from the concern lands — a full
    // re-splice would duplicate every concern already expanded at the
    // first pass (doubled scopes, unique-constraint failures at run).
    let late_on_load = super::on_load_reopen::apply_pending(&mut app);
    if !late_on_load.is_empty() {
        splice_concerns_into_models_named(&mut app, &late_on_load, &concern_class_method_spans);
    }
    // After every association splice, the late one above included: the
    // splice rehomes a defaulted key first.
    resolve_inverse_foreign_keys(&mut app);
    super::model_delegate::lower_model_delegates(&mut app);
    super::on_load_reopen::drain_pending(&mut app);
    // `numericality:` on an untyped attribute is decided per target
    // (`refuse_numericality_allow_on_untyped`, `session::analyze_and_lower_for`).
    gap_acceptance_on_undeclared(&mut app);
    define_confirmation_accessors(&mut app);
    crate::lower::for_each_hook_body(&mut app, &mut drop_discarded_permits);
    super::built_send::devirtualize(&mut app);
    super::built_send::devirtualize_param_sends(&mut app);
    record_mixin_sends(&mut app);
    // Not at model ingest: the `select` naming a model's aliases can sit in another model, class, controller or view.
    super::select_aliases::stamp(&mut app);
    gap_uniqueness_on_polymorphic_attribute(&mut app);
    // After every model and library class: a custom `validates` key is
    // kept only when it names an app `EachValidator`.
    super::each_validator::resolve(&mut app);
    app.const_resolver = const_resolver;
    // Admission needs complete controller permit demand and model DSL,
    // including declarations contributed by either kind of Concern,
    // and reuses the prepared resolver rather than rebuilding it.
    super::concern_accessors::validate(&mut app, &concern_class_method_spans, &framework_shadow_scopes)?;
    super::written_names::model_setting_receivers(
        &mut app.models, &app.const_resolver.for_sources(&app.sources), &model_bases,
    );
    // After every model and reopen: a model may declare its key anywhere.
    key_composite_tables(&mut app)?;
    // Model-to-database ownership reads every model, concern splice and
    // library module, so it runs once they all exist.
    super::database_ownership::resolve(&mut app, schema_file.as_deref());
    super::database_ownership::refuse_routing_settings(&mut app, vfs, dir);
    // Not an error: the queue's tables joined the primary at ingest, so solid_queue's record runs there, where the runtime's one connection is.
    if solid_queue_root.is_some() {
        for refusal in &mut app.database_refusals {
            if refusal.construct == "connects_to" && refusal.detail.contains("`SolidQueue::Record`") {
                refusal.warning = true;
                refusal.detail = "solid_queue's records live in the primary database here, not the queue database `config.solid_queue.connects_to` names: the runtime opens the primary only".to_string();
            }
        }
    }

    // After every library class and include is known: a `...` that only
    // reaches a stdlib method of known signature through `super` takes
    // that signature (campfire's `WebPush::Connections::Stages`).
    crate::lower::known_super_forwarding::restate(&mut app);
    // After the controllers and views are in: their bodies read framework settings too.
    lift_read_framework_settings(vfs, dir, &mut app);
    // After every body is in: a `config_for` call anywhere names a file.
    super::config_for::lift(vfs, dir, &mut app);
    collect_binary_assets(vfs, dir, &mut app);
    collect_source_gem_data(vfs, dir, auto_source_gems, &mut app);
    let mut require_roots: Vec<PathBuf> = roots.iter().map(|root| dir.join(root)).collect();
    require_roots.extend(
        support_roots(vfs, dir, &roots, &path_gems, &lib_ignores)
            .iter()
            .map(|root| dir.join(root)),
    );
    require_roots.extend(boot_required);
    require_roots.extend(required_lib_files);
    app.app_requires = collect_app_requires(&app.sources, &require_roots);
    // Generated re-ingest labels never register real sources. No later
    // pass may append source-backed FileIds beyond the indexed snapshot.
    let late_sources = super::sources::drain();
    super::sources::assert_snapshot_matches(&[], &late_sources);
    // After the concern splices, which copy items in unfolded.
    super::lock_versions::fold_lock_versions(&mut app);
    super::gem_hooks::view_component_templates(&mut app, vfs);
    // A component's template is compiled just above, after the pass that lowers a view's `time_tag`.
    super::time_tag::lower_time_tags(&mut app);
    // After the concern splice, which carries an `included do`'s declarations into each includer; before analysis,
    // which types the accessors and the alias's methods as the model's own.
    super::store_accessor::expand(&mut app);
    super::alias_attribute::expand(&mut app);
    // Before analysis too, so `check` types the recount the emit writes (`Origin.reset_counters(id, :stories)`), rather than reporting a method the lowering answers.
    crate::lower::reset_counters::apply_reset_counters_lowering(&mut app);
    // Before analysis, so the controller a functional test builds and the
    // controllers' clearing methods are typed like source.
    crate::lower::controller_test_case::prepare(&mut app);
    // Before the body statements, which ask whether a class-side writer
    // the class body writes through is defined.
    super::hook_class_attribute::expand(&mut app);
    super::aliased_includes::resolve(&mut app);
    // Between the two: a class body's `respond_to?(:status=)` asks for the writers just made, and the settled branch's writes join the body statements.
    super::settled_conditionals::settle(&mut app);
    // A test file's own classes run their bodies as the file loads, as
    // the app's classes do (`stock :birch` in a registry class beside
    // the test class): their statements are marked with the app's.
    let lent = lend_test_file_classes(&mut app);
    super::app_extension_calls::mark(&mut app);
    super::model::report_unreplayed_state_machines(&app);
    super::body_statements::mark(&mut app);
    return_test_file_classes(&mut app, lent);
    report_unmodelled_records(&app);
    super::unreached_gem_modules::drop(&mut app, dir);
    super::gem_load_program::carry(&mut app);
    super::interpolated_renders::expand(&mut app);
    super::simple_format_sanitize::expand(&mut app);
    super::render_layout_choice::expand(&mut app);
    super::controller_delegates::expand(&mut app);
    super::active_model_super::rewrite(&mut app);
    super::queue_adapter_reader::synthesize(&mut app);
    super::container_specialize::specialize(&mut app);
    super::unreachable_views::mark(&mut app);
    mime_extension_lookups(&mut app);
    super::option_merger::expand(&mut app);
    for d in crate::controller_layout::diagnostics(&app.controllers, &app.views) {
        super::prism::push(d);
    }
    let protocol_calls = crate::analyze::diagnostics::route_protocol_urls(&app);
    app.routes.diagnostics.extend(protocol_calls);
    // Not beside the hoists: later passes give an included module methods and ancestors (forwardable, carried includes, props bases, the queue adapter reader) or take an inactive branch's away.
    app.included_hoist_conflicts = super::library_class::included_hoist_conflicts(&app.library_classes);
    // Here, once later passes stop giving modules methods: a concern's `to_param` before analysis types it on the model.
    splice_concern_to_param_into_includers(&mut app);
    super::job_class_lookup::rewrite(&mut app);
    super::uncalled_definers::mark(&mut app);
    // A feature an installed locked gem ships as `lib/<feature>.rb`, whatever the gem's name or namespace.
    let locked_gem_libs: Vec<PathBuf> = {
        let roots = crate::i18n::gems::gem_roots(vfs, dir);
        // A gem taken from Git is Bundler's checkout of it (`bundler/gems/<repo>-<rev>`), not under `gems/`.
        app.gem_lock
            .iter()
            .flat_map(|lock| lock.specs.iter().map(move |spec| (lock, spec)))
            .filter_map(|(lock, (name, version))| crate::i18n::gems::installed_gem_locked(vfs, &roots, lock, name, version))
            .chain(path_gems.iter().cloned())
            .map(|gem| gem.join("lib"))
            .collect()
    };
    let shipped = |feature: &str| locked_gem_libs.iter().any(|lib| vfs.exists(&lib.join(format!("{feature}.rb"))));
    let gem_texts: Vec<String> = source_gems.iter().flat_map(|gem| gem.texts(vfs)).collect();
    super::absence_guards::mark(&mut app, &source_gem_code, &shipped, &gem_texts);
    // After every pass that changes a controller's methods, the concern
    // splice and the class-body macros above all: the lowering clones
    // from the controller they leave.
    reconcile_controller_helper_methods(&mut app);
    super::uncalled_helper_copies::mark(&mut app);
    // Not beside the route merge: views are ingested, and their calls rewritten, after it.
    super::engine_helpers::settle(&mut app.routes);
    let (rake_tasks_source, rake_task_gaps) = super::rake_tasks::ingest(vfs, dir);
    app.rake_tasks_source = rake_tasks_source;
    app.rake_task_gaps = rake_task_gaps;
    crate::lower::serialize::stamp_singleton_coders(&mut app);
    crate::lower::encrypts::stamp_declined_encrypts(&mut app);
    crate::timings::phase("ingest: compact", || app.compact_units());
    Ok(app)
}

/// The `helper_method_index` entries a controller owns, judged again on
/// the controller ingest is done with. Each was registered from the
/// controller as written, right after `ingest_controller`; the
/// class-side clone the view call relies on is decided in the lowering,
/// on the controller its concerns were spliced into. A concern can make
/// a pure helper impure there: its `class_attribute :salutation` gives
/// the controller a class-side `salutation`, a clone of a `greeting`
/// that calls the private instance `salutation` would reach the
/// attribute instead, and the lowering keeps `greeting` on the
/// instance. Left registered, the view called a
/// `GreetingsController.greeting` nobody defined. Dropped, it reaches
/// the request's controller through `ActionController::Current
/// .controller`, as Rails runs a helper method.
///
/// Only dropped, never added: a helper the splice made pure (its callee
/// is a concern's method) keeps the dynamic path, which is still what
/// Rails runs, and the clone the lowering gives it goes unused. An entry
/// a helper module owns is left as it is.
/// A table whose primary key spans several columns
/// (`Table.primary_key_columns`) keys its records on the column its
/// models declare (`self.primary_key = "cityhash"`), which is then the
/// table's key column. A model that declares none — itself or through a
/// model ancestor — is refused, as the composite key was before: Rails
/// keys such a model on every column of it, and this compiler does not
/// yet.
fn key_composite_tables(app: &mut App) -> IngestResult<()> {
    let declared = |model: &crate::dialect::Model| -> Option<crate::ident::Symbol> {
        let mut current = Some(model);
        let mut seen = 0;
        while let Some(m) = current {
            // A reopen (`app/models/event/mentioned.rb`) is the same class:
            // any of its definitions may carry the declaration.
            if let Some(key) = app.models.iter().filter(|o| o.name == m.name).find_map(|o| o.primary_key.clone()) {
                return Some(key);
            }
            seen += 1;
            if seen > app.models.len() {
                return None;
            }
            current = m.parent.as_ref().and_then(|p| app.models.iter().find(|o| &o.name == p));
        }
        None
    };
    let mut keyed: Vec<(crate::ident::Symbol, crate::ident::Symbol)> = Vec::new();
    for model in &app.models {
        let Some(table) = app.schema.tables.get(&model.table.0) else { continue };
        if table.primary_key_columns.is_empty() {
            continue;
        }
        match declared(model) {
            Some(key) if table.columns.iter().any(|c| c.name == key) => keyed.push((table.name.clone(), key)),
            _ => {
                let columns = table.primary_key_columns.iter().map(|c| c.as_str()).collect::<Vec<_>>().join(", ");
                let refusal = super::IngestError::Unsupported {
                    file: "db/structure.sql".into(),
                    message: format!(
                        "primary key dropped: composite key ({}({columns})): `{}` declares no `self.primary_key` naming one of its columns",
                        table.name.as_str(),
                        model.name.0.as_str()
                    ),
                };
                super::survey::unwrap_or_record::<()>(Err(refusal))?;
            }
        }
    }
    for (table, key) in keyed {
        if let Some(table) = app.schema.tables.get_mut(&table) {
            for column in &mut table.columns {
                column.primary_key = column.name == key;
            }
        }
    }
    Ok(())
}

fn reconcile_controller_helper_methods(app: &mut App) {
    let owners: HashSet<&crate::ident::ClassId> = app.helper_method_index.values().collect();
    let mut still_pure: HashMap<crate::ident::ClassId, Vec<Symbol>> = HashMap::default();
    for controller in app.controllers.iter().filter(|c| owners.contains(&c.name)) {
        still_pure
            .entry(controller.name.clone())
            .or_default()
            .extend(crate::lower::controller_to_library::controller_helper_method_names(controller));
    }
    app.helper_method_index
        .retain(|name, owner| still_pure.get(owner).is_none_or(|names| names.contains(name)));
}

/// Each test module's own classes, appended to the app's library classes
/// for the passes that mark class-body statements; how many each module
/// lent, for [`return_test_file_classes`].
fn lend_test_file_classes(app: &mut App) -> Vec<usize> {
    let mut lent = Vec::new();
    for tm in &mut app.test_modules {
        lent.push(tm.inner_classes.len());
        app.library_classes.append(&mut tm.inner_classes);
    }
    lent
}

fn return_test_file_classes(app: &mut App, lent: Vec<usize>) {
    let mut tail = app.library_classes.split_off(app.library_classes.len() - lent.iter().sum::<usize>()).into_iter();
    for (tm, n) in app.test_modules.iter_mut().zip(lent) {
        tm.inner_classes = tail.by_ref().take(n).collect();
    }
}

/// Standard libraries a Ruby program loads by name, the ones an app's
/// own `require` can mean. A require of anything else is the app's own
/// file (Zeitwerk or `require_relative` territory) or a gem, which the
/// Gemfile and the runtime wiring answer for.
// Not a warning per dropped declaration: the class is not a model here at all, so none of its persistence exists.
fn report_unmodelled_records(app: &App) {
    for lc in app.library_classes.iter().filter(|lc| !lc.is_module) {
        let Some(parent) = &lc.parent else { continue };
        if parent.0.as_str().trim_start_matches("::") != "ActiveRecord::Base" || app.models.iter().any(|m| m.name == lc.name) {
            continue;
        }
        super::prism::push(crate::diagnostic::Diagnostic::unsupported(
            lc.parent_span,
            None,
            super::UNMODELLED_RECORD,
            format!("`{}` extends ActiveRecord::Base from a file the app does not load as a model (a gem's, like audited's `Audited::Audit`), so its table, associations, scopes, validations and callbacks are missing", lc.name.0.as_str()),
        ));
    }
}

pub(crate) const APP_REQUIRABLE_STDLIB: &[&str] = &[
    "base64", "benchmark", "bigdecimal", "cgi", "csv", "date", "delegate", "digest",
    "digest/md5", "digest/sha1", "digest/sha2", "English", "erb", "etc", "fileutils", "find",
    "forwardable", "io/console", "io/nonblock", "io/wait", "ipaddr", "json", "logger",
    "monitor", "net/http", "observer", "open3", "openssl", "optparse", "ostruct", "pathname",
    "pp", "pty", "securerandom", "set", "shellwords", "singleton", "socket", "stringio",
    "strscan", "tempfile", "time", "timeout", "tmpdir", "uri", "weakref", "yaml", "zlib",
];

/// [`App::app_requires`]: every literal `require "lib"` at file level or
/// in a class or module body for a standard library under the app and
/// support roots, including files loaded by the boot chain. A terminal
/// channel that requires `pty` and `io/console` needs the second for `IO#winsize=`,
/// which io/console adds and no constant names, so the bundled requires
/// (driven by the constants a file names) cannot bring it back.
fn collect_app_requires(sources: &[crate::span::SourceFile], roots: &[PathBuf]) -> Vec<String> {
    let mut out = std::collections::BTreeSet::new();
    for source in sources {
        let path = Path::new(&source.path);
        if path.extension().and_then(|e| e.to_str()) != Some("rb")
            || !roots.iter().any(|root| path.starts_with(root))
        {
            continue;
        }
        out.extend(super::file_program::literal_requires(source.text.as_bytes(), &source.path)
            .into_iter().filter(|lib| APP_REQUIRABLE_STDLIB.contains(&lib.as_str())));
    }
    out.into_iter().collect()
}

/// Source subtrees whose binary files are copied into the emitted tree.
///
/// Scoped rather than whole-tree: a Rails checkout also contains
/// `node_modules`, `.git` and `vendor`, none of which an emitted app
/// needs, and walking them would cost more than everything else the
/// ingester does. These three are where an app keeps files it reads at
/// RUN time — images and fonts it serves, and the fixture files its
/// tests open.
const BINARY_ASSET_ROOTS: [&str; 3] = ["app/assets", "public", "test/fixtures/files"];

/// Gather files the text pipeline cannot carry.
///
/// The rule is exactly "not valid UTF-8", which is the same condition
/// that makes a file unrepresentable as an `EmittedFile` (its `content`
/// is a `String`). Text assets under these roots already reach the emit
/// through the normal emitters — `public/404.html` and
/// `app/assets/tailwind.css` both do — so restricting to binary avoids
/// emitting a second copy and keeps the rule one sentence long.
///
/// A TEXT asset under these roots that no emitter produces would still
/// be dropped. That is a different gap and is deliberately not widened
/// into here: this closes the one where the pipeline is structurally
/// incapable, not the one where an emitter simply has no rule yet.
fn collect_binary_assets<V: Vfs + ?Sized>(vfs: &V, dir: &Path, app: &mut App) {
    for root in BINARY_ASSET_ROOTS {
        let start = dir.join(root);
        if vfs.is_dir(&start) {
            walk_binary_assets(vfs, dir, &start, app);
        }
    }
    // Deterministic order: the emit is byte-compared across runs, and
    // `read_dir` order is explicitly unspecified by the trait.
    app.binary_assets.sort_by(|a, b| a.0.cmp(&b.0));
}

/// The `sig/**/*.rbs` of each gem compiled from source, merged into `app.rbs_signatures` as the app's own `sig/` is.
///
/// A source gem's classes are compiled with the app and typed as its own are, so its RBS says what its methods answer
/// where its bodies cannot (a memoized reader, `@v ||= …`, which anything in the program may set). What the app
/// declares itself wins: a method the app's `sig/`, a façade contract or an app `sig` block already declares keeps that
/// (this is read after all three), and the gem's earlier name wins over a later one. A gem's RBS the parser cannot read is skipped whole, which only leaves its methods undeclared. Only a
/// gem compiled from source is read: for one that is not, its RBS would describe a class the app does not compile.
fn read_source_gem_sigs<V: Vfs + ?Sized>(vfs: &V, dir: &Path, app: &mut App) {
    /// Not an unbounded walk: a gem's `sig/` is small, and a link loop would not end.
    const LIMIT: usize = 512;
    let Some(lock) = app.gem_lock.clone() else { return };
    let roots = crate::i18n::gems::gem_roots(vfs, dir);
    // `lock.source` holds the gems that resolved: an automatic candidate that failed to resolve is not compiled.
    let mut names: Vec<&String> = lock.source.iter().collect();
    names.sort();
    names.dedup();
    for name in names {
        let Some(version) = lock.version_of(name) else { continue };
        let Some(installed) = crate::i18n::gems::installed_gem_locked(vfs, &roots, &lock, name, version) else { continue };
        let sig = installed.join("sig");
        if vfs.is_symlink(&sig) || !vfs.is_dir(&sig) {
            continue;
        }
        let mut files = Vec::new();
        let mut stack = vec![sig];
        let mut walked = 0;
        while let Some(current) = stack.pop() {
            walked += 1;
            if walked > LIMIT {
                break;
            }
            let Ok(mut entries) = vfs.read_dir(&current) else { continue };
            entries.sort();
            for entry in entries {
                if vfs.is_symlink(&entry) {
                    continue;
                }
                if vfs.is_dir(&entry) {
                    stack.push(entry);
                } else if entry.extension().is_some_and(|e| e == "rbs") {
                    files.push(entry);
                }
            }
        }
        files.sort();
        for file in files {
            let Ok(source) = vfs.read_to_string(&file) else { continue };
            let (parsed, spellings) = crate::rbs::collect_spellings(|| crate::rbs::parse_app_signatures(&source));
            let Ok(signatures) = parsed else { continue };
            let instance = crate::rbs::parse_unambiguous_instance_method_names(&source).unwrap_or_default();
            for (class_id, methods) in signatures {
                let declared = app.rbs_signatures.entry(class_id.clone()).or_default();
                for (method, ty) in methods {
                    // Only a declaration this gem's file got to keep says which side the method is on.
                    if declared.contains_key(&method) {
                        continue;
                    }
                    if instance.get(&class_id).is_some_and(|names| names.contains(&method)) {
                        app.rbs_instance_methods.entry(class_id.clone()).or_default().insert(method.clone());
                    }
                    declared.insert(method, ty);
                }
            }
            for (class_id, methods) in spellings {
                let spelled = app.rbs_spellings.entry(class_id).or_default();
                for (method, how) in methods {
                    spelled.entry(method).or_insert(how);
                }
            }
        }
    }
}

/// A gem compiled from source reads its own files by a path from its code (lucide-rails' `GEM_ROOT.join("icons/
/// stripped.bin.gz")`), which the emitted `__FILE__` names under the gem's mount: the directories beside its code are
/// carried there, as the installed gem holds them. Not its `lib/` and `app/`, whose code is compiled (and `lib/`'s text
/// carried, `project::carry_source_gem_data`), nor what only its development reads.
fn collect_source_gem_data<V: Vfs + ?Sized>(vfs: &V, dir: &Path, auto_source_gems: &[String], app: &mut App) {
    const CODE_OR_DEVELOPMENT: &[&str] =
        &["lib", "app", "spec", "test", "tests", "bin", "exe", "sig", "rbi", "script", "gemfiles", "node_modules", "doc", "docs", "tmp", "coverage"];
    let Some(lock) = app.gem_lock.clone() else { return };
    let roots = crate::i18n::gems::gem_roots(vfs, dir);
    let mut names: Vec<&String> = lock.source.iter().chain(auto_source_gems.iter()).collect();
    names.sort();
    names.dedup();
    let mut found = Vec::new();
    for name in names {
        let Some(version) = lock.version_of(name) else { continue };
        let Some(installed) = crate::i18n::gems::installed_gem_locked(vfs, &roots, &lock, name, version) else { continue };
        let Ok(entries) = vfs.read_dir(&installed) else { continue };
        for entry in entries {
            let Some(top) = entry.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
            // Not through a link: its target may lie outside the gem.
            if vfs.is_symlink(&entry) || !vfs.is_dir(&entry) || top.starts_with('.') || CODE_OR_DEVELOPMENT.contains(&top.as_str()) {
                continue;
            }
            let mut stack = vec![entry];
            while let Some(at) = stack.pop() {
                let Ok(children) = vfs.read_dir(&at) else { continue };
                for child in children {
                    if vfs.is_symlink(&child) || child.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')) {
                        continue;
                    }
                    if vfs.is_dir(&child) {
                        stack.push(child);
                        continue;
                    }
                    let Ok(bytes) = vfs.read(&child) else { continue };
                    let rel = child.strip_prefix(&installed).unwrap_or(&child).to_string_lossy().replace('\\', "/");
                    found.push((format!("{}/{name}-{version}/{rel}", super::source_gems::MOUNT), bytes));
                }
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    app.binary_assets.extend(found);
}

fn walk_binary_assets<V: Vfs + ?Sized>(vfs: &V, root: &Path, dir: &Path, app: &mut App) {
    let Ok(entries) = vfs.read_dir(dir) else { return };
    for entry in entries {
        if vfs.is_dir(&entry) {
            walk_binary_assets(vfs, root, &entry, app);
            continue;
        }
        // Valid UTF-8 means an emitter can carry it; only what cannot be
        // a `String` is our business here.
        if vfs.read_to_string(&entry).is_ok() {
            continue;
        }
        let Ok(bytes) = vfs.read(&entry) else { continue };
        let rel = entry.strip_prefix(root).unwrap_or(&entry);
        app.binary_assets
            .push((rel.to_string_lossy().replace('\\', "/"), bytes));
    }
}

/// `numericality:` (with or without `allow_nil:` / `allow_blank:`) on an
/// attribute the model does not type as a number (no Integer/Float column: an
/// `attr_accessor` of an `ActiveModel::Model` form, fed request Strings)
/// is the reported gap on a target whose check does not parse a String
/// number (#1158): there it would reject `"30"` where Rails accepts it. The
/// whole `validates` call is refused, and the warnings are returned. The
/// ruby family parses it (`emit::ruby::library::
/// parse_untyped_numericality_input`) and does not run this.
pub(crate) fn refuse_numericality_allow_on_untyped(app: &mut App, target: &str) -> Vec<crate::diagnostic::Diagnostic> {
    use crate::dialect::{ModelBodyItem, ValidationRule};
    let mut gaps: Vec<(crate::span::Span, String)> = Vec::new();
    for model in &mut app.models {
        let numeric = |attr: &crate::ident::Symbol| {
            let ty = model.attributes.fields.get(attr);
            let inner = match ty {
                Some(crate::ty::Ty::Union { variants }) => {
                    variants.iter().find(|v| !matches!(v, crate::ty::Ty::Nil)).cloned()
                }
                other => other.cloned(),
            };
            matches!(inner, Some(crate::ty::Ty::Int | crate::ty::Ty::Float))
        };
        let mut refused: Vec<(usize, crate::span::Span, String)> = Vec::new();
        for (i, item) in model.body.iter().enumerate() {
            let ModelBodyItem::Validation { validation, .. } = item else { continue };
            if numeric(&validation.attribute) {
                continue;
            }
            for rule in &validation.rules {
                if let ValidationRule::Numericality { allow_nil, allow_blank, .. } = rule {
                    // Without `allow_*` the check is `is_a?(Numeric)`, which
                    // rejects `"12"` as surely: refused too.
                    let construct = if *allow_blank == Some(true) {
                        format!("validates :{}, numericality: allow_blank:", validation.attribute.as_str())
                    } else if *allow_nil == Some(true) {
                        format!("validates :{}, numericality: allow_nil:", validation.attribute.as_str())
                    } else {
                        format!("validates :{}, numericality:", validation.attribute.as_str())
                    };
                    refused.push((i, item.span(), construct));
                }
            }
        }
        refuse_validates_calls(model, refused, &mut gaps);
    }
    validates_gap_diagnostics(
        app,
        target,
        gaps,
        "an untyped attribute's String input is not parsed as a number (#1158); emitting the check would reject input Rails accepts",
    )
}

/// `acceptance:` on an attribute the model does not declare as a column,
/// an `attr_*` or a method: Rails' `AcceptanceValidator` defines a plain,
/// uncast reader and writer for it on first use, so the model gains the
/// same `attr_accessor` here and the check reads what it writes. A name
/// declared only by `attribute :name, :type` of another type stays the
/// reported gap: its synthesized writer stores the input verbatim, where
/// Rails casts it (`true` is `"t"` on a String attribute). Refused as a
/// whole call, as the numericality gap is.
fn gap_acceptance_on_undeclared(app: &mut App) {
    use crate::dialect::{ModelBodyItem, ValidationRule};
    use crate::expr::{ExprNode, Literal};
    let mut attribute_api: Vec<(crate::span::Span, String)> = Vec::new();
    for model in &mut app.models {
        let attribute_call = |attr: &crate::ident::Symbol| {
            model.body.iter().any(|item| match item {
                ModelBodyItem::Unknown { expr, .. } => matches!(&*expr.node,
                    ExprNode::Send { recv: None, method, args, .. }
                        if method.as_str() == "attribute"
                            && args.first().is_some_and(|arg| matches!(&*arg.node, ExprNode::Lit { value: Literal::Sym { value } } if value == attr))),
                _ => false,
            })
        };
        let declared = |attr: &crate::ident::Symbol| model_declares_attr(model, attr);
        let mut refused_attribute_api: Vec<(usize, crate::span::Span, String)> = Vec::new();
        let mut virtual_attrs: Vec<(usize, crate::ident::Symbol, crate::span::Span)> = Vec::new();
        for (i, item) in model.body.iter().enumerate() {
            let ModelBodyItem::Validation { validation, .. } = item else { continue };
            if !validation.rules.iter().any(|rule| matches!(rule, ValidationRule::Acceptance { .. })) {
                continue;
            }
            let attr = &validation.attribute;
            let construct = format!("validates :{}, acceptance:", attr.as_str());
            // An `attribute :x, :boolean` with the synthesized writer is
            // lowered on the ruby family and reported per strict target
            // (`lower::validations::acceptance_gaps_for_target`).
            if declared(attr) || crate::lower::model_to_library::markers::synthesized_boolean_attribute(model, attr) {
                continue;
            } else if attribute_call(attr) {
                refused_attribute_api.push((i, item.span(), construct));
            } else if !virtual_attrs.iter().any(|(_, a, _)| a == attr) {
                virtual_attrs.push((i, attr.clone(), item.span()));
            }
        }
        // Rails' `AcceptanceValidator` defines a plain `attr_reader` and
        // `attr_writer` for an attribute the model does not declare
        // (`LazilyDefineAttributes`), uncast: the same accessor written
        // as `attr_accessor :agreement`, placed ahead of the validation.
        for (i, attr, span) in virtual_attrs.into_iter().rev() {
            let accessor = crate::expr::Expr::new(
                span,
                ExprNode::Send {
                    recv: None,
                    method: crate::ident::Symbol::from("attr_accessor"),
                    args: vec![crate::expr::Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: attr } })],
                    block: None,
                    parenthesized: false,
                },
            );
            model.body.insert(i, ModelBodyItem::Unknown { expr: accessor, leading_comments: Vec::new(), leading_blank_line: false });
        }
        // After the inserts: their indices are the body's as scanned, and
        // the refusal removes by span, not by index.
        refuse_validates_calls(model, refused_attribute_api, &mut attribute_api);
    }
    report_validates_gaps(
        app,
        attribute_api,
        "acceptance: on an `attribute` the model declares, whose writer stores the input uncast where Rails casts it",
    );
}

/// A column, an `attr_*` or an instance method of the model names `attr` (or its writer).
fn model_declares_attr(model: &crate::dialect::Model, attr: &crate::ident::Symbol) -> bool {
    model_declares_side(model, attr, true) || model_declares_side(model, attr, false)
}

/// The model answers `attr` (`reader`) or `attr=` itself: a column, its own `def`, or the `attr_*` that defines that side.
fn model_declares_side(model: &crate::dialect::Model, attr: &crate::ident::Symbol, reader: bool) -> bool {
    use crate::dialect::{MethodReceiver, ModelBodyItem};
    use crate::expr::{ExprNode, Literal};
    let name = if reader { attr.clone() } else { crate::ident::Symbol::from(format!("{}=", attr.as_str())) };
    let macros: &[&str] = if reader { &["attr_accessor", "attr_reader"] } else { &["attr_accessor", "attr_writer"] };
    model.attributes.fields.contains_key(attr)
        || model.body.iter().any(|item| match item {
            ModelBodyItem::Method { method, .. } => method.receiver == MethodReceiver::Instance && method.name == name,
            ModelBodyItem::Unknown { expr, .. } => match &*expr.node {
                ExprNode::Send { recv: None, method, args, .. } if macros.contains(&method.as_str()) => {
                    args.iter().any(|arg| matches!(&*arg.node, ExprNode::Lit { value: Literal::Sym { value } } if value == attr))
                }
                _ => false,
            },
            _ => false,
        })
}

/// The module `written` names in `from`'s body: looked up from `from`'s namespace outward, then as written.
fn lexical_module(app: &App, from: &crate::ident::ClassId, written: &crate::ident::ClassId) -> crate::ident::ClassId {
    let name = written.0.as_str();
    if let Some(top) = name.strip_prefix("::") {
        return crate::ident::ClassId(crate::ident::Symbol::from(top));
    }
    let mut scope = Some(from.0.as_str());
    while let Some(prefix) = scope {
        let candidate = format!("{prefix}::{name}");
        if app.library_classes.iter().any(|c| c.name.0.as_str() == candidate) {
            return crate::ident::ClassId(crate::ident::Symbol::from(candidate.as_str()));
        }
        scope = prefix.rsplit_once("::").map(|(p, _)| p);
    }
    written.clone()
}

/// `confirmation:` on `attr`: Rails' `ConfirmationValidator#setup!` defines a plain `<attr>_confirmation` reader and
/// writer where the model has none, so the model gains that `attr_accessor`, ahead of the validation.
fn define_confirmation_accessors(app: &mut App) {
    use crate::dialect::{ModelBodyItem, ValidationRule};
    use crate::expr::{ExprNode, Literal};
    // What the modules each model includes define, which Ruby's `method_defined?` counts as the model's.
    let mixed_in: Vec<crate::det::HashSet<crate::ident::Symbol>> = app
        .models
        .iter()
        .map(|model| {
            let mut out = crate::det::HashSet::default();
            let mut pending = crate::analyze::model_includes(model);
            let mut seen = crate::det::HashSet::default();
            while let Some(id) = pending.pop() {
                if !seen.insert(id.clone()) {
                    continue;
                }
                for lc in app.library_classes.iter().filter(|c| c.name == id) {
                    out.extend(lc.methods.iter().filter(|m| m.receiver == crate::dialect::MethodReceiver::Instance).map(|m| m.name.clone()));
                    // Not as written: a module includes a sibling by its short name, which names it from its own namespace outward.
                    pending.extend(lc.includes.iter().map(|written| lexical_module(app, &lc.name, written)));
                }
            }
            out
        })
        .collect();
    for (model, mixed_in) in app.models.iter_mut().zip(mixed_in) {
        let mut wanted: Vec<(usize, crate::ident::Symbol, crate::span::Span, &'static str)> = Vec::new();
        for (i, item) in model.body.iter().enumerate() {
            let ModelBodyItem::Validation { validation, .. } = item else { continue };
            if !validation.rules.iter().any(|rule| matches!(rule, ValidationRule::Confirmation { .. })) {
                continue;
            }
            let name = crate::ident::Symbol::from(format!("{}_confirmation", validation.attribute.as_str()));
            if wanted.iter().any(|(_, n, _, _)| *n == name) {
                continue;
            }
            // Each side on its own, as `setup!` asks `method_defined?` of the reader and of the writer.
            let writer = crate::ident::Symbol::from(format!("{}=", name.as_str()));
            let reader_declared = model_declares_side(model, &name, true) || mixed_in.contains(&name);
            let writer_declared = model_declares_side(model, &name, false) || mixed_in.contains(&writer);
            let macro_name = match (reader_declared, writer_declared) {
                (true, true) => continue,
                (true, false) => "attr_writer",
                (false, true) => "attr_reader",
                (false, false) => "attr_accessor",
            };
            wanted.push((i, name, item.span(), macro_name));
        }
        for (i, name, span, macro_name) in wanted.into_iter().rev() {
            let accessor = crate::expr::Expr::new(
                span,
                ExprNode::Send {
                    recv: None,
                    method: crate::ident::Symbol::from(macro_name),
                    args: vec![crate::expr::Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: name } })],
                    block: None,
                    parenthesized: false,
                },
            );
            model.body.insert(i, ModelBodyItem::Unknown { expr: accessor, leading_comments: Vec::new(), leading_blank_line: false });
        }
    }
}

/// `attributes.try(:permit!)` as a statement (Devise's `find_or_initialize_with_errors`): it only marks Parameters
/// permitted, and a request's params reach the emitted program as plain Hashes whose permits are already identities
/// (`lower::params_permit`), so on every value it can hold it does nothing the program reads.
fn drop_discarded_permits(body: &mut crate::expr::Expr) {
    use crate::expr::{ExprNode, Literal};
    body.node.for_each_child_mut(&mut drop_discarded_permits);
    let ExprNode::Seq { exprs } = &mut *body.node else { return };
    let last = exprs.len().saturating_sub(1);
    let mut i = 0;
    exprs.retain(|e| {
        let keep = i == last
            || !matches!(&*e.node, ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if method.as_str() == "try"
                    && matches!(args.as_slice(), [a] if matches!(&*a.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "permit!"))
                    && matches!(&*r.node, ExprNode::Var { .. } | ExprNode::Ivar { .. }));
        i += 1;
        keep
    });
}

/// Each model's [`crate::dialect::Model::mixin_sends`]: the Dirty spellings the instance methods of the modules it
/// includes send, through the modules those include, and the ones a library class sends that name one of its
/// columns (a service object's `run.answered_at_will_change!`).
fn record_mixin_sends(app: &mut App) {
    use crate::dialect::MethodReceiver;
    use crate::expr::{Expr, ExprNode};
    fn walk(e: &Expr, out: &mut crate::det::HashSet<crate::ident::Symbol>) {
        match &*e.node {
            ExprNode::Send { method, .. } => {
                out.insert(method.clone());
            }
            // A name sent by its Symbol (`public_send(:email_changed?)`) demands the method as a spelled call does.
            ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => {
                out.insert(value.clone());
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, out));
    }
    let modules: HashMap<&crate::ident::ClassId, Vec<&crate::dialect::LibraryClass>> =
        app.library_classes.iter().filter(|c| c.is_module).fold(HashMap::default(), |mut by, c| {
            by.entry(&c.name).or_default().push(c);
            by
        });
    let mut library_sends = crate::det::HashSet::default();
    for class in &app.library_classes {
        for method in &class.methods {
            walk(&method.body, &mut library_sends);
        }
    }
    let mut found: Vec<Vec<crate::ident::Symbol>> = Vec::new();
    for model in &app.models {
        let mut pending = crate::analyze::model_includes(model);
        let mut seen = crate::det::HashSet::default();
        let mut sends = crate::det::HashSet::default();
        while let Some(id) = pending.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            for module in modules.get(&id).into_iter().flatten() {
                for method in module.methods.iter().filter(|m| m.receiver == MethodReceiver::Instance) {
                    walk(&method.body, &mut sends);
                }
                pending.extend(module.includes.iter().cloned());
            }
        }
        sends.extend(library_sends.iter().filter(|s| names_a_column_of(model, s.as_str())).cloned());
        // Only the names the model's demand reads: the per-column Dirty spellings it synthesizes on demand.
        let mut sends: Vec<_> = sends.into_iter().filter(|s| crate::lower::model_to_library::schema::is_pending_change_spelling(s.as_str())).collect();
        sends.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        found.push(sends);
    }
    for (model, sends) in app.models.iter_mut().zip(found) {
        model.mixin_sends = sends;
    }
}

/// Whether `name` is a per-column Dirty spelling of one of `model`'s columns.
fn names_a_column_of(model: &crate::dialect::Model, name: &str) -> bool {
    model.attributes.fields.keys().any(|column| {
        super::built_send::DIRTY_AFFIXES
            .iter()
            .any(|(prefix, suffix)| name.strip_prefix(prefix).and_then(|n| n.strip_suffix(suffix)) == Some(column.as_str()))
    })
}

/// Drop every Validation item of each refused `validates` call, as an
/// ingest refusal of the call (`ParsedValidates::Gap`) does: every item a call
/// produced shares its span (one per attribute, and per-rule `if:` /
/// `unless:` splits), so a `presence:` beside the refused rule is not kept.
fn refuse_validates_calls(
    model: &mut crate::dialect::Model,
    refused: Vec<(usize, crate::span::Span, String)>,
    gaps: &mut Vec<(crate::span::Span, String)>,
) {
    use crate::dialect::ModelBodyItem;
    let calls: crate::det::HashSet<(crate::span::FileId, u32, u32)> =
        refused.iter().map(|(_, span, _)| (span.file, span.start, span.end)).collect();
    model.body.retain(|item| {
        !matches!(item, ModelBodyItem::Validation { .. }) || {
            let span = item.span();
            !calls.contains(&(span.file, span.start, span.end))
        }
    });
    for (_, span, construct) in refused {
        gaps.push((span, construct));
    }
}

/// `report_validates_gaps` after ingest: the warnings go back to the
/// caller, which reports them with its own diagnostics.
pub(super) fn validates_gap_diagnostics(
    app: &App,
    target: &str,
    gaps: Vec<(crate::span::Span, String)>,
    detail: &str,
) -> Vec<crate::diagnostic::Diagnostic> {
    gaps.into_iter()
        .map(|(span, construct)| {
            let file = crate::ide::source(app, span.file).map(|s| s.path.clone()).unwrap_or_default();
            let mut diagnostic = crate::diagnostic::Diagnostic::unsupported(span, Some(crate::ident::Symbol::from(target)), construct, detail);
            diagnostic.severity = crate::diagnostic::Severity::Warning;
            survey::record(&IngestError::Unsupported { file, message: diagnostic.message.clone() });
            diagnostic
        })
        .collect()
}

pub(super) fn report_validates_gaps(app: &App, gaps: Vec<(crate::span::Span, String)>, detail: &str) {
    for (span, construct) in gaps {
        let file = crate::ide::source(app, span.file).map(|s| s.path.clone()).unwrap_or_default();
        let mut diagnostic = crate::diagnostic::Diagnostic::unsupported(span, None, construct, detail);
        diagnostic.severity = crate::diagnostic::Severity::Warning;
        let message = diagnostic.message.clone();
        super::prism::push(diagnostic);
        survey::record(&IngestError::Unsupported { file, message });
    }
}

/// `uniqueness:` on an attribute naming a polymorphic `belongs_to`
/// (`validates :subject, uniqueness: true`) stays the reported gap. Rails
/// 8.1.4 resolves the attribute to its foreign key through the association's
/// class, which a polymorphic one does not have: validating a record that
/// holds a subject raises `ArgumentError` ("Polymorphic associations do not
/// support computing the class."). Refused as a whole call, as the
/// numericality gap is.
fn gap_uniqueness_on_polymorphic_attribute(app: &mut App) {
    use crate::dialect::{Association, ModelBodyItem, ValidationRule};
    let mut gaps: Vec<(crate::span::Span, String)> = Vec::new();
    for model in &mut app.models {
        let polymorphic = |attr: &crate::ident::Symbol| {
            model
                .associations()
                .any(|a| matches!(a, Association::BelongsTo { name, polymorphic: true, .. } if name == attr))
        };
        let refused: Vec<(crate::span::Span, String)> = model
            .body
            .iter()
            .filter_map(|item| {
                let ModelBodyItem::Validation { validation, .. } = item else { return None };
                (validation.rules.iter().any(|r| matches!(r, ValidationRule::Uniqueness { .. }))
                    && polymorphic(&validation.attribute))
                .then(|| (item.span(), format!("validates :{}, uniqueness:", validation.attribute.as_str())))
            })
            .collect();
        let calls: crate::det::HashSet<(crate::span::FileId, u32, u32)> =
            refused.iter().map(|(span, _)| (span.file, span.start, span.end)).collect();
        model.body.retain(|item| {
            !matches!(item, ModelBodyItem::Validation { .. }) || {
                let span = item.span();
                !calls.contains(&(span.file, span.start, span.end))
            }
        });
        gaps.extend(refused);
    }
    for (span, construct) in gaps {
        let file = crate::ide::source(app, span.file).map(|s| s.path.clone()).unwrap_or_default();
        let mut diagnostic = crate::diagnostic::Diagnostic::unsupported(
            span,
            None,
            construct,
            "the attribute is a polymorphic association, which Rails' uniqueness check cannot resolve to a class; Rails raises ArgumentError validating a record that holds one",
        );
        diagnostic.severity = crate::diagnostic::Severity::Warning;
        let message = diagnostic.message.clone();
        super::prism::push(diagnostic);
        survey::record(&IngestError::Unsupported { file, message });
    }
}

/// A class-body `validate` is the Rails DSL only while the app has not
/// replaced that class method. Leave app-owned calls to the ordinary
/// class-body handling, before inherited validations are copied down.
fn decline_owned_validate_calls(
    app: &mut App,
    sources: &[crate::span::SourceFile],
    carriers: &[ConcernClassMethodSpans],
    resolver: &crate::analyze::ConstResolver,
) -> crate::det::HashSet<(crate::ClassId, crate::span::Span)> {
    use crate::dialect::{MethodReceiver, ModelBodyItem, ValidationRule};
    use crate::expr::ExprNode;
    let classes = crate::analyze::source_finder_classes(app, resolver);
    let class_side = concern_class_method_catalog(&app.library_classes, carriers);
    let dependencies = concern_dependencies(app, carriers);
    let name = Symbol::from("validate");
    let modules: crate::det::HashMap<_, _> = app.library_classes.iter().filter(|c| c.is_module)
        .map(|c| (c.name.clone(), c.methods.iter().any(|m| m.receiver == MethodReceiver::Instance && m.name == name))).collect();
    let inherited = |parent: Option<&crate::ClassId>| parent.is_some_and(|parent|
        crate::analyze::ClassInfo::source_class_method(&classes, parent, &name)
            || crate::analyze::ClassInfo::class_method_ownership_unknown(&classes, parent, &name));
    let concern_owns = |id: &crate::ClassId| with_dependencies(id, &dependencies, &mut Vec::new()).iter().any(|id|
        class_side.get(id).is_some_and(|(methods, _)| methods.iter().any(|m| m.name == name)));
    let mixin_owns = |owner: &str, expr: &crate::expr::Expr| {
        let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { return false };
        args.iter().any(|arg| {
            let ExprNode::Const { path } = &*arg.node else { return false };
            match method.as_str() {
                "include" => concern_owns(&concern_named(owner, path, &class_side)),
                "extend" => modules.get(&concern_named(owner, path, &modules)).copied().unwrap_or(false),
                _ => false,
            }
        })
    };
    // STI subclasses remain library classes. Their methods, includes and
    // unclaimed calls retain source spans, so ownership can be read in order
    // before the harvested callbacks are moved onto their concrete model.
    let mut declined = crate::det::HashSet::default();
    for class in app.library_classes.iter().filter(|c| !c.is_module && c.origin.is_none()) {
        let mut owned = inherited(class.parent.as_ref());
        let mut events: Vec<(crate::span::Span, Option<&crate::expr::Expr>)> = class.methods.iter()
            .filter(|m| m.receiver == MethodReceiver::Class && m.name == name)
            .filter(|m| !class_side.values().any(|(methods, _)| methods.iter().any(|cm| cm.name_span == m.name_span)))
            .map(|m| (m.name_span, None)).collect();
        events.extend(class.includes.iter().zip(&class.include_spans).filter(|(id, _)| concern_owns(id)).map(|(_, span)| (*span, None)));
        events.extend(class.unknown_calls.iter().map(|expr| (expr.span, Some(expr))));
        events.sort_by_key(|(span, _)| (span.file.0, span.start));
        for (span, expr) in events {
            let Some(expr) = expr else { owned = true; continue };
            owned |= mixin_owns(class.name.0.as_str(), expr);
            if owned && matches!(&*expr.node, ExprNode::Send { recv: None, method, .. } if method == &name) {
                declined.insert((class.name.clone(), span));
            }
        }
    }
    for model in &mut app.models {
        let mut owned = inherited(model.parent.as_ref());
        let mut restored = crate::det::HashSet::default();
        model.body.retain_mut(|item| {
            match item {
                ModelBodyItem::Method { method, .. }
                    if method.receiver == MethodReceiver::Class && method.name == name => {
                        owned = true;
                    }
                ModelBodyItem::Unknown { expr, .. } => {
                    owned |= mixin_owns(model.name.0.as_str(), expr);
                }
                ModelBodyItem::Validation { validation, span, leading_comments, leading_blank_line }
                    if owned && validation.rules.iter().any(|r| matches!(r, ValidationRule::Custom { .. })) => {
                        // A symbol batch was split for callback scheduling. An
                        // app-owned call must be restored only once, in place.
                        if restored.contains(span) { return false; }
                        let Some(source) = (span.file.0 as usize).checked_sub(1).and_then(|i| sources.get(i)) else { return true };
                        let Some(text) = source.text.get(span.start as usize..span.end as usize) else { return true };
                        let padded = format!("{}{}", " ".repeat(span.start as usize), text);
                        let parsed = super::prism::parse_silent(padded.as_bytes());
                        let root = parsed.node();
                        let Some(stmt) = root.as_program_node().and_then(|p| p.statements().body().iter().next()) else { return true };
                        if let Ok(expr) = super::expr::ingest_expr(&stmt, &source.path) {
                            restored.insert(*span);
                            *item = ModelBodyItem::Unknown { expr, leading_comments: leading_comments.clone(), leading_blank_line: *leading_blank_line };
                        }
                    }
                _ => {}
            }
            true
        });
    }
    declined
}

/// Splice each concern's `included do` DSL items (already parsed into
/// `App::concern_model_items` — validations, callbacks, associations,
/// scopes, block-form lifecycle callbacks) into every model whose body
/// has the matching `include <Concern>` line, right AFTER that line —
/// so the model lowerer emits them exactly like the model's own
/// declarations (lobsters' Token concern: `after_initialize` token
/// generation + `validates :token`).
///
/// The `include` line itself is KEPT: the ruby-family emit re-emits it
/// verbatim and emits the concern module as a real file, so Ruby's own
/// include provides the module's constants (`User::VALID_USERNAME`)
/// and instance methods at runtime — only the `included do` block is
/// inert there (the emitted module has no ActiveSupport::Concern, so
/// its DSL never ran; that's exactly the half this splice supplies).
/// Strict targets get the DSL items the same way; module
/// methods-via-include remain their separate, ledger-visible gap.
fn splice_concerns_into_models(app: &mut App, carriers: &[ConcernClassMethodSpans]) {
    splice_concerns_into_models_named(app, &[], carriers);
}

/// Splice concern `included do` bodies into models.
///
/// When `only` is empty, every model is visited (the first pass). When
/// non-empty, only models whose [`ClassId`] name is listed — the late
/// `on_load(:active_storage_attachment)` path after Attachment /
/// Markdown synthesis, which must not re-expand includes already
/// spliced on the first pass.
fn splice_concerns_into_models_named(app: &mut App, only: &[crate::ident::Symbol], carriers: &[ConcernClassMethodSpans]) {
    use crate::dialect::ModelBodyItem;
    use crate::expr::ExprNode;

    // The modules that `extend ActiveSupport::Concern`, and the app's own
    // modules: a `prepend X` is written back only when X is both (see
    // `CONCERN_PREPEND`). Read before the skip below, which a Concern with
    // no block of its own must not take: `prepend M` of a module that
    // only holds instance methods contributes no items, but the statement
    // still has to be CLAIMED and written back so the module loads and
    // sits ahead of the model's own methods.
    let concerns_named = concern_modules(carriers);
    let app_modules: crate::det::HashSet<&str> =
        app.library_classes.iter().filter(|c| c.origin.is_none()).map(|c| c.name.0.as_str()).collect();

    if app.concern_model_items.is_empty()
        && app.concern_guarded_items.is_empty()
        && app.concern_prepended_items.is_empty()
        && concerns_named.is_empty()
    {
        return;
    }

    // A carried statement keeps the concern's lexical constants.
    let mut defined = crate::det::HashSet::default();
    for class in &app.library_classes {
        defined.insert(class.name.0.as_str().to_string());
        for (name, _) in &class.constants {
            defined.insert(format!("{}::{}", class.name.0.as_str(), name.as_str()));
        }
    }
    defined.extend(app.models.iter().map(|model| model.name.0.as_str().to_string()));
    // Each concern's own constants whose value is a literal count or
    // duration, for `inline_concern_literals`.
    let literals: crate::det::HashMap<crate::ident::ClassId, Vec<(crate::ident::Symbol, crate::expr::Expr)>> = app
        .library_classes
        .iter()
        .map(|class| {
            let consts = class
                .constants
                .iter()
                .filter(|(_, value)| crate::lower::duration::literal_seconds(value).is_some())
                .cloned()
                .collect::<Vec<_>>();
            (class.name.clone(), consts)
        })
        .filter(|(_, consts)| !consts.is_empty())
        .collect();

    let dependencies = concern_dependencies(app, carriers);
    let facts = super::gem_hooks::Facts::of(app);

    for model in &mut app.models {
        if !only.is_empty() && !only.iter().any(|n| n == &model.name.0) {
            continue;
        }
        // Concerns already spliced into this model. A spliced item may
        // itself be an `include` (a concern's `included do include
        // Other end`), whose own items are spliced in turn; a concern
        // is spliced once, so an include cycle terminates.
        let mut spliced: crate::det::HashSet<crate::ident::ClassId> =
            crate::det::HashSet::default();
        // Class-attribute names that a concern's `included do` block has
        // seeded in this model so far, in body order: a later concern's
        // seed replaces an earlier one.
        let mut concern_seeded: crate::det::HashSet<crate::ident::Symbol> =
            crate::det::HashSet::default();
        let mut i = 0;
        while i < model.body.len() {
            // `include Attachment, Broadcasts, Mentionee` is one
            // statement mixing in three modules, and Rails runs their
            // `included do` blocks left to right — so collect every
            // arg's items in that order and splice them as one run.
            // Matching only single-arg includes skipped campfire's
            // models entirely: every one of them writes the list form.
            //
            // `prepend Trimmed` mixes a module in too, ahead of the
            // class's own methods; its `prepended do` block is the same
            // `class_eval` on this model, so the items come from that
            // block rather than the module's `included do`.
            let (named, prepended, claimed): (Vec<crate::ident::ClassId>, bool, bool) = match &model.body[i] {
                ModelBodyItem::Unknown { expr, .. } => match &*expr.node {
                    ExprNode::Send { recv: None, method, args, block: None, .. }
                        if matches!(method.as_str(), "include" | "prepend") =>
                    {
                        let prepended = method.as_str() == "prepend";
                        let concerns = if prepended {
                            &app.concern_prepended_items
                        } else {
                            &app.concern_model_items
                        };
                        let named: Vec<crate::ident::ClassId> = args
                            .iter()
                            .filter_map(|arg| match &*arg.node {
                                ExprNode::Const { path } => Some(concern_named(
                                    model.name.0.as_str(),
                                    path,
                                    concerns,
                                )),
                                _ => None,
                            })
                            .collect();
                        // Only a `prepend` whose EVERY argument names an
                        // app-defined Concern is claimed. The emit writes
                        // the line back and must load each module, so
                        // anything else keeps its `model DSL call not
                        // lowered` warning rather than becoming a
                        // `prepend` naming a constant nothing defines.
                        let claimed = prepended
                            && !named.is_empty()
                            && named.len() == args.len()
                            && named.iter().all(|id| {
                                concerns_named.contains(id.0.as_str())
                                    && app_modules.contains(id.0.as_str())
                            });
                        (named, prepended, claimed)
                    }
                    _ => (Vec::new(), false, false),
                },
                _ => (Vec::new(), false, false),
            };
            if prepended && (!claimed || named.iter().any(|id| dependencies.contains_key(id))) {
                // A prepend this splice does not carry: not an app Concern
                // (nothing to load), or one with Concern dependencies of
                // its own. `prepend_features` prepends those first
                // (`@_dependencies.each { |dep| base.prepend(dep) }`), and
                // the emit writes a `prepend` line only for what the
                // source wrote — so its methods would go missing. Refused
                // as a whole, which leaves the old warning in place.
                if claimed
                    && let ModelBodyItem::Unknown { expr, .. } = &model.body[i]
                {
                    super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                        expr.span,
                        None,
                        "prepend",
                        format!(
                            "`{}` prepends a module whose own Concern dependencies are not prepended with it",
                            named.iter().map(|id| id.0.as_str()).collect::<Vec<_>>().join("` + `"),
                        ),
                    ));
                }
                i += 1;
                continue;
            }
            // A Concern's own Concern dependencies run on the includer
            // first (concern.rb `append_features`). `prepend_features`
            // prepends them instead; such a prepend was refused above, so
            // nothing reaching here has one left to expand.
            //
            // Ruby runs a multi-argument `prepend A, B` from the last
            // argument back (B's `prepend_features`, then A's), so their
            // `prepended do` items run in that order; separate statements
            // run in source order.
            let ordered: Vec<crate::ident::ClassId> = if prepended {
                named.iter().rev().cloned().collect()
            } else {
                named.clone()
            };
            // One expansion per argument, each concern after its own
            // dependencies: what the splice inserts, and, reversed, the
            // order its seeds merge in (see `seed_order`).
            let groups: Vec<Vec<crate::ident::ClassId>> =
                ordered.iter().map(|id| with_dependencies(id, &dependencies, &mut Vec::new())).collect();
            let concern_ids: Vec<crate::ident::ClassId> = groups.iter().flatten().cloned().collect();
            if claimed
                && let ModelBodyItem::Unknown { expr, .. } = &mut model.body[i]
            {
                // Claimed by this splice: the emit writes the `prepend`
                // back from the model's body, and the lowering must not
                // report it as DSL it did not lower.
                expr.decisions |= crate::expr::CONCERN_PREPEND;
            }
            let model_name = model.name.clone();
            let fresh: Vec<crate::ident::ClassId> = concern_ids
                .iter()
                .filter(|id| spliced.insert((*id).clone()))
                .cloned()
                .collect();
            // The block's `cattr_*` / `mattr_*` seeds are the includer's
            // class variables, as they are on the concern's own module:
            // carried beside the accessors the items above declare. A
            // prepended block's seeds are refused where they are
            // collected, so none of these belong to a prepender.
            //
            // Rails runs the class body top to bottom, and decides each
            // declaration by the VALUE of its default: a non-nil default
            // always sets the class variable, while no default — and an
            // explicit `default: nil` — sets it only when nothing has
            // (`class_variable_set(...) unless sym_default_value.nil? &&
            // class_variable_defined?`). So a concern's seed at this
            // `include` replaces a non-nil declaration the model ran
            // ABOVE it and loses to one below it, while a `nil`
            // declaration never blocks it. Where the order cannot be
            // established, or the default's value cannot be evaluated,
            // the overlap is refused rather than guessed.
            //
            // One statement's arguments run LAST first: `include First,
            // Second` runs Second's `included do` block before First's
            // (`Module#include` appends from the end, so First ends up
            // ahead), and First's seed is the one left standing. Each
            // concern's own dependencies run before it. Separate
            // statements are their own pass through this loop, so they
            // keep source order.
            let seed_order: Vec<crate::ident::ClassId> = if prepended {
                Vec::new()
            } else {
                // A dependency two arguments share runs once, before the
                // first of them to run: the second finds it an ancestor.
                let mut order: Vec<crate::ident::ClassId> = Vec::new();
                for id in groups.iter().rev().flatten().filter(|id| fresh.contains(id)) {
                    if !order.contains(id) {
                        order.push(id.clone());
                    }
                }
                order
            };
            let seed_at = match &model.body[i] {
                ModelBodyItem::Unknown { expr, .. } => Some(expr.span),
                _ => None,
            };
            for id in &seed_order {
                let Some(defaults) = app.concern_class_attr_defaults.get(id) else { continue };
                for (name, value) in defaults {
                    let seed = super::model::Seed::of(value);
                    let existing = model.class_attr_defaults.get(name);
                    let stored = match existing {
                        None => true,
                        // No default, or a literal `nil`: the variable is
                        // only set where nothing defined it, so an earlier
                        // seed stands.
                        Some(_) if matches!(seed, super::model::Seed::Absent | super::model::Seed::Nil) => false,
                        // A literal `nil` declaration set nothing, so it
                        // is not a seed this one has to displace.
                        Some(existing) if matches!(super::model::Seed::of(existing), super::model::Seed::Nil) => true,
                        // An earlier concern's seed, at an earlier include.
                        Some(_) if concern_seeded.contains(name) => true,
                        // The model's own no-default declaration: it wrote
                        // nil when it ran first, and nothing at all when
                        // the concern ran first, so the concern's explicit
                        // value stands either way.
                        Some(existing) if existing.span.is_synthetic() => true,
                        Some(existing) => {
                            // The model's own explicit seed: the include's
                            // position decides which declaration runs last.
                            match seed_at.filter(|at| at.file == existing.span.file) {
                                Some(at) if existing.span.start < at.start => true,
                                // The model's later declaration runs last, but
                                // a default this cannot evaluate may be nil and
                                // leave this seed standing: refused, not guessed.
                                Some(at) if existing.span.start > at.start => {
                                    if super::model::Seed::of(existing) == super::model::Seed::Computed {
                                        super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                                            existing.span,
                                            None,
                                            "cattr_accessor",
                                            format!(
                                                "`{}` is seeded by `{}`'s `included do` block and again later in the class body with a default this cannot evaluate, so whether it replaces the seed cannot be established here",
                                                name.as_str(),
                                                id.0.as_str(),
                                            ),
                                        ));
                                    }
                                    false
                                }
                                _ => {
                                    super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                                        seed_at.unwrap_or_else(crate::span::Span::synthetic),
                                        None,
                                        "cattr_accessor",
                                        format!(
                                            "`{}` is seeded both by the class body and by `{}`'s `included do` block, and which declaration runs last cannot be established here",
                                            name.as_str(),
                                            id.0.as_str(),
                                        ),
                                    ));
                                    false
                                }
                            }
                        }
                    };
                    // A default this cannot evaluate might be nil, leaving
                    // the earlier seed in place — so where it would replace
                    // a non-nil one, the overlap is refused rather than
                    // guessed. Over no seed, or a `nil` one, it stands
                    // whatever it evaluates to.
                    if stored
                        && existing.is_some_and(|e| !matches!(super::model::Seed::of(e), super::model::Seed::Absent | super::model::Seed::Nil))
                        && matches!(seed, super::model::Seed::Computed)
                    {
                        super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                            seed_at.unwrap_or_else(crate::span::Span::synthetic),
                            None,
                            "cattr_accessor",
                            format!(
                                "`{}` is seeded both by the class body and by `{}`'s `included do` block with a default this cannot evaluate, so whether it replaces the seed cannot be established here",
                                name.as_str(),
                                id.0.as_str(),
                            ),
                        ));
                        continue;
                    }
                    // Only a seed that holds: one the model's own later
                    // declaration overrode must not let the next concern's
                    // seed replace that declaration.
                    if stored {
                        let mut value = value.clone();
                        qualify_seed_constants(&mut value, id.0.as_str(), &defined);
                        model.class_attr_defaults.insert(name.clone(), value);
                        if !matches!(seed, super::model::Seed::Absent) {
                            concern_seeded.insert(name.clone());
                        }
                    }
                }
            }
            let items: Vec<ModelBodyItem> = fresh
                .iter()
                .flat_map(|id| {
                    // The module's unconditional items with the guarded
                    // ones that admit this model, in source order (a
                    // callback's place in the chain is its order). A
                    // prepended block's items carry no guard: the
                    // collector refuses those instead.
                    let plain: &[ModelBodyItem] = if prepended {
                        app.concern_prepended_items.get(id).map_or(&[], Vec::as_slice)
                    } else {
                        app.concern_model_items.get(id).map_or(&[], Vec::as_slice)
                    };
                    // A module's guards were asked in its `included do`,
                    // which a prepender never runs: it is the includers'
                    // question, so a prepended block's items carry none.
                    let guarded: &[crate::app::ConcernGuardedItem] = if prepended {
                        &[]
                    } else {
                        app.concern_guarded_items.get(id).map_or(&[], Vec::as_slice)
                    };
                    let includer = model_name.0.as_str();
                    let mut ordered: Vec<&ModelBodyItem> = Vec::new();
                    for i in 0..=plain.len() {
                        for g in guarded {
                            let here = if i == plain.len() { g.at >= i } else { g.at == i };
                            // Not admitted where the module's question goes unanswered: neither branch is known to run.
                            let admitted = match &g.guard.asked {
                                Some((module, method)) => super::gem_hooks::includer_answer(&facts, module, method, includer).is_some_and(|answer| answer != g.guard.negate),
                                None => g.guard.admits(includer),
                            };
                            if here && admitted {
                                ordered.push(&g.item);
                            }
                        }
                        if let Some(item) = plain.get(i) {
                            ordered.push(item);
                        }
                    }
                    ordered.into_iter().map(|item| {
                        let mut item = rehome_default_fk(item, id, &model_name);
                        if let ModelBodyItem::Unknown { expr, .. } = &mut item {
                            qualify_carried_constants(expr, id.0.as_str(), &defined);
                            if let Some(consts) = literals.get(id) {
                                inline_concern_literals(expr, consts);
                            }
                        }
                        item
                    }).collect::<Vec<_>>()
                })
                .collect();
            if items.is_empty() {
                i += 1;
                continue;
            }
            model.body.splice(i + 1..i + 1, items);
            i += 1;
        }
    }
}

/// The modules declared `extend ActiveSupport::Concern`: what Rails'
/// `append_features` / `prepend_features` treat as a Concern.
fn concern_modules(carriers: &[ConcernClassMethodSpans]) -> crate::det::HashSet<&str> {
    carriers.iter().filter(|c| !c.concern_extensions.is_empty()).map(|c| c.owner.0.as_str()).collect()
}

/// Each ActiveSupport::Concern's includes that are Concerns too: Ruby
/// defers them to the Concern's includer (concern.rb's `@_dependencies`),
/// resolved from the Concern's namespace outward.
fn concern_dependencies(
    app: &App,
    carriers: &[ConcernClassMethodSpans],
) -> crate::det::HashMap<crate::ident::ClassId, Vec<crate::ident::ClassId>> {
    let concerns = concern_modules(carriers);
    let mut out: crate::det::HashMap<crate::ident::ClassId, Vec<crate::ident::ClassId>> = Default::default();
    for lc in app.library_classes.iter().filter(|lc| lc.is_module && concerns.contains(lc.name.0.as_str())) {
        for include in &lc.includes {
            let written = include.0.as_str();
            let found = match written.strip_prefix("::") {
                Some(top) => concerns.contains(top).then(|| top.to_string()),
                None => {
                    let mut scope = Some(lc.name.0.as_str());
                    let mut found = None;
                    while let Some(prefix) = scope {
                        let candidate = format!("{prefix}::{written}");
                        if concerns.contains(candidate.as_str()) {
                            found = Some(candidate);
                            break;
                        }
                        scope = prefix.rsplit_once("::").map(|(prefix, _)| prefix);
                    }
                    found.or_else(|| concerns.contains(written).then(|| written.to_string()))
                }
            };
            let Some(found) = found.map(|name| crate::ident::ClassId(crate::ident::Symbol::from(name))) else { continue };
            let deps = out.entry(lc.name.clone()).or_default();
            if found != lc.name && !deps.contains(&found) {
                deps.push(found);
            }
        }
    }
    out
}

/// `id` after its dependencies, each after its own.
fn with_dependencies(
    id: &crate::ident::ClassId,
    dependencies: &crate::det::HashMap<crate::ident::ClassId, Vec<crate::ident::ClassId>>,
    seen: &mut Vec<crate::ident::ClassId>,
) -> Vec<crate::ident::ClassId> {
    if seen.contains(id) {
        return Vec::new();
    }
    seen.push(id.clone());
    let mut out: Vec<crate::ident::ClassId> =
        dependencies.get(id).into_iter().flatten().flat_map(|dep| with_dependencies(dep, dependencies, seen)).collect();
    out.push(id.clone());
    out
}

/// An enclosing module's constant keeps its lexical meaning after splicing.
/// The concern's own constants remain reachable through model ancestry.
/// A macro call carried out of a concern's `included do` block reads a
/// constant the concern itself defines (`generates_token_for :transfer,
/// expires_in: TRANSFER_LINK_EXPIRY_DURATION`, with `TRANSFER_LINK_
/// EXPIRY_DURATION = 4.hours` in campfire's `User::Transferable`). The
/// block runs in the includer, but lexically inside the concern, so
/// Rails reads the concern's constant once, as the class loads. When the
/// value is a literal count or duration, the call's argument becomes that
/// literal: the same value at the same moment, and one a macro that folds
/// its option at compile time (`lower::generates_token_for`'s
/// `expires_in:`) can read. Only the call's arguments, never a block it
/// takes, and only a bare reference to the concern's own constant.
fn inline_concern_literals(
    expr: &mut crate::expr::Expr,
    consts: &[(crate::ident::Symbol, crate::expr::Expr)],
) {
    use crate::expr::ExprNode;
    fn inline(arg: &mut crate::expr::Expr, consts: &[(crate::ident::Symbol, crate::expr::Expr)]) {
        match &mut *arg.node {
            ExprNode::Const { path } if path.len() == 1 => {
                if let Some((_, value)) = consts.iter().find(|(name, _)| name == &path[0]) {
                    let span = arg.span;
                    *arg = value.clone();
                    arg.span = span;
                }
            }
            ExprNode::Hash { entries, .. } => {
                for (_, value) in entries.iter_mut() {
                    inline(value, consts);
                }
            }
            _ => {}
        }
    }
    if let ExprNode::Send { recv: None, args, .. } = &mut *expr.node {
        for arg in args.iter_mut() {
            inline(arg, consts);
        }
    }
}

/// A concern's `cattr_*` seed read in the includer, where it is written
/// as the class variable's initializer: a constant keeps the lexical
/// meaning it had in the `included do` block, the concern's own first
/// (`LIMIT` is `Capped::LIMIT` even where the includer defines one),
/// then the concern's enclosing modules.
fn qualify_seed_constants(
    expr: &mut crate::expr::Expr,
    concern: &str,
    defined: &crate::det::HashSet<String>,
) {
    use crate::expr::ExprNode;
    if let ExprNode::Const { path } = &mut *expr.node {
        if path.first().is_some_and(|first| !first.as_str().is_empty()) {
            let written = path.iter().map(|part| part.as_str()).collect::<Vec<_>>().join("::");
            if defined.contains(&format!("{concern}::{written}")) {
                let mut qualified: Vec<Symbol> = concern.split("::").map(Symbol::from).collect();
                qualified.append(path);
                *path = qualified;
                return;
            }
        }
        qualify_carried_constants(expr, concern, defined);
        return;
    }
    expr.node.for_each_child_mut(&mut |child| qualify_seed_constants(child, concern, defined));
}

pub(super) fn qualify_carried_constants(
    expr: &mut crate::expr::Expr,
    concern: &str,
    defined: &crate::det::HashSet<String>,
) {
    use crate::expr::ExprNode;
    let Some((enclosing, _)) = concern.rsplit_once("::") else { return };
    if let ExprNode::Const { path } = &mut *expr.node {
        if path.first().is_some_and(|first| !first.as_str().is_empty()) {
            let written = path.iter().map(|part| part.as_str()).collect::<Vec<_>>().join("::");
            let mut scope = Some(enclosing);
            while let Some(owner) = scope {
                if defined.contains(&format!("{owner}::{written}")) {
                    let mut qualified: Vec<Symbol> = owner.split("::").map(Symbol::from).collect();
                    qualified.append(path);
                    *path = qualified;
                    break;
                }
                scope = owner.rsplit_once("::").map(|(scope, _)| scope);
            }
        }
        return;
    }
    expr.node.for_each_child_mut(&mut |child| qualify_carried_constants(child, concern, defined));
}

/// The concern an `include` arg written inside `owner` names. A rooted
/// `::Blog::Concerns::X` (a leading empty segment) names the top-level
/// `Blog::Concerns::X`, with no lexical lookup. A relative `Concerns::X`
/// resolves from the owner's namespace outward (`Blog::Post::Concerns::X`,
/// then `Blog::Concerns::X`), innermost first, falling back to the path as
/// written. Keyed by the written path, a rooted include matched no
/// concern and its `included do` block vanished from the includer.
pub(crate) fn concern_named<V>(
    owner: &str,
    path: &[crate::ident::Symbol],
    concerns: &crate::det::HashMap<crate::ident::ClassId, V>,
) -> crate::ident::ClassId {
    let written = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
    if let Some(top) = written.strip_prefix("::") {
        return crate::ident::ClassId(crate::ident::Symbol::from(top));
    }
    let mut scope = Some(owner);
    while let Some(prefix) = scope {
        let id = crate::ident::ClassId(crate::ident::Symbol::from(format!("{prefix}::{written}")));
        if concerns.contains_key(&id) {
            return id;
        }
        scope = prefix.rsplit_once("::").map(|(prefix, _)| prefix);
    }
    crate::ident::ClassId(crate::ident::Symbol::from(written))
}

/// An owner-derived FOREIGN KEY, recomputed for the model the
/// association is being spliced into.
///
/// `has_one :webhook` inside `User::Bot`'s `included do` defaults its
/// key from the declaring scope — and the declaring scope at ingest is
/// the CONCERN, so the key came out `user::bot_id`. Rails derives it
/// from the class the association ends up on, which is the includer:
/// `user_id`. The emitted query said `WHERE webhooks.user::bot_id = 5`
/// and sqlite answered "unrecognized token".
///
/// Only a DEFAULTED key is moved. An explicit `foreign_key:` is left
/// exactly as written, even when its name matches the concern-derived
/// default (`foreign_key: :remarkable_id` inside `Remarkable`). With
/// `as:`, the key belongs to the polymorphic interface, even when its
/// name matches too (`as: :notifiable` inside `Notifiable`).
/// `belongs_to` is untouched — its key derives from the TARGET, which
/// the splice does not change.
fn rehome_default_fk(
    item: &crate::dialect::ModelBodyItem,
    concern: &crate::ident::ClassId,
    model: &crate::ident::ClassId,
) -> crate::dialect::ModelBodyItem {
    use crate::dialect::{Association, ModelBodyItem};
    let mut out = item.clone();
    let ModelBodyItem::Association { assoc, .. } = &mut out else { return out };
    let concern_default =
        crate::ident::Symbol::from(format!("{}_id", crate::naming::snake_case(crate::naming::demodulize(concern.0.as_str()))));
    let model_default =
        crate::ident::Symbol::from(format!("{}_id", crate::naming::snake_case(crate::naming::demodulize(model.0.as_str()))));
    match assoc {
        Association::HasMany { foreign_key, foreign_key_explicit: false, as_interface: None, .. }
        | Association::HasOne { foreign_key, foreign_key_explicit: false, as_interface: None, .. } => {
            if *foreign_key == concern_default {
                *foreign_key = model_default;
            }
        }
        // `belongs_to`'s key derives from the TARGET, which the splice
        // does not change.
        _ => {}
    }
    out
}

/// Canonical carrier definitions and lexical constants. Reopenings replace
/// only the same method; a same-named module singleton is not a carrier.
/// Both receiver-identity splicing and finite configuration use this table.
pub(super) fn concern_class_method_catalog(
    classes: &[LibraryClass],
    carriers: &[ConcernClassMethodSpans],
) -> HashMap<crate::ident::ClassId, (Vec<crate::dialect::MethodDef>, crate::det::HashSet<Symbol>)> {
    use crate::det::HashSet;
    let mut carried: HashMap<&crate::ident::ClassId, HashSet<&crate::span::Span>> = HashMap::default();
    for carrier in carriers {
        carried.entry(&carrier.owner).or_default().extend(&carrier.methods);
    }
    let mut class_side: HashMap<_, (Vec<crate::dialect::MethodDef>, HashSet<Symbol>)> = HashMap::default();
    for lc in classes {
        let Some(spans) = carried.get(&lc.name) else { continue };
        let (methods, consts) = class_side.entry(lc.name.clone()).or_default();
        consts.extend(lc.constants.iter().map(|(n, _)| n.clone()));
        for method in lc.methods.iter()
            .filter(|m| m.receiver == MethodReceiver::Class && spans.contains(&m.name_span))
        {
            if let Some(prior) = methods.iter_mut().find(|m| m.name == method.name) {
                *prior = method.clone();
            } else {
                methods.push(method.clone());
            }
        }
    }
    class_side
}

/// A concern's class method as its includer's: the concern's bare
/// constants are spelled so they still name its own.
pub(super) fn concern_class_method_copy(
    method: &crate::dialect::MethodDef,
    concern: &crate::ident::ClassId,
    consts: &crate::det::HashSet<Symbol>,
) -> crate::dialect::MethodDef {
    let mut copy = method.clone();
    if !consts.is_empty() {
        qualify_lexical_consts(&mut copy.body, concern, consts);
        for param in &mut copy.params {
            if let Some(default) = &mut param.default {
                qualify_lexical_consts(default, concern, consts);
            }
        }
    }
    copy
}

/// Copy a concern's CLASS-side methods onto every model or library class
/// that includes it, before analysis so receiver-relative bodies are
/// typed against each concrete includer.
///
/// `include` never carries them. A concern writes its class side as
/// `class_methods do` / `module ClassMethods`, both of which
/// `ingest_library_classes` flattens into the module as `def self.…` —
/// and Ruby's `include` brings instance methods across, never singleton
/// ones (`C.respond_to?(:x)` is false; verified). Rails only gets away
/// with it because ActiveSupport::Concern's `append_features` runs
/// `base.extend ClassMethods`, and the emitted modules have no Concern.
///
/// So `Message.create_with_attachment!` — campfire's entire message
/// POST — resolved in analyze (the registry fold already copies the
/// class side onto includers) and NoMethodError'd at runtime. Analyze
/// agreeing with Rails while the emit disagreed is what kept it hidden.
///
/// COPY rather than emit `extend Message::Attachment::ClassMethods`:
/// the same call the model side already made for `included do` items and
/// the controller side made for filters, and for the same reason — a
/// mixin is a Ruby-family-only mechanism, and this lands once in the IR
/// for all thirteen targets.
///
/// Precedence follows Ruby's ancestor order for the LIST form campfire
/// writes (`include Attachment, Broadcasts, Mentionee`), where
/// `Module#include` inserts left to right so the EARLIER argument wins;
/// the model's own definition beats every concern. Transitive, so a
/// concern that includes another concern contributes both. Ruby's
/// `prepend_features` puts a PREPENDED concern's carrier ahead of the
/// class's own instead (`singleton_class.prepend`), which a copy cannot
/// express: a name both define is refused there, by the caller below.
///
/// The module keeps its copy: it still emits as a real file, and the
/// copy is unreachable there rather than wrong (nothing calls
/// `Message::Attachment.create_with_attachment!`). Removing it would
/// mean rewriting library-class emit for no behavioural gain.
/// A Concern's `class_methods do include M end` (discourse's `Service::Base`, whose `StepsHelpers` are the DSL every
/// service calls in its body): M's instance methods become the Concern's class methods, carried onto each includer
/// as its `class_methods` defs are. A def of the same name in the block wins, as ClassMethods' own does over M's. A
/// module the program does not define stays the call it was, reported.
fn class_methods_includes(app: &mut App, carriers: &mut Vec<ConcernClassMethodSpans>) {
    use crate::dialect::MethodReceiver;
    use crate::expr::ExprNode;
    let modules: HashMap<String, Vec<crate::dialect::MethodDef>> = app
        .library_classes
        .iter()
        .filter(|c| c.is_module)
        .fold(HashMap::default(), |mut acc, c| {
            acc.entry(c.name.0.as_str().to_string())
                .or_insert_with(Vec::new)
                .extend(c.methods.iter().filter(|m| m.receiver == MethodReceiver::Instance).cloned());
            acc
        });
    for lc in app.library_classes.iter_mut().filter(|c| c.is_module) {
        let mut kept = Vec::new();
        for call in std::mem::take(&mut lc.unknown_calls) {
            let ExprNode::Send { args, .. } = &*call.node else { kept.push(call); continue };
            if call.decisions & crate::expr::CLASS_METHODS_INCLUDE == 0 {
                kept.push(call);
                continue;
            }
            // Lexically, innermost first: `M` in `module A::B` is `A::B::M`, then `A::M`, then `M`.
            let resolved: Option<Vec<String>> = args
                .iter()
                .map(|arg| {
                    let ExprNode::Const { path } = &*arg.node else { return None };
                    let written = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
                    if path.first().is_some_and(|s| s.as_str().is_empty()) {
                        return modules.contains_key(&written).then_some(written);
                    }
                    let scope: Vec<&str> = lc.name.0.as_str().split("::").collect();
                    (0..=scope.len()).rev().map(|n| scope[..n].iter().copied().chain(std::iter::once(written.as_str())).collect::<Vec<_>>().join("::")).find(|c| modules.contains_key(c))
                })
                .collect();
            let Some(resolved) = resolved else {
                super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                    call.span,
                    None,
                    "class_methods include",
                    "an `include` in `class_methods do` of a module this program does not define is not modeled; its methods are not the includer's class methods".to_string(),
                ));
                continue;
            };
            let carrier_index = match carriers.iter().position(|c| c.owner == lc.name) {
                Some(i) => i,
                None => {
                    carriers.push(ConcernClassMethodSpans {
                        owner: lc.name.clone(),
                        methods: Vec::new(),
                        bridges: Vec::new(),
                        has_nested_carrier: false,
                        concern_extensions: Vec::new(),
                        concern_calls: Vec::new(),
                        has_other_extensions: false,
                        own_singleton: Vec::new(),
                    });
                    carriers.len() - 1
                }
            };
            // Ruby's last include is searched first: a later module's method of a name wins over an earlier's.
            for module in resolved.iter().rev() {
                for method in &modules[module] {
                    if lc.methods.iter().any(|m| m.receiver == MethodReceiver::Class && m.name == method.name) {
                        continue;
                    }
                    let mut copy = method.clone();
                    copy.receiver = MethodReceiver::Class;
                    carriers[carrier_index].methods.push(copy.name_span);
                    lc.methods.push(copy);
                }
            }
        }
        lc.unknown_calls = kept;
    }
}

fn splice_concern_class_methods_into_includers(
    app: &mut App,
    carriers: &[ConcernClassMethodSpans],
) {
    use crate::dialect::ModelBodyItem;
    use crate::ident::{ClassId, Symbol};
    use crate::det::{HashMap, HashSet};

    let nested_carriers: HashSet<&ClassId> = carriers.iter()
        .filter(|c| c.has_nested_carrier).map(|c| &c.owner).collect();
    let mut bridges: HashMap<&ClassId, HashSet<&crate::span::Span>> = HashMap::default();
    for carrier in carriers {
        if nested_carriers.contains(&carrier.owner) {
            bridges.entry(&carrier.owner).or_default().extend(&carrier.bridges);
        }
    }
    let class_side = concern_class_method_catalog(&app.library_classes, carriers);
    let mut module_includes: HashMap<ClassId, Vec<ClassId>> = HashMap::default();
    for lc in &app.library_classes {
        module_includes.entry(lc.name.clone()).or_default().extend(lc.includes.clone());
    }
    if class_side.is_empty() {
        return;
    }

    // A complete bridge may precede or follow the actual carrier in a
    // different reopening. Remove only those exact defs, and only after
    // finding registered carrier methods that this splice will copy.
    for lc in &mut app.library_classes {
        if class_side.get(&lc.name).is_some_and(|(methods, _)| !methods.is_empty()) {
            if let Some(spans) = bridges.get(&lc.name) {
                lc.methods.retain(|m| !spans.contains(&m.name_span));
            }
        }
    }

    let copies = |mut queue: Vec<ClassId>, mut taken: HashSet<Symbol>| {
        // Transitive closure of the includer's includes, in ancestor order.
        let mut order: Vec<ClassId> = Vec::new();
        let mut seen: HashSet<ClassId> = HashSet::default();
        while !queue.is_empty() {
            let id = queue.remove(0);
            if !seen.insert(id.clone()) {
                continue;
            }
            order.push(id.clone());
            if let Some(nested) = module_includes.get(&id) {
                queue.extend(nested.iter().cloned());
            }
        }
        let mut added = Vec::new();
        let mut provenance: HashMap<Symbol, ClassId> = HashMap::default();
        for concern in &order {
            let Some((methods, consts)) = class_side.get(concern) else { continue };
            for m in methods {
                if !taken.insert(m.name.clone()) {
                    continue;
                }
                provenance.insert(m.name.clone(), concern.clone());
                added.push(concern_class_method_copy(m, concern, consts));
            }
        }
        (added, provenance)
    };

    let mut spliced: HashMap<ClassId, HashMap<Symbol, ClassId>> = HashMap::default();
    for model in &mut app.models {
        let taken: HashSet<Symbol> = model.methods()
            .filter(|m| m.receiver == MethodReceiver::Class)
            .map(|m| m.name.clone())
            .collect();
        // A prepended concern's `class_methods do` land on the class too:
        // Rails' `prepend_features` runs `base.singleton_class.prepend
        // const_get(:ClassMethods)`, which puts them AHEAD of the class's
        // own `def self.x`, where an included concern's sit behind it. A
        // copy appended to the body answers after the class's own, so a
        // name both define is refused rather than copied with the wrong
        // precedence.
        for id in crate::analyze::model_prepends(model) {
            let Some((methods, _)) = class_side.get(&id) else { continue };
            for m in methods.iter().filter(|m| taken.contains(&m.name)) {
                super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                    m.name_span,
                    None,
                    "prepend",
                    format!(
                        "`{}` from prepended concern `{}` is not carried: the class defines it too, and Rails' `singleton_class.prepend` puts the concern's ahead of it",
                        m.name.as_str(),
                        id.0.as_str(),
                    ),
                ));
            }
        }
        let (added, provenance) = copies(crate::analyze::model_mixins(model), taken);
        model.body.extend(added.into_iter().map(|method| ModelBodyItem::Method {
            method,
            leading_comments: Vec::new(),
            leading_blank_line: true,
        }));
        if !provenance.is_empty() {
            spliced.insert(model.name.clone(), provenance);
        }
    }
    for lc in &mut app.library_classes {
        if lc.is_module {
            continue;
        }
        let taken = lc.methods.iter()
            .filter(|m| m.receiver == MethodReceiver::Class)
            .map(|m| m.name.clone())
            .collect();
        let (added, provenance) = copies(lc.includes.clone(), taken);
        lc.methods.extend(added);
        if !provenance.is_empty() {
            spliced.insert(lc.name.clone(), provenance);
        }
    }
    app.concern_spliced_class_methods = spliced;
}

/// A routed action with a template and no method behind it gets the
/// empty method Rails behaves as if it had.
///
/// `before_action :set_api_token, only: %i[show edit]` with only `edit`
/// written out still serves `api_tokens/show.html.erb`: the router
/// dispatches `show`, the filters run, and the implicit render finds the
/// template. Nothing downstream keys on a template, though — the view's
/// ivar seed, the filter chain and every emitter's dispatch table are
/// built from the controller's actions — so the template was fed by
/// nothing (`@api_token has no known type` at each read) and the emitted
/// app had no `show` to route to. Writing the method here answers all of
/// them at once, the same way an author adding `def show; end` would.
///
/// All three must hold: a route names `controller#action`, a template
/// exists for it, and neither the controller nor an ancestor defines it.
/// A template no route reaches stays the unreachable file it is.
fn synthesize_template_only_actions(app: &mut App) {
    use crate::dialect::{Action, ControllerBodyItem, RenderTarget};
    use std::collections::BTreeSet;
    use crate::det::HashSet;

    let view_names: HashSet<&str> = app.views.iter().map(|v| v.name.as_str()).collect();
    let has_template = |prefix: &str, action: &str| {
        let name = format!("{prefix}/{action}");
        let variant = format!("{name}.");
        view_names.iter().any(|v| *v == name || v.starts_with(&variant))
    };
    let defines = |controller: &crate::dialect::Controller, action: &Symbol| {
        // The controller itself, then its ancestors within the app.
        let mut current = Some(controller);
        let mut depth = 0;
        while let Some(c) = current {
            if c.actions().any(|a| &a.name == action) {
                return true;
            }
            depth += 1;
            if depth > 32 {
                break;
            }
            current = c.parent.as_ref().and_then(|p| app.controllers.iter().find(|o| &o.name == p));
        }
        false
    };

    let mut missing: BTreeSet<(crate::ident::ClassId, Symbol)> = BTreeSet::new();
    for route in crate::lower::routes::flatten_routes_reachable(app) {
        let Some(controller) = app.controllers.iter().find(|c| c.name == route.controller) else {
            continue;
        };
        let prefix = crate::analyze::controller_view_prefix(&controller.name);
        if has_template(&prefix, route.action.as_str()) && !defines(controller, &route.action) {
            missing.insert((route.controller.clone(), route.action.clone()));
        }
    }

    for (controller, action) in missing {
        let Ok(mut methods) =
            crate::runtime_src::parse_methods(&format!("def {}\nend\n", action.as_str()))
        else {
            continue;
        };
        let Some(method) = methods.pop() else { continue };
        let Some(controller) = app.controllers.iter_mut().find(|c| c.name == controller) else {
            continue;
        };
        let item = ControllerBodyItem::Action {
            action: Action {
                name: action,
                params: crate::ty::Row::default(),
                opt_params: Vec::new(),
                kw_params: Vec::new(),
                kwrest_param: None,
                block_param: None,
                rest_param: None,
                anonymous_formal: None,
                name_span: crate::span::Span::synthetic(),
                body: method.body,
                renders: RenderTarget::Inferred,
                effects: crate::effect::EffectSet::pure(),
            },
            leading_comments: Vec::new(),
            leading_blank_line: true,
        };
        // Ahead of `private`: an action the router can reach is public.
        let at = controller
            .body
            .iter()
            .position(|item| matches!(item, ControllerBodyItem::PrivateMarker { .. }))
            .unwrap_or(controller.body.len());
        controller.body.insert(at, item);
    }
}

/// Splice a controller concern's surface into every controller that
/// includes it: the `included do` filters join the filter chain, and the
/// module's instance methods become private methods of the controller.
///
/// Rails does this with `include` at class-definition time. Nothing in
/// the emitted trees can: the ruby-family targets would need Ruby's own
/// mixin semantics (which strict targets have no equivalent for), and
/// the filter chain is built at LOWERING time from `Controller::filters`
/// — a concern's filters were invisible to it. campfire's
/// ApplicationController is nothing BUT
/// `include AllowBrowser, Authentication, …`, so it emitted as an empty
/// class: no `before_action :require_authentication`, no
/// `restore_authentication` to call, every action running
/// unauthenticated.
///
/// Splicing (rather than emitting `include`) is the same choice the
/// model side already made, and for the same reason: it lands once, in
/// the IR, for all thirteen targets.
///
/// Closes transitively — `Authentication` includes `SessionLookup`, and
/// `find_session_by_cookie` has to arrive with it. A name the controller
/// (or an earlier concern) already defines wins, matching Ruby's
/// ancestor order.
///
/// A copied body carries its module's lexical scope with it, so a bare
/// constant reference is qualified on the way in: lobsters'
/// `IntervalHelper#time_interval` reads `TIME_INTERVALS`, which under
/// Ruby resolves against the module the `def` was written in and, once
/// spliced, resolves against the CONTROLLER — `uninitialized constant
/// HomeController::TIME_INTERVALS`, ten of the twenty-six benchmark
/// routes. The constant stays where it was defined (the module still
/// emits) and the reference becomes `IntervalHelper::TIME_INTERVALS`,
/// which is what Ruby's lexical lookup means and what every strict
/// target can resolve.
/// A `sig { abstract… }` method is a declaration: its `def` is an empty stub
/// and the includer supplies the real one. Spliced into the includer, the
/// stub answered `nil` ahead of the implementation the includer inherits
/// (a concern declaring `abstract.returns(ActionController::Parameters)
/// def params; end` made every includer's `params` nil). The sig stays in
/// `rbs_signatures` as the module's declaration; only the empty body goes.
fn drop_abstract_stubs(
    app: &mut App,
    abstracts: &HashMap<crate::ident::ClassId, crate::det::HashSet<crate::ident::Symbol>>,
) {
    for lc in &mut app.library_classes {
        let Some(names) = abstracts.get(&lc.name) else { continue };
        lc.methods.retain(|m| {
            !(matches!(m.receiver, crate::dialect::MethodReceiver::Instance)
                && names.contains(&m.name)
                && is_empty_body(&m.body))
        });
    }
}

fn is_empty_body(body: &crate::expr::Expr) -> bool {
    match &*body.node {
        crate::expr::ExprNode::Seq { exprs } => exprs.is_empty(),
        crate::expr::ExprNode::Lit { value: crate::expr::Literal::Nil } => true,
        _ => false,
    }
}

/// A concern can include a module from its `included do` block:
///
/// ```text
/// module Authorization
///   extend ActiveSupport::Concern
///   included do
///     include ActionPolicy::Controller
///   end
/// end
/// ```
///
/// Rails runs that block on the controller, so the controller gets
/// `ActionPolicy::Controller` too, placed ahead of `Authorization` in
/// method lookup. Rewriting the controller's `include Authorization` to
/// `include ActionPolicy::Controller, Authorization` gives that order,
/// and also registers `Authorization`'s filters first, because a
/// multi-argument `include` runs its modules' hooks last argument first.
/// The method splice, the class-body macro expansion and the analyzer all
/// read include statements, so this one rewrite reaches all three.
///
/// Models get the same through `splice_concerns_into_models`.
fn carry_included_block_includes_into_controllers(app: &mut App) {
    use crate::dialect::{ControllerBodyItem, ModelBodyItem};
    use crate::expr::{Expr, ExprNode};
    use crate::ident::ClassId;

    // `concern_model_items` holds every concern's `included do`
    // statements, a controller concern's too.
    // One entry per `include` call, its arguments as written.
    let block_includes: HashMap<ClassId, Vec<Vec<Expr>>> = app
        .concern_model_items
        .iter()
        .filter_map(|(module, items)| {
            let calls: Vec<Vec<Expr>> = items
                .iter()
                .filter_map(|item| match item {
                    ModelBodyItem::Unknown { expr, .. } => Some(expr),
                    _ => None,
                })
                .filter_map(|expr| match &*expr.node {
                    ExprNode::Send { recv: None, method, args, block: None, .. } if method.as_str() == "include" => {
                        Some(args.iter().filter(|a| matches!(&*a.node, ExprNode::Const { .. })).cloned().collect())
                    }
                    _ => None,
                })
                .collect();
            (!calls.is_empty()).then(|| (module.clone(), calls))
        })
        .collect();
    if block_includes.is_empty() {
        return;
    }

    fn id_of(expr: &Expr) -> Option<ClassId> {
        match &*expr.node {
            ExprNode::Const { path } => Some(crate::analyze::mixin_path_id(path)),
            _ => None,
        }
    }

    // Ruby puts a later `include` call ahead of an earlier one, hence
    // `rev()` over the calls, but keeps one call's `include A, B` as
    // written, with `A` ahead. A module already on the controller is
    // skipped, which also ends an include cycle.
    fn ahead_of(
        module: &ClassId,
        block_includes: &HashMap<ClassId, Vec<Vec<Expr>>>,
        seen: &mut HashSet<ClassId>,
        out: &mut Vec<Expr>,
    ) {
        for call in block_includes.get(module).into_iter().flatten().rev() {
            for included in call {
                let Some(id) = id_of(included) else { continue };
                if !seen.insert(id.clone()) {
                    continue;
                }
                ahead_of(&id, block_includes, seen, out);
                out.push(included.clone());
            }
        }
    }

    for controller in &mut app.controllers {
        // Only what an earlier statement included: a module a hook
        // includes stays where the hook put it, and a later `include` of
        // it moves nothing.
        let mut seen: HashSet<ClassId> = HashSet::default();
        for item in &mut controller.body {
            let ControllerBodyItem::Unknown { expr, .. } = item else { continue };
            let ExprNode::Send { recv: None, method, args, .. } = &mut *expr.node else { continue };
            if method.as_str() != "include" {
                continue;
            }
            // `include B, C, Hooked` includes `Hooked` first, then `C`, then
            // `B`, so the arguments are walked last first: a module the
            // hook includes goes in ahead of `Hooked` before an explicit
            // argument left of it is seen. Each argument's piece is its
            // carried modules, then itself, and the pieces keep the
            // arguments' order. An explicit argument stays even when a hook
            // already included it (`include B, C, B, Hooked`), as Ruby moves
            // nothing for it (#2278).
            let mut pieces: Vec<Vec<Expr>> = Vec::with_capacity(args.len());
            for arg in std::mem::take(args).into_iter().rev() {
                let mut piece = Vec::new();
                if let Some(id) = id_of(&arg) {
                    seen.insert(id.clone());
                    ahead_of(&id, &block_includes, &mut seen, &mut piece);
                }
                piece.push(arg);
                pieces.push(piece);
            }
            *args = pieces.into_iter().rev().flatten().collect();
        }
    }
}

/// A concern's `to_param`, copied onto each model that includes it and
/// writes none of its own (#1897).
///
/// Rails fills a route helper's segment from the record's `to_param`, and
/// an app often writes it in a concern (`include Sluggable`). A def in the
/// concern's `included do` already reaches the model's body, with the
/// block's other items (`splice_concerns_into_models`); a method of the
/// module itself never did. Every model also gets a synthesized
/// `to_param` (`lower::model_to_library::markers::push_to_param_method`),
/// skipped only for a model whose body defines one. On the ruby target
/// that default sat in the class, ahead of the module in Ruby's lookup,
/// and answered `id.to_s`. The strict targets carry no module instance
/// methods, so it was the only `to_param` they had. The view and route
/// lowerings read the same model body to decide that a record fills its
/// segment with `to_param` rather than its id.
///
/// The copy lands once in the IR for every target, like
/// `splice_concern_class_methods_into_includers`, and takes its include
/// order: the first module of the includer's include closure that defines
/// `to_param` wins.
///
/// A module opened more than once (a source gem's, reopened by an
/// initializer) has the `to_param` of its openings read in load order
/// (`openings_gem_first`), as the controller splice reads a concern's
/// methods: a later definition replaces an earlier one, in the same
/// opening or a later one, as a reopen does in Ruby. One under a load-time
/// `if` is what `settle` makes of it: in an arm known to run it replaces as
/// any definition does, in one known not to it is left out, and when only
/// running the program answers the earlier definition stays. Its body
/// reads the constants of every opening of the module.
fn splice_concern_to_param_into_includers(app: &mut App) {
    use crate::det::{HashMap, HashSet};
    use crate::dialect::{MethodReceiver, ModelBodyItem};
    use crate::ident::{ClassId, Symbol};

    let name = Symbol::from("to_param");
    let mut defs: HashMap<ClassId, crate::dialect::MethodDef> = HashMap::default();
    let mut module_includes: HashMap<ClassId, Vec<ClassId>> = HashMap::default();
    // Every opening's constants: the body of one opening's `to_param` reads another's lexically.
    let mut module_consts: HashMap<ClassId, HashSet<Symbol>> = HashMap::default();
    let resolver = app.const_resolver.for_sources(&app.sources);
    let settler = super::settled_conditionals::Settler::of(app, &resolver);
    for lc in openings_gem_first(&app.library_classes, &app.sources) {
        module_includes.entry(lc.name.clone()).or_default().extend(lc.includes.iter().cloned());
        module_consts.entry(lc.name.clone()).or_default().extend(lc.constants.iter().map(|(n, _)| n.clone()));
        if !lc.is_module {
            continue;
        }
        // In source order, within an opening as across them: a later
        // definition replaces the one standing, unless it is known not to run.
        for m in lc.methods.iter().filter(|m| m.name == name && m.receiver == MethodReceiver::Instance) {
            match settler.defines(lc, m) {
                Some(true) => {
                    defs.insert(lc.name.clone(), m.clone());
                }
                None => {
                    defs.entry(lc.name.clone()).or_insert_with(|| m.clone());
                }
                Some(false) => {}
            }
        }
    }
    if defs.is_empty() {
        return;
    }
    for model in &mut app.models {
        if model.methods().any(|m| m.name == name && m.receiver == MethodReceiver::Instance) {
            continue;
        }
        let mut queue = crate::analyze::model_includes(model);
        let mut seen: HashSet<ClassId> = HashSet::default();
        let mut found = None;
        while !queue.is_empty() {
            let id = queue.remove(0);
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Some(def) = defs.get(&id) {
                found = Some((id, def));
                break;
            }
            if let Some(nested) = module_includes.get(&id) {
                queue.extend(nested.iter().cloned());
            }
        }
        let Some((concern, method)) = found else { continue };
        let mut method = method.clone();
        method.enclosing_class = Some(model.name.0.clone());
        if let Some(consts) = module_consts.get(&concern).filter(|c| !c.is_empty()) {
            qualify_lexical_consts(&mut method.body, &concern, consts);
        }
        model.body.push(ModelBodyItem::Method { method, leading_comments: Vec::new(), leading_blank_line: true });
    }
}

/// An opening's `include` statements, each the modules it names in the
/// order written: `include A, B` is one statement of two. The includes of
/// one statement share its span. An opening without a span per include
/// (one a lowering built) has each as a statement of its own.
pub(crate) fn include_statements(lc: &LibraryClass) -> Vec<Vec<crate::ident::ClassId>> {
    spanned_include_statements(lc).into_iter().map(|(_, group)| group).collect()
}

/// [`include_statements`], each with its span: a synthetic one where the
/// opening has no span per include.
fn spanned_include_statements(lc: &LibraryClass) -> Vec<(crate::span::Span, Vec<crate::ident::ClassId>)> {
    if lc.include_spans.len() != lc.includes.len() {
        return lc.includes.iter().map(|m| (crate::span::Span::synthetic(), vec![m.clone()])).collect();
    }
    // A record of the statements, where spans alone don't tell them apart (a `class_eval` loop's, #2278); out of step,
    // it's not read. In step with the spans but not with it, a mutation kept the one and not the other.
    let ids = (lc.include_statements.len() == lc.includes.len()).then_some(&lc.include_statements);
    debug_assert!(
        lc.include_statements.is_empty() || ids.is_some(),
        "{}: include_statements ({}) out of step with includes ({}) and include_spans",
        lc.name.0,
        lc.include_statements.len(),
        lc.includes.len()
    );
    let mut out: Vec<(crate::span::Span, Vec<crate::ident::ClassId>)> = Vec::new();
    let mut last_id = None;
    for (i, (module, span)) in lc.includes.iter().zip(&lc.include_spans).enumerate() {
        let id = ids.map(|ids| ids[i]);
        match out.last_mut() {
            Some((last, group)) if last == span && !span.is_synthetic() && id == last_id => group.push(module.clone()),
            _ => out.push((*span, vec![module.clone()])),
        }
        last_id = id;
    }
    out
}

/// Whether a controller's body item is a `prepend` statement.
fn is_prepend(item: &crate::dialect::ControllerBodyItem) -> bool {
    matches!(item, crate::dialect::ControllerBodyItem::Unknown { expr, .. }
        if matches!(&*expr.node, crate::expr::ExprNode::Send { method, .. } if method.as_str() == "prepend"))
}

/// Where an opening runs `extend ActiveSupport::Concern`, which the
/// ingest keeps as one of its unmodelled calls.
fn extends_active_support_concern(lc: &LibraryClass) -> Option<crate::span::Span> {
    lc.unknown_calls.iter().map(|call| call.span).zip(&lc.unknown_calls).find_map(|(span, call)| {
        let crate::expr::ExprNode::Send { recv, method, args, block: None, .. } = &*call.node else { return None };
        // `self.extend` is the same call.
        if !recv.as_ref().is_none_or(|r| matches!(&*r.node, crate::expr::ExprNode::SelfRef)) {
            return None;
        }
        (method.as_str() == "extend"
            && args.iter().any(|arg| {
                matches!(&*arg.node, crate::expr::ExprNode::Const { path }
                    if path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>() == ["ActiveSupport", "Concern"])
            }))
        .then_some(span)
    })
}

/// Ruby's ancestor order for the modules an includer reaches, nearest
/// first, from each module's `include` statements.
///
/// `include X` puts X and its ancestors directly above the includer. A
/// module of those already there stays where it is, and the ones after
/// it go below it (`[Plain, AB, B, A]` for `include B; include AB` with
/// `AB` including `A` and then `B`). A statement naming several modules
/// includes the last first, so `include A, B` keeps `A` ahead of `B`.
///
/// A module that extends `ActiveSupport::Concern` does not include the
/// concerns it names: it records them, and its includer includes them
/// first, then the concern itself, which it skips when already there
/// (`[Conc, AB, A, B]` for the same three as concerns). An `include`
/// that runs before the module extends `ActiveSupport::Concern` is an
/// ordinary one, whatever it names.
struct Ancestry<'a> {
    statements: &'a HashMap<crate::ident::ClassId, Vec<Vec<crate::ident::ClassId>>>,
    concerns: &'a crate::det::HashSet<crate::ident::ClassId>,
    /// Per module, the indexes of its statements that ran before it
    /// extended `ActiveSupport::Concern`.
    before_concern: &'a crate::det::HashSet<(crate::ident::ClassId, usize)>,
    /// Per module, its own ancestors below it and the concerns it defers
    /// to its includer: the same for every includer, so walked once.
    expanded: std::cell::RefCell<HashMap<crate::ident::ClassId, std::rc::Rc<Expanded>>>,
    /// The modules each walk is in the middle of. A cycle of includes is a
    /// load error in Ruby; a walk that meets one of its own stops there,
    /// however long a chain without one is.
    walking: std::cell::RefCell<crate::det::HashSet<(Walk, crate::ident::ClassId)>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Walk {
    Include,
    Hook,
}

impl Ancestry<'_> {
    /// Runs `body` unless `walk` is already in the middle of `module`.
    fn guarded<T>(&self, walk: Walk, module: &crate::ident::ClassId, body: impl FnOnce() -> T) -> Option<T> {
        if !self.walking.borrow_mut().insert((walk, module.clone())) {
            return None;
        }
        let out = body();
        self.walking.borrow_mut().remove(&(walk, module.clone()));
        Some(out)
    }
}

/// A module's ancestors below it, nearest first, and, for a concern, the
/// concerns its includer includes ahead of it.
struct Expanded {
    own: Vec<crate::ident::ClassId>,
    dependencies: Vec<crate::ident::ClassId>,
}

impl Ancestry<'_> {
    /// Below an includer whose include statements are `statements`, and
    /// whose superclass's chain already has `inherited`: Ruby leaves a
    /// module there where it is, and the includer's walk skips it.
    fn of_statements(
        &self,
        statements: &[Vec<crate::ident::ClassId>],
        inherited: &crate::det::HashSet<crate::ident::ClassId>,
    ) -> Vec<crate::ident::ClassId> {
        let mut chain = Vec::new();
        for statement in statements {
            for module in statement.iter().rev() {
                self.include(&mut chain, module, inherited);
            }
        }
        chain
    }

    /// The modules whose `included` hook runs on an includer whose include
    /// statements are `statements`, in the order the hooks run: the ones
    /// they name, each statement last argument first, and the concerns
    /// those defer to it, each concern's ahead of it in the order it
    /// recorded them. A concern a plain module includes runs its hook on
    /// that module. One the includer's chain already has runs none: one
    /// the superclass's chain has (`inherited`), or one an earlier
    /// statement put there, through a plain module too.
    fn hook_order(
        &self,
        statements: &[Vec<crate::ident::ClassId>],
        inherited: &crate::det::HashSet<crate::ident::ClassId>,
    ) -> Vec<crate::ident::ClassId> {
        // `chain`: the includer's ancestors so far, which `append_features` checks.
        fn visit(
            ancestry: &Ancestry<'_>,
            module: &crate::ident::ClassId,
            inherited: &crate::det::HashSet<crate::ident::ClassId>,
            chain: &mut Vec<crate::ident::ClassId>,
            out: &mut Vec<crate::ident::ClassId>,
        ) {
            if inherited.contains(module) || chain.contains(module) {
                return;
            }
            ancestry.guarded(Walk::Hook, module, || {
                for dependency in &ancestry.expanded(module).dependencies {
                    visit(ancestry, dependency, inherited, chain, out);
                }
                if !out.contains(module) {
                    out.push(module.clone());
                }
                ancestry.include(chain, module, inherited);
            });
        }
        let mut chain = Vec::new();
        let mut out = Vec::new();
        for statement in statements {
            for module in statement.iter().rev() {
                visit(self, module, inherited, &mut chain, &mut out);
            }
        }
        out
    }

    fn expanded(&self, module: &crate::ident::ClassId) -> std::rc::Rc<Expanded> {
        let cached = self.expanded.borrow().get(module).cloned();
        if let Some(done) = cached {
            return done;
        }
        let concern = self.concerns.contains(module);
        let none = crate::det::HashSet::default();
        let mut own = Vec::new();
        let mut dependencies = Vec::new();
        for (at, statement) in self.statements.get(module).into_iter().flatten().enumerate() {
            let deferred = concern && !self.before_concern.contains(&(module.clone(), at));
            for nested in statement.iter().rev() {
                if deferred && self.concerns.contains(nested) {
                    dependencies.push(nested.clone());
                } else {
                    self.include(&mut own, nested, &none);
                }
            }
        }
        let done = std::rc::Rc::new(Expanded { own, dependencies });
        self.expanded.borrow_mut().insert(module.clone(), done.clone());
        done
    }

    fn include(
        &self,
        chain: &mut Vec<crate::ident::ClassId>,
        module: &crate::ident::ClassId,
        inherited: &crate::det::HashSet<crate::ident::ClassId>,
    ) {
        // A concern its includer has already, through the superclass too,
        // adds nothing, its dependencies included.
        if self.concerns.contains(module) && (chain.contains(module) || inherited.contains(module)) {
            return;
        }
        let Some(expanded) = self.guarded(Walk::Include, module, || {
            let expanded = self.expanded(module);
            for dependency in &expanded.dependencies {
                self.include(chain, dependency, inherited);
            }
            expanded
        }) else {
            return;
        };
        let mut at = 0;
        for ancestor in std::iter::once(module).chain(expanded.own.iter()) {
            if inherited.contains(ancestor) {
                continue;
            }
            match chain.iter().position(|c| c == ancestor) {
                // The walk goes on below it, never back up: a module
                // found above the cursor leaves it where it is.
                Some(found) => at = at.max(found + 1),
                None => {
                    chain.insert(at, ancestor.clone());
                    at += 1;
                }
            }
        }
    }
}

/// `alias_method :to, :from` of two literal symbols: `(to, from)`.
fn alias_symbols(call: &crate::expr::Expr) -> Option<(Symbol, Symbol)> {
    let crate::expr::ExprNode::Send { method, args, .. } = &*call.node else { return None };
    let name = |arg: Option<&crate::expr::Expr>| match arg.map(|arg| &*arg.node) {
        Some(crate::expr::ExprNode::Lit { value: crate::expr::Literal::Sym { value } }) => Some(value.clone()),
        _ => None,
    };
    (method.as_str() == "alias_method" && args.len() == 2).then(|| Some((name(args.first())?, name(args.get(1))?))).flatten()
}

/// The statement of an `Unknown` controller body item.
fn item_expr(item: &crate::dialect::ControllerBodyItem) -> Option<&crate::expr::Expr> {
    match item {
        crate::dialect::ControllerBodyItem::Unknown { expr, .. } => Some(expr),
        _ => None,
    }
}

/// The methods an `attr_reader`, `attr_writer` or `attr_accessor` of literal symbols defines: `a` for a reader,
/// `a=` for a writer.
fn attr_names(call: &crate::expr::Expr) -> Vec<Symbol> {
    let crate::expr::ExprNode::Send { recv: None, method, args, .. } = &*call.node else { return Vec::new() };
    let (reader, writer) = match method.as_str() {
        "attr_reader" => (true, false),
        "attr_writer" => (false, true),
        "attr_accessor" => (true, true),
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    for arg in args {
        let crate::expr::ExprNode::Lit { value: crate::expr::Literal::Sym { value } } = &*arg.node else { continue };
        if reader {
            out.push(value.clone());
        }
        if writer {
            out.push(Symbol::from(format!("{}=", value.as_str())));
        }
    }
    out
}

/// An `attr_*` statement without the methods in `names` (`a` a reader, `a=` a writer): an accessor that loses one
/// keeps the other as `attr_reader` or `attr_writer`, and a statement left with nothing goes.
fn without_readers(item: crate::dialect::ControllerBodyItem, names: &[Symbol]) -> Vec<crate::dialect::ControllerBodyItem> {
    let crate::dialect::ControllerBodyItem::Unknown { expr, leading_comments, leading_blank_line } = item else { return vec![item] };
    let crate::expr::ExprNode::Send { method, args, .. } = &*expr.node else {
        return vec![crate::dialect::ControllerBodyItem::Unknown { expr, leading_comments, leading_blank_line }];
    };
    let (reader, writer) = match method.as_str() {
        "attr_reader" => (true, false),
        "attr_writer" => (false, true),
        _ => (true, true),
    };
    let (mut both, mut readers, mut writers) = (Vec::new(), Vec::new(), Vec::new());
    for arg in args {
        let crate::expr::ExprNode::Lit { value: crate::expr::Literal::Sym { value } } = &*arg.node else {
            both.push(arg.clone());
            continue;
        };
        let keep_reader = reader && !names.contains(value);
        let keep_writer = writer && !names.contains(&Symbol::from(format!("{}=", value.as_str())));
        match (keep_reader, keep_writer) {
            (true, true) => both.push(arg.clone()),
            (true, false) if writer => readers.push(arg.clone()),
            (false, true) if reader => writers.push(arg.clone()),
            (true, false) | (false, true) => both.push(arg.clone()),
            (false, false) => {}
        }
    }
    let with = |method: Option<&str>, args: Vec<crate::expr::Expr>| {
        let mut call = expr.clone();
        if let crate::expr::ExprNode::Send { method: m, args: a, .. } = &mut *call.node {
            if let Some(method) = method {
                *m = Symbol::from(method);
            }
            *a = args;
        }
        call
    };
    let mut out = Vec::new();
    let mut leading = Some((leading_comments, leading_blank_line));
    for (method, args) in [(None, both), (Some("attr_reader"), readers), (Some("attr_writer"), writers)] {
        if args.is_empty() {
            continue;
        }
        let (leading_comments, leading_blank_line) = leading.take().unwrap_or_default();
        out.push(crate::dialect::ControllerBodyItem::Unknown { expr: with(method, args), leading_comments, leading_blank_line });
    }
    out
}

/// A required positional after `*rest`: `Action` keeps `*rest` in its own slot, between the optionals and the
/// keywords, so such a parameter has no slot.
fn rest_then_required(method: &crate::dialect::MethodDef) -> bool {
    method
        .params
        .iter()
        .skip_while(|p| !(p.rest && !p.keyword && !p.forwarding))
        .skip(1)
        .any(|p| !p.keyword && !p.rest && !p.forwarding && !p.from_kwrest && !p.from_keyword)
}

/// `alias_method …`, which the controller splice carries only from a hook that ran on the controller (#2349).
fn is_alias_method(call: &crate::expr::Expr) -> bool {
    matches!(&*call.node, crate::expr::ExprNode::Send { recv: None, method, .. } if method.as_str() == "alias_method")
}

fn splice_concerns_into_controllers(app: &mut App, resolver: &crate::analyze::ConstResolver) {
    use crate::dialect::{Action, ControllerBodyItem, MethodReceiver, RenderTarget};
    use crate::ty::{Row, Ty};

    // Instance methods per concern module, the constants those bodies
    // resolve lexically, and the modules it includes. The methods are
    // borrowed, not copied: this indexes every library class, most of
    // which no controller includes, and a method that is spliced has
    // its body cloned below anyway.
    let mut module_methods: HashMap<crate::ident::ClassId, Vec<&crate::dialect::MethodDef>> =
        HashMap::default();
    let mut module_constants: HashMap<
        crate::ident::ClassId,
        crate::det::HashSet<crate::ident::Symbol>,
    > = HashMap::default();
    let mut module_includes: HashMap<crate::ident::ClassId, Vec<crate::ident::ClassId>> =
        HashMap::default();
    // An `included do … delegate … end` runs in the includer: its forwarders are the controller's (`controller_delegates`).
    // So does its `alias_method :to, :from` of two literal symbols (#2349): lowering copies the controller's `from`.
    // One block's calls keep their source order.
    let mut module_delegates: HashMap<crate::ident::ClassId, Vec<crate::expr::Expr>> = app
        .concern_model_items
        .iter()
        .map(|(module, items)| {
            let calls: Vec<crate::expr::Expr> = items
                .iter()
                .filter_map(|item| match item {
                    crate::dialect::ModelBodyItem::Unknown { expr, .. }
                        if matches!(&*expr.node, crate::expr::ExprNode::Send { recv: None, method, .. } if method.as_str() == "delegate") =>
                    {
                        Some(expr.clone())
                    }
                    _ => None,
                })
                .collect();
            (module.clone(), calls)
        })
        .filter(|(_, calls)| !calls.is_empty())
        .collect();
    for (module, aliases) in &app.concern_hook_aliases {
        let calls = module_delegates.entry(module.clone()).or_default();
        calls.extend(aliases.iter().cloned());
        calls.sort_by_key(|call| (call.span.file.0, call.span.start));
    }
    // A module opened more than once (a source gem's, reopened by the
    // app in `lib/` or an initializer) has every opening's methods, read
    // in load order: Bundler loads the gem before the app's code runs, so
    // a gem's opening comes first. A method a later opening defines again
    // replaces the earlier one, as a reopen does in Ruby; the splice below
    // takes the first of a name. One defined under a load-time `if` is
    // what `settle` makes of it, asked here before that pass runs: in an
    // arm known to run it replaces as any definition does, in one known
    // not to it is left out, and when only running the program answers
    // the earlier definition stays ahead of it.
    // Each module's `include` statements across its openings, in load
    // order, and the modules that extend `ActiveSupport::Concern`: what
    // `Ancestry` needs to put the modules in Ruby's ancestor order.
    let mut module_statements: HashMap<crate::ident::ClassId, Vec<Vec<crate::ident::ClassId>>> = HashMap::default();
    let mut concerns: crate::det::HashSet<crate::ident::ClassId> = crate::det::HashSet::default();
    let mut before_concern: crate::det::HashSet<(crate::ident::ClassId, usize)> = crate::det::HashSet::default();
    // The instance methods an `included do` defines, per module: the
    // includer's own, not its ancestor's. Kept apart from the module's own
    // methods, since an ordinary def of the same name in a later opening is
    // the module's and leaves the hook's standing on the includer (#2278).
    let mut hook_methods: HashMap<crate::ident::ClassId, Vec<&crate::dialect::MethodDef>> = HashMap::default();
    // Every def an `included do` makes, in order, including the ones a later def of the same name replaces: an
    // `alias_method` in the hook copies the def that stands at its line (#2613).
    let mut hook_def_history: HashMap<crate::ident::ClassId, Vec<&crate::dialect::MethodDef>> = HashMap::default();
    let settler = super::settled_conditionals::Settler::of(app, resolver);
    for lc in openings_gem_first(&app.library_classes, &app.sources) {
        let conditional = |m: &crate::dialect::MethodDef| settler.defines(lc, m).is_none();
        // `self.included do` is the same hook (#2278). `def self.x` in the
        // hook is the includer's class-side method: not an instance one.
        let in_hook = |m: &crate::dialect::MethodDef| super::library_concern_items::in_included_hook(lc, m);
        let instance: Vec<&crate::dialect::MethodDef> = lc
            .methods
            .iter()
            .filter(|m| matches!(m.receiver, MethodReceiver::Instance) && settler.defines(lc, m) != Some(false))
            .collect();
        // Within one opening, too, the last definition of a name is the
        // one Ruby keeps; an earlier one is replaced, not an ancestor a
        // `super` reaches. The hook's defs and the module's own are two
        // sets of definitions, each read this way.
        for hooked in [false, true] {
            let defs: Vec<&crate::dialect::MethodDef> = instance.iter().copied().filter(|m| in_hook(m) == hooked).collect();
            if hooked {
                hook_def_history.entry(lc.name.clone()).or_default().extend(defs.iter().copied());
            }
            let opened: Vec<&crate::dialect::MethodDef> = defs
                .iter()
                .enumerate()
                .filter(|&(at, m)| !defs[at + 1..].iter().any(|later| later.name == m.name && !conditional(later)))
                .map(|(_, m)| *m)
                .collect();
            let methods = if hooked { &mut hook_methods } else { &mut module_methods }.entry(lc.name.clone()).or_default();
            methods.retain(|m| !opened.iter().any(|o| o.name == m.name && !conditional(o)));
            methods.extend(opened);
        }
        module_constants.entry(lc.name.clone()).or_default().extend(lc.constants.iter().map(|(n, _)| n.clone()));
        module_includes.entry(lc.name.clone()).or_default().extend(lc.includes.iter().cloned());
        // An opening read while the module isn't a concern yet: its
        // statements ahead of its `extend ActiveSupport::Concern`, or all of
        // them without one, include as plain ones. A statement without a
        // span is taken to come after it.
        let extended = extends_active_support_concern(lc);
        let statements = module_statements.entry(lc.name.clone()).or_default();
        for (span, group) in spanned_include_statements(lc) {
            let ahead = extended.is_none_or(|at| span.file == at.file && span.start < at.start);
            if !concerns.contains(&lc.name) && !span.is_synthetic() && ahead {
                before_concern.insert((lc.name.clone(), statements.len()));
            }
            statements.push(group);
        }
        if extended.is_some() {
            concerns.insert(lc.name.clone());
        }
    }
    let filter_edges = filter_dependency_edges(app, &module_includes);
    let ancestry = Ancestry {
        statements: &module_statements,
        concerns: &concerns,
        before_concern: &before_concern,
        expanded: Default::default(),
        walking: Default::default(),
    };
    // A concern's `prepend_features` does nothing when the class has it
    // already, through its superclass too; a plain module is prepended again.
    let not_prepended_again = |groups: Vec<Vec<crate::ident::ClassId>>, inherited: &crate::det::HashSet<crate::ident::ClassId>| {
        groups
            .into_iter()
            .map(|group| group.into_iter().filter(|m| !(concerns.contains(m) && inherited.contains(m))).collect::<Vec<_>>())
            .filter(|group| !group.is_empty())
            .collect::<Vec<_>>()
    };
    // Each controller's statements across its openings, each with whether
    // it is a `prepend`, and its superclass, for the modules a child finds
    // in its superclass's chain.
    let mut controller_groups: HashMap<crate::ident::ClassId, Vec<(bool, Vec<crate::ident::ClassId>)>> = HashMap::default();
    let mut controller_parent: HashMap<crate::ident::ClassId, crate::ident::ClassId> = HashMap::default();
    for controller in &app.controllers {
        controller_groups
            .entry(controller.name.clone())
            .or_default()
            .extend(crate::analyze::controller_include_statements(controller).into_iter().map(|(at, group)| (is_prepend(&controller.body[at]), group)));
        if let Some(parent) = &controller.parent {
            controller_parent.entry(controller.name.clone()).or_insert_with(|| parent.clone());
        }
    }
    // A superclass that isn't a controller (a class in lib/) has its own
    // includes and superclass, from its openings.
    for lc in &app.library_classes {
        if let Some(parent) = &lc.parent {
            controller_parent.entry(lc.name.clone()).or_insert_with(|| parent.clone());
        }
    }
    // The modules of the superclass's chain, nearest first: each
    // superclass's own, without what the classes above it already have,
    // ahead of theirs. And of those, the ones a superclass that isn't a
    // controller has, whose hooks' forwarders no splice emits there.
    let inherited_of = |name: &crate::ident::ClassId| {
        let mut parents: Vec<&crate::ident::ClassId> = Vec::new();
        let mut parent = controller_parent.get(name);
        while let Some(p) = parent {
            if parents.contains(&p) {
                break;
            }
            parents.push(p);
            parent = controller_parent.get(p);
        }
        let mut above: crate::det::HashSet<crate::ident::ClassId> = crate::det::HashSet::default();
        let mut levels: Vec<Vec<crate::ident::ClassId>> = Vec::new();
        let mut library: crate::det::HashSet<crate::ident::ClassId> = crate::det::HashSet::default();
        for p in parents.into_iter().rev() {
            let groups = controller_groups.get(p);
            // A controller's prepends go ahead of it and its includes below:
            // `[M, P, N]` for `prepend M; include N`. A class in lib/ is
            // read from its includes only.
            let chain = match groups {
                Some(groups) => {
                    let of = |prepend: bool| groups.iter().filter(|(p, _)| *p == prepend).map(|(_, group)| group.clone()).collect::<Vec<_>>();
                    let mut chain = ancestry.of_statements(&not_prepended_again(of(true), &above), &crate::det::HashSet::default());
                    for module in ancestry.of_statements(&of(false), &above) {
                        if !chain.contains(&module) {
                            chain.push(module);
                        }
                    }
                    chain
                }
                None => ancestry.of_statements(module_statements.get(p).map(Vec::as_slice).unwrap_or(&[]), &above),
            };
            if groups.is_none() {
                library.extend(chain.iter().cloned());
            }
            above.extend(chain.iter().cloned());
            levels.push(chain);
        }
        (levels.into_iter().rev().flatten().collect::<Vec<_>>(), library)
    };

    // controller -> (spliced method -> the module it came from). Built
    // alongside the splice and stored on the App: the copy is typed
    // against the includer's ivar environment, which is the wrong
    // environment when the concern sits high in the chain, and the
    // seeding site needs to know which module to ask about instead.
    let mut spliced_origin: HashMap<
        crate::ident::ClassId,
        HashMap<crate::ident::Symbol, crate::ident::ClassId>,
    > = HashMap::default();
    let mut posts_spliced: crate::det::HashSet<(crate::ident::ClassId, crate::ident::Symbol)> =
        crate::det::HashSet::default();

    // Per controller, the action names a route reaches on it or on a
    // controller that inherits from it. A module method that is PUBLIC
    // and routed here is an action of the includer, as in Rails (a
    // concern's public method is an action like any other); the rest
    // stay behind the private marker, as helpers.
    let routed_here = routed_actions_with_descendants(app);

    for controller in &mut app.controllers {
        let statements = crate::analyze::controller_include_statements(controller);
        let include_groups: Vec<Vec<crate::ident::ClassId>> =
            statements.iter().map(|(_, group)| group.clone()).collect();
        let includes: Vec<crate::ident::ClassId> = include_groups.iter().flatten().cloned().collect();
        if includes.is_empty() {
            continue;
        }
        // Two orders, because Ruby has two. METHOD precedence follows
        // the ancestor chain (`Ancestry`): the first definition of a name
        // in it wins. FILTER registration is the
        // order the `included` hooks fire, which is the reverse: Ruby
        // processes a multi-argument `include` last-argument-first, and
        // ActiveSupport::Concern includes a concern's dependencies
        // before running its own block. campfire's
        // `include AllowBrowser, Authentication, …, VersionHeaders`
        // therefore runs `set_version_headers` first and `allow_browser`
        // last; the chain used to list them the other way round.
        // Each module comes with the body index of the `include` that
        // registers it.
        // A `prepend` runs the concern's `prepended do`, not its `included
        // do`, so its filters are not registered (#2278).
        let included_statements: Vec<&(usize, Vec<crate::ident::ClassId>)> =
            statements.iter().filter(|(at, _)| !is_prepend(&controller.body[*at])).collect();
        let included_groups: Vec<Vec<crate::ident::ClassId>> = included_statements.iter().map(|(_, group)| group.clone()).collect();
        let filter_order: Vec<(usize, crate::ident::ClassId)> = included_statements
            .iter()
            .zip(filter_registration_by_statement(&included_groups, &filter_edges))
            .flat_map(|((at, _), modules)| modules.into_iter().map(move |module| (*at, module)))
            .collect();
        // Every module the controller reaches, nearest ancestor first:
        // the prepended ones ahead of the class, then the included, then
        // what the superclass's chain has already.
        let (inherited_order, from_library) = inherited_of(&controller.name);
        let inherited: crate::det::HashSet<crate::ident::ClassId> = inherited_order.iter().cloned().collect();
        let (prepended, included): (Vec<_>, Vec<_>) = statements.iter().partition(|(at, _)| is_prepend(&controller.body[*at]));
        let groups = |of: Vec<&(usize, Vec<crate::ident::ClassId>)>| of.into_iter().map(|(_, group)| group.clone()).collect::<Vec<_>>();
        let (prepended, included) = (groups(prepended), groups(included));
        // `prepend` puts a plain module ahead of the class even when the
        // superclass's chain has it already; `include` adds nothing then,
        // and neither does a concern's `prepend` (#2278).
        let none = crate::det::HashSet::default();
        let prepended_here: crate::det::HashSet<crate::ident::ClassId> = prepended.iter().flatten().cloned().collect();
        let mut queue = ancestry.of_statements(&not_prepended_again(prepended, &inherited), &none);
        let ahead = queue.len();
        for module in ancestry.of_statements(&included, &inherited) {
            if !queue.contains(&module) {
                queue.push(module);
            }
        }
        // A module the superclass has is found below everything the child
        // adds, in the superclass's order. It still comes last here, not
        // left out: the splice flattens each controller, and the calls
        // are resolved against the controller's own methods.
        let named: crate::det::HashSet<crate::ident::ClassId> = ancestry.of_statements(&included, &none).into_iter().collect();
        for module in inherited_order.iter().filter(|m| named.contains(*m)) {
            if !queue.contains(module) {
                queue.push(module.clone());
            }
        }

        let mut defined: crate::det::HashSet<crate::ident::Symbol> = controller
            .body
            .iter()
            .filter_map(|item| match item {
                ControllerBodyItem::Action { action, .. } => Some(action.name.clone()),
                _ => None,
            })
            .collect();

        // Each spliced filter with the body index of its `include`.
        let mut filters: Vec<(usize, crate::ident::ClassId, ControllerBodyItem)> = Vec::new();
        let mut methods: Vec<ControllerBodyItem> = Vec::new();
        let mut actions: Vec<ControllerBodyItem> = Vec::new();
        let mut method_origins = Vec::new();
        let routed = routed_here.get(&controller.name);
        for (at, module) in &filter_order {
            for filter in app.concern_filters.get(module).into_iter().flatten() {
                if let Some(call) = &filter.block {
                    // A block-form filter goes back to being what a
                    // controller's own is: an `Unknown` item holding the
                    // call, which `block_form_filter` lowers and
                    // `build_sourced_filter_chain` chains.
                    let crate::expr::ExprNode::Send { .. } = &*call.node else { continue };
                    filters.push((*at, module.clone(), ControllerBodyItem::Unknown {
                        expr: call.clone(),
                        leading_comments: Vec::new(),
                        leading_blank_line: false,
                    }));
                    continue;
                }
                let mut filter = filter.clone();
                // Provenance for the chain view: `defined_in` is the
                // module, not the controller that included it.
                filter.from_concern = Some(module.clone());
                filters.push((*at, module.clone(), ControllerBodyItem::Filter {
                    filter,
                    leading_comments: Vec::new(),
                    leading_blank_line: false,
                }));
            }
        }
        // `included do` runs in the includer, in hook order: its delegates
        // go in that order, and the methods it defines are the includer's
        // own, the last hook's ahead. The rest come in ancestor order.
        // A `prepend` runs the concern's `prepended do`, not this (#2278).
        let hooks = ancestry.hook_order(&included, &inherited);
        let mut hook_order: Vec<&crate::ident::ClassId> = Vec::new();
        for module in hooks.iter().chain(&queue) {
            if !hook_order.contains(&module) {
                hook_order.push(module);
            }
        }
        // The hooks that ran on each module of the chain, in the order they
        // ran: the ones its own statements run there, as they run on an
        // includer (`hook_order`). All of a plain module's statements run
        // there, a concern's only those ahead of its `extend
        // ActiveSupport::Concern`; the rest it defers to its includer. So a
        // plain wrapper of a concern that defers another runs both hooks on
        // itself (#2278). Not the ones that ran on the controller.
        let hooked: crate::det::HashSet<&crate::ident::ClassId> = hooks.iter().collect();
        let none = crate::det::HashSet::default();
        let mut carried: HashMap<&crate::ident::ClassId, Vec<&crate::ident::ClassId>> = HashMap::default();
        for recipient in &queue {
            let runs_here: Vec<Vec<crate::ident::ClassId>> = module_statements
                .get(recipient)
                .into_iter()
                .flatten()
                .enumerate()
                .filter(|(at, _)| !concerns.contains(recipient) || before_concern.contains(&(recipient.clone(), *at)))
                .map(|(_, statement)| statement.clone())
                .collect();
            for ran in ancestry.hook_order(&runs_here, &none) {
                if let Some(module) = queue.iter().find(|m| **m == ran && *m != recipient && !hooked.contains(*m)) {
                    carried.entry(recipient).or_default().push(module);
                }
            }
        }
        let is_carried = |module: &crate::ident::ClassId| carried.values().flatten().any(|m| *m == module);
        // A hook that ran on a module in the chain made its forwarder there:
        // still found from the controller, below its own hooks'. Spliced
        // first, farthest first, and on each module in the order its hooks
        // ran, since the last forwarder stands. A concern no module of the
        // chain runs keeps its forwarder at its own place.
        // One the superclass's chain has stays the superclass's.
        // One a superclass that isn't a controller (a class in lib/) has made
        // its forwarder there, where no splice emits it: the child that
        // names the module has it, below everything else, unless a module
        // this child emits ran its hook, where it goes instead.
        // Only a carrier this child emits counts: one the superclass's chain
        // has holds the modules it carries in that chain too, so they stay
        // out here as on main. Neither rule changes what is emitted: a
        // forwarder spliced twice comes out as one `def` (a lib/ superclass
        // including DelegateTwo under a child including its wrapper W3 has
        // one `label` without them), and a module a skipped carrier holds is
        // skipped on its own. They keep each forwarder at one place.
        let carried_here = |module: &crate::ident::ClassId| {
            carried.iter().any(|(recipient, modules)| !inherited.contains(*recipient) && modules.contains(&module))
        };
        let mut wrapped: Vec<&crate::ident::ClassId> =
            queue.iter().rev().filter(|module| from_library.contains(*module) && !carried_here(module)).collect();
        // One this controller prepends ran no `included` hook (#2278).
        for module in queue.iter().rev().filter(|module| !inherited.contains(*module)) {
            if !hooks.contains(module) && !carried_here(module) && !prepended_here.contains(module) {
                wrapped.push(module);
            }
            wrapped.extend(carried.get(module).into_iter().flatten().copied());
        }
        // A hook's `alias_method :to, :from` copies `from` as Ruby finds it when the hook runs on the controller
        // (`hook_alias_source`, below). It is left out where something besides the alias defines `to`: the
        // controller after the `include` (a def, or its own `alias`, `delegate`, reader or writer), or another hook's
        // or this hook's other statements, whose order the splice doesn't keep (#2349). A hook statement is read
        // only where its form is known (`hook_statement_definers`); any other may define `to`.
        // A hook that ran on a module the controller includes (`wrapped`) aliases there: none is carried.
        let first_include = included_statements.first().map(|(at, _)| *at);
        let call_defines = |call: &crate::expr::Expr, name: &Symbol| {
            let crate::expr::ExprNode::Send { method, args, .. } = &*call.node else { return false };
            let sym = |arg: &crate::expr::Expr| match &*arg.node {
                crate::expr::ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => Some(value.clone()),
                _ => None,
            };
            match method.as_str() {
                // (a `prefix:` names other methods: taken as naming any)
                "delegate" => args.iter().any(|arg| {
                    sym(arg).as_ref() == Some(name)
                        || matches!(&*arg.node, crate::expr::ExprNode::Hash { entries, .. }
                            if entries.iter().any(|(key, _)| sym(key).is_some_and(|k| k.as_str() == "prefix")))
                }),
                "alias_method" | "define_method" => args.first().and_then(sym).as_ref() == Some(name),
                // (a reader defines `x`, a writer `x=`, an accessor both)
                "attr_reader" | "attr_writer" | "attr_accessor" => args.iter().filter_map(sym).any(|attr| {
                    let reader = method.as_str() != "attr_writer" && attr == *name;
                    let writer = method.as_str() != "attr_reader" && name.as_str().strip_suffix('=') == Some(attr.as_str());
                    reader || writer
                }),
                _ => false,
            }
        };
        let alias_runs_here = |module: &crate::ident::ClassId, call: &crate::expr::Expr| {
            let crate::expr::ExprNode::Send { method, args, .. } = &*call.node else { return true };
            if method.as_str() != "alias_method" {
                return true;
            }
            let name = |at: usize| match args.get(at).map(|arg| &*arg.node) {
                Some(crate::expr::ExprNode::Lit { value: crate::expr::Literal::Sym { value } }) => Some(value.clone()),
                _ => None,
            };
            let (Some(to), Some(_)) = (name(0), name(1)) else { return false };
            let Some(at) = filter_order.iter().find(|(_, m)| m == module).map(|(at, _)| *at).or(first_include) else { return false };
            // (a def, or a call that defines one: the keyword `alias` is ingested as `alias_method`)
            if controller.body[at..].iter().any(|item| match item {
                ControllerBodyItem::Action { action, .. } => action.name == to,
                ControllerBodyItem::Unknown { expr, .. } => call_defines(expr, &to),
                _ => false,
            }) {
                return false;
            }
            // (a hook statement this can't read may define `to`: the alias is left out, as on main)
            !hooks.iter().any(|other| {
                hook_methods.get(other).is_some_and(|defs| defs.iter().any(|m| m.name == to))
                    || module_delegates.get(other).into_iter().flatten().any(|other_call| !std::ptr::eq(other_call, call) && call_defines(other_call, &to))
                    || app.concern_hook_definers.get(other).into_iter().flatten().any(|(name, at)| {
                        (at.file, at.start) != (call.span.file, call.span.start) && name.as_ref().is_none_or(|name| *name == to)
                    })
            })
        };
        // Where a hook's `alias_method` finds `from` when the hook runs, which is what it copies: later definitions
        // of `from` leave the copy as it is. Ruby looks in a module a `prepend` above the hook's `include` put ahead
        // of the controller (the last prepended first), then in the controller's own definitions so far (its defs
        // above the `include`, the defs of the hooks that ran before, and this hook's statements ahead of the alias,
        // the latest first), then in the module itself and the modules the `include`s above it brought (the last
        // included first; `include A, B` includes `B` first). The superclass's chain is left out. A definition read
        // only as a call (`delegate`, an accessor, a hook statement this can't read) is not copied.
        enum HookAliasSource {
            /// The controller's own `def`, at this body index.
            Own(usize),
            /// A module's `def`, or one a hook made.
            Def(crate::ident::ClassId, crate::dialect::MethodDef),
        }
        let include_at = |module: &crate::ident::ClassId| filter_order.iter().find(|(_, m)| m == module).map(|(at, _)| *at).or(first_include);
        let hook_alias_source = |module: &crate::ident::ClassId, ran: usize, call: &crate::expr::Expr, from: &Symbol| -> Result<HookAliasSource, &'static str> {
            let Some(at) = include_at(module) else { return Err("has no `include` to run at") };
            let own_def = |m: &crate::ident::ClassId| module_methods.get(m).into_iter().flatten().find(|d| d.name == *from).map(|d| HookAliasSource::Def(m.clone(), (*d).clone()));
            let prepends: Vec<Vec<crate::ident::ClassId>> =
                statements.iter().filter(|(stmt_at, _)| *stmt_at < at && is_prepend(&controller.body[*stmt_at])).map(|(_, group)| group.clone()).collect();
            if let Some(found) = ancestry.of_statements(&prepends, &none).iter().find_map(|m| own_def(m)) {
                return Ok(found);
            }
            // (the latest wins: a body index, then the order the hooks ran at one `include`; `None` is a call)
            let mut latest: Option<((usize, usize), Option<HookAliasSource>)> = None;
            let mut consider = |key: (usize, usize), found: Option<HookAliasSource>| {
                if latest.as_ref().is_none_or(|(k, _)| key >= *k) {
                    latest = Some((key, found));
                }
            };
            for (index, item) in controller.body[..at].iter().enumerate() {
                match item {
                    ControllerBodyItem::Action { action, .. } if action.name == *from => consider((index, 0), Some(HookAliasSource::Own(index))),
                    ControllerBodyItem::Unknown { expr, .. } if call_defines(expr, from) => consider((index, 0), None),
                    _ => {}
                }
            }
            for (order, hook) in hooks[..=ran].iter().enumerate() {
                let Some(hook_at) = include_at(hook) else { continue };
                let this = order == ran;
                let ahead = |span: &crate::span::Span| !this || (span.file == call.span.file && span.end <= call.span.start);
                let defs = hook_methods.get(hook).into_iter().flatten().filter(|d| d.name == *from);
                let history = hook_def_history.get(hook).into_iter().flatten().filter(|d| d.name == *from);
                let definers: Vec<&(Option<Symbol>, crate::span::Span)> = app
                    .concern_hook_definers
                    .get(hook)
                    .into_iter()
                    .flatten()
                    .filter(|(name, span)| ahead(span) && name.as_ref().is_none_or(|name| name == from))
                    .collect();
                let found = if let Some((_, span)) = definers.last() {
                    let inside = |d: &&&crate::dialect::MethodDef| d.name_span.file == span.file && (span.start..span.end).contains(&d.name_span.start);
                    Some(history.clone().find(inside).map(|d| HookAliasSource::Def(hook.clone(), (*d).clone())))
                } else if app.concern_hook_definers.get(hook).is_some_and(|all| !all.is_empty()) {
                    None
                } else if this {
                    // (statements unread: their order against the alias is unknown)
                    defs.clone().next().map(|_| None)
                } else {
                    defs.clone().next().map(|d| Some(HookAliasSource::Def(hook.clone(), (*d).clone())))
                };
                if let Some(found) = found {
                    consider((hook_at, 1 + order), found);
                }
            }
            if let Some((_, found)) = latest {
                return found.ok_or("is defined there by a statement whose method can't be read");
            }
            let mut above: Vec<Vec<crate::ident::ClassId>> =
                statements.iter().filter(|(stmt_at, _)| *stmt_at < at && !is_prepend(&controller.body[*stmt_at])).map(|(_, group)| group.clone()).collect();
            match statements.iter().find(|(stmt_at, group)| *stmt_at == at && group.contains(module)) {
                Some((_, group)) => above.push(group.iter().skip_while(|m| *m != module).cloned().collect()),
                // A concern the `include` reaches as another concern's dependency: that concern includes it, and runs
                // its hook, before it is in the chain itself; the dependencies whose hooks ran first are.
                None => {
                    above.extend(hooks[..ran].iter().filter(|hook| include_at(hook) == Some(at)).map(|hook| vec![hook.clone()]));
                    above.push(vec![module.clone()]);
                }
            }
            for m in ancestry.of_statements(&above, &inherited) {
                // (a hook that ran on a module of the chain made its defs there, ahead of the module's own)
                if carried.get(&m).into_iter().flatten().any(|c| hook_methods.get(*c).is_some_and(|defs| defs.iter().any(|d| d.name == *from))) {
                    return Err("is defined by a hook that ran on a module the controller includes");
                }
                if let Some(found) = own_def(&m) {
                    return Ok(found);
                }
            }
            Err("is not defined when the hook runs (or only by the superclass)")
        };
        for module in wrapped {
            for call in module_delegates.get(module).into_iter().flatten().filter(|call| !is_alias_method(call)) {
                methods.push(ControllerBodyItem::Unknown { expr: call.clone(), leading_comments: Vec::new(), leading_blank_line: false });
            }
        }
        // Then the hooks that ran here, in the order they ran. An `alias_method` is the copy it makes then
        // (`hook_alias_source`), not a call for lowering to resolve against the controller's final `from`.
        // (the controller's own `alias` or `alias_method` of a name a hook's copy replaces: Ruby's hook runs later),
        // each with the body index of the `include` whose hook replaces it
        let mut superseded: crate::det::HashMap<usize, usize> = crate::det::HashMap::default();
        // The includer's `attr_reader`/`attr_writer`/`attr_accessor` statements that define such a method, by body
        // index: that reader or writer is left out (an accessor keeps the other).
        let mut replaced_readers: crate::det::HashMap<usize, Vec<Symbol>> = crate::det::HashMap::default();
        for (ran, module) in hooks.iter().enumerate() {
            for call in module_delegates.get(module).into_iter().flatten().filter(|call| alias_runs_here(module, call)) {
                let Some((to, from)) = alias_symbols(call) else {
                    methods.push(ControllerBodyItem::Unknown { expr: call.clone(), leading_comments: Vec::new(), leading_blank_line: false });
                    continue;
                };
                // The includer's reader of `to` that one of its aliases took before the `include` (`attr_reader
                // :label`, `alias saved label`): the call is carried as it is on main, for lowering to resolve after
                // the readers and the aliases, so `saved` keeps the reader and `to` ends the hook's.
                let aliased_reader = include_at(module).is_some_and(|at| {
                    controller.body[..at].iter().enumerate().any(|(index, item)| {
                        item_expr(item).is_some_and(|expr| attr_names(expr).contains(&to))
                            && controller.body[index + 1..at].iter().any(|later| item_expr(later).and_then(alias_symbols).is_some_and(|(_, from)| from == to))
                    })
                });
                if aliased_reader {
                    methods.push(ControllerBodyItem::Unknown { expr: call.clone(), leading_comments: Vec::new(), leading_blank_line: false });
                    continue;
                }
                let unsupported = |why: &str| {
                    survey::record(&IngestError::Unsupported {
                        file: controller.name.0.as_str().to_string(),
                        message: format!(
                            "included hook alias_method not copied: `:{}` of `:{}` {why} (alias not created)",
                            to.as_str(),
                            from.as_str()
                        ),
                    })
                };
                let (source, routable) = match hook_alias_source(module, ran, call, &from) {
                    Err(why) => {
                        unsupported(why);
                        continue;
                    }
                    Ok(HookAliasSource::Own(at)) => {
                        let ControllerBodyItem::Action { action, .. } = &controller.body[at] else { continue };
                        if calls_super(&action.body) {
                            unsupported("calls `super`, which the copy would resolve from the includer");
                            continue;
                        }
                        let public = !controller.body[..at].iter().any(|item| matches!(item, ControllerBodyItem::PrivateMarker { .. }));
                        (Action { name: to.clone(), name_span: crate::span::Span::synthetic(), ..action.clone() }, public)
                    }
                    Ok(HookAliasSource::Def(owner, def)) => {
                        if calls_super(&def.body) {
                            unsupported("calls `super`, which the copy would resolve from the includer");
                            continue;
                        }
                        if rest_then_required(&def) {
                            unsupported("takes a required positional after `*rest`");
                            continue;
                        }
                        let mut body = def.body.clone();
                        let mut copy = super::library_class::copy_aliased_method(&def, to.as_str());
                        if let Some(consts) = module_constants.get(&owner) {
                            qualify_lexical_consts(&mut body, &owner, consts);
                            // The copy's parameter defaults too: they are read in the def's lexical scope (#2614).
                            for default in copy.params.iter_mut().filter_map(|p| p.default.as_mut()) {
                                qualify_lexical_consts(default, &owner, consts);
                            }
                        }
                        method_origins.push((to.clone(), owner.clone()));
                        copy.name_span = crate::span::Span::synthetic();
                        (spliced_action(&copy, body), matches!(def.visibility, crate::dialect::MethodVisibility::Public))
                    }
                };
                defined.insert(to.clone());
                if let Some(at) = include_at(module) {
                    for (index, item) in controller.body[..at].iter().enumerate() {
                        let replaced = match item {
                            ControllerBodyItem::Unknown { expr, .. } => alias_symbols(expr).is_some_and(|(name, _)| name == to),
                            // The includer's own `def` of the name too: the hook's alias runs after it.
                            ControllerBodyItem::Action { action, .. } => action.name == to,
                            _ => false,
                        };
                        if replaced {
                            let replaced_at = superseded.entry(index).or_insert(at);
                            *replaced_at = (*replaced_at).min(at);
                        }
                        // So does the reader (`label`) or the writer (`value=`) an `attr_*` defines.
                        if item_expr(item).is_some_and(|expr| attr_names(expr).contains(&to)) {
                            let names = replaced_readers.entry(index).or_default();
                            if !names.contains(&to) {
                                names.push(to.clone());
                            }
                        }
                    }
                }
                let into = if routable && routed.is_some_and(|names| names.contains(&to)) { &mut actions } else { &mut methods };
                into.push(ControllerBodyItem::Action { action: source, leading_comments: Vec::new(), leading_blank_line: false });
            }
        }
        /// `method` as an `Action` of the includer, with `body` (its body, qualified where it came from).
        fn spliced_action(method: &crate::dialect::MethodDef, body: crate::expr::Expr) -> Action {
            let mut params = Row::closed();
            let mut opt_params = Vec::new();
            let mut kw_params = Vec::new();
            let mut kwrest_param = None;
            let mut rest_param = None;
            let mut anonymous_formal = None;
            for p in &method.params {
                if p.forwarding {
                    anonymous_formal = Some(crate::dialect::AnonymousFormal::Forwarding);
                    continue;
                }
                if p.keyword && p.rest && p.name.as_str().is_empty() {
                    anonymous_formal = Some(crate::dialect::AnonymousFormal::KeywordRest);
                    continue;
                }
                if p.rest && !p.keyword {
                    rest_param = Some(p.name.clone());
                    continue;
                }
                // A keyword stays a keyword: flattened to a
                // positional it no longer parses when its name is
                // reserved (`next: nil`) or when a required keyword
                // sits beside it, and `**rest` flattened to a
                // required positional breaks every call.
                // `**rest` arrives either as a keyword-rest or, when the
                // library ingest flattened it, as a positional marked
                // `from_kwrest`. Either way it is the keyword-rest, after
                // the keywords; as a positional it would land before them.
                if (p.keyword && p.rest) || p.from_kwrest {
                    kwrest_param = Some(p.name.clone());
                    continue;
                }
                // An optional keyword the library ingest flattened to
                // a positional (`from_keyword`, when no required
                // keyword or rest kept the group) is a keyword in the
                // source too: the includer's callers pass it by name.
                if p.keyword || p.from_keyword {
                    kw_params.push((p.name.clone(), p.default.clone()));
                    continue;
                }
                match &p.default {
                    Some(d) => opt_params.push((p.name.clone(), d.clone())),
                    None => {
                        params.fields.insert(p.name.clone(), Ty::Untyped);
                    }
                }
            }
            Action {
                name_span: method.name_span,
                name: method.name.clone(),
                params,
                opt_params,
                kw_params,
                kwrest_param,
                block_param: method.block_param.as_ref().map(|p| p.name.clone()),
                rest_param,
                anonymous_formal,
                body,
                renders: RenderTarget::Inferred,
                effects: crate::effect::EffectSet::pure(),
            }
        }
        // A def a hook made on a module in the chain is that module's: the
        // module whose statement ran the hook (`carried`) has it, where the
        // chain has that module, the last hook's first. Ruby finds a
        // prepended module ahead of the controller's own, hooks' defs
        // included.
        #[derive(Clone, Copy, PartialEq)]
        enum Pick {
            /// The defs its hook made on the controller.
            Hooked,
            /// The module's own defs, not its hook's.
            Own,
            /// The defs its hook made on the module ahead of it in `carried`.
            Carried,
        }
        fn in_place<'a>(
            modules: &'a [crate::ident::ClassId],
            carried: &HashMap<&'a crate::ident::ClassId, Vec<&'a crate::ident::ClassId>>,
        ) -> Vec<(&'a crate::ident::ClassId, Pick)> {
            modules
                .iter()
                .flat_map(|module| std::iter::once((module, Pick::Own)).chain(carried.get(module).into_iter().flatten().rev().map(|m| (*m, Pick::Carried))))
                .collect()
        }
        // Track whether each pass sits behind the controller's own methods in
        // Ruby's MRO (`include` / `included` hooks do; `prepend` sits ahead).
        let mut passes: Vec<(&crate::ident::ClassId, Pick, bool)> =
            in_place(&queue[..ahead], &carried).into_iter().map(|(m, p)| (m, p, false)).collect();
        passes.extend(hook_order.iter().rev().map(|module| (*module, Pick::Hooked, true)));
        passes.extend(in_place(&queue[ahead..], &carried).into_iter().map(|(m, p)| (m, p, true)));
        for (module, pick, after_controller) in passes {
            let own = module_methods.get(module).into_iter().flatten();
            let by_hook = hook_methods.get(module).into_iter().flatten();
            let picked: Vec<&&crate::dialect::MethodDef> = match pick {
                Pick::Hooked if hooked.contains(module) => by_hook.collect(),
                Pick::Hooked => Vec::new(),
                Pick::Carried => by_hook.collect(),
                // A hook that ran on a lib/ superclass made its defs there,
                // ahead of the module's own (#2278).
                Pick::Own if from_library.contains(module) && !hooked.contains(module) && !is_carried(module) => by_hook.chain(own).collect(),
                // A module this controller prepends ran no `included` hook
                // here: a prepend runs its `prepended do` (#2278).
                Pick::Own if prepended_here.contains(module) && !hooked.contains(module) && !is_carried(module) => own.collect(),
                // A hook that ran nowhere the chain shows: its defs are read
                // as the module's, below its own of the same name.
                Pick::Own if !hooked.contains(module) && !is_carried(module) => {
                    let own: Vec<_> = own.collect();
                    let unshadowed: Vec<_> = by_hook.filter(|m| !own.iter().any(|o| o.name == m.name)).collect();
                    own.into_iter().chain(unshadowed).collect()
                }
                Pick::Own => own.collect(),
            };
            for method in picked {
                let renamed;
                let method: &crate::dialect::MethodDef = if defined.insert(method.name.clone()) {
                    method
                } else {
                    // Not dropped where the winning copy calls `super` (Devise's `Helpers#expire_data_after_sign_out!`
                    // over `SignInOut`'s, or a controller overriding its own included concern's method with `super`):
                    // Ruby runs this one there, which the flattened controller keeps under its own name.
                    // The chain's end: the definition of the name, or a shadowed one kept under its own, that still calls `super`.
                    let chained = |name: &crate::ident::Symbol| {
                        *name == method.name || name.as_str().strip_prefix("__super").is_some_and(|rest| rest.ends_with(&format!("_{}", method.name.as_str())))
                    };
                    let body_candidates = if after_controller {
                        controller.body.as_mut_slice()
                    } else {
                        &mut []
                    };
                    let Some(winner) = methods
                        .iter_mut()
                        .chain(actions.iter_mut())
                        .chain(body_candidates.iter_mut())
                        .find_map(|item| match item {
                            ControllerBodyItem::Action { action, .. } if chained(&action.name) && calls_super(&action.body) => Some(action),
                            _ => None,
                        })
                    else {
                        continue;
                    };
                    // Not a winner that forwards anonymously (`def f(...)`, `def f(**)`): its `super` passes what no name holds.
                    if winner.anonymous_formal.is_some() {
                        continue;
                    }
                    // A distinct name per level, so each shadowed definition keeps its own `super`.
                    let Some(target) = (1..64)
                        .map(|depth| crate::ident::Symbol::from(format!("__super{}_{}", if depth == 1 { String::new() } else { depth.to_string() }, method.name.as_str())))
                        .find(|t| !defined.contains(t))
                    else {
                        continue;
                    };
                    defined.insert(target.clone());
                    let var = |n: &crate::ident::Symbol| crate::expr::Expr::new(winner.body.span, crate::expr::ExprNode::Var { id: crate::ident::VarId(0), name: n.clone() });
                    // Every channel a bare `super` passes on, as Ruby's does: positional, rest, keywords and keyword rest.
                    let mut forwarded: Vec<crate::expr::Expr> = winner.params.fields.keys().chain(winner.opt_params.iter().map(|(n, _)| n)).map(var).collect();
                    if let Some(rest) = &winner.rest_param {
                        forwarded.push(crate::expr::Expr::new(winner.body.span, crate::expr::ExprNode::Splat { value: var(rest) }));
                    }
                    let mut keywords: Vec<(crate::expr::Expr, crate::expr::Expr)> = winner
                        .kw_params
                        .iter()
                        .map(|(n, _)| (crate::expr::Expr::new(winner.body.span, crate::expr::ExprNode::Lit { value: crate::expr::Literal::Sym { value: n.clone() } }), var(n)))
                        .collect();
                    if let Some(kwrest) = &winner.kwrest_param {
                        keywords.push((crate::expr::Expr::new(winner.body.span, crate::expr::ExprNode::KeywordSplat { value: var(kwrest) }), crate::expr::Expr::new(winner.body.span, crate::expr::ExprNode::Lit { value: crate::expr::Literal::Nil })));
                    }
                    if !keywords.is_empty() {
                        forwarded.push(crate::expr::Expr::new(winner.body.span, crate::expr::ExprNode::Hash { entries: keywords, kwargs: true }));
                    }
                    let block = winner.block_param.as_ref().map(var);
                    redirect_super(&mut winner.body, &target, &forwarded, block.as_ref());
                    renamed = crate::dialect::MethodDef { name: target, ..(*method).clone() };
                    &renamed
                };
                let mut body = method.body.clone();
                let defaults_qualified;
                let method: &crate::dialect::MethodDef = match module_constants.get(module) {
                    Some(consts) => {
                        qualify_lexical_consts(&mut body, module, consts);
                        // A parameter's default is evaluated in the method's lexical scope too, the module's (#2614).
                        let mut copy = method.clone();
                        for default in copy.params.iter_mut().filter_map(|p| p.default.as_mut()) {
                            qualify_lexical_consts(default, module, consts);
                        }
                        defaults_qualified = copy;
                        &defaults_qualified
                    }
                    None => method,
                };
                // `Action` keeps `*rest` in its own slot, between the
                // optionals and the keywords; a required positional
                // AFTER it has no slot, and the loop below would move it
                // in front. Ledger that on the module's own def instead
                // (see the end), and splice no misbound copy.
                if rest_then_required(method) {
                    posts_spliced.insert((module.clone(), method.name.clone()));
                    continue;
                }
                method_origins.push((method.name.clone(), module.clone()));
                let is_action = matches!(method.visibility, crate::dialect::MethodVisibility::Public)
                    && routed.is_some_and(|names| names.contains(&method.name));
                let into = if is_action { &mut actions } else { &mut methods };
                into.push(ControllerBodyItem::Action {
                    action: spliced_action(method, body),
                    leading_comments: Vec::new(),
                    leading_blank_line: false,
                });
            }
        }
        if filters.is_empty() && methods.is_empty() && actions.is_empty() {
            continue;
        }
        // Rails runs a concern's `included` block when its `include`
        // runs, so each statement's filters go in just ahead of it:
        // after the includer's own filters declared above it, before
        // those below. Then the routed public methods among the
        // includer's own public actions, then the rest behind a private
        // marker — they're helpers.
        let has_private_marker =
            controller.body.iter().any(|i| matches!(i, ControllerBodyItem::PrivateMarker { .. }));
        let mut actions = Some(actions);
        let mut filters = filters.into_iter().peekable();
        // An alias of a name whose own alias is dropped above took that alias's method, not the hook's: `alias label
        // other`, `alias saved label`, then the hook's `label`, leave `saved` the `other` it was. Such an alias names
        // the method directly (`alias saved other`), until `label` is bound again: by the body, or by the `include`
        // whose hook replaces it, after which an alias of `label` takes the hook's. A dropped `def label` has no other
        // name, so an alias of it (`alias saved label`) becomes that method under its own name (`def saved`).
        let mut rebound: crate::det::HashMap<Symbol, (Symbol, usize)> = crate::det::HashMap::default();
        // An alias that is itself dropped carries the def on under its own name (`alias temp label`, then `alias saved temp` once `label` is the hook's), until its own replacement.
        let mut replaced_defs: crate::det::HashMap<Symbol, (Action, usize)> = crate::det::HashMap::default();
        for (index, item) in controller.body.iter_mut().enumerate() {
            rebound.retain(|_, (_, replaced_at)| *replaced_at > index);
            replaced_defs.retain(|_, (_, replaced_at)| *replaced_at > index);
            match item {
                ControllerBodyItem::Unknown { expr, leading_comments, leading_blank_line } => {
                    let Some((to, written_from)) = alias_symbols(expr) else { continue };
                    let from = rebound.get(&written_from).map(|(from, _)| from.clone()).unwrap_or(written_from.clone());
                    let captured = replaced_defs.get(&written_from).or_else(|| replaced_defs.get(&from)).cloned();
                    if let Some(&replaced_at) = superseded.get(&index) {
                        replaced_defs.remove(&to);
                        if let Some((def, _)) = captured {
                            replaced_defs.insert(to.clone(), (def, replaced_at));
                        }
                        rebound.insert(to, (from, replaced_at));
                        continue;
                    }
                    rebound.remove(&to);
                    replaced_defs.remove(&to);
                    if let Some((def, _)) = captured {
                        let mut copy = def;
                        copy.name = to;
                        copy.name_span = crate::span::Span::synthetic();
                        *item = ControllerBodyItem::Action {
                            action: copy,
                            leading_comments: std::mem::take(leading_comments),
                            leading_blank_line: *leading_blank_line,
                        };
                        continue;
                    }
                    if let crate::expr::ExprNode::Send { args, .. } = &mut *expr.node {
                        if let Some(crate::expr::ExprNode::Lit { value: crate::expr::Literal::Sym { value } }) =
                            args.get_mut(1).map(|arg| &mut *arg.node)
                        {
                            *value = from;
                        }
                    }
                }
                ControllerBodyItem::Action { action, .. } => {
                    rebound.remove(&action.name);
                    replaced_defs.remove(&action.name);
                    if let Some(&replaced_at) = superseded.get(&index) {
                        replaced_defs.insert(action.name.clone(), (action.clone(), replaced_at));
                    }
                }
                _ => {}
            }
        }
        let mut body = Vec::new();
        for (index, item) in std::mem::take(&mut controller.body).into_iter().enumerate() {
            while let Some((_, module, spliced)) = filters.next_if(|(at, _, _)| *at == index) {
                // A block-form filter's provenance rides in the same map
                // the spliced methods use, under the sentinel name the
                // chain builder derives from the item's body index.
                if let ControllerBodyItem::Unknown { expr, .. } = &spliced {
                    if let crate::expr::ExprNode::Send { method, .. } = &*expr.node {
                        let sentinel = crate::ident::Symbol::from(format!(
                            "__{}_block_{}__",
                            method.as_str(),
                            body.len()
                        ));
                        spliced_origin.entry(controller.name.clone()).or_default().insert(sentinel, module);
                    }
                }
                body.push(spliced);
            }
            if matches!(item, ControllerBodyItem::PrivateMarker { .. }) {
                body.extend(actions.take().into_iter().flatten());
            }
            if superseded.contains_key(&index) {
                continue;
            }
            if let Some(names) = replaced_readers.get(&index) {
                body.extend(without_readers(item, names));
                continue;
            }
            body.push(item);
        }
        body.extend(actions.take().into_iter().flatten());
        if !methods.is_empty() && !has_private_marker {
            body.push(ControllerBodyItem::PrivateMarker {
                leading_comments: Vec::new(),
                leading_blank_line: true,
            });
        }
        body.extend(methods);
        for (name, module) in method_origins {
            spliced_origin.entry(controller.name.clone()).or_default().insert(name, module);
        }
        controller.body = body;
    }
    // The `sig` above a module's `def` describes the COPY as well: the
    // includer's method is that `def`, and inference over the copy would
    // otherwise replace the declared return with whatever the body
    // happens to end in.
    for (controller, origins) in &spliced_origin {
        for (name, module) in origins {
            let Some(sig) = app.rbs_signatures.get(module).and_then(|m| m.get(name)).cloned()
            else {
                continue;
            };
            app.rbs_signatures
                .entry(controller.clone())
                .or_default()
                .entry(name.clone())
                .or_insert(sig);
        }
    }
    for lc in &mut app.library_classes {
        for m in &mut lc.methods {
            if m.unsupported_formals.is_none()
                && matches!(m.receiver, MethodReceiver::Instance)
                && posts_spliced.contains(&(lc.name.clone(), m.name.clone()))
            {
                m.unsupported_formals = Some(crate::dialect::UnsupportedFormal::ControllerPosts);
            }
        }
    }
    app.concern_spliced_actions = spliced_origin;
}

/// Controller -> the actions routes name on it or on any controller
/// below it in the inheritance chain (a subclass dispatches an action
/// its ancestor defines).
fn routed_actions_with_descendants(
    app: &App,
) -> HashMap<crate::ident::ClassId, crate::det::HashSet<crate::ident::Symbol>> {
    let parents: HashMap<&crate::ident::ClassId, &crate::ident::ClassId> = app
        .controllers
        .iter()
        .filter_map(|c| c.parent.as_ref().map(|p| (&c.name, p)))
        .collect();
    let mut out: HashMap<crate::ident::ClassId, crate::det::HashSet<crate::ident::Symbol>> =
        HashMap::default();
    for route in crate::lower::routes::flatten_routes_reachable(app) {
        let mut cur = Some(&route.controller);
        let mut depth = 0;
        while let Some(c) = cur {
            out.entry(c.clone()).or_default().insert(route.action.clone());
            depth += 1;
            if depth > 16 {
                break;
            }
            cur = parents.get(c).copied();
        }
    }
    out
}

/// One file's `included do` scan onto the app, for the modules `keep` takes.
fn record_concern_filters(
    app: &mut App,
    scan: super::library_class::ConcernFilterScan,
    keep: impl Fn(&crate::ident::ClassId) -> bool,
) {
    app.concern_filters.extend(scan.filters.into_iter().filter(|(id, _)| keep(id)));
    for (module, file, message) in scan.refusals {
        if keep(&module) {
            app.concern_filter_refusals.entry(module).or_default().push((file, message));
        }
    }
    app.concern_hook_modules.extend(scan.hook_modules.into_iter().filter(|id| keep(id)));
    app.modelled_included_hooks.extend(scan.modelled_hooks);
    app.unguarded_included_hooks.extend(scan.unguarded_hooks);
}

/// Library modules no declaration of which makes them a Concern: no
/// `extend ActiveSupport::Concern`, no other `extend` that might, and no
/// `included do` block, which only a Concern can run. The scan behind
/// `carriers` reads every source file, so a module absent from it has none.
fn plain_mixins(
    app: &App,
    carriers: &[ConcernClassMethodSpans],
) -> crate::det::HashSet<crate::ident::ClassId> {
    let concerns: crate::det::HashSet<&crate::ident::ClassId> = carriers
        .iter()
        .filter(|c| !c.concern_extensions.is_empty() || c.has_other_extensions)
        .map(|c| &c.owner)
        .collect();
    app.library_classes
        .iter()
        .filter(|lc| lc.is_module)
        .map(|lc| &lc.name)
        .filter(|name| {
            // A hook runs on plain modules too, so only an `included do`
            // block proves a Concern.
            let hook = app.concern_hook_modules.contains(*name);
            !concerns.contains(*name)
                && (hook || !app.concern_filters.contains_key(*name))
                && (hook || !app.concern_filter_refusals.contains_key(*name))
        })
        .cloned()
        .collect()
}

/// A concern filter ingest could not read refuses the compile once a
/// controller registers that concern. Dropping it would leave the
/// controller's actions running without the filter, with no error at
/// run time. Survey mode lists the gap instead.
fn refuse_unread_concern_filters(app: &App) -> super::IngestResult<()> {
    if app.concern_filter_refusals.is_empty() && app.concern_hook_modules.is_empty() {
        return Ok(());
    }
    let surfaces = controller_concern_surfaces(app);
    refuse_modelled_hooks_off_controllers(app, &surfaces)?;
    let mut reported = crate::det::HashSet::default();
    for controller in &app.controllers {
        let Some(surface) = surfaces.controllers.get(&controller.name) else { continue };
        for module in &surface.filter_includes {
            if !reported.insert(module.clone()) {
                continue;
            }
            for (file, message) in app.concern_filter_refusals.get(module).into_iter().flatten() {
                super::survey::continue_or_fail(super::IngestError::Unsupported {
                    file: file.clone(),
                    message: message.clone(),
                })?;
            }
        }
        // Ruby calls `included` on every `include`, so Rails registers the
        // hook's filter again, which moves it to the end of the chain.
        for module in &surface.repeated_includes {
            if app.concern_hook_modules.contains(module) && app.concern_filters.contains_key(module) {
                super::survey::continue_or_fail(super::IngestError::Unsupported {
                    file: controller.name.0.as_str().to_string(),
                    message: format!(
                        "controller concern `{}` with a `self.included` filter is included more than once, which moves the filter in Rails and is not modelled",
                        module.0.as_str()
                    ),
                })?;
            }
        }
    }
    Ok(())
}

/// A modelled hook leaves the emitted module and only a controller's
/// filter chain replays it, while Ruby runs it on every includer. A
/// guarded hook stays out of the way of a class that does not answer the
/// macro, which is what the guard is for; an unguarded one raises or
/// calls that class's own macro, whichever it has.
fn refuse_modelled_hooks_off_controllers(
    app: &App,
    surfaces: &ControllerConcernSurfaces,
) -> super::IngestResult<()> {
    let modelled_hook = |hooks: &crate::det::HashSet<crate::span::Span>| -> crate::det::HashSet<crate::ident::ClassId> {
        app.library_classes
            .iter()
            .filter(|lc| lc.methods.iter().any(|m| hooks.contains(&m.name_span)))
            .map(|lc| lc.name.clone())
            .collect()
    };
    let modelled = modelled_hook(&app.modelled_included_hooks);
    if modelled.is_empty() {
        return Ok(());
    }
    let unguarded = modelled_hook(&app.unguarded_included_hooks);
    let edges = filter_dependency_edges(app, &surfaces.module_includes);
    let classes = app.library_classes.iter().map(|lc| (&lc.name, lc.is_module, lc.includes.clone()));
    let models = app.models.iter().map(|m| (&m.name, false, crate::analyze::model_includes(m)));
    for (name, is_module, includes) in classes.chain(models) {
        if surfaces.controllers.contains_key(name) {
            continue;
        }
        for module in filter_registration_order(&[includes], &edges) {
            if !modelled.contains(&module) {
                continue;
            }
            if (!is_module && unguarded.contains(&module)) || answers_callback_macro(app, name) {
                super::survey::continue_or_fail(super::IngestError::Unsupported {
                    file: name.0.as_str().to_string(),
                    message: format!(
                        "`{}` registers a filter from its `self.included` hook, and `{}` includes it but is not a controller, so the hook's effect there is not modelled",
                        module.0.as_str(),
                        name.0.as_str()
                    ),
                })?;
            }
        }
    }
    Ok(())
}

/// Whether a class, its parents included, answers a controller callback
/// macro: a controller, a mailer, or a class-side definition of its own
/// (`class_methods` blocks are copied there by ingest). A macro that only
/// arrives through `extend` is not seen; a guarded hook answers false for it.
fn answers_callback_macro(app: &App, name: &crate::ident::ClassId) -> bool {
    let macro_on = |methods: &[&crate::dialect::MethodDef]| {
        methods.iter().any(|m| {
            m.receiver == crate::dialect::MethodReceiver::Class
                && super::library_class::is_controller_callback_macro(m.name.as_str())
        })
    };
    let mut cur = Some(name.clone());
    let mut seen = crate::det::HashSet::default();
    while let Some(class) = cur {
        if !seen.insert(class.clone()) {
            break;
        }
        if matches!(
            class.0.as_str(),
            "ActionMailer::Base" | "ActionController::Base" | "ActionController::API" | "ActionController::Metal" | "AbstractController::Base"
        ) || app.controllers.iter().any(|c| c.name == class)
        {
            return true;
        }
        let parts: Vec<_> = app.library_classes.iter().filter(|lc| lc.name == class).collect();
        let methods: Vec<_> = parts.iter().flat_map(|lc| lc.methods.iter()).collect();
        let model = app.models.iter().find(|m| m.name == class);
        let model_methods: Vec<_> = model.into_iter().flat_map(|m| m.methods()).collect();
        if macro_on(&methods) || macro_on(&model_methods) {
            return true;
        }
        cur = parts.iter().find_map(|lc| lc.parent.clone()).or_else(|| model.and_then(|m| m.parent.clone()));
    }
    false
}

pub(super) fn calls_super(e: &crate::expr::Expr) -> bool {
    let mut found = matches!(&*e.node, crate::expr::ExprNode::Super { .. });
    e.node.for_each_child(&mut |c| found |= calls_super(c));
    found
}

/// Each `super` of a spliced method, as the call to the shadowed definition kept under `target`; a bare one passes
/// the method's own arguments, as Ruby's does.
fn redirect_super(e: &mut crate::expr::Expr, target: &crate::ident::Symbol, forwarded: &[crate::expr::Expr], block: Option<&crate::expr::Expr>) {
    if let crate::expr::ExprNode::Super { args } = &*e.node {
        let args = args.clone().unwrap_or_else(|| forwarded.to_vec());
        // The method's own block, which `super` hands on as Ruby's does.
        *e.node = crate::expr::ExprNode::Send { recv: None, method: target.clone(), args, block: block.cloned(), parenthesized: true };
        return;
    }
    e.node.for_each_child_mut(&mut |c| redirect_super(c, target, forwarded, block));
}

/// A modelled hook has nothing left to do at load, and the emitted
/// controller has no class-level `before_action` for it to call.
fn drop_modelled_included_hooks(app: &mut App) {
    let hooks = std::mem::take(&mut app.modelled_included_hooks);
    for lc in &mut app.library_classes {
        lc.methods.retain(|m| !hooks.contains(&m.name_span));
    }
}

/// Modules Ruby's `include` runs on one controller more than once. A
/// dependency of a concern that is already included is not revisited:
/// `Concern#append_features` returns early for it.
fn repeated_includes(
    include_groups: &[Vec<crate::ident::ClassId>],
    edges: &HashMap<crate::ident::ClassId, Vec<crate::ident::ClassId>>,
) -> Vec<crate::ident::ClassId> {
    fn visit(
        module: &crate::ident::ClassId,
        edges: &HashMap<crate::ident::ClassId, Vec<crate::ident::ClassId>>,
        seen: &mut std::collections::BTreeSet<crate::ident::ClassId>,
        repeated: &mut Vec<crate::ident::ClassId>,
    ) {
        if !seen.insert(module.clone()) {
            if !repeated.contains(module) {
                repeated.push(module.clone());
            }
            return;
        }
        for dependency in edges.get(module).into_iter().flatten() {
            visit(dependency, edges, seen, repeated);
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut repeated = Vec::new();
    for module in include_groups.iter().flatten() {
        visit(module, edges, &mut seen, &mut repeated);
    }
    repeated
}

/// The include edges filter registration follows. A plain module's are
/// not among them: `include` on it already ran the `included` hooks of
/// what it includes, on the module itself, and including the module
/// later does not run them again.
fn filter_dependency_edges(
    app: &App,
    module_includes: &HashMap<crate::ident::ClassId, Vec<crate::ident::ClassId>>,
) -> HashMap<crate::ident::ClassId, Vec<crate::ident::ClassId>> {
    let is_plain = |m: &crate::ident::ClassId| app.plain_mixins.contains(m);
    module_includes
        .iter()
        .filter(|(m, _)| !is_plain(m))
        .map(|(m, includes)| {
            // A concern defers only other concerns to its includer. A plain
            // module it includes ran its hook then, with the concern as `base`.
            (m.clone(), includes.iter().filter(|inc| !is_plain(inc)).cloned().collect())
        })
        .collect()
}

/// The order a controller's concern filters REGISTER in — the order
/// their `included` hooks fire — from its `include` statements as
/// grouped in the source. Ruby's `Module#include` invokes
/// `append_features` on its arguments last-first, so within one
/// statement the last-listed concern registers first; statements run
/// in source order. `ActiveSupport::Concern#append_features` includes
/// a concern's own concern dependencies before evaluating its
/// `included` block, so a dependency's filters land ahead of the
/// dependent's. A module already registered (Ruby `include` is
/// idempotent) is not registered again.
///
/// The dependency list is a module's `includes` as ingested — a flat
/// list, so a multi-argument `include` INSIDE a concern is walked as
/// written rather than reversed; the grouping isn't kept at that level.
pub(super) fn filter_registration_order(
    include_groups: &[Vec<crate::ident::ClassId>],
    module_includes: &HashMap<crate::ident::ClassId, Vec<crate::ident::ClassId>>,
) -> Vec<crate::ident::ClassId> {
    filter_registration_by_statement(include_groups, module_includes).into_iter().flatten().collect()
}

/// [`filter_registration_order`], split by the statement that registers
/// each module.
fn filter_registration_by_statement(
    include_groups: &[Vec<crate::ident::ClassId>],
    module_includes: &HashMap<crate::ident::ClassId, Vec<crate::ident::ClassId>>,
) -> Vec<Vec<crate::ident::ClassId>> {
    fn visit(
        m: &crate::ident::ClassId,
        module_includes: &HashMap<crate::ident::ClassId, Vec<crate::ident::ClassId>>,
        seen: &mut std::collections::BTreeSet<crate::ident::ClassId>,
        out: &mut Vec<crate::ident::ClassId>,
    ) {
        if !seen.insert(m.clone()) {
            return;
        }
        for dep in module_includes.get(m).into_iter().flatten() {
            visit(dep, module_includes, seen, out);
        }
        out.push(m.clone());
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for group in include_groups {
        let mut registered = Vec::new();
        for m in group.iter().rev() {
            visit(m, module_includes, &mut seen, &mut registered);
        }
        out.push(registered);
    }
    out
}

/// One ancestry snapshot for both class-body expansion paths. Direct include
/// order is retained for the existing filter-macro lookup contract; transitive
/// membership serves finite class configuration. Instance methods of the same
/// name are a different method (`ParamKey` includes the receiver) and are not
/// part of this snapshot.
pub(super) struct ControllerConcernSurface {
    pub direct_includes: Vec<crate::ident::ClassId>,
    pub includes: Vec<crate::ident::ClassId>,
    pub inherited_includes: Vec<crate::ident::ClassId>,
    /// The modules whose `included` blocks run on this controller: `includes`
    /// without what is reached only through a plain module.
    pub filter_includes: Vec<crate::ident::ClassId>,
    /// The modules Ruby's `include` runs more than once on this controller.
    pub repeated_includes: Vec<crate::ident::ClassId>,
}

pub(super) struct ControllerConcernSurfaces {
    pub module_includes: HashMap<crate::ident::ClassId, Vec<crate::ident::ClassId>>,
    pub controllers: HashMap<crate::ident::ClassId, ControllerConcernSurface>,
}

pub(super) fn controller_concern_surfaces(app: &App) -> ControllerConcernSurfaces {
    let mut module_includes: HashMap<_, Vec<_>> = HashMap::default();
    for lc in &app.library_classes {
        module_includes.entry(lc.name.clone()).or_default().extend(lc.includes.clone());
    }
    // A class can have several declarations, including an empty reopening
    // used only as a namespace. Its includes and superclass belong to the
    // whole class, not whichever declaration was visited last.
    let mut parts: HashMap<_, Vec<_>> = HashMap::default();
    for controller in &app.controllers {
        parts.entry(&controller.name).or_default().push(controller);
    }
    let filter_edges = filter_dependency_edges(app, &module_includes);
    let mut controllers = HashMap::default();
    for name in parts.keys() {
        let mut direct_includes = Vec::new();
        let mut include_groups = Vec::new();
        let mut inherited_groups = Vec::new();
        let mut cur = Some(*name);
        let mut seen = crate::det::HashSet::default();
        while let Some(c) = cur {
            if !seen.insert(c) {
                break;
            }
            let Some(declarations) = parts.get(c) else { break };
            let mut groups = Vec::new();
            for part in declarations {
                for group in crate::analyze::controller_include_groups(part) {
                    for inc in &group {
                        if !direct_includes.contains(inc) {
                            direct_includes.push(inc.clone());
                        }
                    }
                    groups.push(group);
                }
            }
            // Ancestors register before descendants; each class's statements
            // retain source order, with only a statement's arguments reversed.
            if c != *name {
                inherited_groups.splice(0..0, groups.iter().cloned());
            }
            include_groups.splice(0..0, groups);
            cur = declarations.iter().find_map(|part| part.parent.as_ref());
        }
        controllers.insert((*name).clone(), ControllerConcernSurface {
            filter_includes: filter_registration_order(&include_groups, &filter_edges),
            repeated_includes: repeated_includes(&include_groups, &filter_edges),
            includes: filter_registration_order(&include_groups, &module_includes),
            inherited_includes: filter_registration_order(&inherited_groups, &module_includes),
            direct_includes,
        });
    }
    ControllerConcernSurfaces { module_includes, controllers }
}

#[cfg(test)]
mod controller_concern_surface_tests {
    use super::*;

    /// An app whose `LoopHost` includes through a `class_eval` loop, and
    /// whose `CarryHost` writes `include CarryA, CarryB` and has
    /// `CarryExtra` included into it from another module's body.
    fn include_statements_app() -> crate::App {
        let tree = [
            ("db/schema.rb", "ActiveRecord::Schema.define do\nend\n"),
            ("app/controllers/concerns/loop_a.rb", "module LoopA\n  def label\n    \"loop a\"\n  end\nend\n"),
            ("app/controllers/concerns/loop_b.rb", "module LoopB\n  def label\n    \"loop b\"\n  end\nend\n"),
            ("lib/loop_host.rb", "module LoopHost\n  %w[LoopA LoopB].each { |m| class_eval \"include #{m}\" }\n\n  def host\n    \"loop\"\n  end\nend\n"),
            ("lib/one_statement_host.rb", "module OneStatementHost\n  %w[LoopA].each { |m| class_eval \"include #{m}, LoopB\" }\n\n  def host\n    \"one\"\n  end\nend\n"),
            ("lib/loop_then_include_host.rb", "module LoopThenIncludeHost\n  %w[LoopA].each { |m| class_eval \"include #{m}\" }\n  include LoopB\n\n  def host\n    \"then\"\n  end\nend\n"),
            ("app/controllers/concerns/carry_a.rb", "module CarryA\n  def label\n    \"carry a\"\n  end\nend\n"),
            ("app/controllers/concerns/carry_b.rb", "module CarryB\n  def label\n    \"carry b\"\n  end\nend\n"),
            ("app/controllers/concerns/carry_extra.rb", "module CarryExtra\n  def extra\n    \"extra\"\n  end\nend\n"),
            ("lib/carry_host.rb", "module CarryHost\n  include CarryA, CarryB\n\n  def host\n    \"carry\"\n  end\nend\n"),
            ("lib/carry_wiring.rb", "module CarryWiring\n  CarryHost.include CarryExtra\nend\n"),
            ("app/controllers/hosts_controller.rb", "class HostsController < ActionController::Base\n  include LoopHost\n  include CarryHost\nend\n"),
        ]
        .into_iter()
        .map(|(path, source)| (std::path::PathBuf::from(path), source.as_bytes().to_vec()))
        .collect();
        crate::ingest::ingest_app_from_tree(tree).expect("ingest")
    }

    fn statements_of(app: &crate::App, name: &str) -> Vec<Vec<String>> {
        app.library_classes
            .iter()
            .filter(|lc| lc.name.0.as_str() == name)
            .flat_map(include_statements)
            .map(|group| group.iter().map(|m| m.0.as_str().to_string()).collect())
            .collect()
    }

    /// One `include A, B` in a `class_eval` loop's string stays one
    /// statement (#2211). Ruby 4.0.7: `[OneStatementHost, LoopA, LoopB]`.
    #[test]
    fn a_class_eval_string_s_include_of_two_modules_is_one_statement() {
        let app = include_statements_app();
        assert_eq!(statements_of(&app, "OneStatementHost"), vec![vec!["LoopA".to_string(), "LoopB".to_string()]]);
    }

    /// A `class_eval` loop's includes come where the loop stands, ahead of
    /// an ordinary `include` written after it (#2211). Ruby 4.0.7:
    /// `[LoopThenIncludeHost, LoopB, LoopA]`.
    #[test]
    fn a_class_eval_loop_s_includes_come_before_a_later_include() {
        let app = include_statements_app();
        assert_eq!(statements_of(&app, "LoopThenIncludeHost"), vec![vec!["LoopA".to_string()], vec!["LoopB".to_string()]]);
    }

    /// An include another body adds is a statement of its own, and the
    /// module's `include A, B` stays one (#2211). Ruby 4.0.7:
    /// `[CarryHost, CarryExtra, CarryA, CarryB]`.
    #[test]
    fn an_include_another_body_adds_keeps_the_module_s_statements() {
        let app = include_statements_app();
        assert_eq!(
            statements_of(&app, "CarryHost"),
            vec![vec!["CarryA".to_string(), "CarryB".to_string()], vec!["CarryExtra".to_string()]]
        );
    }

    /// A walk that meets modules already in the chain goes on below the
    /// lowest it has met, never back up (#2211). Ruby 4.0.7: `X` including
    /// `C`, `B`, `A` (ancestors `[X, A, B, C]`), and a class including
    /// `A`, `B`, then `X`, has `[X, B, A, C]`.
    #[test]
    fn an_include_walk_never_moves_its_cursor_back_up() {
        let id = |name: &str| crate::ident::ClassId(name.into());
        let names = |chain: Vec<crate::ident::ClassId>| chain.iter().map(|m| m.0.as_str().to_string()).collect::<Vec<_>>();
        let mut statements: HashMap<crate::ident::ClassId, Vec<Vec<crate::ident::ClassId>>> = HashMap::default();
        statements.insert(id("X"), vec![vec![id("C")], vec![id("B")], vec![id("A")]]);
        let concerns = crate::det::HashSet::default();
        let ancestry = Ancestry { statements: &statements, concerns: &concerns, before_concern: &Default::default(), expanded: Default::default(), walking: Default::default() };
        let class = [vec![id("A")], vec![id("B")], vec![id("X")]];
        assert_eq!(names(ancestry.of_statements(&class, &Default::default())), ["X", "B", "A", "C"]);
    }

    #[test]
    fn reopened_concern_filters_keep_include_statement_order() {
        for (initial, reopened, expected) in [
            ("include FirstConcern", "include SecondConcern", vec!["first", "second"]),
            ("include FirstConcern, SecondConcern", "include ThirdConcern", vec!["second", "first", "third"]),
        ] {
            let mut tree: crate::vfs::FileTree = [
                ("db/schema.rb", "ActiveRecord::Schema.define do\nend\n".to_string()),
                ("app/controllers/a_order_controller.rb", format!("class OrderController < ActionController::Base\n  {initial}\nend\n")),
                ("app/controllers/b_order_extra.rb", format!("class OrderController\n  {reopened}\nend\n")),
                ("app/controllers/child_controller.rb", "class ChildController < OrderController\n  include ThirdConcern\nend\n".to_string()),
            ]
            .into_iter()
            .map(|(path, source)| (std::path::PathBuf::from(path), source.into_bytes()))
            .collect();
            for (name, target) in [("FirstConcern", "first"), ("SecondConcern", "second"), ("ThirdConcern", "third")] {
                tree.insert(
                    format!("app/controllers/concerns/{target}.rb").into(),
                    format!("module {name}\n  extend ActiveSupport::Concern\n  included {{ before_action :{target} }}\nend\n").into_bytes(),
                );
            }
            let app = crate::ingest::ingest_app_from_tree(tree).expect("ingest");
            let surfaces = controller_concern_surfaces(&app);
            let filters = |name: &str| -> Vec<_> {
                surfaces.controllers[&crate::ident::ClassId(name.into())]
                    .includes.iter()
                    .flat_map(|module| app.concern_filters.get(module).into_iter().flatten())
                    .map(|filter| filter.target.as_str())
                    .collect()
            };
            assert_eq!(filters("OrderController"), expected);
            let mut inherited = expected;
            if !inherited.contains(&"third") {
                inherited.push("third");
            }
            assert_eq!(filters("ChildController"), inherited);
        }
    }

    #[test]
    fn a_namespace_reopening_keeps_own_and_inherited_includes() {
        let tree = [
            ("db/schema.rb", "ActiveRecord::Schema.define do\nend\n"),
            ("app/controllers/base_controller.rb", "class BaseController < ActionController::Base\n  include ParentConcern\nend\n"),
            ("app/controllers/child_controller.rb", "class ChildController < BaseController\n  include ChildConcern\nend\n"),
        ]
        .into_iter()
        .map(|(path, source)| (std::path::PathBuf::from(path), source.as_bytes().to_vec()))
        .collect();
        let mut app = crate::ingest::ingest_app_from_tree(tree).expect("ingest");
        // Opening a class just to declare a nested constant contributes no
        // superclass or includes of its own.
        let mut reopening = app.controllers.iter().find(|c| c.name.0.as_str() == "BaseController").unwrap().clone();
        reopening.parent = None;
        reopening.parent_span = Default::default();
        reopening.body.clear();
        app.controllers.push(reopening);
        for _ in 0..2 {
            let surfaces = controller_concern_surfaces(&app);
            let parent = &surfaces.controllers[&crate::ident::ClassId("BaseController".into())];
            assert_eq!(parent.direct_includes, vec![crate::ident::ClassId("ParentConcern".into())]);
            let child = &surfaces.controllers[&crate::ident::ClassId("ChildController".into())];
            assert_eq!(child.direct_includes, vec![
                crate::ident::ClassId("ChildConcern".into()),
                crate::ident::ClassId("ParentConcern".into()),
            ]);
            assert_eq!(child.inherited_includes, vec![crate::ident::ClassId("ParentConcern".into())]);
            app.controllers.reverse();
        }
    }

    #[test]
    fn a_namespaced_source_reopening_keeps_own_and_inherited_includes() {
        let tree = [
            ("db/schema.rb", "ActiveRecord::Schema.define do\nend\n"),
            ("app/controllers/a_base_controller.rb", "module Review\n  class BaseController < ActionController::Base\n    include ParentConcern\n  end\nend\n"),
            ("app/controllers/b_base_extra.rb", "module Review\n  class BaseController\n    include ExtraConcern\n  end\nend\n"),
            ("app/controllers/c_base_nested.rb", "module Review\n  class BaseController\n    class Nested; end\n  end\nend\n"),
            ("app/controllers/d_child_controller.rb", "module Review\n  class ChildController < BaseController\n    include ChildConcern\n  end\nend\n"),
        ]
        .into_iter()
        .map(|(path, source)| (std::path::PathBuf::from(path), source.as_bytes().to_vec()))
        .collect();
        let mut app = crate::ingest::ingest_app_from_tree(tree).expect("ingest");
        let base = crate::ident::ClassId("Review::BaseController".into());
        let child = crate::ident::ClassId("Review::ChildController".into());
        // The namespace-only opening in `c_base_nested.rb` is dropped.
        assert_eq!(app.controllers.iter().filter(|c| c.name == base).count(), 2);
        for _ in 0..2 {
            let surfaces = controller_concern_surfaces(&app);
            let parent = &surfaces.controllers[&base];
            let child = &surfaces.controllers[&child];
            for included in ["ParentConcern", "ExtraConcern"] {
                let id = crate::ident::ClassId(included.into());
                assert!(parent.direct_includes.contains(&id));
                assert!(child.inherited_includes.contains(&id));
            }
            assert!(child.direct_includes.contains(&crate::ident::ClassId("ChildConcern".into())));
            app.controllers.reverse();
        }
    }
}

/// Rails' `remove_duplicates`: declaring `before_action :set_room` a
/// second time REPLACES the earlier callback rather than adding one.
/// `ActiveSupport::Callbacks::CallbackChain#append` deletes every entry
/// whose kind and filter match before pushing the new one, so the later
/// declaration's `only:` / `except:` are the ones that apply, and the
/// body runs once. campfire writes exactly this: its `RoomScoped` concern
/// says `before_action :set_room` and `MessagesController` says
/// `before_action :set_room, except: :create` — Rails runs `set_room`
/// once, and not at all for `create`; the emit ran it twice, a
/// `find_by!` and a `room` read each time.
///
/// The chain here is body order with a concern's filters ahead of the
/// includer's own (`splice_concerns_into_controllers`), which is Rails'
/// order too, so keeping the LAST of each (kind, target) is the same
/// rule. Conditions (`if:` / `unless:`) do not enter the match, as in
/// Rails. `skip_*` entries are subtractions, not declarations, and are
/// left alone.
fn dedup_repeated_filters(app: &mut App) {
    for controller in app.controllers.iter_mut() {
        let body = &controller.body;
        let superseded: Vec<bool> = body
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let crate::dialect::ControllerBodyItem::Filter { filter, .. } = item else {
                    return false;
                };
                if filter.kind.is_skip() {
                    return false;
                }
                body[i + 1..].iter().any(|later| {
                    matches!(later, crate::dialect::ControllerBodyItem::Filter { filter: f, .. }
                        if f.kind == filter.kind && f.target == filter.target)
                })
            })
            .collect();
        if !superseded.iter().any(|s| *s) {
            continue;
        }
        let mut i = 0;
        controller.body.retain(|_| {
            let keep = !superseded[i];
            i += 1;
            keep
        });
    }
}

/// Qualify the bare constant references in a body being lifted out of
/// `owner`'s lexical scope: `TIME_INTERVALS` -> `IntervalHelper::TIME_INTERVALS`.
///
/// Only names `owner` actually defines are touched, so a concern method
/// reading one of the INCLUDER's constants — or any global one — is left
/// alone to resolve where it always did. Already-qualified paths are
/// left alone too: a single segment is the only form whose meaning
/// changes when the `def` moves.
fn qualify_lexical_consts(
    expr: &mut crate::expr::Expr,
    owner: &crate::ident::ClassId,
    consts: &crate::det::HashSet<crate::ident::Symbol>,
) {
    use crate::expr::ExprNode;

    expr.node.for_each_child_mut(&mut |child| qualify_lexical_consts(child, owner, consts));
    if let ExprNode::Const { path } = &mut *expr.node {
        if let [segment] = &path[..] {
            if consts.contains(segment) {
                // Rooted (`::Owner::NAME`): the includer's own constant named like the owner doesn't answer (#2614).
                *path = std::iter::once(crate::ident::Symbol::from(""))
                    .chain(owner.0.as_str().split("::").map(crate::ident::Symbol::from))
                    .chain(std::iter::once(segment.clone()))
                    .collect();
            }
        }
    }
}

/// Give a model's own class methods their implicit receiver.
///
/// `def self.banned?(ip) exists?(ip_address: ip) end` means
/// `Ban.exists?(…)` — inside a class method, self IS the model. Written
/// bare, the arel builder never sees it: its base arm needs a Const
/// receiver to resolve a table from, so the call fell through to the
/// runtime's `Base.exists?`, which takes an ID and got a Hash
/// (`Db.escape_int: undefined method 'to_i' for an instance of Hash`).
///
/// Naming the receiver here rather than teaching arel about an
/// enclosing class keeps the knowledge where it is certain — the walk
/// already knows which model owns the method — and pays off for every
/// consumer: the analyzer types the call through the model, and the
/// scope/relation machinery downstream sees the same shape a
/// `Model.where(…)` site has.
///
/// Only the base AR class methods, and only when the model does not
/// define that name itself: a model with its own `count` means its own.
///
/// The receiver it names is the model CONSTANT, which is exactly right
/// for a call on the class and loses one distinction Rails keeps: a
/// method reached through an association runs against the caller's
/// scope, so bare `count` means "this room's messages" where
/// `Message.count` means the whole table. The Ruby-family emit seam
/// re-roots those on the threaded relation
/// (`scope_chain::AssocClassMethods`), reading the model constant back
/// as the implicit self it stands for; the strict targets, which have
/// no relation to thread, keep the class-level reading.
fn qualify_model_class_method_ar_calls(app: &mut App, resolver: &crate::analyze::ConstResolver) {
    use crate::dialect::{MethodReceiver, ModelBodyItem};
    use crate::expr::{Expr, ExprNode};

    /// The base-arm shapes `lower::arel::build` resolves from a Const
    /// receiver. `find`/`first`/`last` are deliberately absent: they
    /// take an id or no argument and already work receiverless through
    /// the runtime.
    const AR_CLASS_METHODS: &[&str] = &["all", "count", "where", "find_by", "exists?"];

    // Concerns have already been spliced. Preserve class-side ownership
    // across the complete source ancestry, including tableless parents.
    let classes = crate::analyze::source_finder_classes(app, resolver);
    for model in &mut app.models {
        let recv = Expr::new(
            crate::span::Span::synthetic(),
            ExprNode::Const { path: vec![model.name.0.clone()] },
        );
        let qualify = |expr: &mut Expr| {
            fn walk(
                expr: &mut Expr,
                recv: &Expr,
                owner: &crate::ident::ClassId,
                classes: &crate::det::HashMap<crate::ident::ClassId, crate::analyze::ClassInfo>,
                resolver: &crate::analyze::ConstResolver,
            ) {
                expr.node.for_each_child_mut(&mut |c| walk(c, recv, owner, classes, resolver));
                // Do this before query classification: a dynamic finder
                // must consume the caller's threaded relation too.
                // Only class-object syntax is proven at ingest. Chained
                // receivers wait for the analyzer's relation type.
                let finder_send = matches!(&*expr.node, ExprNode::Send { method, args, .. }
                    if method.as_str().starts_with("find_by_") || matches!(method.as_str(), "find_by" | "find_by!")
                        || (matches!(method.as_str(), "send" | "public_send" | "__send__")
                            && match args.first().map(|a| &*a.node) {
                                Some(ExprNode::Lit { value: crate::expr::Literal::Sym { value } }) => value.as_str().starts_with("find_by_"),
                                Some(ExprNode::Lit { value: crate::expr::Literal::Str { value } }) => value.starts_with("find_by_"),
                                _ => false,
                            }));
                let class_receiver = finder_send && match &mut *expr.node {
                    ExprNode::Send { recv: None, .. } => true,
                    ExprNode::Send { recv: Some(r), .. } => match &*r.node {
                        ExprNode::SelfRef => true,
                        ExprNode::Const { path } => {
                            // Constant spelling alone is not ownership:
                            // Category inside Forum can name Forum::Category.
                            if let Some(id) = resolver.namespace(r.span, path).filter(|id| classes.contains_key(*id)) {
                                r.ty = Some(crate::ty::Ty::Class { id: id.clone(), args: vec![].into() });
                                true
                            } else {
                                path.first().is_some_and(|head| head.as_str().is_empty())
                            }
                        }
                        _ => false,
                    },
                    _ => false,
                };
                if class_receiver {
                    crate::lower::arel::normalize_dynamic_finder_send(expr, classes, Some(owner), true);
                }
                let ExprNode::Send { recv: r @ None, method, .. } = &mut *expr.node else {
                    return;
                };
                if !AR_CLASS_METHODS.contains(&method.as_str())
                    || crate::analyze::ClassInfo::source_class_method(classes, owner, method)
                    || crate::analyze::ClassInfo::class_method_ownership_unknown(classes, owner, method)
                {
                    return;
                }
                let mut qualified = recv.clone();
                if method.as_str() == "find_by" {
                    qualified.decisions |= crate::expr::IMPLICIT_MODEL_FINDER_RECEIVER;
                }
                *r = Some(qualified);
            }
            walk(expr, &recv, &model.name, &classes, resolver);
        };
        for item in &mut model.body {
            let ModelBodyItem::Method { method, .. } = item else { continue };
            if !matches!(method.receiver, MethodReceiver::Class) {
                continue;
            }
            qualify(&mut method.body);
        }
    }
}

/// Class-body calls the pipeline consumes from an `Unknown` item
/// without turning it into a typed item: the concern splice reads
/// `include`, the ingester's side channel reads `layout`, the lowering
/// reads `helper_method` and `rescue_from`. Visibility keywords are
/// markers. (`protect_from_forgery` / `skip_forgery_protection` are not
/// here: `parse_filter_call` types the forms that are modeled, and one
/// left in the body — `with: :null_session`, say — is a real gap.)
const CONSUMED_CONTROLLER_MACROS: &[&str] = &[
    "include",
    "extend",
    "layout",
    // Read by `view_paths`, which reports a form it cannot evaluate.
    "prepend_view_path",
    "append_view_path",
    "helper_method",
    "rescue_from",
    "private",
    "protected",
    "public",
    // The generator's own `allow_browser versions: :modern` on
    // ApplicationController: recognized, held back from the emit per
    // target until every runtime's request answers `user_agent` — see
    // `ingest::allow_browser`'s module doc. A per-target decision, not
    // a coverage gap.
    "allow_browser",
    // `ingest::inertia` records its own survey gap, with the reason, for
    // an `inertia_share` it cannot lower; the generic gap would count it
    // a second time without the reason.
    "inertia_share",
    // Conditional GET: the runtime answers every request fresh, a
    // decision recorded in docs/pipeline/runtime.md ("Conditional GET
    // is ALWAYS FRESH"), so the importmap ETag macro has nothing to do.
    "stale_when_importmap_changes",
    // `prepend Mod` — read the same way `include Mod` is, by
    // `controller_includes`/`controller_include_groups` (which now
    // scan for both). Ruby's MRO puts a prepended module AHEAD of the
    // class rather than behind it — not modeled, so a prepended
    // module that redefines a name the controller ALSO defines itself
    // resolves to the controller's own version rather than the
    // module's, the opposite of Rails. No controller in this
    // codebase's fixtures collides that way; a real one would need the
    // priority modeled, not just the membership.
    "prepend",
    // `private_constant :NAME` — restricts constant visibility outside
    // the class. Roundhouse's targets have no notion of a private
    // constant (nothing outside the app constant-resolves across a
    // component boundary the same way), so there's nothing to enforce
    // and nothing lost by not enforcing it.
    "private_constant",
    // `helper SomeHelper` / `helper :all` — registers Ruby view
    // helpers for ERB. Rails core, same family as `helper_method`
    // (already recognized): it changes what a VIEW can call, not the
    // controller's own instance surface, so it has nothing to do here.
    "helper",
    // `delegate :a, :b, to: :assoc` — consumed by the controller→
    // library lowering (`lower::controller_to_library::
    // collect_delegate_calls` + `ingest::delegate::
    // expand_delegates_in_class`), the same machinery a model's or
    // concern's `delegate` already goes through. Left here rather
    // than typed at ingest because the shape it can and can't expand
    // (zero-arg forwarders only) is exactly `delegate.rs`'s call, and
    // duplicating that decision would risk the two disagreeing.
    "delegate",
    // `attr_reader`/`attr_writer`/`attr_accessor` — consumed by
    // `lower::controller_to_library::collect_attr_accessor_methods`,
    // which synthesizes the same accessor `MethodDef`s
    // `ingest::library_class` already does for models and concerns.
    "attr_reader",
    "attr_writer",
    "attr_accessor",
    // `alias_method :new, :old` / `undef_method :a, :b` — consumed by
    // `lower::controller_to_library::apply_alias_methods` /
    // `apply_undef_methods`, which resolve against the controller's
    // own already-built methods. A target that resolves to nothing
    // (an inherited or concern-defined name this same-class-only scan
    // can't see) earns its OWN specific ledger line from there, not
    // this generic one — see those functions' doc comments.
    "alias_method",
    "undef_method",
    // `with_options(kw) do … end` — `ingest::controller::
    // ingest_controller_with_options` claims every one of these at
    // ingest time, before this scan ever runs: composed, it folds into
    // the `Filter`/other body items its block held and never becomes an
    // `Unknown` at all; declined, it stays `Unknown` WITH its own
    // specific "with_options: …" gap already recorded (ALL-OR-NOTHING —
    // see that function's doc comment). Either way this generic bucket
    // (and the block-shaped one just below) would only double it.
    "with_options",
];

/// `using SomeRefinement` — Ruby's block-scoped monkey-patch
/// mechanism. Recognized so it earns its own ledger line rather than
/// the generic "not recognized" one, but never modeled: refinement
/// semantics (a method visible only within the `using` scope) have no
/// analogue in any target here, and pretending the refined methods
/// exist everywhere would be worse than not modeling them at all.
const REFINEMENT_MACROS: &[&str] = &["using"];

/// `wrap_parameters` in a form ParamsWrapper's lowering reads
/// (`false`, a name, a model, `format:`/`include:`/`exclude:`/`name:`):
/// consumed by `lower::controller_to_library::params_wrapper`, so not a
/// survey line. Any other form keeps the line, and the lowering does not
/// guess at it.
fn is_recognized_wrap_parameters(method: &str, args: &[crate::expr::Expr]) -> bool {
    method == "wrap_parameters"
        && crate::lower::controller_to_library::params_wrapper::is_recognized_wrap_parameters_call(args)
}

/// `serialization_scope nil` (active_model_serializers'
/// `ActionController::Serialization`): the serializers a render builds
/// get no scope, so `current_user` is never called for one. Its only
/// reader is a `render json: …, serializer:` render, which the lowering
/// refuses (`refuse_serializer_options`), so no lowered action depends
/// on it. A named scope (`serialization_scope :current_account`) stays
/// the gap.
fn is_serialization_scope_nil(method: &str, args: &[crate::expr::Expr]) -> bool {
    method == "serialization_scope"
        && matches!(args, [a] if matches!(&*a.node, crate::expr::ExprNode::Lit { value: crate::expr::Literal::Nil }))
}

/// `respond_to :html`: what `respond_with` lowers for (`lower::controller_to_library::respond_with`).
fn respond_to_macro_is_html_only(args: &[crate::expr::Expr]) -> bool {
    use crate::expr::{ExprNode, Literal};
    !args.is_empty() && args.iter().all(|a| matches!(&*a.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "html"))
}

/// Class-level `respond_to :json` is consumed as a no-op when nothing
/// in this controller's ANCESTOR CHAIN (self included) calls
/// `respond_with` — the only thing the responders gem's `respond_to`
/// declaration ever feeds. `respond_with` is modeled for html-only
/// declarations; a controller that calls it with another format is
/// left to fail there (an ordinary unresolved-method error at analyze
/// time), not silenced by this check.
fn respond_to_macro_is_consumed(
    controller: &crate::dialect::Controller,
    all: &[crate::dialect::Controller],
) -> bool {
    use crate::det::HashSet;
    let mut seen: HashSet<crate::ident::ClassId> = HashSet::default();
    let mut cur = Some(controller);
    while let Some(c) = cur {
        if !seen.insert(c.name.clone()) {
            break;
        }
        if c.actions().any(|a| expr_calls_respond_with(&a.body)) {
            return false;
        }
        cur = c.parent.as_ref().and_then(|p| all.iter().find(|x| &x.name == p));
    }
    true
}

/// Does `expr` contain a receiverless (or `self.`) call to
/// `respond_with` anywhere in its tree?
fn expr_calls_respond_with(expr: &crate::expr::Expr) -> bool {
    use crate::expr::ExprNode;
    if let ExprNode::Send { recv, method, .. } = &*expr.node
        && method.as_str() == "respond_with"
        && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
    {
        return true;
    }
    let mut found = false;
    expr.node.for_each_child(&mut |c| {
        if !found && expr_calls_respond_with(c) {
            found = true;
        }
    });
    found
}

/// Rails' `ActionDispatch::ContentSecurityPolicy` directive names — the
/// methods a `content_security_policy do |p| … end` block calls on its
/// block parameter to build the policy Rails would send as a response
/// header.
pub(super) const CSP_DIRECTIVES: &[&str] = &[
    "base_uri",
    "block_all_mixed_content",
    "child_src",
    "connect_src",
    "default_src",
    "font_src",
    "form_action",
    "frame_ancestors",
    "frame_src",
    "img_src",
    "manifest_src",
    "media_src",
    "navigate_to",
    "object_src",
    "plugin_types",
    "prefetch_src",
    "report_uri",
    "require_trusted_types_for",
    "sandbox",
    "script_src",
    "script_src_attr",
    "script_src_elem",
    "style_src",
    "style_src_attr",
    "style_src_elem",
    "trusted_types",
    "upgrade_insecure_requests",
    "worker_src",
];

/// The message `csp_block_is_unrecognized`'s SENDER (`report_unrecognized_
/// controller_macros` below) records for a `content_security_policy` block
/// this module cannot read — kept as a constant so
/// `project::futamura_whole_route`'s gap filter and this recorder can't
/// drift apart. See that filter's doc comment for why the message, not the
/// `IngestError` variant, is what tells the two kinds of record apart: both
/// are `IngestError::Unsupported`, and only one of them blocks a route.
pub(crate) const CSP_DIVERGENCE_MESSAGE: &str =
    "content_security_policy: not emitted, the lowered app sends no CSP header";

/// Is `blk` a `content_security_policy` block roundhouse can read well
/// enough to know it does nothing but build a policy object — every
/// statement a direct call on the block's own parameter, naming a known
/// CSP directive, with symbol/string/simple-literal arguments? Rails'
/// directive builders are themselves not modelled (the lowered app sends
/// no `Content-Security-Policy` header either way — tracked as a
/// TEMPORARY divergence on rubys/roundhouse#58 until CSP is modelled), so
/// this is never about faithfully building the policy; it's about telling
/// a block this predictable (no conditionals, no dynamic nonce generator,
/// no method-call argument) apart from one that might be doing something
/// this ingest gap would otherwise hide without a trace.
pub(crate) fn csp_block_is_recognized(blk: &crate::expr::Expr) -> bool {
    use crate::expr::ExprNode;
    let ExprNode::Lambda { params, rest_param, block_param, extra_params, body, .. } = &*blk.node
    else {
        return false;
    };
    if rest_param.is_some() || block_param.is_some() || !extra_params.is_empty() {
        return false;
    }
    let [p] = params.as_slice() else { return false };
    fn stmt_ok(stmt: &crate::expr::Expr, param: &crate::ident::Symbol) -> bool {
        use crate::expr::ExprNode;
        let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*stmt.node
        else {
            return false;
        };
        let ExprNode::Var { name, .. } = &*recv.node else { return false };
        name == param
            && CSP_DIRECTIVES.contains(&method.as_str())
            && args.iter().all(|a| matches!(&*a.node, ExprNode::Lit { .. }))
    }
    match &*body.node {
        ExprNode::Seq { exprs } => exprs.iter().all(|s| stmt_ok(s, p)),
        _ => stmt_ok(body, p),
    }
}

/// A receiverless, blockless call left in a controller's class body
/// after every consumer has run is a macro roundhouse does not
/// recognize — `rate_limit`, say. Its effect (a guard, a filter, a
/// header) would otherwise vanish from the output with no trace, which
/// is the one thing the survey exists to prevent: record it so
/// `check --continue` lists it and the coverage note names it. Filters
/// were typed at ingest, concern-exported macros were expanded above,
/// and block-form filters carry a block, so none of those reach here.
fn report_unrecognized_controller_macros(app: &App) {
    use crate::ControllerBodyItem;
    use crate::expr::ExprNode;
    if !survey::is_active() {
        return;
    }
    for controller in &app.controllers {
        // `sources::drain` already ran; use the App snapshot via the
        // canonical FileId helper (thread-local `sources::path_of` misses).
        let file_of = |file_id: crate::span::FileId| {
            crate::ide::source(app, file_id)
                .map(|s| s.path.clone())
                .unwrap_or_else(|| controller.name.0.as_str().to_string())
        };
        let mut scope_consts = super::controller::ScopeConsts::for_controller(controller);
        for item in &controller.body {
            let ControllerBodyItem::Unknown { expr, .. } = item else { continue };
            super::controller::record_expr_scope_const(expr, Some(&controller.name), &mut scope_consts);
            let ExprNode::Send { recv: None, method, args, block, .. } = &*expr.node else {
                continue;
            };
            if CONSUMED_CONTROLLER_MACROS.contains(&method.as_str()) {
                continue;
            }
            // A class-body call carrying a BLOCK that no lowering
            // claims — the same "vanished with no trace" shape #778
            // was: `around_block_filter` already claims a block-form
            // `around_action` (successfully lowered, so it is no
            // longer `Unknown` at all by the time this runs; or
            // refused, which records its OWN specific gap already —
            // either way this generic bucket must not ALSO flag it).
            // `rescue_from`/`helper_method`/`layout` (with or without a
            // block) are already excluded above via
            // `CONSUMED_CONTROLLER_MACROS`, since that list is keyed on
            // the method name alone. `respond_to` at class-body level
            // writes no block in any fixture here, but is excluded on
            // the same reasoning in case one ever does. Concern-only
            // shapes (`included do`, `class_methods do`) never reach
            // this loop at all — it walks `app.controllers`, and
            // those two live on the CONCERN module, consumed before
            // the splice ever copies anything controller-side.
            //
            // `before_action`/`after_action`/`prepend_before_action` are
            // NOT skipped by name alone: unlike `around_action` (whose
            // every refusal already records its own gap via
            // `around_block_filter`), `lambda_filter_target` can decline
            // one of these silently — e.g. a `before_action(&callback)`
            // forwarding an existing Proc, which `ir_lambda_body` does
            // not read (that slot holds a `Var`, not a `Lambda`) — and
            // #778 exists to stop exactly that kind of silent drop, not
            // just around_action's. So these three are claimed only
            // when `lambda_filter_target` actually recognizes the call,
            // or when it declined it for the ONE reason that already has
            // its own gap: a `next` the body can't restructure (#779,
            // `next_restructure_refusal`) — recording this generic gap
            // too would double it for the one statement.
            if block.is_some() {
                const NAMED_CLAIMED_CONTROLLER_BLOCKS: &[&str] = &["around_action", "respond_to"];
                let claimed = NAMED_CLAIMED_CONTROLLER_BLOCKS.contains(&method.as_str())
                    || (matches!(
                        method.as_str(),
                        "before_action" | "after_action" | "prepend_before_action"
                    ) && (super::controller::lambda_filter_target_with_consts(expr, Some(&controller.name), &scope_consts)
                        .is_some()
                        || super::controller::next_restructure_refusal(expr)));
                if claimed {
                    continue;
                }
                // INTERIM (rubys/roundhouse#58, CSP option 2): a BARE
                // `content_security_policy do |p| … end` whose
                // directives this ingest can read is a recorded
                // DIVERGENCE, not a blocking gap — see
                // `csp_block_is_recognized` and
                // `CSP_DIVERGENCE_MESSAGE`. `args.is_empty()` excludes
                // `content_security_policy only: :player do …`: Rails
                // scopes that policy to one action, which this ingest
                // does not model at all (every action on the
                // controller would wrongly get the same policy, or
                // none), so it keeps today's gap regardless of how
                // plain the block is. Anything stranger (a dynamic
                // directive, conditionals, other code in the block)
                // also keeps today's gap below, unchanged.
                if method.as_str() == "content_security_policy"
                    && args.is_empty()
                    && block.as_ref().is_some_and(csp_block_is_recognized)
                {
                    survey::record(&IngestError::Unsupported {
                        file: file_of(expr.span.file),
                        message: CSP_DIVERGENCE_MESSAGE.to_string(),
                    });
                    continue;
                }
                survey::record(&IngestError::Unsupported {
                    file: file_of(expr.span.file),
                    message: format!(
                        "controller class-body block not recognized: `{}` (its effect is dropped from the output)",
                        method.as_str()
                    ),
                });
                continue;
            }
            // `const` / `prop` belong to a lowered `T::Struct` (or a
            // gem base the sidecar expands). On a real controller they
            // are leftover Sorbet props with no runtime in the emitted
            // tree — name that, rather than the generic "macro not
            // recognized" bucket that also covers unmodeled app DSL.
            if matches!(method.as_str(), "const" | "prop") {
                survey::record(&IngestError::Unsupported {
                    file: file_of(expr.span.file),
                    message: format!(
                        "Sorbet `{}` outside a lowered T::Struct (its effect is dropped from the output)",
                        method.as_str()
                    ),
                });
                continue;
            }
            // Class-level `respond_to :json` (the responders gem) — a
            // pure config declaration: it names the mimes `respond_with`
            // answers, and has no effect of its own. `respond_with` is
            // modeled for html-only declarations
            // (`lower::controller_to_library::respond_with`); for others
            // a controller that depends on it keeps failing loudly there
            // (an ordinary unresolved-method error). Otherwise this macro
            // configures a call nothing in the chain makes, so it's
            // consumed as a no-op rather than flagged as a gap. Distinct
            // from the ACTION-body `respond_to do |format| … end`
            // block, which carries a block and never reaches this
            // (blockless) branch at all.
            if method.as_str() == "respond_to"
                && (respond_to_macro_is_html_only(args) || respond_to_macro_is_consumed(controller, &app.controllers))
            {
                continue;
            }
            // `before_action -> { … }, only: […]` (233 controllers) and
            // its `prepend_before_action`/`after_action` siblings — a
            // lambda/proc argument target instead of a Symbol, with no
            // block attached (a block-attached filter already failed
            // the `block: None` match above and never reaches here).
            // `super::controller::lambda_filter_target` is the same
            // recognizer `build_filter_preamble` lowers it with and
            // `build_sourced_filter_chain` seeds its ivars with, so this
            // exclusion is exactly as wide as the support actually is.
            if super::controller::lambda_filter_target_with_consts(expr, Some(&controller.name), &scope_consts).is_some() {
                continue;
            }
            if is_recognized_wrap_parameters(method.as_str(), args) {
                continue;
            }
            if is_serialization_scope_nil(method.as_str(), args) {
                continue;
            }
            let file = file_of(expr.span.file);
            if REFINEMENT_MACROS.contains(&method.as_str()) {
                // `using SomeRefinement` — name the refinement in the
                // ledger so the gap is actionable, rather than folding
                // it into the generic "not recognized" bucket every
                // other dropped macro shares.
                let refinement = match &*expr.node {
                    ExprNode::Send { args, .. } => args.first().and_then(|a| match &*a.node {
                        ExprNode::Const { path } => {
                            Some(path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::"))
                        }
                        _ => None,
                    }),
                    _ => None,
                }
                .unwrap_or_else(|| "?".to_string());
                survey::record(&IngestError::Unsupported {
                    file,
                    message: format!(
                        "refinement activated: `using {refinement}` (not modeled)"
                    ),
                });
                continue;
            }
            // Two more causes that already recorded their OWN specific
            // gap for this exact method name — this generic bucket must
            // not ALSO flag the call, which would double it.
            // `stored_options_init`'s writer/reader split is one; a
            // macro whose body held a BLOCK-FORM
            // `around_action` that `controller::around_block_filter`
            // recognized but refused (`app::expand_macro_filters`'
            // `AroundRefusal`) is the other — the same exemption a
            // hand-written `around_action { ... }` refusal already gets
            // just above (`NAMED_CLAIMED_CONTROLLER_BLOCKS`), extended
            // to the macro path, which reaches this blockless-call
            // branch instead (the block lives in the macro's OWN body,
            // not on this call site).
            if survey::recorded().iter().any(|gap| {
                (gap.contains("class configuration") || gap.contains("holds an around_action block that"))
                    && gap.contains(method.as_str())
            }) {
                continue;
            }
            survey::record(&IngestError::Unsupported {
                file,
                message: format!(
                    "controller class-body macro not recognized: `{}` (its effect is dropped from the output)",
                    method.as_str()
                ),
            });
        }
    }
}

/// Run a controller's class-body macros at compile time.
///
/// A concern that exports a filter macro is ordinary modern Rails —
/// Rails 8 ships `allow_browser` that way, and campfire's Authentication
/// concern exports three (`allow_unauthenticated_access`,
/// `allow_bot_access`, `require_unauthenticated_access`). Each is a
/// `class_methods do` method whose whole body is filter DSL:
///
/// ```text
/// def self.allow_unauthenticated_access(options)
///   skip_before_action :require_authentication, options
/// end
/// ```
///
/// Rails runs that at class-definition time with literal arguments, so
/// the compiler can run it symbolically: bind the call's arguments to
/// the macro's parameters, substitute, and recognize what comes out as
/// the filters it is. `allow_unauthenticated_access only: %i[new create]`
/// folds to `skip_before_action :require_authentication, only: [:new,
/// :create]`, which every consumer of the chain already understands.
/// Left unexpanded, campfire's sign-in page demanded sign-in.
///
/// ALL-OR-NOTHING, and the reason is the failure direction, not
/// tidiness. Dropping the whole macro fails CLOSED — a page asks for
/// authentication it shouldn't. Expanding half of
/// `require_unauthenticated_access` — taking its `skip_before_action`
/// and losing the `before_action :restore_authentication,
/// :redirect_signed_in_user_to_root` behind it — fails OPEN. So a macro
/// whose body holds one statement this can't read stays Unknown, whole,
/// and is recorded as a gap.
fn expand_class_body_macros(app: &mut App) -> IngestResult<()> {
    use crate::dialect::{ControllerBodyItem, MethodDef, MethodReceiver};
    use crate::expr::ExprNode;

    // No class-side method means no macro to expand. Checked before the
    // concern surface is built so an app with none skips that walk.
    if !app.library_classes.iter().any(|lc| {
        lc.methods.iter().any(|m| matches!(m.receiver, MethodReceiver::Class))
    }) {
        return Ok(());
    }

    let surfaces = controller_concern_surfaces(app);
    let inherited_class_methods: HashMap<_, crate::det::HashSet<_>> = app
        .controllers
        .iter()
        .map(|controller| {
            let mut methods = crate::det::HashSet::default();
            let mut current = Some(controller);
            let mut seen = crate::det::HashSet::default();
            while let Some(ancestor) = current {
                if !seen.insert(&ancestor.name) {
                    break;
                }
                methods.extend(ancestor.body.iter().filter_map(|item| match item {
                    ControllerBodyItem::ClassMethod { method, .. } => Some(method.name.clone()),
                    _ => None,
                }));
                current = ancestor
                    .parent
                    .as_ref()
                    .and_then(|parent| app.controllers.iter().find(|candidate| &candidate.name == parent));
            }
            (controller.name.clone(), methods)
        })
        .collect();

    // Class-side methods per library class — the macro table. Borrowed,
    // not copied: this indexes every library class, most of which no
    // controller includes, and a macro that expands substitutes from
    // the borrowed body. A later reopening of the same name replaces
    // the earlier def, as the owned table did. Library classes are only
    // read here; the loop below mutates controllers.
    let mut macros: HashMap<crate::ident::ClassId, Vec<&MethodDef>> = HashMap::default();
    for lc in &app.library_classes {
        for method in lc
            .methods
            .iter()
            .filter(|m| matches!(m.receiver, MethodReceiver::Class))
        {
            let methods = macros.entry(lc.name.clone()).or_default();
            if let Some(prior) = methods.iter_mut().find(|m| m.name == method.name) {
                *prior = method;
            } else {
                methods.push(method);
            }
        }
    }

    for controller in &mut app.controllers {
        let includes = &surfaces.controllers[&controller.name].direct_includes;
        if includes.is_empty() {
            continue;
        }
        let surface = &surfaces.controllers[&controller.name];
        let mut macro_definitions = HashMap::<crate::ident::Symbol, usize>::default();
        for included in &surface.includes {
            if let Some(methods) = macros.get(included) {
                for method in methods {
                    *macro_definitions.entry(method.name.clone()).or_default() += 1;
                }
            }
        }
        let mut shadowed_macros: crate::det::HashSet<_> = macro_definitions
            .into_iter()
            .filter_map(|(name, definitions)| (definitions > 1).then_some(name))
            .collect();
        shadowed_macros.extend(inherited_class_methods[&controller.name].iter().cloned());
        // Shared with this controller's own hand-written block-form
        // `around_action` pass (`ingest::controller::
        // ingest_controller`), which always runs first:
        // same owner-ident encoding, and a starting sequence number
        // picked up AFTER whatever it already placed, so a macro's own
        // block-form `around_action` never synthesizes the same method
        // name as a hand-written one on this controller.
        let around_block_owner_ident = super::controller::around_block_owner_ident(&controller.name);
        let mut around_block_seq =
            super::controller::next_around_block_seq(&controller.body, &around_block_owner_ident);
        let mut expanded: Vec<ControllerBodyItem> = Vec::new();
        for item in std::mem::take(&mut controller.body) {
            let ControllerBodyItem::Unknown { expr, leading_comments, leading_blank_line } = &item
            else {
                expanded.push(item);
                continue;
            };
            let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else {
                expanded.push(item);
                continue;
            };
            // The macro has to come from a module this controller
            // includes; a same-named method elsewhere is not it.
            let found = includes.iter().find_map(|inc| {
                macros
                    .get(inc)
                    .and_then(|ms| ms.iter().copied().find(|m| &m.name == method))
                    .map(|m| (inc.clone(), m))
            });
            let Some((module, macro_def)) = found else {
                expanded.push(item);
                continue;
            };
            // A reader beside the writer is the normal shape
            // (`def options; @options || {}; end`). The writer still
            // only stores the keyword rest, so the call is consumed.
            // An attached block never reaches this arm.
            // A refused concern is not executed. A method whose body is
            // only the keyword-rest store is still consumed: the other
            // statements stay unexpanded.
            let another_unreadable = controller.body.iter().any(|other| {
                let ControllerBodyItem::Unknown { expr: other_expr, .. } = other else {
                    return false;
                };
                let ExprNode::Send { recv: None, method: other_method, args, block: None, .. } =
                    &*other_expr.node
                else {
                    return false;
                };
                other_method == method && stored_options_init(other_expr, macro_def).is_none() && !args.is_empty()
            });
            // Not over a controller's own method of the name, which Ruby calls instead of the concern's.
            let overridden = controller.body.iter().any(|i| matches!(i, ControllerBodyItem::ClassMethod { method: m, .. } if m.name == macro_def.name));
            if let Some(init) = stored_rest_init(expr, macro_def).filter(|_| !overridden) {
                // The setter is its reader too (`self.class.permitted_accountable_attributes`), which the controller
                // answers as Rails' extend does; the class-method splice leaves a controller that called it alone.
                if !expanded.iter().chain(controller.body.iter()).any(|i| matches!(i, ControllerBodyItem::ClassMethod { method: m, .. } if m.name == macro_def.name)) {
                    let mut method = concern_class_method_copy(macro_def, &module, &Default::default());
                    method.receiver = crate::dialect::MethodReceiver::Class;
                    expanded.push(ControllerBodyItem::ClassMethod {
                        method,
                        configuration_slot: None,
                        configuration_role: None,
                        leading_comments: vec![],
                        leading_blank_line: true,
                    });
                }
                expanded.push(ControllerBodyItem::ClassIvarInit {
                    expr: init,
                    carrier: module,
                    leading_comments: leading_comments.clone(),
                    leading_blank_line: *leading_blank_line,
                });
                continue;
            }
            if method_stores_keyword_rest(macro_def) && !another_unreadable {
                if let Some(init) = stored_options_init(expr, macro_def) {
                    survey::record(&IngestError::Unsupported {
                        file: controller.name.0.as_str().to_string(),
                        message: format!(
                            "class configuration call stored: `{}`",
                            method.as_str()
                        ),
                    });
                    expanded.push(ControllerBodyItem::ClassIvarInit {
                        expr: init,
                        carrier: module,
                        leading_comments: leading_comments.clone(),
                        leading_blank_line: *leading_blank_line,
                    });
                    continue;
                }
            }
            // A keyword shape that can't be bound (see `substitute_params`) refuses the macro, like any other
            // statement that isn't filter DSL.
            let Some(body) = substitute_params(macro_def, args) else {
                survey::record(&IngestError::Unsupported {
                    file: format!("{}", controller.name.0.as_str()),
                    message: format!(
                        "class-body macro not expanded: `{}` from {} holds a statement that is not filter DSL",
                        method.as_str(),
                        module.0.as_str()
                    ),
                });
                expanded.push(item);
                continue;
            };
            let Some(body) = expand_nested_filter_macros(
                &body,
                &module,
                &macros,
                &shadowed_macros,
                &mut Vec::new(),
            )
            else {
                survey::record(&IngestError::Unsupported {
                    file: format!("{}", controller.name.0.as_str()),
                    message: format!(
                        "class-body macro not expanded: `{}` from {} holds a statement that is not filter DSL",
                        method.as_str(),
                        module.0.as_str()
                    ),
                });
                expanded.push(item);
                continue;
            };
            let param_names: Vec<crate::Symbol> =
                macro_def.params.iter().map(|p| p.name.clone()).collect();
            match expand_macro_filters(
                &body,
                &module,
                &param_names,
                &around_block_owner_ident,
                &mut around_block_seq,
            ) {
                Ok(items) => {
                    let mut comments = leading_comments.clone();
                    let mut blank = *leading_blank_line;
                    for macro_item in items {
                        match macro_item {
                            MacroFilterItem::Filter(filter) => {
                                expanded.push(ControllerBodyItem::Filter {
                                    filter,
                                    leading_comments: std::mem::take(&mut comments),
                                    leading_blank_line: std::mem::take(&mut blank),
                                });
                            }
                            // A block-form filter the macro body wraps —
                            // reconstructed in exactly the shape a
                            // hand-written `before_action(...) { ... }`
                            // would ingest as, so it stays `Unknown` and
                            // rides the SAME path through
                            // `build_filter_preamble` /
                            // `report_unrecognized_controller_macros` that
                            // a literal one takes (both read it via
                            // `lambda_filter_target`). No separate
                            // lowering to keep in step with that one.
                            MacroFilterItem::Block(expr) => {
                                expanded.push(ControllerBodyItem::Unknown {
                                    expr,
                                    leading_comments: std::mem::take(&mut comments),
                                    leading_blank_line: std::mem::take(&mut blank),
                                });
                            }
                            // A block-form `around_action` the macro body
                            // wraps — already fully lowered (synthesized
                            // method, named `Around` filter) by
                            // `controller::around_block_filter` itself,
                            // unlike `Block` above: registered on THIS
                            // controller (where the macro is called), same
                            // as a hand-written one would be.
                            MacroFilterItem::Around(filter, action) => {
                                expanded.push(ControllerBodyItem::Filter {
                                    filter,
                                    leading_comments: std::mem::take(&mut comments),
                                    leading_blank_line: std::mem::take(&mut blank),
                                });
                                expanded.push(ControllerBodyItem::Action {
                                    action,
                                    leading_comments: Vec::new(),
                                    leading_blank_line: false,
                                });
                            }
                        }
                    }
                }
                // A block-form filter's `next` that `restructure_next_in_
                // block` can't lower — narrow enough to name the actual
                // reason, and important enough to hard-fail strict mode
                // rather than silently accept an app whose filter never
                // actually runs: unlike `NotFilterDsl` just below,
                // `block_filter_from_macro_stmt` already accepted this
                // shape as a successfully expanded filter (the refusal
                // used to surface only much later, at lowering time, as
                // a silent drop with no gap at all). Survey mode keeps
                // the same shape every other refusal here has — record
                // and keep the macro call whole.
                Err(MacroExpansionRefusal::NextRestructure { method: blocked_method }) => {
                    let err = IngestError::Unsupported {
                        file: format!("{}", controller.name.0.as_str()),
                        message: format!(
                            "class-body macro not expanded: `{}` from {} holds a `{}` block whose `next` can't be restructured to an if/unless",
                            method.as_str(),
                            module.0.as_str(),
                            blocked_method.as_str()
                        ),
                    };
                    if survey::is_active() {
                        survey::record(&err);
                        expanded.push(item);
                    } else {
                        return Err(err);
                    }
                }
                // A block-form `around_action` `controller::
                // around_block_filter` recognized but refused — same
                // always-record-and-keep-whole shape as `NotFilterDsl`
                // just below (this macro call is one gap, not a hard
                // ingest failure), but with that function's own specific
                // reason instead of the generic message.
                Err(MacroExpansionRefusal::AroundRefusal(reason)) => {
                    survey::record(&IngestError::Unsupported {
                        file: format!("{}", controller.name.0.as_str()),
                        message: format!(
                            "class-body macro not expanded: `{}` from {} holds an around_action block that {reason}",
                            method.as_str(),
                            module.0.as_str()
                        ),
                    });
                    expanded.push(item);
                }
                Err(MacroExpansionRefusal::NotFilterDsl) => {
                    survey::record(&IngestError::Unsupported {
                        file: format!("{}", controller.name.0.as_str()),
                        message: format!(
                            "class-body macro not expanded: `{}` from {} holds a statement that is not filter DSL",
                            method.as_str(),
                            module.0.as_str()
                        ),
                    });
                    expanded.push(item);
                }
            }
        }
        controller.body = expanded;
    }
    Ok(())
}

/// Inline same-concern class-method calls inside a filter macro before
/// interpreting its body. Rails concerns commonly compose a macro from
/// another macro (`require_unauthenticated_access` calls
/// `allow_unauthenticated_access`, then adds its own redirect filter).
/// Each nested call is substituted with the same literal-argument rules as
/// the outer call; unknown calls, cycles, or non-filter statements remain a
/// fail-closed refusal in `expand_macro_filters`.
fn expand_nested_filter_macros(
    body: &crate::expr::Expr,
    module: &crate::ident::ClassId,
    macros: &HashMap<crate::ident::ClassId, Vec<&crate::dialect::MethodDef>>,
    shadowed: &crate::det::HashSet<crate::ident::Symbol>,
    stack: &mut Vec<crate::ident::Symbol>,
) -> Option<crate::expr::Expr> {
    use crate::expr::{Expr, ExprNode};

    const MAX_EXPANSION_STATEMENTS: usize = 4096;

    fn expand_statements(
        body: &Expr,
        module: &crate::ident::ClassId,
        macros: &HashMap<crate::ident::ClassId, Vec<&crate::dialect::MethodDef>>,
        shadowed: &crate::det::HashSet<crate::ident::Symbol>,
        stack: &mut Vec<crate::ident::Symbol>,
        remaining: &mut usize,
    ) -> Option<Vec<Expr>> {
        let statements: Vec<&Expr> = match &*body.node {
            ExprNode::Seq { exprs } => exprs.iter().collect(),
            _ => vec![body],
        };
        let mut out = Vec::new();
        for statement in statements {
            if *remaining == 0 {
                return None;
            }
            *remaining -= 1;
            let ExprNode::Send { recv: None, method, args, block: None, .. } = &*statement.node
            else {
                out.push(statement.clone());
                continue;
            };
            let Some(def) = macros
                .get(module)
                .and_then(|methods| methods.iter().find(|candidate| &candidate.name == method))
            else {
                out.push(statement.clone());
                continue;
            };
            // A call in a class method runs with the including controller
            // as `self`; another concern or the controller itself may
            // override this name. Inlining the lexical concern's version
            // would change Ruby's lookup result, so refuse the whole macro.
            if shadowed.contains(method) || stack.len() >= 32 || stack.contains(method) {
                return None;
            }
            stack.push(method.clone());
            let Some(nested) = substitute_params(def, args) else {
                stack.pop();
                return None;
            };
            let expanded =
                expand_statements(&nested, module, macros, shadowed, stack, remaining);
            stack.pop();
            out.extend(expanded?);
        }
        Some(out)
    }

    let mut remaining = MAX_EXPANSION_STATEMENTS;
    let exprs = expand_statements(body, module, macros, shadowed, stack, &mut remaining)?;
    Some(Expr::new(body.span, ExprNode::Seq { exprs }))
}

/// The macro's body with its parameters replaced by the call's
/// arguments. Positional binding, which is all these macros need: the
/// `**options` a concern macro forwards binds its trailing value. Consume
/// any call-site keyword producer before substituting that value into
/// the body; an argument marker is not part of the options Hash itself.
///
/// A parameter the call site does NOT supply still has to bind, or the
/// body keeps a free variable and `filters_from_macro_body` rejects the
/// whole macro — which is how the bare `allow_unauthenticated_access`
/// (no arguments at all, campfire's FirstRunsController) silently kept
/// `require_authentication` and made `/first_run` redirect to
/// `/session/new`, which redirects back.
///
/// What an unsupplied parameter binds to is DERIVED, not guessed. In
/// valid Ruby a trailing parameter the caller may omit is exactly one of
/// three things, and the IR distinguishes all three:
///   * it declares a default        → bind the default
///   * `*rest` (`Param::rest`)      → bind an empty Array
///   * otherwise it can only be `**rest`, which ingest models as a plain
///     trailing positional          → bind an empty Hash
///
/// The empty Hash is what makes the bare call mean what Ruby means:
/// `skip_before_action :require_authentication, **{}` is an UNSCOPED
/// skip, so the filter comes off every action rather than none.
fn stored_options_init(
    expr: &crate::expr::Expr,
    method: &crate::dialect::MethodDef,
) -> Option<crate::expr::Expr> {
    use crate::expr::{Expr, ExprNode, LValue, Literal};
    let body = match &*method.body.node {
        ExprNode::Seq { exprs } if exprs.len() == 1 => &*exprs[0].node,
        other => other,
    };
    let ExprNode::Assign { target: LValue::Ivar { name }, .. } = body else {
        return None;
    };
    let ExprNode::Send { args, .. } = &*expr.node else { return None };
    let value = match args.as_slice() {
        [] => Expr::new(expr.span, ExprNode::Hash { entries: vec![], kwargs: false }),
        [hash] => {
            let readable = match &*hash.node {
                ExprNode::Hash { entries, .. } => entries.iter().all(|(key, value)| {
                    matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { .. } })
                        && matches!(
                            &*value.node,
                            ExprNode::Lit { .. } | ExprNode::Lambda { .. } | ExprNode::Array { .. }
                        )
                }),
                ExprNode::KeywordSplat { value } => matches!(&*value.node, ExprNode::Hash { .. }),
                _ => false,
            };
            if !readable {
                return None;
            }
            let mut value = hash.clone();
            if let ExprNode::KeywordSplat { value: inner } = &*value.node {
                value = inner.clone();
            }
            value
        }
        _ => return None,
    };
    Some(Expr::new(
        expr.span,
        ExprNode::Assign {
            target: LValue::Ivar { name: name.clone() },
            value,
        },
    ))
}

/// `permitted_accountable_attributes :a, :b` on a class method that keeps its `*rest` in an ivar (maybe's
/// `@x = attrs if attrs.any?` then `@x ||= [:id]`): the call is the store, an `@x = [:a, :b]` as the class body runs.
/// Only literal arguments, whose list is the stored value as written.
fn stored_rest_init(expr: &crate::expr::Expr, method: &crate::dialect::MethodDef) -> Option<crate::expr::Expr> {
    use crate::expr::{Expr, ExprNode, LValue};
    let [param] = method.params.as_slice() else { return None };
    if !param.rest || param.keyword || method.block_param.is_some() || method.has_anonymous_block {
        return None;
    }
    // The store and, after it, at most the reader's `@x ||= default`: anything else is an effect the init would drop.
    let (first, rest): (&Expr, &[Expr]) = match &*method.body.node {
        ExprNode::Seq { exprs } => (exprs.first()?, &exprs[1..]),
        _ => (&method.body, &[]),
    };
    let reads_rest = |e: &Expr| matches!(&*e.node, ExprNode::Var { name, .. } if name == &param.name);
    let store = match &*first.node {
        ExprNode::If { cond, then_branch, else_branch }
            if matches!(&*cond.node, ExprNode::Send { recv: Some(r), method, args, block: None, .. } if method.as_str() == "any?" && args.is_empty() && reads_rest(r))
                && matches!(&*else_branch.node, ExprNode::Lit { value: crate::expr::Literal::Nil }) =>
        {
            then_branch
        }
        _ => return None,
    };
    let ExprNode::Assign { target: LValue::Ivar { name }, value } = &*store.node else { return None };
    if !reads_rest(value) {
        return None;
    }
    let reads_slot = |e: &Expr| matches!(&*e.node, ExprNode::Ivar { name: n } if n == name);
    let only_its_reader = match rest {
        [] => true,
        [read] => match &*read.node {
            ExprNode::OpAssign { target: LValue::Ivar { name: n }, op: crate::expr::OpAssignOp::OrOr, .. } => n == name,
            _ => reads_slot(read),
        },
        _ => false,
    };
    if !only_its_reader {
        return None;
    }
    let ExprNode::Send { args, block: None, .. } = &*expr.node else { return None };
    // A literal that is truthy: `attrs.any?` is false for a list of nil and false, which keeps the reader's default.
    if args.is_empty()
        || !args.iter().all(|a| {
            matches!(&*a.node, ExprNode::Hash { .. } | ExprNode::Array { .. })
                || matches!(&*a.node, ExprNode::Lit { value } if !matches!(value, crate::expr::Literal::Nil | crate::expr::Literal::Bool { value: false }))
        })
    {
        return None;
    }
    let list = Expr::new(expr.span, ExprNode::Array { elements: args.clone(), style: Default::default() });
    Some(Expr::new(expr.span, ExprNode::Assign { target: LValue::Ivar { name: name.clone() }, value: list }))
}

fn method_stores_keyword_rest(method: &crate::dialect::MethodDef) -> bool {
    use crate::expr::{ExprNode, LValue};
    let [param] = method.params.as_slice() else { return false };
    if method.block_param.is_some() || method.has_anonymous_block {
        return false;
    }
    let body = match &*method.body.node {
        ExprNode::Seq { exprs } if exprs.len() == 1 => &*exprs[0].node,
        other => other,
    };
    matches!(body, ExprNode::Assign { target: LValue::Ivar { .. }, value }
        if matches!(&*value.node, ExprNode::Var { name, .. } if name == &param.name))
}

fn substitute_params(
    macro_def: &crate::dialect::MethodDef,
    args: &[crate::expr::Expr],
) -> Option<crate::expr::Expr> {
    use crate::expr::ExprNode;

    fn replace(expr: &mut crate::expr::Expr, bindings: &[(crate::ident::Symbol, crate::expr::Expr)]) {
        if let ExprNode::Var { name, .. } = &*expr.node {
            if let Some((_, value)) = bindings.iter().find(|(n, _)| n == name) {
                *expr = value.clone();
                return;
            }
        }
        expr.node.for_each_child_mut(&mut |child| replace(child, bindings));
    }

    let span = macro_def.body.span;
    // `options = actions.extract_options!` on the `*actions` parameter:
    // the trailing Hash of the call is the options, everything before it
    // the actions. Bound here because after substitution the receiver is
    // an Array literal and `actions` below must not still hold the Hash.
    let mut body = macro_def.body.clone();
    let mut extracted: Vec<(crate::ident::Symbol, crate::expr::Expr)> = Vec::new();
    if let (ExprNode::Seq { exprs }, Some((rest_index, rest))) = (
        &mut *body.node,
        macro_def.params.iter().enumerate().find(|(_, p)| p.rest),
    ) {
        let taken = match exprs.first().map(|e| &*e.node) {
            Some(ExprNode::Assign {
                target: crate::expr::LValue::Var { name, .. },
                value,
            }) => match &*value.node {
                ExprNode::Send { recv: Some(r), method, args: a, block: None, .. }
                    if method.as_str() == "extract_options!"
                        && a.is_empty()
                        && matches!(&*r.node, ExprNode::Var { name: n, .. } if n == &rest.name) =>
                {
                    Some(name.clone())
                }
                _ => None,
            },
            _ => None,
        };
        // `*%i[a b]` spreads its elements; any other splat's actions are
        // unknown here, so the statement stays and the macro is refused
        // rather than expanded with those actions missing.
        let spread: Option<Vec<crate::expr::Expr>> = args
            .get(rest_index..)
            .unwrap_or(&[])
            .iter()
            .map(|a| match &*a.node {
                ExprNode::Splat { value } => match &*value.node {
                    ExprNode::Array { elements, .. } => Some(elements.clone()),
                    _ => None,
                },
                _ => Some(vec![a.clone()]),
            })
            .collect::<Option<Vec<_>>>()
            .map(|groups| groups.concat());
        if let (Some(options_name), Some(mut positional)) = (taken, spread) {
            exprs.remove(0);
            let options = match positional.last().map(|a| match &*a.node {
                ExprNode::KeywordSplat { value } => matches!(&*value.node, ExprNode::Hash { .. }),
                ExprNode::Hash { .. } => true,
                _ => false,
            }) {
                Some(true) => {
                    let last = positional.pop().expect("checked");
                    match &*last.node {
                        ExprNode::KeywordSplat { value } => value.clone(),
                        _ => last,
                    }
                }
                _ => crate::expr::Expr::new(span, ExprNode::Hash { entries: vec![], kwargs: false }),
            };
            extracted.push((options_name, options));
            extracted.push((
                rest.name.clone(),
                crate::expr::Expr::new(
                    span,
                    ExprNode::Array { elements: positional, style: Default::default() },
                ),
            ));
        }
    }
    // A NAMED keyword param — one the source declared `name:`/`name:
    // default`, whether or not `library_class` kept it honest
    // (`p.keyword`) or flattened it to a positional-with-default
    // (`p.from_keyword`, see that flag's doc) — has to bind BY NAME from
    // the call's trailing keyword producer, not by position: positional
    // binding alone is what let `retire_endpoint '2022-11-14', only:
    // [:index]` (a `sunset: nil` keyword beside a forwarded `**kwargs`)
    // bind `sunset` to the whole `{only: [:index]}` options Hash and
    // `kwargs` to `{}`, losing the filter's scope and emitting Ruby that
    // does not even parse (`headers['Sunset'] = only: [:index] if
    // only: [:index]`). Every shape below this check still has zero or
    // one keyword-ish param (bare `**options`/`**kwargs`, no named
    // keyword beside it), where positional binding already does the
    // right thing — that branch is untouched so those shapes keep
    // emitting byte-for-byte what they did before.
    let has_named_keyword = macro_def.params.iter().any(|p| {
        !extracted.iter().any(|(n, _)| n == &p.name) && ((p.keyword && !p.rest) || p.from_keyword)
    });
    let mut bindings: Vec<(crate::ident::Symbol, crate::expr::Expr)> = if has_named_keyword {
        bind_params_by_name(macro_def, args, &extracted, span)?
    } else {
        macro_def
            .params
            .iter()
            .enumerate()
            .map(|(i, p)| {
                if let Some((_, v)) = extracted.iter().find(|(n, _)| n == &p.name) {
                    return (p.name.clone(), v.clone());
                }
                let value = match args.get(i) {
                    Some(a) => match &*a.node {
                        ExprNode::KeywordSplat { value } => value.clone(),
                        _ => a.clone(),
                    },
                    None if p.default.is_some() => p.default.clone().expect("checked"),
                    // `p.rest` alone doesn't say which: `library_class`'s
                    // `body_forwards_rest` keeps a literally-forwarded
                    // `**kwrest` as `Param::keyword(name, None); p.rest =
                    // true` (NOT flattened to the `from_kwrest`
                    // positional-with-`{}`-default this match's `None =>`
                    // arm below exists for) when the def's own source calls
                    // `(**name)`/`, **name)` — exactly the
                    // `before_action(**kwargs) { ... }` shape a block-form
                    // filter macro forwards through. `p.keyword` is what
                    // tells the two apart: only a plain `*rest` (`keyword:
                    // false`) binds an empty Array when the caller omits
                    // it; a kept `**kwrest` (`keyword: true`) means `{}`,
                    // same as the flattened/defaulted shape just below.
                    None if p.rest && !p.keyword => crate::expr::Expr::new(
                        span,
                        ExprNode::Array { elements: vec![], style: Default::default() },
                    ),
                    None => crate::expr::Expr::new(
                        span,
                        ExprNode::Hash { entries: vec![], kwargs: false },
                    ),
                };
                (p.name.clone(), value)
            })
            .collect()
    };
    let extra: Vec<_> = extracted
        .into_iter()
        .filter(|(n, _)| !bindings.iter().any(|(b, _)| b == n))
        .collect();
    bindings.extend(extra);
    // Collect conditionals whose condition reads a parameter that the macro
    // body reassigns, BEFORE `replace` turns those parameter reads into their
    // initial/default literals. Folding them here would freeze the pre-reassignment
    // value before `expand_macro_filters` evaluates the reassignment.
    let reassigned_locals = collect_assigned_local_names(&body);
    let blocked_if_spans = collect_ifs_reading_any(&body, &reassigned_locals);
    let initial_locals: crate::det::HashSet<crate::ident::Symbol> =
        bindings.iter().map(|(n, _)| n.clone()).collect();
    replace(&mut body, &bindings);
    flatten_literal_keyword_splats(&mut body);
    fold_literal_hash_reads(&mut body);
    fold_literal_conditionals(&mut body, &blocked_if_spans, &initial_locals);
    Some(body)
}

fn holds_lambda(e: &crate::expr::Expr) -> bool {
    if matches!(&*e.node, crate::expr::ExprNode::Lambda { .. }) {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found = found || holds_lambda(c));
    found
}

/// `before_action :guard, **{ unless: … }`, as a forwarded `**options` reads once bound to the call's literal
/// keywords: the keywords themselves, which the filter reader takes (`guard_feature(**options)` in maybe).
fn flatten_literal_keyword_splats(expr: &mut crate::expr::Expr) {
    use crate::expr::ExprNode;
    expr.node.for_each_child_mut(&mut |c| flatten_literal_keyword_splats(c));
    let ExprNode::Send { args, .. } = &mut *expr.node else { return };
    for arg in args.iter_mut() {
        if let ExprNode::KeywordSplat { value } = &*arg.node
            && let ExprNode::Hash { entries, .. } = &*value.node
        {
            let entries = entries.clone();
            *arg = crate::expr::Expr::new(arg.span, ExprNode::Hash { entries, kwargs: true });
        }
    }
}

/// True for the call-site expression that supplies keyword arguments —
/// a trailing bare-kwargs Hash (`only: [:index]`, `KeywordHashNode` in
/// the Ruby parser) or an explicit `**`-splat. An explicit `{...} =>`
/// Hash literal (`kwargs: false`) is a plain positional argument, not
/// this — see `ExprNode::Hash`'s doc.
fn is_keyword_producer(e: &crate::expr::Expr) -> bool {
    matches!(
        &*e.node,
        crate::expr::ExprNode::Hash { kwargs: true, .. } | crate::expr::ExprNode::KeywordSplat { .. }
    )
}

/// `substitute_params`'s binding when the macro declares at least one
/// NAMED keyword parameter (kept honest or flattened — see
/// `has_named_keyword`'s comment at the call site). Binds the way Ruby
/// does: positionals from the call's positional args (required,
/// optional-with-default, and at most one `*rest` gathering the
/// middle); named keywords from the call's trailing keyword producer BY
/// NAME, applying defaults when the caller omits one; a trailing
/// `**rest` (kept honest or flattened to `from_kwrest`) collects
/// whatever keys the named params didn't consume.
///
/// Returns `None` — refuse the macro, caller keeps the gap — the moment
/// a shape can't be read back statically: a required keyword the call
/// omits, an unknown keyword with no `**rest` to catch it, a keyword
/// producer that isn't a literal Hash (names unreadable), a computed
/// key (might be any name), or too many/few positional arguments. Never
/// guesses.
fn bind_params_by_name(
    macro_def: &crate::dialect::MethodDef,
    args: &[crate::expr::Expr],
    extracted: &[(crate::ident::Symbol, crate::expr::Expr)],
    span: crate::span::Span,
) -> Option<Vec<(crate::ident::Symbol, crate::expr::Expr)>> {
    use crate::expr::{Expr, ExprNode, Literal};

    let remaining: Vec<&crate::dialect::Param> = macro_def
        .params
        .iter()
        .filter(|p| !extracted.iter().any(|(n, _)| n == &p.name))
        .collect();

    // A real `**kwrest` (`p.keyword && p.rest`) or one `library_class`
    // flattened to a positional default of `{}` (`p.from_kwrest`) — same
    // binding either way, only the emitted shape differs.
    let is_kwrest = |p: &crate::dialect::Param| (p.keyword && p.rest) || p.from_kwrest;
    // A named keyword (`sunset: nil`, required `at:`), kept honest or
    // flattened to a positional default — see `has_named_keyword`.
    let is_named_keyword = |p: &crate::dialect::Param| (p.keyword && !p.rest) || p.from_keyword;

    let positional_params: Vec<&crate::dialect::Param> = remaining
        .iter()
        .copied()
        .filter(|p| !is_kwrest(p) && !is_named_keyword(p))
        .collect();
    let named_keyword_params: Vec<&crate::dialect::Param> =
        remaining.iter().copied().filter(|p| is_named_keyword(p)).collect();
    let kwrest_param: Option<&crate::dialect::Param> = remaining.iter().copied().find(|p| is_kwrest(p));

    // The call's trailing keyword producer, split off the positional
    // args it does not belong to.
    let (positional_args, kw_source): (&[Expr], Option<&Expr>) = match args.last() {
        Some(last) if is_keyword_producer(last) => (&args[..args.len() - 1], Some(last)),
        _ => (args, None),
    };

    // A positional `*splat` at the call site (`retire_endpoint *dates,
    // only: [:index]`) has an element count that isn't known here —
    // binding it to a single param slot would guess (and the resulting
    // body would read `headers['Deprecation'] = *dates`, which isn't
    // what Ruby assigns). Refuse rather than guess; the only splat this
    // function spreads is the literal-array one `substitute_params`
    // already handles for the `extract_options!` rest, above.
    if positional_args.iter().any(|a| matches!(&*a.node, ExprNode::Splat { .. })) {
        return None;
    }

    // --- positional: required / optional-with-default / one `*rest` ---
    let rest_pos = positional_params.iter().position(|p| p.rest && !p.keyword);
    let mut positional_bindings: Vec<(crate::ident::Symbol, Expr)> = Vec::new();
    if let Some(rest_pos) = rest_pos {
        let leading = &positional_params[..rest_pos];
        let rest_param = positional_params[rest_pos];
        let posts = &positional_params[rest_pos + 1..];
        if positional_args.len() < posts.len() {
            return None; // not enough args left for the required posts
        }
        let split = positional_args.len() - posts.len();
        let (for_leading_and_rest, for_posts) = positional_args.split_at(split);
        let mut cursor = 0;
        for p in leading {
            if cursor < for_leading_and_rest.len() {
                positional_bindings.push((p.name.clone(), for_leading_and_rest[cursor].clone()));
                cursor += 1;
            } else if let Some(default) = &p.default {
                positional_bindings.push((p.name.clone(), default.clone()));
            } else {
                return None; // a required positional the call doesn't supply
            }
        }
        let rest_elements: Vec<Expr> = for_leading_and_rest[cursor..].to_vec();
        positional_bindings.push((
            rest_param.name.clone(),
            Expr::new(span, ExprNode::Array { elements: rest_elements, style: Default::default() }),
        ));
        for (p, a) in posts.iter().zip(for_posts.iter()) {
            positional_bindings.push((p.name.clone(), a.clone()));
        }
    } else {
        if positional_args.len() > positional_params.len() {
            return None; // too many positional arguments
        }
        let mut cursor = 0;
        for p in &positional_params {
            if cursor < positional_args.len() {
                positional_bindings.push((p.name.clone(), positional_args[cursor].clone()));
                cursor += 1;
            } else if let Some(default) = &p.default {
                positional_bindings.push((p.name.clone(), default.clone()));
            } else {
                return None; // a required positional the call doesn't supply
            }
        }
    }

    // --- keyword: named params by name, `**rest` gets the leftovers ---
    let entries: Vec<(Expr, Expr)> = match kw_source {
        None => Vec::new(),
        Some(src) => {
            let hash_entries = match &*src.node {
                ExprNode::Hash { entries, .. } => Some(entries),
                ExprNode::KeywordSplat { value } => match &*value.node {
                    ExprNode::Hash { entries, .. } => Some(entries),
                    // A forwarded, non-literal keyword bundle (`**var`):
                    // the names it carries aren't known here, and a
                    // named param needs its name — refuse rather than
                    // guess which key is which.
                    _ => None,
                },
                _ => None,
            };
            let Some(hash_entries) = hash_entries else { return None };
            // A computed key might be any name — same reason.
            if hash_entries
                .iter()
                .any(|(k, _)| !matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { .. } }))
            {
                return None;
            }
            hash_entries.clone()
        }
    };
    let key_name = |e: &Expr| match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        _ => None,
    };
    let mut consumed = vec![false; entries.len()];
    let mut keyword_bindings: Vec<(crate::ident::Symbol, Expr)> = Vec::new();
    for p in &named_keyword_params {
        // A repeated key's LAST entry wins, as Ruby's own Hash literal
        // construction already collapsed it by the time the call runs.
        let found = entries
            .iter()
            .enumerate()
            .rev()
            .find(|(i, (k, _))| !consumed[*i] && key_name(k).as_ref() == Some(&p.name));
        match found {
            Some((_, (_, v))) => {
                // Every entry sharing this name is spent, not just the
                // last one: Ruby's own Hash literal construction already
                // collapsed the earlier duplicates by the time the call
                // runs, so none of them is real data left over for
                // `**rest` — only the bound value is.
                for (j, (k, _)) in entries.iter().enumerate() {
                    if key_name(k).as_ref() == Some(&p.name) {
                        consumed[j] = true;
                    }
                }
                keyword_bindings.push((p.name.clone(), v.clone()));
            }
            None => match &p.default {
                Some(default) => keyword_bindings.push((p.name.clone(), default.clone())),
                None => return None, // a required keyword the call omits
            },
        }
    }
    let leftover: Vec<(Expr, Expr)> = entries
        .iter()
        .enumerate()
        .filter(|(i, _)| !consumed[*i])
        .map(|(_, kv)| kv.clone())
        .collect();
    match kwrest_param {
        Some(p) => {
            // An empty leftover still needs a value bound to the kwrest
            // param, but `kwargs: true` (bare trailing-kwargs form) on
            // zero entries emits nothing at all — wrapped in a `**`
            // splat at the call site, that's `before_action(**)`, which
            // `ruby -c` refuses to parse. `kwargs: false` emits the
            // explicit `{}` a double-splat can actually take.
            let kwargs = !leftover.is_empty();
            keyword_bindings
                .push((p.name.clone(), Expr::new(span, ExprNode::Hash { entries: leftover, kwargs })));
        }
        // A keyword the call passes that no named param claims, and
        // nothing left to catch it — the macro's `**rest` is gone, the
        // keyword wouldn't go anywhere real Ruby wouldn't error on too.
        None if !leftover.is_empty() => return None,
        None => {}
    }

    let mut bindings = positional_bindings;
    bindings.extend(keyword_bindings);
    Some(bindings)
}

/// `{only: [:a]}[:if]` → the value, or nil for an absent key — what the
/// read means once `options` is bound to the call's literal Hash.
fn fold_literal_hash_reads(expr: &mut crate::expr::Expr) {
    use crate::expr::{ExprNode, Literal};
    expr.node.for_each_child_mut(&mut |c| fold_literal_hash_reads(c));
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*expr.node else {
        return;
    };
    let (ExprNode::Hash { entries, .. }, [key]) = (&*r.node, args.as_slice()) else { return };
    let ExprNode::Lit { value: Literal::Sym { value: k } } = &*key.node else { return };
    if method.as_str() != "[]" {
        return;
    }
    // A computed or `**` key might be this one: leave the read, and the
    // filter it feeds is refused instead of losing its guard.
    if entries.iter().any(|(ek, _)| !matches!(&*ek.node, ExprNode::Lit { .. })) {
        return;
    }
    // A repeated key reads its last value, as in Ruby.
    let found = entries.iter().rev().find_map(|(ek, ev)| match &*ek.node {
        ExprNode::Lit { value: Literal::Sym { value } } if value == k => Some(ev.clone()),
        _ => None,
    });
    *expr = found.unwrap_or_else(|| {
        crate::expr::Expr::new(expr.span, ExprNode::Lit { value: Literal::Nil })
    });
}

/// Collect all plain local variable names assigned anywhere in `expr`.
fn collect_assigned_local_names(expr: &crate::expr::Expr) -> crate::det::HashSet<crate::ident::Symbol> {
    use crate::expr::{ExprNode, LValue};
    fn is_plain_local(name: &crate::ident::Symbol) -> bool {
        let s = name.as_str();
        !s.starts_with("@@") && !s.starts_with('$')
    }
    fn walk(expr: &crate::expr::Expr, out: &mut crate::det::HashSet<crate::ident::Symbol>) {
        match &*expr.node {
            ExprNode::Assign { target: LValue::Var { name, .. }, .. }
            | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => {
                if is_plain_local(name) {
                    out.insert(name.clone());
                }
            }
            ExprNode::MultiAssign { targets, .. } => {
                for target in targets {
                    if let LValue::Var { name, .. } = target
                        && is_plain_local(name)
                    {
                        out.insert(name.clone());
                    }
                }
            }
            ExprNode::Let { name, .. } => {
                if is_plain_local(name) {
                    out.insert(name.clone());
                }
            }
            _ => {}
        }
        expr.node.for_each_child(&mut |c| walk(c, out));
    }
    let mut out = crate::det::HashSet::default();
    walk(expr, &mut out);
    out
}

/// Collect the spans of `ExprNode::If` nodes whose condition references any
/// variable in `names`.
fn collect_ifs_reading_any(
    expr: &crate::expr::Expr,
    names: &crate::det::HashSet<crate::ident::Symbol>,
) -> crate::det::HashSet<crate::span::Span> {
    use crate::expr::ExprNode;
    if names.is_empty() {
        return crate::det::HashSet::default();
    }
    fn reads_any(expr: &crate::expr::Expr, names: &crate::det::HashSet<crate::ident::Symbol>) -> bool {
        if let ExprNode::Var { name, .. } = &*expr.node
            && names.contains(name)
        {
            return true;
        }
        let mut found = false;
        expr.node.for_each_child(&mut |c| found |= reads_any(c, names));
        found
    }
    fn walk(
        expr: &crate::expr::Expr,
        names: &crate::det::HashSet<crate::ident::Symbol>,
        out: &mut crate::det::HashSet<crate::span::Span>,
    ) {
        if let ExprNode::If { cond, .. } = &*expr.node
            && reads_any(cond, names)
        {
            out.insert(expr.span);
        }
        expr.node.for_each_child(&mut |c| walk(c, names, out));
    }
    let mut out = crate::det::HashSet::default();
    walk(expr, names, &mut out);
    out
}

/// `true ? :a : :b` / `if false; ...; else ...; end` once macro parameters
/// have been substituted with literals: replace with the statically chosen
/// branch so filter macros like
/// `around_action(render_steps ? :a : :b, only: only)` expand cleanly.
///
/// Any local assigned only in the discarded branch (not yet bound in scope
/// and not already defined by the kept branch) is declared as `nil` ahead of
/// the kept expression, matching Ruby's parse-time local scoping without
/// overwriting existing bindings.
fn fold_literal_conditionals(
    expr: &mut crate::expr::Expr,
    blocked_if_spans: &crate::det::HashSet<crate::span::Span>,
    initial_locals: &crate::det::HashSet<crate::ident::Symbol>,
) {
    use crate::expr::{Expr, ExprNode, LValue, Literal};
    use crate::ident::{Symbol, VarId};

    fn is_plain_local(name: &Symbol) -> bool {
        let s = name.as_str();
        !s.starts_with("@@") && !s.starts_with('$')
    }

    fn literal_truthiness(cond: &Expr) -> Option<bool> {
        match &*cond.node {
            ExprNode::Lit { value: Literal::Bool { value } } => Some(*value),
            ExprNode::Lit { value: Literal::Nil } => Some(false),
            ExprNode::Lit {
                value:
                    Literal::Int { .. }
                    | Literal::Float { .. }
                    | Literal::Str { .. }
                    | Literal::Sym { .. }
                    | Literal::Regex { .. },
            } => Some(true),
            _ => None,
        }
    }

    /// Locals declared in the same Ruby scope as `expr` (not descending into
    /// nested `Lambda` bodies, whose fresh locals do not escape outward).
    fn same_scope_assigned_locals(expr: &Expr, out: &mut Vec<(VarId, Symbol)>) {
        let mut push = |id: VarId, name: &Symbol| {
            if is_plain_local(name) && !out.iter().any(|(_, n)| n == name) {
                out.push((id, name.clone()));
            }
        };
        match &*expr.node {
            ExprNode::Lambda { extra_params, .. } => {
                for p in extra_params {
                    if let Some(default) = &p.default {
                        same_scope_assigned_locals(default, out);
                    }
                }
                return;
            }
            ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => {
                if let LValue::Var { id, name } = target {
                    push(*id, name);
                }
            }
            ExprNode::MultiAssign { targets, .. } => {
                for target in targets {
                    if let LValue::Var { id, name } = target {
                        push(*id, name);
                    }
                }
            }
            ExprNode::Let { id, name, .. } => push(*id, name),
            ExprNode::BeginRescue { rescues, .. } => {
                for r in rescues {
                    if let Some(binding) = &r.binding {
                        push(VarId(0), binding);
                    }
                }
            }
            ExprNode::CaseMatch { arms, .. } => {
                let mut bound = Vec::new();
                for arm in arms {
                    arm.pattern.bound_names(&mut bound);
                }
                for name in bound {
                    push(VarId(0), &name);
                }
            }
            ExprNode::MatchPredicate { pattern, .. } | ExprNode::MatchRequired { pattern, .. } => {
                let mut bound = Vec::new();
                pattern.bound_names(&mut bound);
                for name in bound {
                    push(VarId(0), &name);
                }
            }
            _ => {}
        }
        expr.node.for_each_child(&mut |c| same_scope_assigned_locals(c, out));
    }

    fn collect_var_reads(expr: &Expr, out: &mut crate::det::HashSet<Symbol>) {
        if let ExprNode::Var { name, .. } = &*expr.node
            && is_plain_local(name)
        {
            out.insert(name.clone());
        }
        expr.node.for_each_child(&mut |c| collect_var_reads(c, out));
    }

    fn record_lvalue_locals(target: &LValue, known: &mut crate::det::HashSet<Symbol>) {
        if let LValue::Var { name, .. } = target
            && is_plain_local(name)
        {
            known.insert(name.clone());
        }
    }

    fn fold_inner(
        expr: &mut Expr,
        known: &mut crate::det::HashSet<Symbol>,
        blocked: &crate::det::HashSet<crate::span::Span>,
        in_loop: bool,
    ) {
        let span = expr.span;
        match &mut *expr.node {
            ExprNode::Lambda {
                params,
                rest_param,
                extra_params,
                block_param,
                block_locals,
                body,
                ..
            } => {
                for p in extra_params.iter_mut() {
                    if let Some(default) = &mut p.default {
                        fold_inner(default, known, blocked, in_loop);
                    }
                }
                let mut inner_known = known.clone();
                inner_known.extend(params.iter().cloned());
                inner_known.extend(rest_param.iter().cloned());
                inner_known.extend(extra_params.iter().map(|p| p.name.clone()));
                inner_known.extend(block_param.iter().cloned());
                inner_known.extend(block_locals.iter().cloned());
                fold_inner(body, &mut inner_known, blocked, false);
                return;
            }
            ExprNode::While { cond, body, .. } => {
                fold_inner(cond, known, blocked, true);
                fold_inner(body, known, blocked, true);
                return;
            }
            ExprNode::Assign { target, value } | ExprNode::OpAssign { target, value, .. } => {
                record_lvalue_locals(target, known);
                match target {
                    LValue::Attr { recv, .. } => fold_inner(recv, known, blocked, in_loop),
                    LValue::Index { recv, index } => {
                        fold_inner(recv, known, blocked, in_loop);
                        fold_inner(index, known, blocked, in_loop);
                    }
                    _ => {}
                }
                fold_inner(value, known, blocked, in_loop);
                return;
            }
            ExprNode::MultiAssign { targets, value } => {
                for target in targets.iter() {
                    record_lvalue_locals(target, known);
                }
                for target in targets.iter_mut() {
                    match target {
                        LValue::Attr { recv, .. } => fold_inner(recv, known, blocked, in_loop),
                        LValue::Index { recv, index } => {
                            fold_inner(recv, known, blocked, in_loop);
                            fold_inner(index, known, blocked, in_loop);
                        }
                        _ => {}
                    }
                }
                fold_inner(value, known, blocked, in_loop);
                return;
            }
            ExprNode::Let { name, value, body, .. } => {
                fold_inner(value, known, blocked, in_loop);
                if is_plain_local(name) {
                    known.insert(name.clone());
                }
                fold_inner(body, known, blocked, in_loop);
                return;
            }
            ExprNode::BeginRescue { body, rescues, else_branch, ensure, .. } => {
                fold_inner(body, known, blocked, in_loop);
                for r in rescues.iter_mut() {
                    for c in &mut r.classes {
                        fold_inner(c, known, blocked, in_loop);
                    }
                    if let Some(binding) = &r.binding
                        && is_plain_local(binding)
                    {
                        known.insert(binding.clone());
                    }
                    fold_inner(&mut r.body, known, blocked, in_loop);
                }
                if let Some(eb) = else_branch.as_mut() {
                    fold_inner(eb, known, blocked, in_loop);
                }
                if let Some(en) = ensure.as_mut() {
                    fold_inner(en, known, blocked, in_loop);
                }
                return;
            }
            ExprNode::CaseMatch { scrutinee, arms, else_body } => {
                fold_inner(scrutinee, known, blocked, in_loop);
                for arm in arms.iter_mut() {
                    arm.pattern.for_each_expr_mut(&mut |c| fold_inner(c, known, blocked, in_loop));
                    let mut bound = Vec::new();
                    arm.pattern.bound_names(&mut bound);
                    known.extend(bound.into_iter().filter(is_plain_local));
                    if let Some((_, g)) = arm.guard.as_mut() {
                        fold_inner(g, known, blocked, in_loop);
                    }
                    fold_inner(&mut arm.body, known, blocked, in_loop);
                }
                if let Some(eb) = else_body.as_mut() {
                    fold_inner(eb, known, blocked, in_loop);
                }
                return;
            }
            ExprNode::MatchPredicate { value, pattern }
            | ExprNode::MatchRequired { value, pattern } => {
                fold_inner(value, known, blocked, in_loop);
                pattern.for_each_expr_mut(&mut |c| fold_inner(c, known, blocked, in_loop));
                let mut bound = Vec::new();
                pattern.bound_names(&mut bound);
                known.extend(bound.into_iter().filter(is_plain_local));
                return;
            }
            ExprNode::If { cond, then_branch, else_branch } => {
                fold_inner(cond, known, blocked, in_loop);
                let truthy = (!blocked.contains(&span)).then(|| literal_truthiness(cond)).flatten();
                let Some(truthy) = truthy else {
                    fold_inner(then_branch, known, blocked, in_loop);
                    fold_inner(else_branch, known, blocked, in_loop);
                    return;
                };
                let before_kept = known.clone();
                let (mut kept, discarded) = if truthy {
                    (then_branch.clone(), else_branch.clone())
                } else {
                    (else_branch.clone(), then_branch.clone())
                };
                let mut discarded_locals = Vec::new();
                same_scope_assigned_locals(&discarded, &mut discarded_locals);

                let mut kept_known = before_kept.clone();
                fold_inner(&mut kept, &mut kept_known, blocked, in_loop);

                let mut kept_assigned_vec = Vec::new();
                same_scope_assigned_locals(&kept, &mut kept_assigned_vec);
                let kept_assigned: crate::det::HashSet<Symbol> =
                    kept_assigned_vec.into_iter().map(|(_, n)| n).collect();
                let kept_reads = if truthy {
                    crate::det::HashSet::default()
                } else {
                    let mut reads = crate::det::HashSet::default();
                    collect_var_reads(&kept, &mut reads);
                    reads
                };

                let fresh: Vec<(VarId, Symbol)> = discarded_locals
                    .iter()
                    .filter(|(_, name)| {
                        !before_kept.contains(name)
                            && if truthy {
                                !kept_assigned.contains(name)
                            } else {
                                !kept_assigned.contains(name) || kept_reads.contains(name)
                            }
                    })
                    .cloned()
                    .collect();

                if !fresh.is_empty() && in_loop {
                    // Inside a loop, emitting `x = nil` ahead of `kept` could
                    // overwrite a value assigned later in an earlier iteration.
                    // Leave the `if` intact so Ruby's parse-time scoping applies.
                    fold_inner(then_branch, known, blocked, in_loop);
                    fold_inner(else_branch, known, blocked, in_loop);
                    return;
                }

                known.extend(kept_known);
                for (_, name) in discarded_locals {
                    known.insert(name);
                }

                *expr = if fresh.is_empty() {
                    kept
                } else {
                    let kept_span = kept.span;
                    let mut exprs: Vec<Expr> = fresh
                        .into_iter()
                        .map(|(id, name)| {
                            let nil = Expr::new(kept_span, ExprNode::Lit { value: Literal::Nil });
                            Expr::new(
                                kept_span,
                                ExprNode::Assign { target: LValue::Var { id, name }, value: nil },
                            )
                        })
                        .collect();
                    exprs.push(kept);
                    Expr::new(kept_span, ExprNode::Seq { exprs })
                };
                return;
            }
            _ => {}
        }
        expr.node.for_each_child_mut(&mut |c| fold_inner(c, known, blocked, in_loop));
    }

    let mut known = initial_locals.clone();
    fold_inner(expr, &mut known, blocked_if_spans, false);
}

/// Every filter the macro body declares, or None if any statement in it
/// is something else. The IR twin of `parse_filter_call`, which reads
/// prism nodes — by this point the concern's body is already lowered.
pub(super) fn filters_from_macro_body(
    body: &crate::expr::Expr,
    module: &crate::ident::ClassId,
) -> Option<Vec<crate::dialect::Filter>> {
    use crate::expr::ExprNode;

    let mut out = Vec::new();
    let statements: Vec<&crate::expr::Expr> = match &*body.node {
        ExprNode::Seq { exprs } => exprs.iter().collect(),
        _ => vec![body],
    };
    for stmt in statements {
        out.extend(filter_from_send(stmt, module)?);
    }
    if out.is_empty() { None } else { Some(out) }
}

fn filter_from_send(
    expr: &crate::expr::Expr,
    module: &crate::ident::ClassId,
) -> Option<Vec<crate::dialect::Filter>> {
    use crate::dialect::{Filter, FilterKind};
    use crate::expr::{ExprNode, Literal};

    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else {
        return None;
    };
    let kind = match method.as_str() {
        "before_action" | "prepend_before_action" | "append_before_action" => FilterKind::Before,
        "around_action" | "append_around_action" | "prepend_around_action" => FilterKind::Around,
        "after_action" | "append_after_action" => FilterKind::After,
        "skip_before_action" => FilterKind::Skip,
        "skip_around_action" => FilterKind::SkipAround,
        "skip_after_action" => FilterKind::SkipAfter,
        _ => return None,
    };

    let sym_of = |e: &crate::expr::Expr| match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        _ => None,
    };
    // `only:` / `except:` actions, a Symbol or String each as Rails takes
    // them. None when any is something else: dropping it would narrow
    // the list, or empty it into an unscoped filter.
    let action_of = |e: &crate::expr::Expr| match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(crate::ident::Symbol::from(value.as_str())),
        _ => None,
    };
    let sym_list = |e: &crate::expr::Expr| -> Option<Vec<crate::ident::Symbol>> {
        match &*e.node {
            ExprNode::Array { elements, .. } => elements.iter().map(&action_of).collect(),
            _ => action_of(e).map(|a| vec![a]),
        }
    };

    let mut targets: Vec<(crate::ident::Symbol, crate::span::Span)> = Vec::new();
    let mut only: Vec<crate::ident::Symbol> = Vec::new();
    let mut except: Vec<crate::ident::Symbol> = Vec::new();
    let mut only_present = false;
    let mut prepend = matches!(method.as_str(), "prepend_before_action" | "prepend_around_action");
    let (mut if_cond, mut unless_cond, mut if_cond_expr, mut unless_cond_expr) = (None, None, None, None);
    for arg in args {
        if let Some(sym) = sym_of(arg) {
            targets.push((sym, arg.span));
            continue;
        }
        // Macro substitution has already bound this keyword producer. Keep
        // the existing literal-options contract without guessing dynamic data.
        let arg = match &*arg.node {
            ExprNode::KeywordSplat { value } => value,
            _ => arg,
        };
        let ExprNode::Hash { entries, .. } = &*arg.node else {
            // An argument that is neither a target nor an options hash
            // (a forwarded parameter the call site never supplied, say)
            // means this macro was written for a shape not modeled here.
            return None;
        };
        for (key, value) in entries {
            match sym_of(key).as_ref().map(|k| k.as_str().to_string()).as_deref() {
                Some("only") => {
                    only_present = true;
                    only = sym_list(value)?;
                }
                Some("except") => except = sym_list(value)?,
                Some("prepend") => match &*value.node {
                    ExprNode::Lit { value: Literal::Bool { value: true } } => prepend = true,
                    ExprNode::Lit { value: Literal::Bool { value: false } | Literal::Nil } => {}
                    _ => return None,
                },
                // A guard Rails runs on the controller instance, as a hand-written filter's: a Symbol names the
                // predicate, a parameterless lambda's body is it. Any other value is refused: dropping a guard
                // changes when a filter fires.
                // The last of a repeated key is the one Ruby keeps: a final nil is no guard.
                Some(which @ ("if" | "unless")) if matches!(&*value.node, ExprNode::Lit { value: Literal::Nil }) => {
                    if which == "if" {
                        (if_cond, if_cond_expr) = (None, None);
                    } else {
                        (unless_cond, unless_cond_expr) = (None, None);
                    }
                }
                Some(which @ ("if" | "unless")) => {
                    let (sym, body) = match &*value.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => (Some(value.clone()), None),
                        // Not one holding a block of its own: the macro's parameters were substituted by name through
                        // it, so a block parameter of the same name was rewritten too.
                        ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. }
                            if params.is_empty() && extra_params.is_empty() && !holds_lambda(body) =>
                        {
                            (None, Some(body.clone()))
                        }
                        _ => return None,
                    };
                    if which == "if" {
                        (if_cond, if_cond_expr) = (sym, body);
                    } else {
                        (unless_cond, unless_cond_expr) = (sym, body);
                    }
                }
                _ => {}
            }
        }
    }
    if targets.is_empty() {
        return None;
    }
    Some(
        targets
            .into_iter()
            .map(|(target, target_span)| Filter {
                target_span,
                kind: kind.clone(),
                target,
                from_concern: Some(module.clone()),
                only: only.clone(),
                except: except.clone(),
                only_style: crate::expr::ArrayStyle::default(),
                except_style: crate::expr::ArrayStyle::default(),
                if_cond: if_cond.clone(),
                unless_cond: unless_cond.clone(),
                if_cond_expr: if_cond_expr.clone(),
                unless_cond_expr: unless_cond_expr.clone(),
                unread_guard: false,
                unread_options: false,
                only_present,
                block: None,
                prepend,
                forgery_strategy: None,
            })
            .collect(),
    )
}

/// One macro-body statement's expansion, in declaration order: a
/// Symbol-target filter `filter_from_send` already reads, or a
/// block-form filter `block_filter_from_macro_stmt` folded one down to.
/// Kept as two cases (not flattened to `Filter` alone) so a macro body
/// mixing both kinds — a `skip_before_action :x` beside a
/// `before_action(**kwargs) { ... }` — expands each statement to its own
/// shape without either one pretending to be the other.
enum MacroFilterItem {
    Filter(crate::dialect::Filter),
    Block(crate::expr::Expr),
    /// A block-form `around_action` the macro body wraps, already fully
    /// lowered by `controller::around_block_filter` — a named `Around`
    /// filter plus the synthesized method it dispatches to. Unlike
    /// `Block` (which rides the SAME later path a hand-written
    /// `before_action { ... }` does, via `lambda_filter_target`),
    /// `around_action`'s own lowering has no such shared path to defer
    /// to: `is_lambda_filter_macro` excludes it on purpose (see that
    /// function's doc comment), so this crate's one around-action
    /// lowering is called here directly instead of being duplicated.
    Around(crate::dialect::Filter, crate::dialect::Action),
}

/// Every statement of a (parameter-substituted) macro body, expanded to a
/// `MacroFilterItem`, or `None` if any statement is neither a Symbol-target
/// filter nor a recognized block-form one — the all-or-nothing contract
/// `expand_class_body_macros` relies on to decide whether to expand the
/// whole macro or keep it whole and ledgered.
///
/// A PREFIX of plain-local assignments (`stamp = "@#{date.to_datetime.to_i}"`,
/// `sunset = sunset&.to_date&.httpdate` — the latter reassigning, and so
/// shadowing, a bound parameter of the same name) is folded away before any
/// statement is tried as a filter: each is evaluated with
/// `fold_local_value` against the locals already folded, and the result —
/// always a LITERAL, never executed at runtime (this crate's Spinel target
/// has no `to_datetime`/`httpdate` to call) — both drops the statement and
/// extends the environment later statements (including the filter's own
/// block body, via `substitute_locals`) read it back from. Two
/// environments, not one: `by_name` for a genuinely new local (`stamp` is
/// never a parameter, so its `Var` reads survive substitution untouched);
/// `by_span` for one that shadows a parameter (`sunset` IS one, so
/// `substitute_params` already replaced every read of it, body-wide, with
/// a clone of the call's value — carrying that clone's span — before this
/// function ever ran; see `by_span`'s own doc at its declaration). Which
/// case applies is decided by `param_names` — the macro's OWN declared
/// parameter names, threaded in from the call site's `macro_def` — never
/// by shape alone: a local's value can reach a parameter's literal clone
/// mid-expression (`stamp`'s `date.to_datetime.to_i` does, for the date
/// parameter) without the ASSIGNMENT itself reassigning that parameter,
/// and `by_span` must stay empty for that local or a later, unrelated
/// read sharing the same span (`date` read again in the filter body)
/// would be wrongly rewritten to `stamp`'s value instead of its own. The
/// first statement that is not a plain-local assignment is tried as the
/// filter the existing two branches already read, with every local folded
/// so far substituted in first; anything after it — another local
/// assignment or not — hits the same `return None` an unrecognized
/// statement always has, since neither branch accepts an `Assign`. A
/// local whose value cannot be reduced to a literal (an unknown method, a
/// non-literal date) refuses the whole macro the same way, rather than
/// leave the free variable for
/// `filter_from_send`/`block_filter_from_macro_stmt` to choke on.
///
/// A macro with no such prefix (every macro this crate recognized before
/// this environment existed) never populates either environment, so every
/// statement is tried exactly as before — `substitute_locals` is not even
/// called — which is what keeps #680's and afc2462f's expansions
/// byte-identical.
/// Why `expand_macro_filters` refused a macro body. `expand_class_body_
/// macros` reads this to pick the right message: `NextRestructure` is
/// narrow enough to name the actual reason (and, unlike every other
/// refusal here, to hard-fail strict mode — see its call site), while
/// `NotFilterDsl` keeps the generic message and always-keep-whole
/// behavior every other refusal already had.
enum MacroExpansionRefusal {
    /// A block-form filter statement whose body holds a `next`
    /// `restructure_next_in_block` can't lower to an if/unless — the
    /// same cause `ingest::controller::next_restructure_refusal` names
    /// for a hand-written block, here reached through a concern macro's
    /// own `before_action`/`after_action`/`prepend_before_action`
    /// (`method`) instead. Narrow: never raised for any OTHER reason
    /// `block_filter_from_macro_stmt` refuses a block (an unreadable
    /// `only:`/`except:`/`if:`/`unless:` entry, a shadowed block
    /// parameter, …) — those stay `NotFilterDsl`, same as before this
    /// variant existed.
    NextRestructure { method: crate::Symbol },
    /// A block-form `around_action` statement `controller::
    /// around_block_filter` recognized but refused — the continuation
    /// used for something other than a bare `.call`, 3+ block params, or
    /// an unrepresentable option. Carries that function's own `reason`
    /// string verbatim, the same specific wording a hand-written
    /// `around_action { ... }` refusal already surfaces, rather than
    /// folding it into `NotFilterDsl`'s generic message.
    AroundRefusal(String),
    /// Every other refusal this function already had: an unreducible
    /// local, a statement that's neither Symbol-target nor block-form
    /// filter DSL, one after the filter, or no filter at all.
    NotFilterDsl,
}

fn expand_macro_filters(
    body: &crate::expr::Expr,
    module: &crate::ident::ClassId,
    param_names: &[crate::Symbol],
    owner_ident: &str,
    around_seq: &mut u32,
) -> Result<Vec<MacroFilterItem>, MacroExpansionRefusal> {
    use crate::expr::{ExprNode, LValue};

    let mut out = Vec::new();
    let statements: Vec<&crate::expr::Expr> = match &*body.node {
        ExprNode::Seq { exprs } => exprs.iter().collect(),
        _ => vec![body],
    };
    let mut by_name: Vec<(crate::Symbol, crate::expr::Expr)> = Vec::new();
    // A local that REASSIGNS a macro parameter (`sunset = sunset&.…`)
    // shadows the bound value — but `substitute_params` already replaced
    // every read of that parameter, body-wide, with a CLONE of its
    // call-site value, before this function ever runs (and must keep
    // doing so unmodified — see this function's own doc). A clone keeps
    // its original's span, and two DISTINCT source literals never share
    // one, so every surviving occurrence of "a read of the shadowed
    // parameter" in a LATER statement is identifiable by span alone:
    // `const_fold_expr` records the span of every `Lit` leaf it folds
    // through, and the ones gathered while folding a reassignment's
    // value are exactly the parameter's pre-fold occurrences, wherever
    // they still appear. `by_name` alone (a `Var` named `sunset`) finds
    // nothing there, because there is no `Var` left to find.
    let mut by_span: Vec<(crate::span::Span, crate::expr::Expr)> = Vec::new();
    let mut seen_filter = false;
    for stmt in statements {
        if !seen_filter {
            if let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &*stmt.node {
                let mut consumed_spans = Vec::new();
                match fold_local_value(value, &by_name, &mut consumed_spans) {
                    Some(lit) => {
                        by_name.retain(|(n, _)| n != name);
                        by_name.push((name.clone(), lit.clone()));
                        // Only a local that REASSIGNS a macro parameter
                        // (its name is one of `param_names`) has anything
                        // to find by span: `substitute_params` replaced
                        // every read of THAT parameter, body-wide, with a
                        // clone of its call-site value before this
                        // function ever ran, so matching by span finds
                        // those surviving clones. A plain new local
                        // (`stamp`, never a parameter) binds by name only
                        // — its value's `consumed_spans` are some OTHER
                        // read's literal (e.g. `date`'s), and registering
                        // them here would wrongly rewrite that other
                        // read's later occurrences to `stamp`'s value.
                        if param_names.contains(name) {
                            for span in consumed_spans {
                                by_span.retain(|(s, _)| *s != span);
                                by_span.push((span, lit.clone()));
                            }
                        }
                        continue;
                    }
                    // A local that doesn't reduce to a literal is a gap,
                    // same as any other statement that isn't filter DSL:
                    // refuse the whole macro rather than leave it a free
                    // variable downstream.
                    None => return Err(MacroExpansionRefusal::NotFilterDsl),
                }
            }
        }
        let substituted;
        let candidate: &crate::expr::Expr = if by_name.is_empty() && by_span.is_empty() {
            stmt
        } else {
            substituted = {
                let mut s = stmt.clone();
                substitute_locals(&mut s, &by_name, &by_span);
                let empty_blocked = crate::det::HashSet::default();
                let mut initial_locals: crate::det::HashSet<crate::Symbol> =
                    param_names.iter().cloned().collect();
                initial_locals.extend(by_name.iter().map(|(n, _)| n.clone()));
                fold_literal_conditionals(&mut s, &empty_blocked, &initial_locals);
                s
            };
            &substituted
        };
        if let Some(filters) = filter_from_send(candidate, module) {
            out.extend(filters.into_iter().map(MacroFilterItem::Filter));
            seen_filter = true;
            continue;
        }
        // `block_filter_from_macro_stmt` doesn't itself check whether the
        // block's `next` (if any) can be restructured — that's
        // `lambda_filter_target`'s job, reached only later at lowering
        // time, by which point `block_filter_from_macro_stmt` has
        // already succeeded at reconstructing the block and this macro
        // would otherwise be accepted as expanded with no gap recorded
        // at all. Catch that one cause here, BEFORE accepting the
        // block, narrowly, so it refuses with a located message instead
        // of silently riding through as a successfully expanded filter.
        if let ExprNode::Send { recv: None, method, block: Some(_), .. } = &*candidate.node {
            if super::controller::is_lambda_filter_macro(method.as_str())
                && super::controller::next_restructure_refusal(candidate)
            {
                return Err(MacroExpansionRefusal::NextRestructure { method: method.clone() });
            }
            // `around_action`'s block form is excluded from `is_lambda_
            // filter_macro` on purpose (see its doc comment): a
            // before/after block inlines as a plain conditional
            // statement, but an around has to run the rest of the
            // filter chain from inside its own body, which that path
            // can't express. `controller::around_block_filter` is the
            // ONE lowering for that shape, reused here rather than
            // duplicated — same refusals, same synthesized-method
            // machinery, just reached through a macro's (already
            // parameter-substituted) body instead of a controller's own
            // source. `raw_text: None`: this statement came from the
            // macro's IR, not from source text in THIS file, so the one
            // check that reads source text (the `.()` sugar spelling —
            // see `around_block_filter`'s doc comment) is skipped.
            if method.as_str() == "around_action" {
                match super::controller::around_block_filter(candidate, None, owner_ident, around_seq)
                {
                    Some(Ok((filter, action))) => {
                        out.push(MacroFilterItem::Around(filter, action));
                        seen_filter = true;
                        continue;
                    }
                    Some(Err(reason)) => return Err(MacroExpansionRefusal::AroundRefusal(reason)),
                    // Not actually this shape (shouldn't happen given the
                    // `method.as_str() == "around_action"` check above) —
                    // fall through to the generic refusal rather than
                    // silently drop the statement.
                    None => return Err(MacroExpansionRefusal::NotFilterDsl),
                }
            }
        }
        if let Some(block) = block_filter_from_macro_stmt(candidate) {
            out.push(MacroFilterItem::Block(block));
            seen_filter = true;
            continue;
        }
        return Err(MacroExpansionRefusal::NotFilterDsl);
    }
    if out.is_empty() { Err(MacroExpansionRefusal::NotFilterDsl) } else { Ok(out) }
}

/// Replace every `Var` read in `expr` naming one of `by_name`'s locals,
/// and every `Lit` whose span is one of `by_span`'s, with the literal it
/// folded to — the same blind, scope-unaware full-tree rewrite
/// `substitute_params::replace` already does for macro parameters, run a
/// second time for the locals `expand_macro_filters` folds on top of
/// that substitution. Safe for the same reason `replace` is: `by_name`'s
/// names are the macro body's own locals, not ones a nested block could
/// re-declare out from under it in any of the shapes this crate expands
/// (a reused block-param name would shadow correctly in real Ruby and
/// wrongly here, same pre-existing caveat `rewrite_var_to_self_ref`
/// documents); `by_span`'s spans each identify one SOURCE location — two
/// distinct ones never collide, and two clones of the same one (which is
/// exactly what a shadowed parameter's surviving occurrences are) always
/// do.
fn substitute_locals(
    expr: &mut crate::expr::Expr,
    by_name: &[(crate::Symbol, crate::expr::Expr)],
    by_span: &[(crate::span::Span, crate::expr::Expr)],
) {
    use crate::expr::ExprNode;
    match &*expr.node {
        ExprNode::Var { name, .. } => {
            if let Some((_, value)) = by_name.iter().rev().find(|(n, _)| n == name) {
                *expr = value.clone();
                return;
            }
        }
        ExprNode::Lit { .. } => {
            if let Some((_, value)) = by_span.iter().rev().find(|(s, _)| *s == expr.span) {
                *expr = value.clone();
                return;
            }
        }
        _ => {}
    }
    expr.node.for_each_child_mut(&mut |c| substitute_locals(c, by_name, by_span));
}

/// A local assignment's value, folded to a literal against the locals
/// already bound in `by_name` — `None` if any part of it cannot be
/// reduced, which `expand_macro_filters` reads as "refuse the macro".
/// Every `Lit` leaf the fold passes through (its own value, or one
/// reached via a chained method call) is appended to `consumed_spans` —
/// see `by_span`'s doc at its declaration in `expand_macro_filters` for
/// why that identifies a shadowed parameter's other occurrences.
fn fold_local_value(
    value: &crate::expr::Expr,
    by_name: &[(crate::Symbol, crate::expr::Expr)],
    consumed_spans: &mut Vec<crate::span::Span>,
) -> Option<crate::expr::Expr> {
    let mut scratch: Vec<(crate::Symbol, FoldedValue)> =
        by_name.iter().map(|(n, e)| (n.clone(), FoldedValue::Lit(e.clone()))).collect();
    match const_fold_expr(value, &mut scratch, consumed_spans)? {
        FoldedValue::Lit(e) => Some(e),
        // `.to_datetime`/`.to_date` with no following `.to_i`/`.httpdate`
        // to finish the chain: not a value this macro-folding DSL
        // understands as terminal, so the local can't be bound.
        FoldedValue::DateTimeStr(_) | FoldedValue::DateStr(_) => None,
    }
}

/// An intermediate result of folding a macro-local's value at compile
/// time. `Lit` is a real, emittable Ruby literal; the other two variants
/// exist only to carry a validated `YYYY-MM-DD` string between the two
/// links of the one two-call chain each models (`.to_datetime.to_i`,
/// `.to_date.httpdate`) — see `fold_date_method`. Neither survives past
/// `fold_local_value`: a local whose value is still one of them (the
/// chain's second call never came) refuses the macro rather than bind a
/// value this crate has no literal shape for.
#[derive(Clone)]
enum FoldedValue {
    Lit(crate::expr::Expr),
    DateTimeStr(String),
    DateStr(String),
}

impl FoldedValue {
    /// Ruby truthiness: `nil` and `false` are the only falsy values,
    /// which only `Lit` can ever hold (the date-chain intermediates are
    /// always truthy, same as any other real object).
    fn is_truthy(&self) -> bool {
        use crate::expr::{ExprNode, Literal};
        match self {
            FoldedValue::Lit(e) => !matches!(
                &*e.node,
                ExprNode::Lit { value: Literal::Nil } | ExprNode::Lit { value: Literal::Bool { value: false } }
            ),
            FoldedValue::DateTimeStr(_) | FoldedValue::DateStr(_) => true,
        }
    }
}

/// Reduce `expr` to a `FoldedValue` at compile time, reading `env` (both
/// the macro's folded locals and, mid-expression, the safe-navigation
/// temps `&.` desugars to — see `ingest::expr`'s `__safe_nav<pos>`
/// locals) for `Var` reads, and pushing new ones for `Assign`. Only the
/// shapes `fold_local_value`'s two callers actually need are modeled —
/// everything else is a refusal, never a guess, so a date-folding mistake
/// is a missed expansion rather than a wrong `Deprecation`/`Sunset`
/// header value.
///
/// Every `Lit` leaf reached — whether written directly in the macro
/// source or substituted in for a parameter read — appends its span to
/// `consumed_spans`; see `by_span`'s doc at its declaration in
/// `expand_macro_filters` for why.
fn const_fold_expr(
    expr: &crate::expr::Expr,
    env: &mut Vec<(crate::Symbol, FoldedValue)>,
    consumed_spans: &mut Vec<crate::span::Span>,
) -> Option<FoldedValue> {
    use crate::expr::{BoolOpKind, ExprNode, LValue};

    match &*expr.node {
        ExprNode::Lit { .. } => {
            consumed_spans.push(expr.span);
            Some(FoldedValue::Lit(expr.clone()))
        }
        ExprNode::Var { name, .. } => {
            env.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v.clone())
        }
        ExprNode::StringInterp { parts } => {
            let mut out = String::new();
            for part in parts {
                match part {
                    crate::expr::InterpPart::Text { value } => out.push_str(value),
                    crate::expr::InterpPart::Expr { expr } => {
                        let FoldedValue::Lit(lit) = const_fold_expr(expr, env, consumed_spans)? else {
                            // An interpolated `.to_date`/`.to_datetime`
                            // with no finishing call — not a string this
                            // DSL can render.
                            return None;
                        };
                        out.push_str(&literal_to_s(&lit)?);
                    }
                }
            }
            Some(FoldedValue::Lit(crate::expr::Expr::new(
                expr.span,
                ExprNode::Lit { value: crate::expr::Literal::Str { value: out } },
            )))
        }
        // `nil&.x` / `false&.x` (Ruby's only safe-nav-guarded values) —
        // `ingest::expr` desugars `a&.b` to `a && a.b` (or
        // `(tmp = a) && tmp.b` for a non-plain-read receiver), so a
        // literal-nil/false left operand already means the right-hand
        // call never ran; short-circuit the same way here rather than
        // fold into a call on nil.
        ExprNode::BoolOp { op: BoolOpKind::And, left, right, .. } => {
            let l = const_fold_expr(left, env, consumed_spans)?;
            if !l.is_truthy() {
                return Some(l);
            }
            const_fold_expr(right, env, consumed_spans)
        }
        // The safe-nav temp's own binding (`__safe_nav17 = <recv>`):
        // fold the value and extend the SCRATCH env the same way a
        // macro local extends the persistent one, so the paired read a
        // few nodes over resolves.
        ExprNode::Assign { target: LValue::Var { name, .. }, value } => {
            let v = const_fold_expr(value, env, consumed_spans)?;
            env.push((name.clone(), v.clone()));
            Some(v)
        }
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. } if args.is_empty() => {
            let recv = const_fold_expr(recv, env, consumed_spans)?;
            fold_date_method(&recv, method.as_str(), expr.span)
        }
        _ => None,
    }
}

/// The one method pair each of `FoldedValue::DateTimeStr`/`DateStr`
/// exists for: `'YYYY-MM-DD'.to_datetime.to_i` (Integer Unix seconds at
/// UTC midnight — what `String#to_datetime` parses a date-only string
/// to, offset-less so UTC, per Rails 8.1/ActiveSupport) and
/// `'YYYY-MM-DD'.to_date.httpdate` (`Date#httpdate`'s RFC 2822 string,
/// always `00:00:00 GMT` — a `Date` carries no time of day). Both calls
/// on anything else — a non-literal receiver, extra args, a method this
/// chain doesn't use — refuse rather than guess.
fn fold_date_method(recv: &FoldedValue, method: &str, span: crate::span::Span) -> Option<FoldedValue> {
    use crate::expr::{ExprNode, Literal};

    match (recv, method) {
        (FoldedValue::Lit(e), "to_datetime") => {
            let ExprNode::Lit { value: Literal::Str { value } } = &*e.node else { return None };
            parse_ymd(value)?;
            Some(FoldedValue::DateTimeStr(value.clone()))
        }
        (FoldedValue::Lit(e), "to_date") => {
            let ExprNode::Lit { value: Literal::Str { value } } = &*e.node else { return None };
            parse_ymd(value)?;
            Some(FoldedValue::DateStr(value.clone()))
        }
        (FoldedValue::DateTimeStr(date), "to_i") => {
            let (y, m, d) = parse_ymd(date)?;
            let seconds = days_from_civil(y, m, d) * 86_400;
            Some(FoldedValue::Lit(crate::expr::Expr::new(
                span,
                ExprNode::Lit { value: Literal::Int { value: seconds } },
            )))
        }
        (FoldedValue::DateStr(date), "httpdate") => {
            let (y, m, d) = parse_ymd(date)?;
            Some(FoldedValue::Lit(crate::expr::Expr::new(
                span,
                ExprNode::Lit { value: Literal::Str { value: format_httpdate(y, m, d) } },
            )))
        }
        _ => None,
    }
}

/// A Ruby literal's `to_s` — what a `#{}` interpolation actually renders.
/// Only the shapes `fold_date_method`'s own results (and a literal
/// already in the body) can produce: `Integer#to_s` and (vacuously)
/// `String#to_s`. Not a general `Object#to_s`: a receiver this crate
/// cannot fold has already refused the macro higher up.
fn literal_to_s(e: &crate::expr::Expr) -> Option<String> {
    use crate::expr::{ExprNode, Literal};
    match &*e.node {
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Int { value } } => Some(value.to_string()),
        ExprNode::Lit { value: Literal::Nil } => Some(String::new()),
        ExprNode::Lit { value: Literal::Bool { value } } => Some(value.to_string()),
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        _ => None,
    }
}

/// Strict `YYYY-MM-DD` parse (four digits, `-`, two digits, `-`, two
/// digits — nothing else, no the loose leading-digits `String#to_i`
/// would accept) plus calendar validity (real month, real day for that
/// month/year, leap years included). `retire_endpoint`'s date arrives as
/// a string literal from the controller's call site; a value this loose
/// about its own shape is exactly where "fold a wrong header value"
/// would come from; refusing is always the safe alternative.
fn parse_ymd(s: &str) -> Option<(i64, u32, u32)> {
    let bytes = s.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let digits = |r: std::ops::Range<usize>| -> Option<u32> {
        if s[r.clone()].bytes().all(|b| b.is_ascii_digit()) { s[r].parse().ok() } else { None }
    };
    let year = digits(0..4)? as i64;
    let month = digits(5..7)?;
    let day = digits(8..10)?;
    if !(1..=12).contains(&month) {
        return None;
    }
    if day < 1 || day > days_in_month(year, month) {
        return None;
    }
    Some((year, month, day))
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    const DAYS: [u32; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if month == 2 && is_leap_year(year) { 29 } else { DAYS[(month - 1) as usize] }
}

/// Days since the Unix epoch (1970-01-01) for a proleptic-Gregorian
/// civil date — Howard Hinnant's `days_from_civil`
/// (<https://howardhinnant.github.io/date_algorithms.html>, public
/// domain), the standard exact algorithm so this doesn't quietly drift
/// from ActiveSupport on some year this crate's test dates don't cover.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let mp = (i64::from(m) + 9) % 12; // [0, 11]
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

/// `Date#httpdate`'s RFC 2822 rendering — `Thu, 01 Oct 2026 00:00:00
/// GMT` — always midnight: a `Date` has no time component to carry.
fn format_httpdate(y: i64, m: u32, d: u32) -> String {
    const MONTHS: [&str; 12] =
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    // 1970-01-01 (day 0 of `days_from_civil`) was a Thursday.
    const WEEKDAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    let days = days_from_civil(y, m, d);
    let weekday = WEEKDAYS[(days.rem_euclid(7)) as usize];
    format!("{weekday}, {d:02} {month} {y:04} 00:00:00 GMT", month = MONTHS[(m - 1) as usize])
}

/// Try a macro-body statement (already parameter-substituted) as a
/// BLOCK-FORM `before_action` / `after_action` / `prepend_before_action` —
/// the shape `filter_from_send` cannot read (it accepts only a Symbol
/// target), but which `ingest::controller::lambda_filter_target` already
/// recognizes on a hand-written controller body. Mastodon's `vary_by`
/// (and this crate's reduced fixture, `stamp_header`) write exactly this
/// idiom in a concern's `class_methods do`, to let the macro accept either
/// a literal value or a lambda evaluated against the controller:
///
/// ```text
/// def stamp_header(value, **kwargs)
///   before_action(**kwargs) do |controller|
///     response.headers['X-Stamp'] =
///       value.respond_to?(:call) ? controller.instance_exec(&value) : value
///   end
/// end
/// ```
///
/// After `substitute_params`, `value` is a literal or a `Lambda` — never a
/// free variable — so `value.respond_to?(:call)` is statically decidable.
/// Folding it collapses the ternary to one branch; when that branch is the
/// `instance_exec` one, inlining a zero-param, control-flow-free lambda's
/// body in its place leaves an ordinary block-form filter. It is
/// reconstructed in the exact shape `lambda_filter_target` reads off a
/// hand-written one, so it rides the SAME path through
/// `build_filter_preamble` (and is excluded from
/// `report_unrecognized_controller_macros` the same way) — no separate
/// lowering for this one to fall out of step with.
///
/// A block declaring its own `|controller|` parameter is folded to use
/// `self` instead: Rails runs an arity-1 filter block as
/// `instance_exec(controller)`, which rebinds `self` to the controller
/// AND passes it as the block's first argument — the same value twice.
/// `ir_lambda_body` (which every consumer of a block-form filter's body
/// reads it through) keeps only the body, discarding the declared
/// parameter list entirely, so a reference to that parameter by name has
/// to become a `self`-based one or it would dangle.
///
/// A folded-away `nil` (the lambda guard returns false, so the ternary's
/// literal `value` — not the lambda — would have run, except here the
/// LAMBDA branch is the one that ran, and ITS body returned nil) means
/// the filter sets the header to nil. The runtime's HeaderStore drops a
/// nil-valued header, where Rails/Puma would still send an (empty-valued)
/// one; accepted here as a pre-existing runtime gap, not something this
/// expansion introduces or could reasonably paper over.
///
/// ALL-OR-NOTHING, same direction as `filters_from_macro_body`: `None` on
/// a block declaring 2+ params or a rest/block param (no
/// `instance_exec(controller, ...)` convention to fall back on), on a
/// `respond_to?(:call)` whose receiver isn't statically a literal or a
/// `Lambda` (can't fold it, so the ternary can't collapse, so there is no
/// safe single filter body to emit), or on an `instance_exec` that isn't
/// this exact zero-param / `return`-`next`-`break`-free shape (those exit
/// the ENCLOSING macro method in source, not the filter — inlining the
/// body would change what they do).
fn block_filter_from_macro_stmt(stmt: &crate::expr::Expr) -> Option<crate::expr::Expr> {
    use crate::expr::{Expr, ExprNode, Literal};

    let ExprNode::Send { recv: None, method, args, block: Some(blk), parenthesized } = &*stmt.node
    else {
        return None;
    };
    if !super::controller::is_lambda_filter_macro(method.as_str()) {
        return None;
    }
    let ExprNode::Lambda { params, rest_param, block_param, extra_params, block_locals, body, block_style } = &*blk.node
    else {
        return None;
    };
    // Only options may ride beside a block target, and only options
    // `lambda_filter_target` can actually read back off the expanded
    // block-form filter it reconstructs below. A positional arg that is
    // neither a bare options Hash nor a `**`-splatted one is a shape
    // `before_action`'s block form never takes; refused outright.
    //
    // Beyond the Hash shape, every ENTRY is checked too — this is the
    // difference from `filter_from_send`'s Symbol-target path, which
    // never had this gap because `lambda_filter_target` only loosely
    // parses `only:`/`except:`/`if:`/`unless:` (and silently ignores any
    // other key): a value shape it can't read back doesn't fail, it
    // just quietly becomes "no scope"/"no guard", which would make the
    // expanded filter run with the WRONG scope or guard instead of not
    // expanding — a correctness regression the all-or-nothing contract
    // exists to prevent. So refuse here, unexpanded, unless every entry
    // is one `lambda_filter_target` is known to read faithfully:
    //   * key is a Symbol literal in {only, except, if, unless};
    //   * only/except: a Symbol literal, or an Array of Symbol literals;
    //   * if/unless: a Symbol literal, or exactly the lambda shapes
    //     `ir_lambda_body` reads (`-> { … }` / `lambda { … }` /
    //     `proc { … }`).
    // `lambda_filter_target` itself keeps its existing loose parsing —
    // that's the pre-existing gap for a HAND-WRITTEN
    // `before_action(if: 'cond') { … }`, a separate issue.
    for a in args {
        let unwrapped = match &*a.node {
            ExprNode::KeywordSplat { value } => value,
            _ => a,
        };
        let ExprNode::Hash { entries, .. } = &*unwrapped.node else {
            return None;
        };
        for (k, v) in entries {
            let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else {
                return None;
            };
            let shape_ok = match key.as_str() {
                "only" | "except" => is_symbol_or_symbol_array(v),
                "if" | "unless" => {
                    super::controller::ir_symbol(v).is_some()
                        || super::controller::ir_lambda_body(v).is_some()
                }
                _ => false,
            };
            if !shape_ok {
                return None;
            }
        }
    }
    if rest_param.is_some() || block_param.is_some() || !extra_params.is_empty() || params.len() > 1 {
        return None;
    }

    let mut body = body.clone();
    if let [self_param] = params.as_slice() {
        // `rewrite_var_to_self_ref` is a blind full-tree rewrite: it
        // turns every `Var` read matching `self_param`'s name into
        // `SelfRef`, with no notion of scope. Refused, rather than
        // risked, whenever `body_shadows_param` finds either a nested
        // block/lambda that redeclares the same name as its own
        // parameter (`items.map { |controller| controller.name }`
        // would wrongly become `items.map { |controller| self.name }`)
        // or a plain reassignment of that name anywhere in the body
        // (`controller = nil`) — no scope-aware rewrite
        // exists here to tell any of those apart from a genuine read of
        // the filter block's own parameter.
        if body_shadows_param(&body, self_param) {
            return None;
        }
        rewrite_var_to_self_ref(&mut body, self_param);
    }

    let mut ok = true;
    // Three SEPARATE full-tree passes, strictly in this order. Folding
    // `respond_to?(:call)` first, then collapsing the now-literal-cond
    // `If`, means a dead branch's `instance_exec` is physically gone from
    // the tree before the instance_exec pass ever looks at it — the
    // literal-value case's `value.instance_exec(&"a string")`-shaped
    // dead code never has to be (and cannot be) folded, only discarded.
    fold_respond_to_call(&mut body, &mut ok);
    fold_literal_if(&mut body);
    fold_self_instance_exec(&mut body, &mut ok);
    if !ok {
        return None;
    }

    Some(Expr::new(
        stmt.span,
        ExprNode::Send {
            recv: None,
            method: method.clone(),
            args: args.clone(),
            block: Some(Expr::new(
                blk.span,
                ExprNode::Lambda {
                    params: vec![],
                    rest_param: None,
                    block_param: None,
                    extra_params: Vec::new(),
                    block_locals: block_locals.clone(),
                    body,
                    block_style: block_style.clone(),
                },
            )),
            parenthesized: *parenthesized,
        },
    ))
}

/// `only:`/`except:` shape `lambda_filter_target` reads faithfully via
/// `ir_symbol_list`: a bare Symbol literal, or an Array whose elements
/// are ALL Symbol literals. Stricter than `ir_symbol_list` itself, which
/// silently drops any element that isn't one (so `only: ['index']`
/// would read back as an EMPTY list, scoping the filter to no actions
/// at all rather than refusing) — exactly the loose-parsing gap this
/// function exists to keep `block_filter_from_macro_stmt` out of.
pub(super) fn is_symbol_or_symbol_array(e: &crate::expr::Expr) -> bool {
    use crate::expr::ExprNode;
    match &*e.node {
        ExprNode::Array { elements, .. } => {
            elements.iter().all(|el| super::controller::ir_symbol(el).is_some())
        }
        _ => super::controller::ir_symbol(e).is_some(),
    }
}

/// `true` if `expr` holds, ANYWHERE at any depth, either of two things
/// that make rewriting every `name`-named `Var` read to `self` unsafe:
///
///   * a Lambda node — a nested block or a nested `->`/`lambda`/`proc`
///     literal — that redeclares `name` as one of its own parameters
///     (required, rest, or block-capture). That nested scope shadows
///     the outer binding of the same name, so its body's reads of
///     `name` mean ITS OWN parameter, not the filter block's.
///   * an assignment (`Assign`, `OpAssign`, or a `MultiAssign` target)
///     whose target is a local variable named `name`. Even a PLAIN
///     reassignment in the SAME scope (`controller = nil`) means every
///     read after that point is of whatever was assigned, not the
///     filter block's own parameter — rewriting it to `self` would be
///     just as wrong as the lambda-shadowing case, only without a new
///     scope to blame.
///
/// A nested block-local (`|x; name|`) needs no check here: ingest has
/// already renamed it apart (`scope_block_locals` in `ingest/expr.rs`),
/// so its reads and writes no longer carry `name`.
///
/// See `block_filter_from_macro_stmt`'s call site for why this refuses
/// rather than rewriting scope-aware — no scope-aware rewrite exists
/// here to tell a shadowed/reassigned binding from the filter block's
/// own parameter.
pub(super) fn body_shadows_param(expr: &crate::expr::Expr, name: &crate::ident::Symbol) -> bool {
    use crate::expr::{ExprNode, LValue};
    match &*expr.node {
        ExprNode::Lambda { params, rest_param, block_param, .. } => {
            if params.iter().any(|p| p == name)
                || rest_param.as_ref() == Some(name)
                || block_param.as_ref() == Some(name)
            {
                return true;
            }
        }
        ExprNode::Assign { target: LValue::Var { name: n, .. }, .. }
        | ExprNode::OpAssign { target: LValue::Var { name: n, .. }, .. }
            if n == name =>
        {
            return true;
        }
        ExprNode::MultiAssign { targets, .. }
            if targets.iter().any(|t| matches!(t, LValue::Var { name: n, .. } if n == name)) =>
        {
            return true;
        }
        _ => {}
    }
    let mut found = false;
    expr.node.for_each_child(&mut |c| {
        if !found && body_shadows_param(c, name) {
            found = true;
        }
    });
    found
}

/// Rewrite every read of `name` (a block's own declared parameter) to
/// `SelfRef` — see `block_filter_from_macro_stmt`'s doc comment for why.
pub(super) fn rewrite_var_to_self_ref(expr: &mut crate::expr::Expr, name: &crate::ident::Symbol) {
    use crate::expr::ExprNode;
    if let ExprNode::Var { name: n, .. } = &*expr.node {
        if n == name {
            *expr = crate::expr::Expr::new(expr.span, ExprNode::SelfRef);
            return;
        }
    }
    expr.node.for_each_child_mut(&mut |c| rewrite_var_to_self_ref(c, name));
}

/// `<X>.respond_to?(:call)` → `true`/`false` when `X` is statically
/// knowable (a `Lambda`, or any other literal-ish value a lambda never
/// is); leaves it alone and sets `*ok = false` otherwise. Receiver
/// shapes besides `Lambda` (a `Var`, another `Send`, a `Const`, ...)
/// can't be judged without running the program, so the whole macro is
/// refused rather than guessed at.
fn fold_respond_to_call(expr: &mut crate::expr::Expr, ok: &mut bool) {
    use crate::expr::{ExprNode, Literal};
    expr.node.for_each_child_mut(&mut |c| fold_respond_to_call(c, ok));
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*expr.node else {
        return;
    };
    if method.as_str() != "respond_to?" {
        return;
    }
    let [sym] = args.as_slice() else { return };
    let ExprNode::Lit { value: Literal::Sym { value } } = &*sym.node else { return };
    if value.as_str() != "call" {
        return;
    }
    let callable = match &*r.node {
        ExprNode::Lambda { .. } | ExprNode::MethodRef { .. } => true,
        ExprNode::Lit { .. } | ExprNode::Array { .. } | ExprNode::Hash { .. } | ExprNode::StringInterp { .. } => {
            false
        }
        _ => {
            *ok = false;
            return;
        }
    };
    *expr = crate::expr::Expr::new(expr.span, ExprNode::Lit { value: Literal::Bool { value: callable } });
}

/// `If { cond: Lit::Bool(b), then_branch, else_branch }` → whichever
/// branch `b` selects. Bottom-up so a nested `If` this same fold already
/// collapsed is visible to its parent.
fn fold_literal_if(expr: &mut crate::expr::Expr) {
    use crate::expr::{ExprNode, Literal};
    expr.node.for_each_child_mut(&mut |c| fold_literal_if(c));
    let ExprNode::If { cond, then_branch, else_branch } = &*expr.node else {
        return;
    };
    // Ruby's only two falsy values: `nil` is what a folded-away `sunset:`
    // local leaves behind in `… if sunset` once `expand_macro_filters`
    // has substituted the literal in — a guard that never had an `unless`
    // counterpart to confuse it with.
    let truthy = match &*cond.node {
        ExprNode::Lit { value: Literal::Bool { value } } => *value,
        ExprNode::Lit { value: Literal::Nil } => false,
        _ => return,
    };
    *expr = if truthy { then_branch.clone() } else { else_branch.clone() };
}

/// `self.instance_exec(&<lambda>)` (receiver `SelfRef`, or implicit self)
/// → the lambda's body, when the lambda takes no parameters and its body
/// has no `return`/`next`/`break` (those would exit the enclosing macro
/// METHOD in the original source, not this filter, so inlining them
/// would change what they do). Sets `*ok = false` on any other
/// `instance_exec` shape — a non-self receiver is left alone (not this
/// pattern), everything else means the call survived folding and cannot
/// be executed symbolically.
fn fold_self_instance_exec(expr: &mut crate::expr::Expr, ok: &mut bool) {
    use crate::expr::ExprNode;
    expr.node.for_each_child_mut(&mut |c| fold_self_instance_exec(c, ok));
    let ExprNode::Send { recv, method, args, block: Some(blk), .. } = &*expr.node else {
        return;
    };
    if method.as_str() != "instance_exec" || !args.is_empty() {
        return;
    }
    let recv_is_self = match recv {
        None => true,
        Some(r) => matches!(&*r.node, ExprNode::SelfRef),
    };
    if !recv_is_self {
        return;
    }
    let ExprNode::Lambda { params, rest_param, block_param, body: lam_body, .. } = &*blk.node else {
        *ok = false;
        return;
    };
    if !params.is_empty() || rest_param.is_some() || block_param.is_some() {
        *ok = false;
        return;
    }
    if contains_return_next_break(lam_body) {
        *ok = false;
        return;
    }
    *expr = lam_body.clone();
}

/// Deep scan for `return`/`next`/`break` anywhere in `expr` — see
/// `fold_self_instance_exec`.
fn contains_return_next_break(expr: &crate::expr::Expr) -> bool {
    use crate::expr::ExprNode;
    if matches!(&*expr.node, ExprNode::Return { .. } | ExprNode::Next { .. } | ExprNode::Break { .. }) {
        return true;
    }
    let mut found = false;
    expr.node.for_each_child(&mut |c| {
        if !found && contains_return_next_break(c) {
            found = true;
        }
    });
    found
}

/// Copy each concern's `enum` columns onto the models that include it,
/// the same way the DSL splice copies its `included do` items. Campfire
/// declares `enum :role` in `User::Role`, and `User::Bot` — a different
/// concern — queries it with `where(role: :bot)`, so the table has to be
/// whole before any label can be mapped.
fn fold_concern_enums_into_models(
    app: &mut App,
    concern_enums: &[(crate::ident::ClassId, Vec<ConcernEnumDecl>)],
) {
    if concern_enums.is_empty() {
        return;
    }
    for model in &mut app.models {
        let includes = crate::analyze::model_includes(model);
        for (module, decls) in concern_enums {
            if !includes.contains(module) {
                continue;
            }
            for decl in decls {
                model
                    .enums
                    .entry(decl.column.clone())
                    .or_insert_with(|| decl.mapping.clone());
                if let Some(d) = &decl.default {
                    model
                        .enum_defaults
                        .entry(decl.column.clone())
                        .or_insert_with(|| d.clone());
                }
                if decl.validated && !model.enum_validated.contains(&decl.column) {
                    model.enum_validated.push(decl.column.clone());
                }
            }
        }
    }
}

/// Replace enum LABELS with the values their columns store, at the
/// hand-written sites Rails' own enum type would have mapped:
/// `where(role: :bot)` → `where(role: 2)`, `update!(status:
/// :deactivated)` → `update!(status: 1)`.
///
/// The `enum` declaration itself expands into scopes and predicates
/// that already carry stored values (see `expand_enum_decl`); what's
/// left is code the app wrote by hand. Two rules decide which model a
/// hash belongs to, neither needing type inference:
///
///   * inside a model's own body — including everything a concern
///     spliced in — a key naming one of THAT model's enum columns is
///     that column (campfire: `active.where(role: :bot)`, and
///     `update! status: :deactivated` on self);
///   * anywhere at all, an explicit `Model.…` receiver names the model
///     (`User.create!(attributes.merge(role: :bot))`).
///
/// Both walk the whole argument subtree rather than just a top-level
/// hash argument, because the double-splat desugar buries the literal
/// pairs inside a `merge` chain.
///
/// A value that isn't a literal (`involvement: params[:involvement]`)
/// stays put: it's a runtime string that already holds what the column
/// holds. A label with no matching enum entry also stays put — the
/// mapping only fires on an exact label match, so a same-named column
/// on another model can't be caught by rule one.
///
/// A writer call keeps the label of a column the app reads through
/// `<column>_before_type_cast`: Rails answers the value as assigned
/// until the record is saved or loaded.
fn map_enum_labels(app: &mut App) {
    use crate::dialect::ModelBodyItem;
    use crate::expr::{Expr, ExprNode, Literal};
    use crate::ident::{ClassId, Symbol};
    use std::collections::BTreeSet;

    type EnumTable = indexmap::IndexMap<Symbol, Vec<(String, Literal)>>;

    fn is_writer(expr: &Expr) -> bool {
        matches!(&*expr.node, ExprNode::Send { method, .. }
            if crate::lower::ENUM_WRITER_METHODS.contains(&method.as_str()))
    }

    /// Rewrite every hash entry in this subtree whose key names a column
    /// in `table` and whose value is a label of that column.
    fn map_in_subtree(expr: &mut Expr, table: &EnumTable, kept: &BTreeSet<Symbol>, in_writer: bool) {
        if let ExprNode::Send { recv, method, args, block, .. } = &mut *expr.node {
            // Only a writer's own arguments, through the `merge` a double
            // splat desugars to, are assigned. A query in its receiver or
            // inside an argument compares against the column.
            let writer = crate::lower::ENUM_WRITER_METHODS.contains(&method.as_str());
            let merged = in_writer && matches!(method.as_str(), "merge" | "merge!" | "reverse_merge" | "reverse_merge!");
            if let Some(recv) = recv {
                map_in_subtree(recv, table, kept, merged);
            }
            for arg in args.iter_mut() {
                map_in_subtree(arg, table, kept, writer || merged);
            }
            if let Some(block) = block {
                map_in_subtree(block, table, kept, false);
            }
            return;
        }
        expr.node.for_each_child_mut(&mut |child| map_in_subtree(child, table, kept, in_writer));
        let ExprNode::Hash { entries, .. } = &mut *expr.node else { return };
        for (key, value) in entries.iter_mut() {
            let ExprNode::Lit { value: Literal::Sym { value: column } } = &*key.node else {
                continue;
            };
            let Some(mapping) = table.get(column) else { continue };
            if in_writer && kept.contains(column) {
                continue;
            }
            // A String mapping keeps its label: one cast turns it into the
            // stored value later, the writer's (`enum_str`) for an
            // assignment, and for a query the runtime relation's or, on a
            // target without one, `lower::enum_symbols`. Mapped here as
            // well, a stored value that is also a label (`{ queued: "sent",
            // sent: "done" }`) was cast a second time.
            if string_mapping(mapping) {
                continue;
            }
            let label = match &*value.node {
                ExprNode::Lit { value: Literal::Sym { value } } => value.as_str().to_string(),
                ExprNode::Lit { value: Literal::Str { value } } => value.clone(),
                _ => continue,
            };
            let Some((_, stored)) = mapping.iter().find(|(l, _)| *l == label) else { continue };
            *value.node = ExprNode::Lit { value: stored.clone() };
        }
    }

    /// Every stored value a String (the `nil` entry aside).
    fn string_mapping(mapping: &[(String, Literal)]) -> bool {
        let mut stored = mapping.iter().map(|(_, v)| v).filter(|v| !matches!(v, Literal::Nil)).peekable();
        stored.peek().is_some() && stored.all(|v| matches!(v, Literal::Str { .. }))
    }

    /// Rule two: `Model.method(…)` anywhere in the app.
    fn map_const_receiver_sites(
        expr: &mut Expr,
        tables: &HashMap<ClassId, EnumTable>,
        kept: &BTreeSet<Symbol>,
    ) {
        expr.node.for_each_child_mut(&mut |child| map_const_receiver_sites(child, tables, kept));
        let in_writer = is_writer(expr);
        let ExprNode::Send { recv: Some(recv), args, .. } = &mut *expr.node else { return };
        let ExprNode::Const { path } = &*recv.node else { return };
        let id = ClassId(Symbol::from(
            path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::"),
        ));
        let Some(table) = tables.get(&id) else { return };
        for arg in args.iter_mut() {
            map_in_subtree(arg, table, kept, in_writer);
        }
    }

    let tables: HashMap<ClassId, EnumTable> = app
        .models
        .iter()
        .filter(|m| !m.enums.is_empty())
        .map(|m| (m.name.clone(), m.enums.clone()))
        .collect();
    if tables.is_empty() {
        return;
    }
    let kept = crate::analyze::raw_input_columns(app);

    for model in &mut app.models {
        let Some(table) = tables.get(&model.name).cloned() else { continue };
        for item in &mut model.body {
            match item {
                ModelBodyItem::Method { method, .. } => map_in_subtree(&mut method.body, &table, &kept, false),
                ModelBodyItem::Scope { scope, .. } => map_in_subtree(&mut scope.body, &table, &kept, false),
                ModelBodyItem::Unknown { expr, .. } => map_in_subtree(expr, &table, &kept, false),
                _ => {}
            }
        }
    }
    crate::lower::for_each_hook_body(app, &mut |expr| map_const_receiver_sites(expr, &tables, &kept));
}

/// Fill each `belongs_to …, polymorphic: true` association's target
/// set from the inverse side: every model declaring a `has_many`/
/// `has_one` with `as: <name>` implements that polymorphic interface
/// (the Rails-canonical registration). Runs once at app assembly so
/// the IR is self-describing — lowerers and the analyzer read the
/// resolved set instead of re-scanning the app. Models are collected
/// in ingest order (alphabetical fs walk), so the set is stable.
///
/// An association that neither names: every concrete, table-backed
/// app model that stores its own name in a type column (an STI
/// subclass stores its base class's), since Rails' reader constantizes
/// whatever class name the row holds. Leaving the set empty dropped the
/// reader and writer while the analyzer still typed calls to them, so a
/// clean `check` emitted a program that raised NoMethodError there.
fn resolve_polymorphic_targets(app: &mut App) {
    use crate::dialect::{Association, ModelBodyItem};

    let any_model: Vec<crate::ident::ClassId> = app
        .models
        .iter()
        .filter(|m| {
            app.schema.tables.contains_key(&m.table.0)
                && !crate::lower::model_to_library::markers::is_abstract_class(m)
                && !m.parent.as_ref().is_some_and(|p| {
                    app.models.iter().any(|base| &base.name == p && base.table == m.table)
                })
        })
        .map(|m| m.name.clone())
        .collect();

    let mut implementors: HashMap<crate::ident::Symbol, Vec<crate::ident::ClassId>> =
        HashMap::default();
    for model in &app.models {
        for assoc in model.associations() {
            let (Association::HasMany { as_interface: Some(intf), .. }
            | Association::HasOne { as_interface: Some(intf), .. }) = assoc
            else {
                continue;
            };
            let entry = implementors.entry(intf.clone()).or_default();
            if !entry.contains(&model.name) {
                entry.push(model.name.clone());
            }
        }
    }
    for model in &mut app.models {
        // Secondary source, resolved before the mutable borrow: the
        // owner model's own body may name implementors as literals —
        // `where(item_type: "Moderation")` hash conditions or raw-SQL
        // joins (`item_type = 'Moderation'`). Rails apps without
        // inverse `as:` declarations (lobsters' ModActivity) register
        // the set this way.
        let literal_sets: Vec<(crate::ident::Symbol, Vec<crate::ident::ClassId>)> = model
            .associations()
            .filter_map(|assoc| match assoc {
                Association::BelongsTo { name, polymorphic: true, .. }
                    if !implementors.contains_key(name) =>
                {
                    let found = scan_type_literals(model, name);
                    (!found.is_empty()).then(|| (name.clone(), found))
                }
                _ => None,
            })
            .collect();
        for item in &mut model.body {
            let ModelBodyItem::Association { assoc, .. } = item else { continue };
            let Association::BelongsTo {
                name, polymorphic: true, polymorphic_targets, ..
            } = assoc
            else {
                continue;
            };
            if !polymorphic_targets.is_empty() {
                continue;
            }
            if let Some(targets) = implementors.get(name) {
                *polymorphic_targets = targets.clone();
            } else if let Some((_, found)) =
                literal_sets.iter().find(|(n, _)| n == name)
            {
                *polymorphic_targets = found.clone();
            } else {
                *polymorphic_targets = any_model.clone();
            }
        }
    }
}

/// Set the target of each `has_many …, through:` association that no
/// `class_name:` or `source_type:` names to the class of its source
/// association, as Rails' `ThroughReflection#derive_class_name` does.
/// `has_many :article_remarks, through: :articles, source: :remarks`,
/// with `Article` `has_many :remarks, class_name: "Comment"`, reads
/// `Comment` rows. Ingest guessed `Remark` from the name.
///
/// [`Model::through_source`](crate::dialect::Model::through_source)
/// finds the source association. The guess stays when the app does not
/// have the through model or the source association, or when the source
/// is a polymorphic `belongs_to` (only `source_type:` names that class).
/// The pass repeats so that a source association that is itself a
/// `through:` gives its resolved class.
/// An association's class named as Rails' `compute_type` finds it: from
/// the model's own name outward (`has_many :conditions` in `Rule` is
/// `Rule::Condition` when that model exists; `belongs_to :job` in
/// `SolidQueue::ClaimedExecution` is `SolidQueue::ClaimedExecution::Job`,
/// then `SolidQueue::Job`, else `Job`), and one named for its own model
/// (`belongs_to :article` in `Article`) the top-level class first. Ingest
/// names the target bare; a rooted `class_name: "::Job"` names `Job`.
fn resolve_namespaced_targets(app: &mut App) {
    use crate::dialect::{Association, ModelBodyItem};
    let models: crate::det::HashSet<String> = app.models.iter().map(|m| m.name.0.as_str().to_string()).collect();
    for model in &mut app.models {
        let owner = model.name.0.as_str().to_string();
        let scopes: Vec<String> = {
            let parts: Vec<&str> = owner.split("::").collect();
            (1..=parts.len()).rev().map(|n| parts[..n].join("::")).collect()
        };
        for item in &mut model.body {
            let ModelBodyItem::Association { assoc, .. } = item else { continue };
            let target = match assoc {
                Association::BelongsTo { polymorphic: true, .. } => continue,
                Association::BelongsTo { target, .. }
                | Association::HasMany { target, .. }
                | Association::HasOne { target, .. }
                | Association::HasAndBelongsToMany { target, .. } => target,
            };
            let written = target.0.as_str().to_string();
            if let Some(top) = written.strip_prefix("::") {
                *target = crate::ident::ClassId(crate::ident::Symbol::from(top));
                continue;
            }
            // Rails' `_klass`: an association named for its own model (`belongs_to :article` in `Article`) tries
            // the top-level class first.
            if crate::naming::demodulize(&owner) == written && models.contains(&written) {
                continue;
            }
            if let Some(found) = scopes.iter().map(|scope| format!("{scope}::{written}")).find(|name| models.contains(name)) {
                *target = crate::ident::ClassId(crate::ident::Symbol::from(found.as_str()));
            }
        }
    }
}

fn resolve_through_targets(app: &mut App) {
    use crate::dialect::{Association, ModelBodyItem};
    use crate::ident::ClassId;

    fn target_of(assoc: &Association) -> Option<&ClassId> {
        match assoc {
            Association::BelongsTo { polymorphic: true, .. } => None,
            Association::BelongsTo { target, .. }
            | Association::HasMany { target, .. }
            | Association::HasOne { target, .. }
            | Association::HasAndBelongsToMany { target, .. } => Some(target),
        }
    }

    for _ in 0..app.models.len() {
        let mut updates: Vec<(usize, usize, ClassId)> = Vec::new();
        for (i, model) in app.models.iter().enumerate() {
            for (j, item) in model.body.iter().enumerate() {
                let ModelBodyItem::Association { assoc, .. } = item else { continue };
                let (Association::HasMany { target, through: Some(through), class_explicit: false, .. }
                | Association::HasOne { target, through: Some(through), class_explicit: false, .. }) = assoc
                else {
                    continue;
                };
                let resolved = model
                    .associations()
                    .filter(|a| a.name() == through)
                    .last()
                    .and_then(target_of)
                    .and_then(|class| app.models.iter().find(|m| &m.name == class))
                    .and_then(|through_model| through_model.through_source(assoc))
                    .and_then(target_of);
                if let Some(resolved) = resolved.filter(|r| *r != target) {
                    updates.push((i, j, resolved.clone()));
                }
            }
        }
        if updates.is_empty() {
            return;
        }
        for (i, j, resolved) in updates {
            if let ModelBodyItem::Association {
                assoc: Association::HasMany { target, .. } | Association::HasOne { target, .. }, ..
            } = &mut app.models[i].body[j]
            {
                *target = resolved;
            }
        }
    }
}

/// A `has_many` or `has_one` with `inverse_of:` and no `foreign_key:`
/// or `as:` takes its key from the inverse association, as Rails'
/// `derive_foreign_key` does: `has_many :links, inverse_of:
/// :from_comment` reads `links.from_comment_id`, not `links.comment_id`.
/// The inverse's key is its own, not inferred from an inverse in turn
/// (`infer_from_inverse_of: false`), so every key is read before any
/// changes. Rails looks the inverse up on the target class and its
/// ancestors, and raises when none declares it, once the association is
/// used; `check` reports it at the declaration.
fn resolve_inverse_foreign_keys(app: &mut App) {
    use crate::dialect::{Association, ModelBodyItem};

    let mut updates = Vec::new();
    for (i, model) in app.models.iter().enumerate() {
        for (j, item) in model.body.iter().enumerate() {
            let ModelBodyItem::Association { assoc, .. } = item else { continue };
            let (Association::HasMany {
                name,
                target,
                foreign_key,
                foreign_key_explicit: false,
                as_interface: None,
                through: None,
                inverse_of: Some(inverse),
                ..
            }
            | Association::HasOne {
                name,
                target,
                foreign_key,
                foreign_key_explicit: false,
                as_interface: None,
                through: None,
                inverse_of: Some(inverse),
                ..
            }) = assoc
            else {
                continue;
            };
            // A later association of the same name replaces this one, as
            // Rails keeps the last reflection: its inverse is never read.
            let later = model.body[j + 1..]
                .iter()
                .chain(app.models[i + 1..].iter().filter(|m| m.name == model.name).flat_map(|m| m.body.iter()));
            if later.into_iter().any(|later| matches!(later, ModelBodyItem::Association { assoc, .. } if assoc.name() == name)) {
                continue;
            }
            // Every declaration of a class, its reopenings included, in
            // order: the last association of that name is the one Rails keeps.
            fn declared<'a>(
                models: &'a [crate::dialect::Model],
                class: &crate::ident::ClassId,
            ) -> impl Iterator<Item = &'a crate::dialect::Model> {
                // A rooted name (`::Citation`, a parent written `< ::Base`) is the top-level class.
                let class = class.0.as_str().trim_start_matches("::").to_string();
                models.iter().filter(move |m| m.name.0.as_str() == class)
            }
            // A target outside the app's models (a gem's) is not read here.
            if declared(&app.models, target).next().is_none() {
                continue;
            }
            let mut class = target.clone();
            let mut found = None;
            for _ in 0..app.models.len() {
                found = declared(&app.models, &class).flat_map(|m| m.associations()).filter(|a| a.name() == inverse).last();
                let parent = declared(&app.models, &class).find_map(|m| m.parent.clone());
                match parent {
                    Some(parent) if found.is_none() && declared(&app.models, &parent).next().is_some() => class = parent,
                    _ => break,
                }
            }
            let Some(found) = found else {
                super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                    item.span(),
                    None,
                    format!("{} :{name}, inverse_of: :{inverse}", if matches!(assoc, Association::HasMany { .. }) { "has_many" } else { "has_one" }),
                    format!("`{}` declares no association `{inverse}`, so Rails raises InverseOfAssociationNotFoundError once the association is used", target.0.as_str()),
                ));
                continue;
            };
            let key = match found {
                Association::BelongsTo { foreign_key, .. }
                | Association::HasMany { foreign_key, .. }
                | Association::HasOne { foreign_key, .. } => foreign_key,
                Association::HasAndBelongsToMany { .. } => continue,
            };
            if key != foreign_key {
                updates.push((i, j, key.clone()));
            }
        }
    }
    for (i, j, key) in updates {
        if let ModelBodyItem::Association {
            assoc: Association::HasMany { foreign_key, .. } | Association::HasOne { foreign_key, .. },
            ..
        } = &mut app.models[i].body[j]
        {
            *foreign_key = key;
        }
    }
}

/// Scan a model's body expressions for literal mentions of
/// `<assoc>_type` paired with a class-name string: hash conditions
/// (`where(item_type: "Moderation")`) and raw-SQL fragments
/// (`… item_type = 'Moderation' …`). Returns the class names in
/// first-appearance order.
fn scan_type_literals(
    model: &crate::dialect::Model,
    assoc_name: &crate::ident::Symbol,
) -> Vec<crate::ident::ClassId> {
    use crate::dialect::{Association, ModelBodyItem};
    use crate::expr::{Expr, ExprNode, Literal};

    let type_col = format!("{assoc_name}_type");
    let mut found: Vec<crate::ident::ClassId> = Vec::new();
    let mut push = |s: &str| {
        // Class names only — reject anything that isn't a constant path.
        if !s.is_empty()
            && s.chars().next().is_some_and(|c| c.is_ascii_uppercase())
            && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':')
        {
            let id = crate::ident::ClassId(crate::ident::Symbol::from(s));
            if !found.contains(&id) {
                found.push(id);
            }
        }
    };

    fn walk(e: &Expr, f: &mut dyn FnMut(&Expr)) {
        f(e);
        e.node.for_each_child(&mut |c| walk(c, f));
    }
    let mut visit = |e: &Expr| {
        walk(e, &mut |e| {
            match &*e.node {
                // where(item_type: "Moderation") — hash entry keyed by
                // the type column with a string literal value.
                ExprNode::Hash { entries, .. } => {
                    for (k, v) in entries {
                        let key_matches = match &*k.node {
                            ExprNode::Lit { value: Literal::Sym { value } } => {
                                value.as_str() == type_col
                            }
                            ExprNode::Lit { value: Literal::Str { value } } => {
                                value == &type_col
                            }
                            _ => false,
                        };
                        if key_matches {
                            if let ExprNode::Lit { value: Literal::Str { value } } = &*v.node {
                                push(value);
                            }
                        }
                    }
                }
                // Raw SQL: every `<col> = '<Name>'` / `= "<Name>"`
                // occurrence inside one string literal.
                ExprNode::Lit { value: Literal::Str { value } } => {
                    let mut rest = value.as_str();
                    while let Some(pos) = rest.find(type_col.as_str()) {
                        rest = &rest[pos + type_col.len()..];
                        let tail = rest.trim_start();
                        let Some(tail) = tail.strip_prefix('=') else { continue };
                        let tail = tail.trim_start();
                        let Some(quote) = tail.chars().next().filter(|c| *c == '\'' || *c == '"')
                        else {
                            continue;
                        };
                        let inner = &tail[1..];
                        if let Some(end) = inner.find(quote) {
                            push(&inner[..end]);
                        }
                    }
                }
                _ => {}
            }
        });
    };

    for item in &model.body {
        match item {
            ModelBodyItem::Scope { scope, .. } => visit(&scope.body),
            ModelBodyItem::Method { method, .. } => visit(&method.body),
            ModelBodyItem::Unknown { expr, .. } => visit(expr),
            ModelBodyItem::Association { assoc, .. } => {
                if let Association::HasMany { scope: Some(s), .. } = assoc {
                    visit(s);
                }
            }
            _ => {}
        }
    }
    found
}

/// Ingest `config/importmap.rb`. The DSL has three common shapes:
///
/// ```ruby
/// pin "name"                    # → name → /assets/<name>.js
/// pin "name", to: "path.js"     # → name → /assets/path.js
/// pin_all_from "app/javascript/controllers", under: "controllers"
/// # → walks the dir, for each `foo_controller.js` pins
/// #    "controllers/foo_controller" → /assets/controllers/foo_controller.js
/// ```
///
/// We parse the AST directly rather than evaluating the Ruby so
/// ingest stays deterministic across environments. `preload:` /
/// `ignore:` kwargs are accepted-and-skipped; they don't affect
/// the rendered importmap tags' name→path entries for our
/// current needs.
fn ingest_importmap<V: Vfs + ?Sized>(
    vfs: &V,
    source: &str,
    app_dir: &Path,
    file: &str,
) -> IngestResult<crate::app::Importmap> {
    ingest_importmap_of(vfs, source, app_dir, file, None)
}

/// [`ingest_importmap`] for an importmap whose `pin_all_from` may name
/// its directory as `<engine>.root.join("…")`: `engine` is that engine
/// class's path, and `app_dir` its root.
pub(super) fn ingest_importmap_of<V: Vfs + ?Sized>(
    vfs: &V,
    source: &str,
    app_dir: &Path,
    file: &str,
    engine: Option<&[String]>,
) -> IngestResult<crate::app::Importmap> {
    use crate::app::{Importmap, ImportmapPin};
    super::sources::register(file, source);
    let result = super::prism::parse(source.as_bytes(), file);
    let root = result.node();
    let program = root.as_program_node().ok_or_else(|| IngestError::Parse {
        file: file.into(),
        message: "importmap.rb is not a program".into(),
    })?;
    let stmts = program.statements();
    let mut pins: Vec<ImportmapPin> = Vec::new();
    for stmt in stmts.body().iter() {
        let Some(call) = stmt.as_call_node() else {
            continue;
        };
        // Skip receiver-qualified calls; we only recognize top-
        // level `pin` / `pin_all_from`.
        if call.receiver().is_some() {
            continue;
        }
        let name = call.name();
        let name_str = name.as_slice();
        let Ok(method) = std::str::from_utf8(name_str) else {
            continue;
        };
        let args: Vec<Node<'_>> = call
            .arguments()
            .map(|a| a.arguments().iter().collect())
            .unwrap_or_default();

        match method {
            "pin" => {
                // First positional arg is the name (Str literal);
                // optional `to:` kwarg overrides the derived path.
                let Some(name_arg) = args.first() else {
                    continue;
                };
                let Some(name) = string_literal_value(name_arg) else {
                    continue;
                };
                let to = args.iter().skip(1).find_map(|a| extract_kwarg_str(a, "to"));
                let path = match to {
                    Some(filename) => format!("/assets/{filename}"),
                    None => format!("/assets/{name}.js"),
                };
                pins.push(ImportmapPin { name, path });
            }
            "pin_all_from" => {
                // `pin_all_from "dir", under: "ns"` — walk dir and
                // add a pin per *.js file. Name is `ns/basename`;
                // path is `/assets/ns/basename.js`.
                let Some(dir_arg) = args.first() else {
                    continue;
                };
                let Some(dir_str) = string_literal_value(dir_arg).or_else(|| engine.and_then(|e| engine_root_join(dir_arg, e))) else {
                    continue;
                };
                let under = args
                    .iter()
                    .skip(1)
                    .find_map(|a| extract_kwarg_str(a, "under"));
                // importmap-rails' `to:`: the asset path the files live under, when it is not `under:`.
                let to = args.iter().skip(1).find_map(|a| extract_kwarg_str(a, "to")).or_else(|| under.clone());
                let walk_dir = app_dir.join(&dir_str);
                if !vfs.is_dir(&walk_dir) {
                    continue;
                }
                // RECURSIVE. importmap-rails globs `**/*.js` and names
                // each pin by its path RELATIVE to the pinned root, so
                // `app/javascript/lib/autocomplete/helpers.js` pins as
                // `lib/autocomplete/helpers`. Reading one level deep
                // dropped seventeen of campfire's modules — every file
                // under `lib/autocomplete/` and `lib/rich_text/` — from
                // both the import map and the page's modulepreloads,
                // which is a page that loads and a composer whose
                // autocomplete never resolves its imports.
                let mut entries: Vec<PathBuf> = Vec::new();
                collect_js_tree(vfs, &walk_dir, &mut entries)?;
                entries.sort();
                for entry in entries {
                    let Ok(rel) = entry.strip_prefix(&walk_dir) else { continue };
                    let Some(rel) = rel.to_str() else { continue };
                    // MEASURED against the oracle's rendered import map:
                    // a trailing `index.js` names its DIRECTORY, at any
                    // depth (`controllers/index.js` → `controllers`),
                    // matching JS module resolution.
                    let stem = rel
                        .strip_suffix(".js")
                        .unwrap_or(rel)
                        .trim_end_matches("index")
                        .trim_end_matches('/')
                        .to_string();
                    let name = match (&under, stem.is_empty()) {
                        (Some(ns), true) => ns.clone(),
                        (Some(ns), false) => format!("{ns}/{stem}"),
                        (None, true) => continue,
                        (None, false) => stem.clone(),
                    };
                    let file = rel.strip_suffix(".js").unwrap_or(rel);
                    let path = match &to {
                        Some(ns) => format!("/assets/{ns}/{file}.js"),
                        None => format!("/assets/{file}.js"),
                    };
                    pins.push(ImportmapPin { name, path });
                }
            }
            _ => {}
        }
    }
    Ok(Importmap { pins })
}

/// Every `*.js` under `dir`, at any depth — importmap-rails'
/// `Dir[path.join("**/*.js")]`.
fn collect_js_tree<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    out: &mut Vec<PathBuf>,
) -> IngestResult<()> {
    for entry in vfs.read_dir(dir)? {
        if vfs.is_dir(&entry) {
            collect_js_tree(vfs, &entry, out)?;
        } else if entry.extension().and_then(|e| e.to_str()) == Some("js") {
            out.push(entry);
        }
    }
    Ok(())
}

/// `"lit"` for `<engine>.root.join("lit")`, `engine` the engine class's path.
fn engine_root_join(node: &Node<'_>, engine: &[String]) -> Option<String> {
    let join = node.as_call_node()?;
    let root = join.receiver()?.as_call_node()?;
    if super::util::constant_id_str(&join.name()) != "join" || super::util::constant_id_str(&root.name()) != "root" {
        return None;
    }
    if super::util::constant_path_of(&root.receiver()?)?.as_slice() != engine {
        return None;
    }
    let args: Vec<Node<'_>> = join.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
    let [arg] = args.as_slice() else { return None };
    let rel = string_literal_value(arg)?;
    (!rel.contains("..") && !rel.starts_with('/')).then_some(rel)
}

fn string_literal_value(node: &Node<'_>) -> Option<String> {
    let s = node.as_string_node()?;
    Some(String::from_utf8_lossy(s.unescaped()).into_owned())
}

fn extract_kwarg_str(arg: &Node<'_>, key: &str) -> Option<String> {
    let hash = arg.as_keyword_hash_node()?;
    for element in hash.elements().iter() {
        let Some(pair) = element.as_assoc_node() else {
            continue;
        };
        let k = pair.key();
        let k_node = k.as_symbol_node()?;
        let k_str = String::from_utf8_lossy(k_node.unescaped()).into_owned();
        if k_str != key {
            continue;
        }
        return string_literal_value(&pair.value());
    }
    None
}

/// Every `.yml`/`.yaml` under `dir`, RECURSIVELY. Rails fixture sets
/// nest — `test/fixtures/push/subscriptions.yml` is the fixture set
/// `push_subscriptions` loading `Push::Subscription` — and a flat
/// `read_dir` silently skipped them: the file was never ingested, so
/// `push_subscriptions(:david_chrome)` reached no method at all.
/// Non-YAML files in the tree (campfire's `test/fixtures/files/*.png`,
/// which `file_fixture` reads) are filtered out here as before, and so
/// is all of `test/fixtures/files/`: it is `file_fixture_path`, data a
/// test reads, and Rails leaves it out of `fixtures :all` even when the
/// files there are YAML.
fn read_yml_files<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> IngestResult<Vec<PathBuf>> {
    let mut out: Vec<PathBuf> = Vec::new();
    walk_yml(vfs, dir, &mut out)?;
    let file_fixtures = dir.join("files");
    out.retain(|p| !p.starts_with(&file_fixtures));
    out.sort();
    Ok(out)
}

fn walk_yml<V: Vfs + ?Sized>(vfs: &V, dir: &Path, out: &mut Vec<PathBuf>) -> IngestResult<()> {
    for path in vfs.read_dir(dir)? {
        if vfs.is_dir(&path) {
            walk_yml(vfs, &path, out)?;
            continue;
        }
        if matches!(path.extension().and_then(|e| e.to_str()), Some("yml") | Some("yaml")) {
            out.push(path);
        }
    }
    Ok(())
}

pub(super) fn read_erb_files<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
) -> IngestResult<Vec<(PathBuf, ViewEngine)>> {
    Ok(read_view_templates(vfs, dir)?.0)
}

/// [`read_erb_files`], and the templates among them taken for a lone
/// segment that may be a locale, which [`skip_non_locale_segments`]
/// decides once the app's locales are read.
pub(super) fn read_view_templates<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
) -> IngestResult<(Vec<(PathBuf, ViewEngine)>, Vec<LoneSegment>)> {
    let mut out = Vec::new();
    let mut lone = Vec::new();
    walk_erb(vfs, dir, &mut out, &mut lone)?;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    lone.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((out, lone))
}

/// A template whose one segment before its handler is no format the
/// walker takes but may be a locale (`show.zh-Hans.erb`).
pub(super) struct LoneSegment {
    path: PathBuf,
    handler: String,
    segment: String,
}

/// The [`LoneSegment`] templates, once the app's locales are read: one
/// whose segment no available locale names and is not shaped like one
/// (`show.foo.erb`, or `show.zh-Hans.erb` without `zh-Hans`) is skipped
/// as the walker skips a format it does not take, and leaves no view.
/// `implicit`, with `available_locales` unset, is the locales the gems'
/// files make available besides the app's.
pub(super) fn skip_non_locale_segments(app: &mut App, lone: &[LoneSegment], implicit: Option<&[String]>) -> IngestResult<()> {
    let mut available = app.i18n.locales();
    available.extend(implicit.unwrap_or_default().iter().cloned());
    let mut skipped: HashSet<String> = HashSet::default();
    for t in lone.iter().filter(|t| !super::locale_templates::names_locale(&t.segment, &available)) {
        record_skipped_view(&t.path, &format!("{} (non-html format)", t.handler))?;
        skipped.insert(t.path.display().to_string());
    }
    if !skipped.is_empty() {
        let skipped_file = |file| super::sources::path_of(file).is_some_and(|p| skipped.contains(&p));
        app.views.retain(|v| !skipped_file(v.body.span.file));
        super::prism::retain(|d| !skipped_file(d.span.file));
    }
    Ok(())
}

fn walk_erb<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    out: &mut Vec<(PathBuf, ViewEngine)>,
    lone: &mut Vec<LoneSegment>,
) -> IngestResult<()> {
    for path in vfs.read_dir(dir)? {
        if vfs.is_dir(&path) {
            walk_erb(vfs, &path, out, lone)?;
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str());
        match ext {
            // jbuilder is ingested by `walk_jbuilder`; leave it alone.
            Some("jbuilder") => {}
            // A supported text-template engine (ERB today; HAML/herb as
            // they land). Only HTML-format templates render through the
            // view path: mailer plain-text variants (`.text.erb` /
            // `.text.haml`) carry Ruby we don't type and would collide on
            // emit (their stems strip to the HTML template's name), so
            // surface them as a coverage gap rather than dropping silently.
            Some(e) if ViewEngine::from_extension(e).is_some() => {
                let engine = ViewEngine::from_extension(e).expect("checked is_some");
                // `.html.erb` renders through the view path. So does a
                // FORMAT-AGNOSTIC template (`rss.erb` — engine ext with
                // no inner format): Rails renders those for any request
                // format (lobsters' home/rss.erb backs its RSS feeds).
                // Explicit non-html formats (`.text.erb` mailer variants)
                // stay skipped: their stems collide with the html
                // template's on emit and their bodies aren't typed.
                let file_name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let stem = file_name
                    .strip_suffix(&format!(".{e}"))
                    .unwrap_or(&file_name);
                // `.turbo_stream.erb` also renders through the view path.
                // The stem-collision worry above is answered by naming:
                // a non-html format's lowered method carries the format
                // suffix (`create_turbo_stream`), the same shape the
                // jbuilder `_json` variants already use, so it sits
                // beside `create` rather than on top of it.
                let format = stem.rsplit_once('.').map(|(_, f)| f);
                // `.svg.erb` joins them: campfire renders a user's
                // initials as an SVG avatar (`users/avatars/show.svg.erb`)
                // and reaches it with `render formats: :svg`. Same naming
                // answer to the stem-collision worry — the lowered method
                // carries the format suffix (`show_svg`) and sits beside
                // `show` rather than on top of it.
                // `.text.erb` (mailer plain-text variants, the mailer
                // layout) and `.json.erb` (the PWA manifest) join them
                // the same way: lowered as `<action>_text` /
                // `<action>_json`, beside the html template. They were
                // the last un-ingested templates in every `rails new`
                // app, so an otherwise fully-covered app still showed
                // four coverage gaps.
                // `.pdf.erb` / `.csv.erb` / `.txt.erb` join the same way:
                // ordinary ERB producing text (a PDF renderer's HTML
                // input, a `CSV.generate` body, a mailer's plaintext
                // part) whose format is a naming/dispatch label, not a
                // different template shape. Lowered as `<action>_pdf` /
                // `<action>_csv` / `<action>_txt`, beside the html
                // template.
                // `.css.erb` joins them too: a CSS responder with no
                // HTML sibling (Mastodon's `custom_css#show`, served
                // through `render content_type: "text/css"` with no
                // template name — `resolve_formats_only_render` binds
                // that to THIS action's own template). Lowered as
                // `<action>_css`, same naming answer.
                if stem.ends_with(".html")
                    || !stem.contains('.')
                    || matches!(
                        format,
                        Some("turbo_stream" | "svg" | "text" | "json" | "js" | "pdf" | "csv" | "txt" | "css" | "md")
                    )
                    // Feeds: `.rss.builder` / `.atom.builder` (lobsters'
                    // `home/stories.rss.builder`), lowered as
                    // `<action>_rss` beside the html template, the same
                    // naming answer `_json` and `_svg` use. `.xls.builder`
                    // joins them: it's Builder XML markup too (Microsoft's
                    // SpreadsheetML — `xml.Workbook`/`xml.Worksheet` tags),
                    // served with an `.xls` extension so Excel opens it;
                    // the DSL and shape are identical to the feed formats,
                    // not a different engine concern.
                    || matches!(format, Some("rss" | "atom" | "xml" | "xls"))
                {
                    out.push((path, engine));
                } else if let Some(segment) = format.filter(|f| super::locale_templates::lone_segment(f)) {
                    // `show.de.erb`, `show.zh-Hans.erb`: a lone segment
                    // that may be a locale, which `locale_templates` reads
                    // as Rails does once the app's locales are read
                    // (`skip_non_locale_segments`).
                    lone.push(LoneSegment { path: path.clone(), handler: e.to_string(), segment: segment.to_string() });
                    out.push((path, engine));
                } else {
                    record_skipped_view(&path, &format!("{e} (non-html format)"))?;
                }
            }
            // A view with a format and NO handler extension renders
            // through Rails' default `Raw` handler: its bytes, verbatim.
            // campfire's `pwa/service_worker.js` is one — the service
            // worker every push subscription registers. Only a name
            // that can become a method is taken. The `rails new` default
            // `service-worker.js` is hyphenated and reached only through
            // Rails' own `Rails::PwaController`, which no app here routes;
            // it holds no Ruby, so passing it over loses no analysis, and
            // recording it would put a gap on every default app.
            Some("js") => {
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
                if !stem.is_empty()
                    && !stem.contains('.')
                    && stem.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
                {
                    out.push((path, ViewEngine::Raw));
                }
            }
            // Template engines we don't ingest yet — they hold Ruby the
            // analyzer never sees (`.rabl`). Record
            // so the hole is visible to `--continue` and the LSP/MCP.
            // Moving one of these into `ViewEngine::from_extension` (above)
            // is the whole walker-side change to support a new engine.
            Some("rabl") => {
                record_skipped_view(&path, ext.expect("matched a Some arm"))?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Record an un-ingested view template as a survey gap under
/// `--continue` (and the LSP/MCP, which now ingest in survey mode) —
/// makes the HAML / `.text.erb` / `.ruby` coverage hole visible instead
/// of letting whole template files vanish without a trace. STRICT mode
/// now aborts instead of silently dropping the template: it used to
/// call `survey::record` directly, a no-op outside survey, so a
/// still-unsupported format (`.rabl`, or any non-html ERB
/// format this allow-list doesn't carry) emitted the controller with
/// no view and reported no error — the one silent-drop `check`'s error
/// gate is supposed to rule out.
fn record_skipped_view(path: &Path, engine: &str) -> IngestResult<()> {
    survey::continue_or_fail(IngestError::Unsupported {
        file: path.display().to_string(),
        message: format!("view template not ingested: {engine}"),
    })
}

fn read_jbuilder_files<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> IngestResult<Vec<PathBuf>> {
    let mut out = Vec::new();
    walk_jbuilder(vfs, dir, &mut out)?;
    out.sort();
    Ok(out)
}

fn walk_jbuilder<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    out: &mut Vec<PathBuf>,
) -> IngestResult<()> {
    for path in vfs.read_dir(dir)? {
        if vfs.is_dir(&path) {
            walk_jbuilder(vfs, &path, out)?;
        } else if path.extension().and_then(|e| e.to_str()) == Some("jbuilder") {
            out.push(path);
        }
    }
    Ok(())
}

/// Every `.rb` file under `dir`, recursively, sorted for determinism.
/// Recursion matters on real apps: Rails autoloads nested directories
/// (`app/controllers/admin/…`, `app/models/concerns/…`), and a flat
/// listing silently ignored them — on Mastodon that dropped 306 of 337
/// controller files (admin/, api/, settings/, concerns/) with no gap
/// recorded anywhere. The textbook silent gap; never again.
/// The Ruby an app runs at boot, before it loads models and draws
/// routes: `config/application.rb`, `config/environment.rb`,
/// `config/boot.rb`, each `config/environments/*.rb` (whichever one
/// runs), every `config/initializers` file, and each file one of those
/// loads by a literal top-level `require_relative`. A file already
/// recorded as an input is left out, so its writes are not counted twice.
/// The targets of `file`'s literal top-level `require_relative` calls,
/// under [`boot_required_files`]' checks: an existing `.rb` file inside the
/// app, reached without a symbolic link, other than the boot chain itself.
/// Silent: a computed or outside path is simply not followed.
fn literal_require_relative_targets<V: Vfs + ?Sized>(vfs: &V, dir: &Path, file: &Path) -> Vec<PathBuf> {
    let config_dir = dir.join("config");
    let boot_chain = ["boot.rb", "application.rb", "environment.rb"].map(|name| config_dir.join(name));
    let Some(base) = file.parent() else { return Vec::new() };
    let Ok(source) = vfs.read(file) else { return Vec::new() };
    let parsed = super::prism::parse_silent(&source);
    let Some(program) = parsed.node().as_program_node() else { return Vec::new() };
    let mut out = Vec::new();
    for statement in program.statements().body().iter() {
        let Some(call) = statement.as_call_node() else { continue };
        if call.receiver().is_some()
            || call.block().is_some()
            || super::util::constant_id_str(&call.name()) != "require_relative"
        {
            continue;
        }
        let arguments: Vec<_> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        let Some(mut target) = (arguments.len() == 1)
            .then(|| super::util::string_value(&arguments[0]))
            .flatten()
            .and_then(|request| normalize_engine_library_require(dir, base, &request))
        else {
            continue;
        };
        if target.extension().is_none() {
            target.set_extension("rb");
        }
        if !boot_chain.contains(&target)
            && target.extension().is_some_and(|e| e == "rb")
            && vfs.exists(&target)
            && !vfs.is_dir(&target)
            && !path_has_symlink_component(vfs, dir, &target)
            && !out.contains(&target)
        {
            out.push(target);
        }
    }
    out
}

fn boot_source_files<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    inputs: &crate::det::HashSet<PathBuf>,
) -> IngestResult<Vec<PathBuf>> {
    let config = dir.join("config");
    let mut files: Vec<PathBuf> = ["application.rb", "environment.rb", "boot.rb"]
        .iter()
        .map(|name| config.join(name))
        .filter(|path| vfs.exists(path) && !vfs.is_dir(path))
        .collect();
    for sub in ["environments", "initializers"] {
        let sub_dir = config.join(sub);
        if vfs.is_dir(&sub_dir) {
            files.extend(read_rb_files(vfs, &sub_dir)?);
        }
    }
    // What the boot chain, an environment file or an initializer loads by
    // a literal `require_relative` runs at boot too. Followed here with
    // `boot_required_files`' checks, silently: that function reports the
    // paths it can't follow for `application.rb` / `environment.rb` once,
    // and feeds the support-root batch, which this list does not.
    // To the end of each chain (`a.rb` requires `b.rb`), each file once.
    let mut visited: crate::det::HashSet<PathBuf> = files.iter().cloned().collect();
    let mut pending: Vec<PathBuf> = files.clone();
    while let Some(file) = pending.pop() {
        for target in literal_require_relative_targets(vfs, dir, &file) {
            if visited.insert(target.clone()) {
                files.push(target.clone());
                pending.push(target);
            }
        }
    }
    files.retain(|file| !inputs.contains(file));
    files.sort();
    files.dedup();
    Ok(files)
}

fn component_templates<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in vfs.read_dir(dir).unwrap_or_default() {
        if vfs.is_dir(&entry) {
            out.extend(component_templates(vfs, &entry));
        } else if entry.to_str().is_some_and(|path| path.ends_with(".erb")) {
            out.push(entry);
        }
    }
    out.sort();
    out
}

pub(super) fn read_rb_files<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> IngestResult<Vec<PathBuf>> {
    fn collect<V: Vfs + ?Sized>(
        vfs: &V,
        dir: &Path,
        out: &mut Vec<PathBuf>,
    ) -> IngestResult<()> {
        for entry in vfs.read_dir(dir)? {
            if vfs.is_dir(&entry) {
                collect(vfs, &entry, out)?;
            } else if entry.extension().and_then(|e| e.to_str()) == Some("rb") {
                out.push(entry);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    collect(vfs, dir, &mut out)?;
    out.sort();
    Ok(out)
}

/// Check configured roots before directory checks, which follow symbolic links.
fn validate_additional_test_paths<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    paths: &[PathBuf],
) -> IngestResult<()> {
    let config_path = dir.join("roundhouse.yml");
    for path in paths {
        let tests_dir = dir.join(path);
        if path_has_symlink_component(vfs, dir, &tests_dir) {
            return Err(IngestError::Parse {
                file: config_path.display().to_string(),
                message: format!(
                    "test_paths entries must not contain symbolic links: {path:?}"
                ),
            });
        }
        if vfs.exists(&tests_dir) && !vfs.is_dir(&tests_dir) {
            return Err(IngestError::Parse {
                file: config_path.display().to_string(),
                message: format!("test_paths entries must name directories: {path:?}"),
            });
        }
    }
    Ok(())
}

/// Return true when a path component below `root` is a symbolic link.
pub(super) fn path_has_symlink_component<V: Vfs + ?Sized>(vfs: &V, root: &Path, path: &Path) -> bool {
    let relative = if root.as_os_str().is_empty() {
        path
    } else if let Ok(relative) = path.strip_prefix(root) {
        relative
    } else {
        return true;
    };
    let mut current = root.to_path_buf();
    for component in relative.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(segment) => {
                current.push(segment);
                if vfs.is_symlink(&current) {
                    return true;
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return true,
        }
    }
    false
}

/// Collect Ruby test files without following symbolic links.
fn read_test_rb_files<V: Vfs + ?Sized>(
    vfs: &V,
    app_root: &Path,
    test_root: &Path,
) -> IngestResult<Vec<PathBuf>> {
    fn collect<V: Vfs + ?Sized>(
        vfs: &V,
        app_root: &Path,
        dir: &Path,
        out: &mut Vec<PathBuf>,
    ) -> IngestResult<()> {
        if path_has_symlink_component(vfs, app_root, dir) {
            return Ok(());
        }
        for entry in vfs.read_dir(dir)? {
            if path_has_symlink_component(vfs, app_root, &entry) {
                continue;
            }
            if vfs.is_dir(&entry) {
                collect(vfs, app_root, &entry, out)?;
            } else if entry.extension().and_then(|extension| extension.to_str()) == Some("rb") {
                out.push(entry);
            }
        }
        Ok(())
    }

    let mut files = Vec::new();
    collect(vfs, app_root, test_root, &mut files)?;
    Ok(files)
}

/// Whether test class `tm` derives from a base the emitted harness lacks
/// (`TestModule::unharnessed`, resolved at ingest against the framework
/// bases and the app classes `unharnessed` holds). Such a class is
/// reported in `app.test_drops`, added to `unharnessed`, and left out
/// rather than emitted to fail at load.
fn drop_unharnessed(app: &mut App, tm: &TestModule, path: &Path, unharnessed: &mut Vec<String>) -> bool {
    let name = tm.name.0.as_str();
    let base = match tm.unharnessed.as_ref().map(|b| b.0.as_str()) {
        None => return false,
        // A reopen (`class NoticeTest` with no superclass) of a class
        // already left out is the same class, still on its base.
        Some(found) if found == name => return true,
        Some(base) => base,
    };
    app.test_drops.push(crate::app::IngestDrop {
        span: crate::span::Span { file: super::sources::file_id(&path.display().to_string()), start: 0, end: 0 },
        message: format!("`{} < {base}`: the emitted tests have no harness for {base}, so its tests are not emitted", tm.name.0),
    });
    unharnessed.push(tm.name.0.as_str().to_string());
    true
}

/// The folders whose `.rb` files are all read as tests, beside the
/// Rails default glob ([`rails_default_test_files`]).
const DEFAULT_TEST_ROOTS: [&str; 5] =
    ["test/models", "test/controllers", "test/helpers", "test/channels", "test/lib"];

/// The files `bin/rails test` runs with no arguments: Rails'
/// `test/**/*_test.rb`, less `test/{system,dummy,fixtures}`
/// (`Rails::TestUnit::Runner.default_test_exclude_glob`). This is what
/// reaches `test/integration`, `test/mailers`, `test/middleware` and an
/// app's own folders, which Rails runs as tests too.
fn rails_default_test_files<V: Vfs + ?Sized>(vfs: &V, app_root: &Path) -> IngestResult<Vec<PathBuf>> {
    let test_dir = app_root.join("test");
    if path_has_symlink_component(vfs, app_root, &test_dir) || !vfs.is_dir(&test_dir) {
        return Ok(Vec::new());
    }
    let excluded = ["system", "dummy", "fixtures"].map(|d| test_dir.join(d));
    let mut files = Vec::new();
    for entry in vfs.read_dir(&test_dir)? {
        if excluded.contains(&entry) || path_has_symlink_component(vfs, app_root, &entry) {
            continue;
        }
        if vfs.is_dir(&entry) {
            files.extend(read_test_rb_files(vfs, app_root, &entry)?);
        } else {
            files.push(entry);
        }
    }
    files.retain(|f| f.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with("_test.rb")));
    Ok(files)
}

/// The app's `roundhouse.yml`. An absent file is the default configuration.
#[derive(Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RoundhouseConfig {
    test_paths: Vec<PathBuf>,
    /// Extension directories (`crate::extensions`), in listing order.
    extensions: Vec<PathBuf>,
    spinel: SpinelConfig,
}

#[derive(Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SpinelConfig {
    int_overflow: Option<String>,
}

/// Read and parse the app's `roundhouse.yml`.
fn roundhouse_config<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> IngestResult<RoundhouseConfig> {
    let config_path = dir.join("roundhouse.yml");
    let text = match vfs.read_to_string(&config_path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(RoundhouseConfig::default()),
        Err(error) => {
            return Err(IngestError::Io(std::io::Error::new(
                error.kind(),
                format!("{}: {error}", config_path.display()),
            )));
        }
    };
    let config: Option<RoundhouseConfig> = serde_yaml_ng::from_str(&text).map_err(|error| {
        IngestError::Parse {
            file: config_path.display().to_string(),
            message: error.to_string(),
        }
    })?;
    Ok(config.unwrap_or_default())
}

/// A configured directory as a literal app-relative path, `.` segments
/// dropped. `None` for an empty path, an absolute one, or one with `..`.
fn app_relative_dir(path: &Path) -> Option<PathBuf> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(segment) => normalized.push(segment),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!normalized.as_os_str().is_empty()).then_some(normalized)
}

/// Additional test roots from the app's `roundhouse.yml`.
fn additional_test_paths(dir: &Path, config: &RoundhouseConfig) -> IngestResult<Vec<PathBuf>> {
    let config_path = dir.join("roundhouse.yml");
    let mut paths = Vec::new();
    for path in &config.test_paths {
        let Some(normalized) = app_relative_dir(path) else {
            return Err(IngestError::Parse {
                file: config_path.display().to_string(),
                message: format!(
                    "test_paths entries must be non-empty app-relative directories without '..': {path:?}"
                ),
            });
        };
        paths.push(normalized);
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// The facts of the extensions `roundhouse.yml` lists, loaded for this app
/// alone (`crate::extensions`). Entries follow the `test_paths` rules, and
/// listing order is load order, so an entry listed twice is refused rather
/// than silently loaded twice or deduplicated.
fn project_extensions<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    config: &RoundhouseConfig,
) -> IngestResult<crate::extensions::Extensions> {
    let config_path = dir.join("roundhouse.yml");
    let refuse = |message: String| IngestError::Parse { file: config_path.display().to_string(), message };
    let mut dirs: Vec<PathBuf> = Vec::new();
    for entry in &config.extensions {
        let Some(relative) = app_relative_dir(entry) else {
            return Err(refuse(format!(
                "extensions entries must be non-empty app-relative directories without '..': {entry:?}"
            )));
        };
        let resolved = dir.join(relative);
        if path_has_symlink_component(vfs, dir, &resolved) {
            return Err(refuse(format!("extensions entries must not contain symbolic links: {entry:?}")));
        }
        if dirs.contains(&resolved) {
            return Err(refuse(format!("extensions entries must be listed once: {entry:?}")));
        }
        dirs.push(resolved);
    }
    crate::extensions::load(vfs, &dirs).map_err(|error| IngestError::Parse { file: error.file, message: error.message })
}

/// The classes from `classes` that are NESTED under `outer` — the ones
/// a model's or controller's own body walk skipped. The outer class
/// itself is ingested by its own pass and must not be registered twice.
/// Add one file's concern items to the app's, per module. A concern can
/// be reopened in another file, and every `included do` block it has runs
/// for the includer, so a second file's items are appended to the first's
/// rather than replacing them.
pub(super) fn append_concern_items(
    app: &mut App,
    scan: super::library_class::ConcernModelScan,
    keep: impl Fn(&crate::ident::ClassId) -> bool,
) -> Vec<(crate::ident::ClassId, Vec<super::library_class::ConcernEnumDecl>)> {
    use super::library_class::ConcernModelScan;
    let ConcernModelScan { items, enums, guarded, class_attrs, prepended, hook_aliases, hook_definers } = scan;
    // A guarded item's `at` counts the unconditional items before it in
    // its own file; offset it by what earlier files already hold.
    for (id, items) in guarded.into_iter().filter(|(id, _)| keep(id)) {
        let offset = app.concern_model_items.get(&id).map_or(0, Vec::len);
        app.concern_guarded_items.entry(id).or_default().extend(
            items.into_iter().map(|g| crate::app::ConcernGuardedItem { at: g.at + offset, ..g }),
        );
    }
    for (id, items) in items.into_iter().filter(|(id, _)| keep(id)) {
        app.concern_model_items.entry(id).or_default().extend(items);
    }
    for (id, items) in prepended.into_iter().filter(|(id, _)| keep(id)) {
        app.concern_prepended_items.entry(id).or_default().extend(items);
    }
    for (id, calls) in hook_aliases.into_iter().filter(|(id, _)| keep(id)) {
        app.concern_hook_aliases.entry(id).or_default().extend(calls);
    }
    for (id, definers) in hook_definers.into_iter().filter(|(id, _)| keep(id)) {
        app.concern_hook_definers.entry(id).or_default().extend(definers);
    }
    // A reopened module's second `cattr_accessor` seed for a name the
    // first already holds is the same declaration; the first stands.
    for (id, defaults) in class_attrs.into_iter().filter(|(id, _)| keep(id)) {
        let entry = app.concern_class_attr_defaults.entry(id).or_default();
        for (name, value) in defaults {
            entry.entry(name).or_insert(value);
        }
    }
    enums
}

/// A support file's library classes that failed to ingest: surveyed, and
/// left out of the IR named at what failed them.
fn record_library_ingest_failure(app: &mut App, path: &str, err: &IngestError) {
    if survey::is_active() {
        survey::record(err);
    }
    if let IngestError::Unsupported { message, .. } = err {
        let (start, end) = super::error_site::of(err).unwrap_or((0, 0));
        let file = super::sources::file_id(path);
        app.ingest_drops.push(crate::app::IngestDrop {
            span: crate::span::Span { file, start: start as u32, end: end as u32 },
            message: message.clone(),
        });
    }
}

/// The classes of `classes` the file declares in `outer`'s body: named
/// under it, or written inside it with a rooted name (`class ::Parser`
/// in a model is top-level, though only this walk reaches it). The
/// generated base of a kept `class X < Struct.new(...)` is kept with it,
/// whatever its name.
fn nested_under(
    source: &[u8],
    outer: &crate::ident::ClassId,
    classes: Vec<crate::dialect::LibraryClass>,
) -> Vec<crate::dialect::LibraryClass> {
    let prefix = format!("{}::", outer.0.as_str());
    let parsed = super::prism::parse_silent(source);
    let inside = super::util::declared_inside(&parsed.node(), outer.0.as_str());
    let declared = |name: &str| name.starts_with(&prefix) || inside.contains(name);
    let struct_owner = |c: &crate::dialect::LibraryClass| match &c.origin {
        Some(crate::dialect::LibraryClassOrigin::StructSuperclass { owner, .. }) => Some(owner.as_str().to_string()),
        _ => None,
    };
    classes
        .into_iter()
        .filter(|c| declared(c.name.0.as_str()) || struct_owner(c).is_some_and(|owner| declared(&owner)))
        .collect()
}

/// The generated base of a `class X < Struct.new(…)`, or of a `X = Struct.new(…)` whose block defines `initialize`, is
/// named `XStruct` (`struct_base_id`). Where the app names a class or constant that way besides (`PairStruct =
/// Struct.new(:tag)` beside `class Pair < Struct.new(:value)`, in this opening of the owner or another), the two
/// would be one class and the later `initialize` would replace the earlier. Ruby's base is anonymous, so it takes
/// the first of `XStruct2`, `XStruct3`, … that nothing names, and the classes that inherit it follow (#2562).
///
/// Every name is compared as the constant path Ruby resolves it to: what a reopened `Object` declares (`class Object;
/// PairStruct2 = 5; end`, a class or module in its body, or a struct subclass whose base is `Object::PairStruct`) is
/// recorded under `Object::` and is the top-level name, and a file of constants alone writes its constants at the
/// top level.
fn rename_colliding_struct_bases(app: &mut App, initializer_defined: &[crate::dialect::LibraryClass]) {
    use crate::dialect::{LibraryClass, LibraryClassOrigin};
    let owner_of = |lc: &LibraryClass| match &lc.origin {
        Some(LibraryClassOrigin::StructSuperclass { owner, .. }) => Some(owner.clone()),
        _ => None,
    };
    let canonical = |name: &str| name.strip_prefix("Object::").unwrap_or(name).to_string();
    let mut taken: HashSet<String> = HashSet::default();
    // A class or module's own name (a generated base's is what may move) and its constants: the support files' and,
    // kept or dropped later (`keep_initializer_defined`), an initializer's, which would give way to a base of their
    // name.
    for lc in app.library_classes.iter().chain(initializer_defined) {
        let name = lc.name.0.as_str();
        if owner_of(lc).is_none() {
            taken.insert(canonical(name));
        }
        for (constant, _) in &lc.constants {
            let path = if lc.is_file_constants() { constant.as_str().to_string() } else { format!("{name}::{}", constant.as_str()) };
            taken.insert(canonical(&path));
        }
    }
    taken.extend(app.models.iter().map(|m| canonical(m.name.0.as_str())));
    taken.extend(app.controllers.iter().map(|c| canonical(c.name.0.as_str())));
    // A model's or a controller's own constants (`PairStruct2 = 5` in its body).
    let own_constant = |owner: &ClassId, expr: &crate::expr::Expr| match &*expr.node {
        crate::expr::ExprNode::Assign { target: crate::expr::LValue::Const { path }, .. } if path.len() == 1 => {
            Some(canonical(&format!("{}::{}", owner.0.as_str(), path[0].as_str())))
        }
        _ => None,
    };
    for model in &app.models {
        taken.extend(model.body.iter().filter_map(|item| match item {
            crate::dialect::ModelBodyItem::Unknown { expr, .. } => own_constant(&model.name, expr),
            _ => None,
        }));
    }
    for controller in &app.controllers {
        // The empty top-level classes its file declares beside it (`class PairStruct2 < StandardError; end`).
        taken.extend(controller.sibling_classes.iter().map(|sibling| canonical(sibling.name.as_str())));
        taken.extend(controller.body.iter().filter_map(|item| match item {
            crate::dialect::ControllerBodyItem::Unknown { expr, .. } => own_constant(&controller.name, expr),
            _ => None,
        }));
    }
    let mut renames: Vec<(Symbol, String, String)> = Vec::new();
    for lc in &app.library_classes {
        let Some(owner) = owner_of(lc) else { continue };
        let old = lc.name.0.as_str();
        if !taken.contains(&canonical(old)) || renames.iter().any(|(o, _, _)| *o == owner) {
            continue;
        }
        let bases: HashSet<String> = app.library_classes.iter().map(|c| canonical(c.name.0.as_str())).collect();
        let Some(new) = (2..).map(|n| format!("{old}{n}")).find(|name| {
            let name = canonical(name);
            !taken.contains(&name) && !bases.contains(&name)
        }) else {
            continue;
        };
        taken.insert(canonical(&new));
        renames.push((owner, old.to_string(), new));
    }
    for (owner, old, new) in renames {
        let new_id = ClassId(Symbol::from(new.as_str()));
        for lc in &mut app.library_classes {
            if lc.name.0.as_str() == old && owner_of(lc).as_ref() == Some(&owner) {
                lc.name = new_id.clone();
                for m in &mut lc.methods {
                    if m.enclosing_class.as_ref().is_some_and(|c| c.as_str() == old) {
                        m.enclosing_class = Some(new_id.0.clone());
                    }
                }
            } else if lc.name.0 == owner && lc.parent.as_ref().is_some_and(|p| p.0.as_str() == old) {
                lc.parent = Some(new_id.clone());
            }
        }
    }
}

/// The support roots to walk for library classes: every `app/*`
/// subdirectory that has no ingest pass of its own, plus `extras` and
/// `lib`, each in-repository path gem's `lib/`, and the autoload or
/// eager-load paths from `config/application.rb`. The app's ignore
/// list removes roots. Paths are app-relative, deduplicated, and sorted.
///
/// Rails autoloads *every* `app/*` subdirectory, so a fixed list was a
/// guess about what an app calls its layers. An app whose use cases live
/// in `app/interactors/` registered none of them, and every call site
/// into them reported `send_dispatch_failed` (#86). Discovery matches
/// Rails rather than guessing, including for the trees that are only
/// ever loaded in development: a RuboCop cop under `app/` is autoloaded
/// by Rails too, and an app that does not want that says so itself —
/// which is what the ignore list below is.
///
/// A LIST OF ROOTS on purpose: a Packwerk app puts the same layers under
/// `packs/*/app/*`, which becomes one more source of roots here rather
/// than a second walker.
fn support_roots<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    roots: &[PathBuf],
    path_gems: &[PathBuf],
    lib_ignores: &[String],
) -> Vec<String> {
    // Directories under an app root that another pass already ingests
    // (models, controllers, views, helpers) or that hold no Ruby at all
    // (assets, javascript).
    const OWN_PASS: &[&str] =
        &["models", "controllers", "views", "helpers", "assets", "javascript"];

    let mut out: Vec<String> = vec!["extras".to_string(), "lib".to_string()];
    for gem in path_gems {
        let lib = gem.join("lib");
        if vfs.is_dir(&lib) {
            out.push(lib.strip_prefix(dir).expect("path gems are inside the app").display().to_string());
        }
    }
    for root in roots {
        if let Ok(entries) = vfs.read_dir(&dir.join(root)) {
            for entry in entries {
                if !vfs.is_dir(&entry) {
                    continue;
                }
                let Some(name) = entry.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if OWN_PASS.contains(&name) {
                    continue;
                }
                out.push(format!("{}/{name}", root.display()));
            }
        }
        // A package's `lib/` sits beside its `app/` (`packs/blog/lib`
        // beside `packs/blog/app`) and is autoloaded the same way the
        // root app's `lib/` is. `root.parent()` of the bare `app` root
        // is the empty path, whose `lib` is the root `lib` already
        // pushed above — deduped below, not special-cased here.
        if let Some(parent) = root.parent() {
            let lib = parent.join("lib");
            if vfs.is_dir(&dir.join(&lib)) {
                out.push(lib.display().to_string());
            }
        }
    }
    if let Ok(source) = vfs.read(&dir.join("config/application.rb")) {
        out.extend(extract_autoload_path_roots(&source));
    }
    // `autoload_lib(ignore: %w[…])` names directories the app takes off
    // the autoload paths; a root by that name is off the list for the
    // same reason its `lib/` namesake is skipped below.
    out.retain(|root| !lib_ignores.iter().any(|ignored| ignored == root));
    out.sort();
    out.dedup();
    out
}

/// Files `config/application.rb` and `config/environment.rb` load with a
/// literal top-level `require_relative`, in file order.
///
/// Rails runs both files top to bottom before any initializer, so a
/// constant defined in a file they load is defined for the whole process.
/// An app that keeps boot-time settings in `config/site_settings.rb` and
/// writes `require_relative "site_settings"` beside `require "rails/all"`
/// has nothing in an autoload path, and no support root reached the file:
/// every reference to its constants reported `constant not supported`
/// (#1013).
///
/// `boot`, `application` and `environment` are the boot chain itself, not
/// support code. A target must be an existing `.rb` file inside the app,
/// reached without a symbolic link. A computed path, or one outside the
/// app, is not followed; survey mode records it as a gap.
/// The files `config/application.rb` requires with `require_relative` above its first `require` of `rails` (or a
/// framework's railtie): they run before any framework loads.
fn required_before_rails<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> Vec<PathBuf> {
    let config_dir = dir.join("config");
    let Ok(source) = vfs.read(&config_dir.join("application.rb")) else { return Vec::new() };
    let parsed = super::prism::parse_silent(&source);
    let Some(program) = parsed.node().as_program_node() else { return Vec::new() };
    let mut out = Vec::new();
    for statement in program.statements().body().iter() {
        let Some(call) = statement.as_call_node() else { continue };
        if call.receiver().is_some() {
            continue;
        }
        let arguments: Vec<_> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        let [argument] = arguments.as_slice() else { continue };
        let Some(request) = super::util::string_value(argument) else { continue };
        match super::util::constant_id_str(&call.name()) {
            "require" if request == "rails" || request.starts_with("rails/") || request.ends_with("/railtie") || request.ends_with("/engine") => break,
            "require_relative" => {
                if let Some(mut target) = normalize_engine_library_require(dir, &config_dir, &request) {
                    if target.extension().is_none() {
                        target.set_extension("rb");
                    }
                    out.push(target);
                }
            }
            _ => {}
        }
    }
    // Not those alone: what they `require_relative` in turn runs before the frameworks too (`config/early.rb`
    // requiring `lib/tasks/setup.rb`).
    let mut at = 0;
    while at < out.len() {
        let file = out[at].clone();
        at += 1;
        let Some(parent) = file.parent() else { continue };
        let Ok(source) = vfs.read(&file) else { continue };
        let parsed = super::prism::parse_silent(&source);
        let Some(program) = parsed.node().as_program_node() else { continue };
        for statement in program.statements().body().iter() {
            let Some(call) = statement.as_call_node() else { continue };
            if call.receiver().is_some() || super::util::constant_id_str(&call.name()) != "require_relative" {
                continue;
            }
            let arguments: Vec<_> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
            let [argument] = arguments.as_slice() else { continue };
            let Some(request) = super::util::string_value(argument) else { continue };
            let Some(mut target) = normalize_engine_library_require(dir, parent, &request) else { continue };
            if target.extension().is_none() {
                target.set_extension("rb");
            }
            if vfs.exists(&target) && !out.contains(&target) {
                out.push(target);
            }
        }
    }
    out
}

fn boot_required_files<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> Vec<PathBuf> {
    let config_dir = dir.join("config");
    let boot_chain = ["boot.rb", "application.rb", "environment.rb"].map(|name| config_dir.join(name));
    let mut out = Vec::new();
    for name in ["application.rb", "environment.rb"] {
        let file = config_dir.join(name);
        let Ok(source) = vfs.read(&file) else { continue };
        let parsed = super::prism::parse_silent(&source);
        let Some(program) = parsed.node().as_program_node() else { continue };
        for statement in program.statements().body().iter() {
            let Some(call) = statement.as_call_node() else { continue };
            if call.receiver().is_some()
                || call.block().is_some()
                || super::util::constant_id_str(&call.name()) != "require_relative"
            {
                continue;
            }
            let arguments: Vec<_> =
                call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
            let target = (arguments.len() == 1)
                .then(|| super::util::string_value(&arguments[0]))
                .flatten()
                .and_then(|request| normalize_engine_library_require(dir, &config_dir, &request))
                .map(|mut target| {
                    if target.extension().is_none() {
                        target.set_extension("rb");
                    }
                    target
                });
            match target {
                Some(target) if boot_chain.contains(&target) => {}
                Some(target)
                    if target.extension().is_some_and(|e| e == "rb")
                        && vfs.exists(&target)
                        && !vfs.is_dir(&target)
                        && !path_has_symlink_component(vfs, dir, &target) =>
                {
                    if !out.contains(&target) {
                        out.push(target);
                    }
                }
                _ => {
                    if survey::is_active() {
                        let location = statement.location();
                        let text = String::from_utf8_lossy(location.as_slice());
                        survey::record(&super::IngestError::Unsupported {
                            file: file.display().to_string(),
                            message: format!(
                                "require_relative not followed (not a literal path to a Ruby file inside the app): `{text}`"
                            ),
                        });
                    }
                }
            }
        }
    }
    out
}

/// Files in a directory `config.autoload_lib(ignore:)` names that the
/// app's own Ruby loads with a literal top-level `require_relative`, or
/// with `require` through `lib/`, which Rails puts on the load path, and
/// the files those load in turn, sorted.
///
/// Zeitwerk neither autoloads nor eager loads an ignored file, but Ruby
/// still loads it when a model requires it, so its constants are defined
/// for the whole process once the model is. A file nothing requires stays
/// out of the app.
///
/// A target must be an existing `.rb` file inside the app, reached
/// without a symbolic link. A required file outside the ignored
/// directories is left to the walk that already reads it.
fn required_ignored_lib_files<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    app_files: Vec<PathBuf>,
    ignored_lib_file: &dyn Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let lib = dir.join("lib");
    let mut out: Vec<PathBuf> = Vec::new();
    let mut pending = app_files;
    pending.sort();
    pending.dedup();
    while let Some(file) = pending.pop() {
        let Ok(source) = vfs.read(&file) else { continue };
        if !source.windows(7).any(|w| w == b"require") {
            continue;
        }
        let parsed = super::prism::parse_silent(&source);
        let Some(program) = parsed.node().as_program_node() else { continue };
        for statement in program.statements().body().iter() {
            let Some((request, relative)) =
                statement.as_call_node().and_then(|call| super::file_program::literal_require(&call))
            else {
                continue;
            };
            let base = if relative { file.parent().unwrap_or(dir) } else { lib.as_path() };
            let Some(mut target) = normalize_engine_library_require(dir, base, &request) else { continue };
            if target.extension().is_none() {
                target.set_extension("rb");
            }
            if target.extension().is_some_and(|e| e == "rb")
                && ignored_lib_file(&target)
                && !out.contains(&target)
                && vfs.exists(&target)
                && !vfs.is_dir(&target)
                && !path_has_symlink_component(vfs, dir, &target)
            {
                out.push(target.clone());
                pending.push(target);
            }
        }
    }
    out.sort();
    out
}

/// The gem-source files the boot loads (`App::boot_gem_entries`), in
/// load order: config/boot.rb, config/application.rb and
/// config/environment.rb, statement by statement at their top level. A
/// literal `require "x"` is the gem file `lib/x.rb` of a PATH or source
/// gem that has it; `Bundler.require` is each such gem the lockfile
/// names, in lock order, by what its Gemfile `require:` says or else by
/// its name (`act-kit`, then `act/kit`). A `require: false` gem loads
/// nothing.
fn boot_gem_entries<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    lock: Option<&crate::gems::Lockfile>,
    path_gems: &[PathBuf],
) -> Vec<String> {
    let libs: Vec<PathBuf> = path_gems.iter().map(|gem| gem.join("lib")).collect();
    let feature_file = |feature: &str| -> Option<PathBuf> {
        let file = if feature.ends_with(".rb") { feature.to_string() } else { format!("{feature}.rb") };
        libs.iter().map(|lib| lib.join(&file)).find(|path| vfs.exists(path))
    };
    let bundled = || -> Vec<PathBuf> {
        let Some(lock) = lock else { return Vec::new() };
        let mut out = Vec::new();
        // A dependency compiled from source has its directory among the
        // path gems: a PATH gem's, or a source gem's mount.
        for name in &lock.dependencies {
            let version = lock.version_of(name).unwrap_or_default();
            let Some(gem) = path_gems.iter().find(|gem| {
                gem.file_name().and_then(|n| n.to_str()).is_some_and(|base| {
                    base == name.as_str()
                        || base == format!("{name}-{version}")
                        || base.strip_prefix(name.as_str()).is_some_and(|rest| rest.starts_with('-'))
                })
            }) else {
                continue;
            };
            let lib = gem.join("lib");
            let features: Vec<String> = match lock.gemfile_requires.get(name) {
                Some(features) => features.clone(),
                None => [name.clone(), name.replace('-', "/")]
                    .into_iter()
                    .filter(|f| vfs.exists(&lib.join(format!("{f}.rb"))))
                    .take(1)
                    .collect(),
            };
            for feature in features {
                let file = lib.join(if feature.ends_with(".rb") { feature } else { format!("{feature}.rb") });
                if vfs.exists(&file) {
                    out.push(file);
                }
            }
        }
        out
    };
    let mut out: Vec<String> = Vec::new();
    for name in ["boot.rb", "application.rb", "environment.rb"] {
        let Ok(source) = vfs.read(&dir.join("config").join(name)) else { continue };
        let parsed = super::prism::parse_silent(&source);
        let Some(program) = parsed.node().as_program_node() else { continue };
        for statement in program.statements().body().iter() {
            let Some(call) = statement.as_call_node() else { continue };
            let method = super::util::constant_id_str(&call.name());
            let on_bundler = call
                .receiver()
                .and_then(|r| r.as_constant_read_node())
                .is_some_and(|r| super::util::constant_id_str(&r.name()) == "Bundler");
            let found: Vec<PathBuf> = if on_bundler && method == "require" {
                bundled()
            } else if call.receiver().is_none() && method == "require" {
                let args: Vec<_> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
                match args.as_slice() {
                    [one] => super::util::string_value(one).and_then(|f| feature_file(&f)).into_iter().collect(),
                    _ => Vec::new(),
                }
            } else {
                Vec::new()
            };
            for file in found {
                let file = file.display().to_string();
                if !out.contains(&file) {
                    out.push(file);
                }
            }
        }
    }
    out
}

/// App-layer roots for one Rails app: `app` first, then one
/// `<pkg>/app` per Packwerk package that has an `app/` directory and
/// one `<engine>/app` per in-repo Rails engine — sorted (after `app`)
/// and deduplicated. Every other layer walk in this file loops over
/// these instead of hardwiring `app/…`, so a Packwerk app's
/// `packs/*/app/*` (or `components/*/app/*`, `engines/*/app/*`) and an
/// engine's `lib/<name>/app/*` get the same
/// models/controllers/views/helpers passes the root `app/` does.
///
/// Apps without Packwerk packages or in-repository engines retain the
/// `["app"]` app-root list. Library-only path gems contribute support
/// roots instead.
pub(super) fn app_roots<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    path_gems: &[PathBuf],
) -> Vec<PathBuf> {
    let mut roots = vec![PathBuf::from("app")];
    packwerk_app_roots(vfs, dir, &mut roots);
    engine_app_roots(vfs, dir, path_gems, &mut roots);
    roots[1..].sort();
    roots.dedup();
    roots
}

/// In-repository `PATH` sources, normalized once for app and library discovery.
///
/// A remote that is itself a gem (`gem "billing", path: "lib/billing"`,
/// a `.gemspec` in that directory) is one directory. A Bundler path block
/// (`path "engines" do gem "accounts" … end`) locks the parent as the
/// remote and each gem as a spec; those gems are the child directories
/// whose `.gemspec` names a spec of that source. The parent is not a gem.
/// A remote with no gemspec and no matching child stays the one directory
/// it was, so a path source that is not a block is unchanged.
fn path_gem_dirs<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> Vec<PathBuf> {
    let Ok(lock) = vfs.read_to_string(&dir.join("Gemfile.lock")) else { return Vec::new() };
    let mut dirs = Vec::new();
    for source in crate::gems::lock_path_sources(&lock) {
        let Some(gem) = path_remote_inside_app(dir, &source.remote) else { continue };
        if path_has_symlink_component(vfs, dir, &gem) || !vfs.is_dir(&gem) {
            continue;
        }
        if gemspec_names(vfs, &gem).is_empty() {
            let children = child_gem_dirs(vfs, dir, &gem, &source.specs);
            if !children.is_empty() {
                dirs.extend(children);
                continue;
            }
        }
        dirs.push(gem);
    }
    dirs.sort();
    dirs.dedup();
    dirs
}

/// `remote` as a directory inside `dir`. Absolute remotes, parent-directory
/// components, and the app root itself are not path gems.
fn path_remote_inside_app(dir: &Path, remote: &str) -> Option<PathBuf> {
    let remote = Path::new(remote);
    let remote = remote.strip_prefix(dir).unwrap_or(remote);
    let mut relative = PathBuf::new();
    for component in remote.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => relative.push(part),
            _ => return None,
        }
    }
    if relative.as_os_str().is_empty() {
        return None;
    }
    Some(dir.join(relative))
}

/// Gem names declared by `*.gemspec` files directly in `dir`.
fn gemspec_names<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> Vec<String> {
    let Ok(entries) = vfs.read_dir(dir) else { return Vec::new() };
    let mut names = Vec::new();
    for entry in entries {
        if vfs.is_dir(&entry) {
            continue;
        }
        let Some(name) = entry.file_name().and_then(|n| n.to_str()) else { continue };
        let Some(stem) = name.strip_suffix(".gemspec") else { continue };
        if !stem.is_empty() {
            names.push(stem.to_string());
        }
    }
    names
}

/// Child directories of a path-block remote that are gems of that source.
fn child_gem_dirs<V: Vfs + ?Sized>(vfs: &V, dir: &Path, parent: &Path, specs: &[String]) -> Vec<PathBuf> {
    let Ok(entries) = vfs.read_dir(parent) else { return Vec::new() };
    let mut dirs = Vec::new();
    for entry in entries {
        if !vfs.is_dir(&entry) || path_has_symlink_component(vfs, dir, &entry) {
            continue;
        }
        if gemspec_names(vfs, &entry).iter().any(|name| specs.iter().any(|spec| spec == name)) {
            dirs.push(entry);
        }
    }
    dirs
}

/// Exclude symbolic links throughout selected path gems, without changing other sources.
struct PathGemVfs<'a, V: Vfs + ?Sized> {
    inner: &'a V,
    root: &'a Path,
    /// The selected path-gem directories, sorted and deduplicated for
    /// [`PathGemVfs::within_dirs`].
    dirs: Vec<PathBuf>,
    /// `linked` per path: the tree does not change during an ingest, and a
    /// `require` is probed against every load path.
    linked_paths: std::cell::RefCell<crate::det::HashMap<PathBuf, bool>>,
}

impl<'a, V: Vfs + ?Sized> PathGemVfs<'a, V> {
    fn new(inner: &'a V, root: &'a Path, dirs: &[PathBuf]) -> Self {
        let mut dirs = dirs.to_vec();
        dirs.sort();
        dirs.dedup();
        Self { inner, root, dirs, linked_paths: Default::default() }
    }
}

impl<V: Vfs + ?Sized> PathGemVfs<'_, V> {
    /// Whether `path` is one of the selected path-gem directories or below one:
    /// some prefix of it is in `dirs`, which is sorted.
    fn within_dirs(&self, path: &Path) -> bool {
        let mut prefix = PathBuf::new();
        path.components().any(|component| {
            prefix.push(component);
            self.dirs.binary_search_by(|dir| dir.as_path().cmp(prefix.as_path())).is_ok()
        })
    }

    /// Apply the path-gem boundary to direct reads as well as directory walks.
    fn linked(&self, path: &Path) -> bool {
        if let Some(&known) = self.linked_paths.borrow().get(path) {
            return known;
        }
        let linked = self.within_dirs(path) && path_has_symlink_component(self.inner, self.root, path);
        self.linked_paths.borrow_mut().insert(path.to_path_buf(), linked);
        linked
    }

    /// Treat excluded paths as absent, as directory discovery does.
    fn check(&self, path: &Path) -> std::io::Result<()> {
        if self.linked(path) {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "symbolic link excluded from path gem sources",
            ))
        } else {
            Ok(())
        }
    }
}

impl<V: Vfs + ?Sized> Vfs for PathGemVfs<'_, V> {
    /// Read source bytes only after the path-gem link check.
    fn read(&self, path: &Path) -> std::io::Result<Vec<u8>> {
        self.check(path)?;
        self.inner.read(path)
    }

    /// Read source text only after the path-gem link check.
    fn read_to_string(&self, path: &Path) -> std::io::Result<String> {
        self.check(path)?;
        self.inner.read_to_string(path)
    }

    /// Omit linked children from directory listings inside selected path gems.
    fn read_dir(&self, path: &Path) -> std::io::Result<Vec<PathBuf>> {
        self.check(path)?;
        let mut entries = self.inner.read_dir(path)?;
        if self.within_dirs(path) {
            entries.retain(|entry| !self.inner.is_symlink(entry));
        }
        Ok(entries)
    }

    /// Report an excluded path-gem path as absent.
    fn exists(&self, path: &Path) -> bool {
        !self.linked(path) && self.inner.exists(path)
    }

    /// Exclude linked path-gem directories from source discovery.
    fn is_dir(&self, path: &Path) -> bool {
        !self.linked(path) && self.inner.is_dir(path)
    }

    /// Inspect link metadata without opening the target.
    fn is_symlink(&self, path: &Path) -> bool {
        self.inner.is_symlink(path)
    }
}

/// `<engine>/app` for every Rails engine the app carries in its own
/// tree: a `PATH` source in `Gemfile.lock` (`gem "x", path: "lib/x"`)
/// whose directory is inside the app, has an `app/` tree, and declares
/// a `Rails::Engine` subclass under its `lib/`. Rails adds such an
/// engine's `app/*` to the host's autoload and view paths, so its code
/// is the app's code. A path gem without an engine class is a plain
/// library whose `app/` Rails never loads, and one outside the tree
/// (`path: "../shared"`) is not this app's source — neither is a root.
fn engine_app_roots<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    path_gems: &[PathBuf],
    roots: &mut Vec<PathBuf>,
) {
    for engine_dir in path_gems {
        if !vfs.is_dir(&engine_dir.join("app"))
            || !declares_rails_engine(vfs, &engine_dir.join("lib"))
        {
            continue;
        }
        let relative = engine_dir.strip_prefix(dir).expect("path gems are inside the app");
        roots.push(relative.join("app"));
    }
}

/// Whether any Ruby file under `lib_dir` subclasses `Rails::Engine`
/// (`class Engine < ::Rails::Engine`).
pub(super) fn declares_rails_engine<V: Vfs + ?Sized>(vfs: &V, lib_dir: &Path) -> bool {
    if !vfs.is_dir(lib_dir) {
        return false;
    }
    let Ok(files) = read_rb_files(vfs, lib_dir) else { return false };
    struct EngineVisitor {
        found: bool,
    }
    impl<'pr> ruby_prism::Visit<'pr> for EngineVisitor {
        fn visit_class_node(&mut self, class: &ruby_prism::ClassNode<'pr>) {
            if self.found {
                return;
            }
            self.found = class.superclass()
                .and_then(|parent| parent.as_constant_path_node())
                .is_some_and(|parent| {
                    parent.name().is_some_and(|name| super::util::constant_id_str(&name) == "Engine")
                        && parent.parent().is_some_and(|namespace| {
                            if let Some(name) = namespace.as_constant_read_node() {
                                super::util::constant_id_str(&name.name()) == "Rails"
                            } else {
                                namespace.as_constant_path_node().is_some_and(|name| {
                                    name.parent().is_none()
                                        && name.name().is_some_and(|id| super::util::constant_id_str(&id) == "Rails")
                                })
                            }
                        })
                });
            if !self.found {
                ruby_prism::visit_class_node(self, class);
            }
        }
    }
    files.iter().any(|file| {
        vfs.read(file).is_ok_and(|source| {
            let parsed = super::prism::parse_silent(&source);
            let mut visitor = EngineVisitor { found: false };
            ruby_prism::Visit::visit(&mut visitor, &parsed.node());
            visitor.found
        })
    })
}

/// Exact source-backed, isolated engines available to a literal `mount`.
/// Only the PATH roots already confined by [`path_gem_dirs`] participate;
/// each engine class must have one unambiguous `Rails::Engine` declaration,
/// one direct literal `isolate_namespace`, and an in-tree routes file.
fn engine_route_sources<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    path_gems: &[PathBuf],
    lock: Option<&crate::gems::Lockfile>,
) -> (HashMap<String, EngineRouteSource>, HashMap<String, String>) {
    struct Declaration {
        engine_dir: PathBuf,
        namespace: Option<String>,
        is_rails_engine: bool,
        in_lib: bool,
    }

    let mut declarations: HashMap<String, Vec<Declaration>> = HashMap::default();
    for engine_dir in path_gems {
        if !vfs.is_dir(&engine_dir.join("app")) {
            continue;
        }
        let lib_dir = engine_dir.join("lib");
        let Ok(mut files) = read_rb_files(vfs, &lib_dir) else { continue };
        let app_dir = engine_dir.join("app");
        if let Ok(app_files) = read_rb_files(vfs, &app_dir) {
            files.extend(app_files);
        }
        files.sort();
        files.dedup();
        for file in files {
            let Ok(source) = vfs.read(&file) else { continue };
            let parsed = super::prism::parse_silent(&source);
            if parsed.errors().next().is_some() {
                continue;
            }
            for (scope, class) in super::util::find_all_classes_with_scope(&parsed.node()) {
                let Some(mut class_path) = super::util::class_name_path(&class) else { continue };
                let mut qualified = scope;
                qualified.append(&mut class_path);
                let class_name = qualified.join("::");
                // Count all `...::Engine` class declarations, not just the
                // original Rails subclass. Ruby class reopenings commonly
                // omit the superclass; accepting only the first matching
                // subclass would miss later engine-name or initialization
                // changes in another in-tree source file.
                if !class_name.ends_with("::Engine") {
                    continue;
                }
                let is_rails_engine = class.superclass().is_some_and(|parent| {
                    super::util::constant_path_of(&parent)
                        .is_some_and(|path| path.len() == 2 && path[0] == "Rails" && path[1] == "Engine")
                });
                let namespace = is_rails_engine.then(|| literal_isolated_namespace(&class)).flatten();
                let in_lib = is_rails_engine && file.starts_with(&lib_dir);
                declarations.entry(class_name).or_default().push(Declaration {
                    engine_dir: engine_dir.clone(),
                    namespace,
                    is_rails_engine,
                    in_lib,
                });
            }
        }
    }

    let mut sources = HashMap::default();
    let mut refusals = HashMap::default();
    for (class_name, declarations) in declarations {
        if declarations.len() != 1 {
            continue;
        }
        let declaration = declarations.into_iter().next().expect("one declaration");
        if !declaration.is_rails_engine || !declaration.in_lib {
            continue;
        }
        let Some(namespace) = declaration.namespace else { continue };
        let engine_dir = declaration.engine_dir;
        // For this slice the engine's isolating module must be exactly the
        // namespace that owns its `Engine` class (`Catalog::Engine` →
        // `isolate_namespace Catalog`). Other arrangements need Rails'
        // own constant/proxy resolution rules and are not inferred here.
        if class_name.strip_suffix("::Engine") != Some(namespace.as_str()) {
            continue;
        }
        // The PATH gem's Ruby entrypoint runs before Rails mounts the
        // engine. Admit only in-tree literal requires and declarations in
        // lib/; executable file/class-body calls can register initializers,
        // middleware, or route mutations outside the Engine class file.
        if let Some(at) = first_unplain_library_statement(vfs, &engine_dir, &class_name, lock) {
            refusals.insert(class_name, format!("its lib/ runs code at load this mount does not check: {at}"));
            continue;
        }
        // Not only a plain class body: what its class body and its config/initializers do at boot is each
        // read or settled (the initializer ledger), and a mount stays refused while one is not.
        let initializers = engine_dir.join("config/initializers");
        if path_has_symlink_component(vfs, &engine_dir, &initializers) {
            continue;
        }
        let unaccounted = super::initializer_ledger::engine_unaccounted(vfs, &engine_dir, &class_name);
        if !unaccounted.is_empty() {
            refusals.insert(class_name, format!("its boot statements nothing replays yet: {}", unaccounted.join(", ")));
            continue;
        }
        let Ok(relative) = engine_dir.strip_prefix(dir) else { continue };
        if relative.as_os_str().is_empty() {
            continue;
        }
        let routes_path = engine_dir.join("config/routes.rb");
        let Ok(source) = vfs.read(&routes_path) else { continue };
        let app_root = engine_dir.join("app");
        sources.insert(
            class_name,
            EngineRouteSource {
                source,
                file: routes_path.display().to_string(),
                namespace,
                app_root: app_root.display().to_string(),
            },
        );
    }
    (sources, refusals)
}

/// Sources where route helpers can be called. This is collected on the first
/// accepted source-backed engine mount only, and only from the app roots the
/// normal walker already treats as live code. Engine origin is retained for
/// the helper boundary check so a host `root_path` can remain valid while an
/// engine's same-named helper is rejected.
fn route_helper_sources<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    path_gems: &[PathBuf],
    engines: &HashMap<String, EngineRouteSource>,
    roots: &[PathBuf],
    additional_test_paths: &[PathBuf],
    lib_ignores: &[String],
) -> Vec<RouteHelperSource> {
    if engines.is_empty() {
        return Vec::new();
    }
    let mut sources = Vec::new();
    let mut rb_files = std::collections::BTreeSet::new();
    let mut mapped_view_files = std::collections::BTreeMap::new();
    let mut jbuilder_files = std::collections::BTreeSet::new();
    let mut roots_to_scan: Vec<PathBuf> = roots
        .iter()
        .flat_map(|root| ["models", "controllers", "helpers"].map(|layer| dir.join(root).join(layer)))
        .collect();
    roots_to_scan.extend(
        support_roots(vfs, dir, roots, path_gems, lib_ignores)
            .into_iter()
            .map(|root| dir.join(root)),
    );
    // These are the non-app source roots that the normal Rails walker
    // ingests as Ruby. Include the configured test roots too: a helper
    // proxy used there still must not bind to a host helper accidentally.
    roots_to_scan.extend([
        dir.join("config"),
    ]);
    roots_to_scan.sort();
    roots_to_scan.dedup();
    for root in roots_to_scan {
        if vfs.is_dir(&root) {
            if let Ok(files) = read_rb_files(vfs, &root) {
                rb_files.extend(files);
            }
        }
    }
    let mut test_roots: Vec<PathBuf> =
        DEFAULT_TEST_ROOTS.into_iter().chain(TEST_HELPER_DIRS.iter().copied()).map(PathBuf::from).collect();
    test_roots.extend(additional_test_paths.iter().cloned());
    if let Ok(files) = rails_default_test_files(vfs, dir) {
        rb_files.extend(files);
    }
    test_roots.sort();
    test_roots.dedup();
    for test_root in test_roots {
        let test_dir = dir.join(&test_root);
        if !path_has_symlink_component(vfs, dir, &test_dir) && vfs.is_dir(&test_dir) {
            if let Ok(files) = read_test_rb_files(vfs, dir, &test_dir) {
                rb_files.extend(files);
            }
        }
    }
    let test_helper = dir.join("test/test_helper.rb");
    if !path_has_symlink_component(vfs, dir, &test_helper) && vfs.exists(&test_helper) {
        rb_files.insert(test_helper);
    }
    for app_root in roots {
        let views = dir.join(app_root).join("views");
        if vfs.is_dir(&views) {
            if let Ok(files) = read_erb_files(vfs, &views) {
                for (file, engine) in files {
                    // The name is historical; the walker returns every
                    // supported mapped text-template engine (ERB, HAML,
                    // Slim, Builder and Raw). The boundary scan needs the
                    // same compiled Ruby and source map the view ingester
                    // uses, or helper calls in a supported template could
                    // fall back to a host helper silently.
                    mapped_view_files.insert(file, engine);
                }
            }
            if let Ok(files) = read_jbuilder_files(vfs, &views) {
                jbuilder_files.extend(files);
            }
        }
    }

    // Engine route files are parsed separately for composition, so they do
    // not appear under the host `config/` source walk. Include them here as
    // engine-origin Ruby too: route options can evaluate helpers at draw
    // time, and those calls must not fall through to a host helper.
    for (engine_class, engine) in engines {
        sources.push(RouteHelperSource {
            source: engine.source.clone(),
            original: String::from_utf8_lossy(&engine.source).into_owned(),
            file: engine.file.clone(),
            engine_class: Some(engine_class.clone()),
            erb_map: None,
        });
    }

    let mut engine_roots: Vec<(usize, String, PathBuf)> = engines
        .iter()
        .filter_map(|(class, engine)| {
            let root = Path::new(&engine.app_root).parent()?.to_path_buf();
            Some((root.components().count(), class.clone(), root))
        })
        .collect();
    engine_roots.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.2.cmp(&right.2)));
    let engine_class = |path: &Path| {
        engine_roots
            .iter()
            .find(|(_, _, root)| path.starts_with(root))
            .map(|(_, class, _)| class.clone())
    };
    let ignored_lib_file = |entry: &Path| {
        entry.strip_prefix(dir.join("lib")).is_ok_and(|rel| {
            rel.components().next().is_some_and(|component| {
                lib_ignores.iter().any(|ignored| component.as_os_str() == ignored.as_str())
            })
        })
    };
    for file in rb_files {
        if ignored_lib_file(&file) {
            continue;
        }
        let Ok(source) = vfs.read(&file) else { continue };
        let original = String::from_utf8_lossy(&source).into_owned();
        sources.push(RouteHelperSource {
            source,
            original,
            file: file.display().to_string(),
            engine_class: engine_class(&file),
            erb_map: None,
        });
    }
    for (file, engine) in mapped_view_files {
        let Ok(original) = vfs.read_to_string(&file) else { continue };
        let (ruby, erb_map) = engine.compile_fn()(&original);
        sources.push(RouteHelperSource {
            source: ruby.into_bytes(),
            original,
            file: file.display().to_string(),
            engine_class: engine_class(&file),
            erb_map: Some(erb_map),
        });
    }
    for file in jbuilder_files {
        let Ok(source) = vfs.read(&file) else { continue };
        let original = String::from_utf8_lossy(&source).into_owned();
        sources.push(RouteHelperSource {
            source,
            original,
            file: file.display().to_string(),
            engine_class: engine_class(&file),
            erb_map: None,
        });
    }
    sources
}

/// A class-local direct `isolate_namespace Some::Literal` call. Calls through
/// receivers, dynamic arguments, and duplicate declarations are unavailable.
fn literal_isolated_namespace(class: &ruby_prism::ClassNode<'_>) -> Option<String> {
    let body = class.body()?;
    // Not the class body's only statement: the rest is the initializer ledger's to account for.
    let isolates: Vec<ruby_prism::CallNode<'_>> = super::util::flatten_statements(body)
        .iter()
        .filter_map(|statement| statement.as_call_node())
        .filter(|call| super::util::constant_id_str(&call.name()) == "isolate_namespace")
        .collect();
    let [call] = isolates.as_slice() else { return None };
    if call.receiver().is_some() || call.block().is_some() {
        return None;
    }
    let args = call.arguments()?;
    let values: Vec<_> = args.arguments().iter().collect();
    let namespace = (values.len() == 1)
        .then(|| super::util::constant_path_of(&values[0]))
        .flatten()
        .map(|parts| parts.join("::"))?;
    Some(namespace)
}

/// What one engine's lib/ grammar needs beyond the statement at hand.
struct LibGrammar<'a> {
    lib_dir: &'a Path,
    lib_files: &'a HashSet<PathBuf>,
    engine_name: &'a str,
    lock: Option<&'a crate::gems::Lockfile>,
    /// Every class and module the lib/ declares, qualified.
    declared: HashSet<String>,
    /// The constant the file being checked is named for (Zeitwerk's
    /// convention: `lib/active_job/jobs_relation.rb` is `ActiveJob::JobsRelation`).
    owned: Option<String>,
    /// Inside a class whose superclass is a framework class: a literal-argument
    /// call in its body is that framework's class-level DSL.
    framework_body: std::cell::Cell<bool>,
}

impl LibGrammar<'_> {
    /// At or below the engine's owner, or the constant the file is named for.
    fn belongs(&self, scope: &[String]) -> bool {
        engine_library_scope_belongs_to_owner(scope, self.engine_name)
            || self.owned.as_deref().is_some_and(|owned| {
                let name = scope.join("::");
                name == owned || name.strip_prefix(owned).is_some_and(|rest| rest.starts_with("::"))
            })
    }

    /// A namespace module on the way to [`Self::belongs`].
    fn leads(&self, scope: &[String]) -> bool {
        if engine_library_module_scope_is_admitted(scope, self.engine_name) || self.belongs(scope) {
            return true;
        }
        let name = scope.join("::");
        !name.is_empty()
            && self.owned.as_deref().is_some_and(|owned| owned.strip_prefix(&name).is_some_and(|rest| rest.starts_with("::")))
    }

    /// A module whose inclusion runs no hook this check has not read: a
    /// core mixin, `ActiveSupport::Concern`, or one the lib/ declares.
    fn mixin(&self, node: &Node<'_>, scope: &[String]) -> bool {
        let Some(path) = super::util::constant_path_of(node) else { return false };
        let name = path.join("::");
        if matches!(name.as_str(), "Enumerable" | "Comparable" | "ActiveSupport::Concern") {
            return true;
        }
        (0..=scope.len()).rev().any(|depth| {
            let candidate: Vec<String> = scope[..depth].iter().chain(path.iter()).cloned().collect();
            self.declared.contains(&candidate.join("::"))
        })
    }

    /// A superclass whose `inherited` hook is Ruby's or Rails' own, or one
    /// the lib/ declares (whose own hooks this grammar refuses).
    fn superclass(&self, node: &Node<'_>, scope: &[String]) -> bool {
        let Some(path) = super::util::constant_path_of(node) else { return false };
        if self.mixin(node, scope) {
            return true;
        }
        let root = path.first().map(String::as_str).unwrap_or_default();
        let name = path.join("::");
        // Not a railtie, an engine or an application: their class bodies register boot (`initializer`).
        if matches!(name.as_str(), "Rails::Railtie" | "Rails::Engine" | "Rails::Application") {
            return false;
        }
        (path.len() == 1 && (name == "StandardError" || name == "Struct" || (name.ends_with("Error") && name != "Error")))
            || matches!(
                root,
                "ActiveJob" | "ActiveRecord" | "ActiveModel" | "ActiveSupport" | "ActionController" | "ActionView"
                    | "ActionMailer" | "ActionDispatch" | "ActionCable" | "Rails" | "I18n" | "IRB"
            )
    }
}

/// A declaration in a class or module body that defines methods and runs
/// nothing else: `attr_*`, `mattr_*`/`cattr_*`/`thread_mattr_*` (with a
/// literal, a literal-argument constructor or a duration default), a bare
/// visibility change, and `include`/`extend` of a module [`LibGrammar::mixin`]
/// admits.
fn engine_library_macro(grammar: &LibGrammar<'_>, scope: &[String], call: &ruby_prism::CallNode<'_>) -> bool {
    if call.receiver().is_some() || call.block().is_some() {
        return false;
    }
    let name = super::util::constant_id_str(&call.name());
    let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
    let symbols = |args: &[Node<'_>]| !args.is_empty() && args.iter().all(|a| a.as_symbol_node().is_some());
    match &*name {
        "private" | "protected" | "public" | "module_function" => args.is_empty() || symbols(&args),
        "attr_reader" | "attr_writer" | "attr_accessor" => {
            !args.is_empty()
                && args.iter().all(|a| {
                    a.as_symbol_node().is_some()
                        || a.as_splat_node().and_then(|s| s.expression()).is_some_and(|e| super::util::constant_path_of(&e).is_some())
                })
        }
        "include" | "extend" => !args.is_empty() && args.iter().all(|a| grammar.mixin(a, scope)),
        "alias_method" => args.len() == 2 && args.iter().all(|a| a.as_symbol_node().is_some() || a.as_string_node().is_some()),
        "delegate" => {
            let (keywords, names): (Vec<&Node<'_>>, Vec<&Node<'_>>) = args.iter().partition(|a| a.as_keyword_hash_node().is_some());
            !names.is_empty()
                && names.iter().all(|a| a.as_symbol_node().is_some())
                && keywords.iter().all(|k| {
                    k.as_keyword_hash_node().is_some_and(|hash| {
                        hash.elements().iter().all(|e| {
                            e.as_assoc_node().is_some_and(|pair| {
                                matches!(super::util::symbol_value(&pair.key()).as_deref(), Some("to" | "prefix" | "allow_nil" | "private"))
                                    && (engine_library_literal(&pair.value()) || super::util::constant_path_of(&pair.value()).is_some())
                            })
                        })
                    })
                })
        }
        "mattr_accessor" | "mattr_reader" | "mattr_writer" | "cattr_accessor" | "cattr_reader" | "cattr_writer"
        | "thread_mattr_accessor" | "thread_mattr_reader" | "thread_cattr_accessor" | "class_attribute" => {
            let (keywords, names): (Vec<&Node<'_>>, Vec<&Node<'_>>) = args.iter().partition(|a| a.as_keyword_hash_node().is_some());
            names.iter().all(|a| a.as_symbol_node().is_some())
                && !names.is_empty()
                && keywords.iter().all(|k| {
                    k.as_keyword_hash_node().is_some_and(|hash| {
                        hash.elements().iter().all(|element| {
                            element.as_assoc_node().is_some_and(|pair| {
                                matches!(super::util::symbol_value(&pair.key()).as_deref(), Some("default" | "instance_accessor" | "instance_reader" | "instance_writer" | "instance_predicate"))
                                    && engine_library_default(&pair.value())
                            })
                        })
                    })
                })
        }
        _ => false,
    }
}

/// A value computed at load with no effect beyond the object: a literal, a
/// constant's `new` of literal arguments, or a duration (`1.minute`).
fn engine_library_default(node: &Node<'_>) -> bool {
    let literal = |n: &Node<'_>| {
        n.as_string_node().is_some()
            || n.as_symbol_node().is_some()
            || n.as_integer_node().is_some()
            || n.as_float_node().is_some()
            || n.as_true_node().is_some()
            || n.as_false_node().is_some()
            || n.as_nil_node().is_some()
    };
    if literal(node) {
        return true;
    }
    let Some(call) = node.as_call_node() else { return false };
    if call.block().is_some() {
        return false;
    }
    let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
    let name = super::util::constant_id_str(&call.name());
    match call.receiver() {
        Some(r) if &*name == "new" => super::util::constant_path_of(&r).is_some() && args.iter().all(|a| literal(a)),
        Some(r) => {
            r.as_integer_node().is_some()
                && args.is_empty()
                && matches!(&*name, "second" | "seconds" | "minute" | "minutes" | "hour" | "hours" | "day" | "days")
        }
        None => false,
    }
}

/// A literal, or an Array or Hash of them (`%i[pending failed]`,
/// `{ pending: :ready }`): a value that runs nothing.
fn engine_library_literal(node: &Node<'_>) -> bool {
    if let Some(array) = node.as_array_node() {
        return array.elements().iter().all(|e| engine_library_literal(&e));
    }
    if let Some(hash) = node.as_hash_node() {
        return hash.elements().iter().all(|e| {
            e.as_assoc_node().is_some_and(|pair| engine_library_literal(&pair.key()) && engine_library_literal(&pair.value()))
        });
    }
    node.as_string_node().is_some()
        || node.as_symbol_node().is_some()
        || node.as_integer_node().is_some()
        || node.as_float_node().is_some()
        || node.as_true_node().is_some()
        || node.as_false_node().is_some()
        || node.as_nil_node().is_some()
}

/// `Name = Struct.new(:a, :b, keyword_init: true) do … end`: a class built
/// from literal member names, whose block is a class body this grammar
/// reads like any other.
fn engine_library_struct<V: Vfs + ?Sized>(
    vfs: &V,
    file: &Path,
    grammar: &LibGrammar<'_>,
    scope: &mut Vec<String>,
    node: &Node<'_>,
) -> bool {
    let Some(call) = node.as_call_node() else { return false };
    if super::util::constant_id_str(&call.name()) != "new"
        || call.receiver().and_then(|r| super::util::constant_path_of(&r)).is_none_or(|p| p != ["Struct"])
    {
        return false;
    }
    let members = call.arguments().is_some_and(|a| {
        a.arguments().iter().all(|arg| {
            arg.as_symbol_node().is_some()
                || arg.as_keyword_hash_node().is_some_and(|hash| {
                    hash.elements().iter().all(|e| {
                        e.as_assoc_node().is_some_and(|pair| {
                            super::util::symbol_value(&pair.key()).as_deref() == Some("keyword_init")
                                && (pair.value().as_true_node().is_some() || pair.value().as_false_node().is_some())
                        })
                    })
                })
        })
    });
    let body = call.block().and_then(|b| b.as_block_node()).and_then(|b| b.body());
    members
        && body.is_none_or(|body| {
            super::util::flatten_statements(body)
                .iter()
                .all(|inner| plain_engine_library_statement(vfs, file, grammar, scope, inner, false, &mut Vec::new()))
        })
}

/// `Const::LIST.each do |status| define_method … end`: a loop over a
/// constant this lib/ declares, or a literal list, whose block only
/// defines methods.
fn engine_library_define_loop(grammar: &LibGrammar<'_>, scope: &[String], call: &ruby_prism::CallNode<'_>) -> bool {
    if super::util::constant_id_str(&call.name()) != "each" || call.arguments().is_some() {
        return false;
    }
    let over = call.receiver().is_some_and(|r| {
        engine_library_literal(&r)
            || super::util::constant_path_of(&r).is_some_and(|path| {
                let owner: Vec<String> = path[..path.len().saturating_sub(1)].to_vec();
                // A bare name is the lexical scope's own constant (`STATUSES` in the class that sets it).
                owner.is_empty() || (0..=scope.len()).rev().any(|depth| {
                    let candidate: Vec<String> = scope[..depth].iter().chain(owner.iter()).cloned().collect();
                    grammar.declared.contains(&candidate.join("::"))
                })
            })
    });
    let body = call.block().and_then(|b| b.as_block_node()).and_then(|b| b.body());
    over && body.is_some_and(|body| {
        super::util::flatten_statements(body).iter().all(|inner| {
            inner.as_call_node().is_some_and(|c| {
                c.receiver().is_none() && super::util::constant_id_str(&c.name()) == "define_method" && c.block().is_some()
            })
        })
    })
}

/// The first statement of the engine's lib/ that [`plain_engine_library_statement`]
/// does not admit, as `` `head` (path:line) ``; None when every one is.
fn first_unplain_library_statement<V: Vfs + ?Sized>(
    vfs: &V,
    engine_dir: &Path,
    engine_name: &str,
    lock: Option<&crate::gems::Lockfile>,
) -> Option<String> {
    let lib_dir = engine_dir.join("lib");
    let Ok(files) = read_rb_files(vfs, &lib_dir) else { return Some("an unreadable lib/".to_string()) };
    let lib_files: HashSet<PathBuf> = files.iter().cloned().collect();
    let mut declared = HashSet::default();
    for file in &files {
        let Ok(source) = vfs.read(file) else { continue };
        let parsed = super::prism::parse_silent(&source);
        for (scope, class) in super::util::find_all_classes_with_scope(&parsed.node()) {
            declared.insert(scope.into_iter().chain(super::util::class_name_path(&class).unwrap_or_default()).collect::<Vec<_>>().join("::"));
        }
        for (scope, module) in super::util::find_all_modules_with_scope(&parsed.node()) {
            declared.insert(scope.into_iter().chain(super::util::module_name_path(&module).unwrap_or_default()).collect::<Vec<_>>().join("::"));
        }
    }
    let mut grammar = LibGrammar {
        lib_dir: &lib_dir,
        lib_files: &lib_files,
        engine_name,
        lock,
        declared,
        owned: None,
        framework_body: std::cell::Cell::new(false),
    };
    #[allow(clippy::too_many_arguments)]
    fn rejected<V: Vfs + ?Sized>(
        vfs: &V,
        file: &Path,
        grammar: &LibGrammar<'_>,
        scope: &mut Vec<String>,
        statement: &Node<'_>,
        top_level: bool,
        loaders: &mut Vec<String>,
    ) -> Option<usize> {
        if plain_engine_library_statement(vfs, file, grammar, scope, statement, top_level, loaders) {
            return None;
        }
        let here = statement.location().start_offset();
        let (name, body) = if let Some(module) = statement.as_module_node() {
            (super::util::module_name_path(&module), module.body())
        } else if let Some(class) = statement.as_class_node() {
            let mut qualified = scope.clone();
            qualified.extend(super::util::class_name_path(&class).unwrap_or_default());
            if qualified.join("::") == grammar.engine_name {
                return Some(here);
            }
            (super::util::class_name_path(&class), class.body())
        } else {
            return Some(here);
        };
        let Some(name) = name else { return Some(here) };
        let depth = scope.len();
        scope.extend(name);
        let inner = body.and_then(|b| {
            super::util::flatten_statements(b).iter().find_map(|s| rejected(vfs, file, grammar, scope, s, false, &mut Vec::new()))
        });
        scope.truncate(depth);
        Some(inner.unwrap_or(here))
    }
    let unloaded = never_loaded(vfs, &lib_dir, &files);
    for file in &files {
        let relative = file.strip_prefix(engine_dir).unwrap_or(file).display().to_string();
        if path_has_symlink_component(vfs, &lib_dir, file) {
            return Some(format!("a linked file ({relative})"));
        }
        if unloaded.contains(file) {
            continue;
        }
        let Ok(source) = vfs.read(file) else { return Some(format!("an unreadable file ({relative})")) };
        let parsed = super::prism::parse_silent(&source);
        if parsed.errors().next().is_some() {
            return Some(format!("a file that does not parse ({relative})"));
        }
        let Some(program) = parsed.node().as_program_node() else { continue };
        grammar.owned = file
            .strip_prefix(&lib_dir)
            .ok()
            .and_then(|r| r.to_str())
            .and_then(|r| r.strip_suffix(".rb"))
            .map(crate::naming::camelize_path);
        let mut scope = Vec::new();
        let mut loaders = Vec::new();
        for statement in program.statements().body().iter() {
            if let Some(at) = rejected(vfs, file, &grammar, &mut scope, &statement, true, &mut loaders) {
                let line = source[..at.min(source.len())].iter().filter(|b| **b == b'\n').count() + 1;
                let text = String::from_utf8_lossy(&source[at.min(source.len())..]);
                let head: String = text.lines().next().unwrap_or("").trim().chars().take(60).collect();
                return Some(format!("`{head}` ({relative}:{line})"));
            }
        }
    }
    None
}

/// The lib/ files Ruby never loads: under a Zeitwerk loader's ignore, and
/// required by no lib/ file outside a branch boot does not take
/// (`engine_config::dead_spans`), as mission_control-jobs requires
/// `resque/thread_safe_redis` only for an app on Resque.
fn never_loaded<V: Vfs + ?Sized>(vfs: &V, lib_dir: &Path, files: &[PathBuf]) -> HashSet<PathBuf> {
    let ignored = super::source_gems::zeitwerk_ignored(vfs, lib_dir);
    if ignored.is_empty() {
        return HashSet::default();
    }
    let dead = super::engine_config::dead_spans();
    let live: Vec<String> = files
        .iter()
        .filter_map(|file| {
            let mut text = vfs.read(file).ok()?;
            let path = file.display().to_string();
            for (_, start, end) in dead.iter().filter(|(p, ..)| *p == path) {
                let end = (*end as usize).min(text.len());
                for b in &mut text[(*start as usize).min(end)..end] {
                    *b = b' ';
                }
            }
            Some(String::from_utf8_lossy(&text).into_owned())
        })
        .collect();
    files
        .iter()
        .filter(|file| ignored.iter().any(|i| file.starts_with(i)))
        .filter(|file| {
            let feature = file.strip_prefix(lib_dir).ok().and_then(|r| r.to_str()).and_then(|r| r.strip_suffix(".rb")).unwrap_or_default();
            let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
            !live.iter().any(|text| {
                [format!("\"{feature}\""), format!("\"{feature}.rb\""), format!("{stem}\""), format!("{stem}.rb\"")]
                    .iter()
                    .any(|spelling| text.contains(spelling.as_str()))
            })
        })
        .cloned()
        .collect()
}

/// Admit one statement from the engine library's narrow load-time grammar.
/// Namespace modules may lead to the engine owner or to the constant the
/// file is named for; executable definitions, constants, and the Engine
/// declaration itself are checked at their exact namespace. Unknown AST
/// shapes fail closed so boot effects are not skipped.
fn plain_engine_library_statement<V: Vfs + ?Sized>(
    vfs: &V,
    file: &Path,
    grammar: &LibGrammar<'_>,
    scope: &mut Vec<String>,
    statement: &Node<'_>,
    top_level: bool,
    loaders: &mut Vec<String>,
) -> bool {
    let engine_name = grammar.engine_name;
    if let Some(module) = statement.as_module_node() {
        if module.constant_path().as_constant_path_node()
            .is_some_and(|path| super::util::constant_path_is_rooted(&path))
        {
            return false;
        }
        let Some(name) = super::util::module_name_path(&module) else { return false };
        let old_len = scope.len();
        scope.extend(name);
        // A nested engine can be declared under a chain of namespace
        // modules (for example `Catalog::Admin::Engine`). Admit only the
        // exact ancestor modules needed to reach its owner; executable
        // declarations inside those ancestors remain rejected below.
        let valid = grammar.leads(scope)
            && module.body().is_none_or(|body| {
                super::util::flatten_statements(body).iter().all(|inner| {
                    plain_engine_library_statement(vfs, file, grammar, scope, inner, false, &mut Vec::new())
                })
            });
        scope.truncate(old_len);
        return valid;
    }
    if let Some(class) = statement.as_class_node() {
        if class.constant_path().as_constant_path_node()
            .is_some_and(|path| super::util::constant_path_is_rooted(&path))
        {
            return false;
        }
        let Some(name) = super::util::class_name_path(&class) else { return false };
        let mut qualified = scope.clone();
        qualified.extend(name.iter().cloned());
        if qualified.join("::") == engine_name {
            let is_rails_engine = class.superclass().is_some_and(|parent| {
                super::util::constant_path_of(&parent)
                    .is_some_and(|parts| parts.len() == 2 && parts[0] == "Rails" && parts[1] == "Engine")
            });
            let expected_namespace = engine_name.strip_suffix("::Engine");
            return is_rails_engine
                && expected_namespace.is_some_and(|expected| {
                    literal_isolated_namespace(&class).as_deref() == Some(expected)
                });
        }
        if !grammar.belongs(&qualified) {
            return false;
        }
        // A superclass can run its `inherited` hook as this class is loaded:
        // only Ruby's, Rails', or one this lib/ declares (whose own hooks are refused below).
        if class.superclass().is_some_and(|parent| !grammar.superclass(&parent, scope)) {
            return false;
        }
        let framework = class.superclass().is_some_and(|parent| !grammar.mixin(&parent, scope));
        let was = grammar.framework_body.replace(framework);
        let old_len = scope.len();
        scope.extend(name);
        let valid = class.body().is_none_or(|body| {
            super::util::flatten_statements(body).iter().all(|inner| {
                plain_engine_library_statement(vfs, file, grammar, scope, inner, false, &mut Vec::new())
            })
        });
        scope.truncate(old_len);
        grammar.framework_body.set(was);
        return valid;
    }
    if statement.as_alias_method_node().is_some() {
        return !top_level && grammar.belongs(scope);
    }
    if let Some(def) = statement.as_def_node() {
        if top_level || !grammar.belongs(scope) {
            return false;
        }
        if def.receiver().is_none() {
            return true;
        }
        // Ordinary singleton helpers are safe declarations, but the Ruby
        // loading callbacks can run while later engine classes are defined.
        let method = super::util::constant_id_str(&def.name());
        return def.receiver().is_some_and(|receiver| receiver.as_self_node().is_some())
            && !engine_library_load_hook(method);
    }
    if let Some(write) = statement.as_constant_write_node() {
        if !grammar.belongs(scope) {
            return false;
        }
        let value = write.value();
        return value.as_string_node().is_some()
            || value.as_symbol_node().is_some()
            || value.as_integer_node().is_some()
            || value.as_float_node().is_some()
            || value.as_true_node().is_some()
            || value.as_false_node().is_some()
            || value.as_nil_node().is_some()
            || engine_library_literal(&value)
            || engine_library_struct(vfs, file, grammar, scope, &value);
    }
    if let Some(write) = statement.as_constant_path_write_node() {
        let mut target = scope.clone();
        target.extend(super::util::constant_path_of(&write.target().as_node()).unwrap_or_default());
        return top_level && grammar.belongs(&target) && engine_library_struct(vfs, file, grammar, &mut target.clone(), &write.value());
    }
    if let Some(call) = statement.as_call_node() {
        if !top_level && grammar.belongs(scope) {
            if engine_library_macro(grammar, scope, &call) {
                return true;
            }
            // ActiveSupport::Concern: what `included` runs in the includer and what `class_methods` defines, each read as a body here.
            let name = super::util::constant_id_str(&call.name());
            if call.receiver().is_none() && call.arguments().is_none() && matches!(name, "included" | "class_methods") {
                let body = call.block().and_then(|b| b.as_block_node()).and_then(|b| b.body());
                return body.is_none_or(|body| {
                    super::util::flatten_statements(body)
                        .iter()
                        .all(|inner| plain_engine_library_statement(vfs, file, grammar, scope, inner, false, &mut Vec::new()))
                });
            }
            if engine_library_define_loop(grammar, scope, &call) {
                return true;
            }
            // A framework superclass's class-level DSL (`category "Jobs"`): literal arguments, no block.
            let literal_args = call.arguments().is_some_and(|a| a.arguments().iter().all(|arg| engine_library_literal(&arg)));
            // Not a Kernel call: these load or run code this check never reads.
            let kernel = matches!(
                name,
                "require" | "require_relative" | "load" | "autoload" | "eval" | "instance_eval" | "class_eval" | "module_eval"
                    | "system" | "exec" | "spawn" | "`" | "fork" | "exit" | "exit!" | "abort" | "at_exit" | "trap" | "send"
                    | "public_send" | "__send__"
            );
            if grammar.framework_body.get() && call.receiver().is_none() && call.block().is_none() && literal_args && !kernel {
                return true;
            }
        }
    }
    if top_level {
        // The loader's setup: the tree loads the files under its roots itself (`file_program`).
        if super::file_program::is_zeitwerk(statement, loaders) {
            return true;
        }
        if let Some(call) = statement.as_call_node() {
            return engine_library_require_is_admitted(vfs, grammar, file, &call);
        }
    }
    false
}

/// Return whether methods, constants, or ordinary classes are scoped at the
/// engine's owning namespace or below it.
fn engine_library_scope_belongs_to_owner(scope: &[String], engine_name: &str) -> bool {
    let Some(owner) = engine_name.strip_suffix("::Engine") else { return false };
    let name = scope.join("::");
    name == owner || name.strip_prefix(owner).is_some_and(|suffix| suffix.starts_with("::"))
}

/// Namespace wrappers may also occupy a strict ancestor on the path to the
/// engine owner; their bodies are still checked statement by statement.
fn engine_library_module_scope_is_admitted(scope: &[String], engine_name: &str) -> bool {
    if engine_library_scope_belongs_to_owner(scope, engine_name) {
        return true;
    }
    let Some(owner) = engine_name.strip_suffix("::Engine") else { return false };
    let name = scope.join("::");
    !name.is_empty() && owner.strip_prefix(&name).is_some_and(|suffix| suffix.starts_with("::"))
}

/// Ruby callbacks that can run while classes or modules are loaded or changed.
/// Their definitions are excluded because the mount slice does not execute or
/// model callback effects.
fn engine_library_load_hook(method: &str) -> bool {
    matches!(
        method,
        "inherited"
            | "included"
            | "extended"
            | "prepended"
            | "append_features"
            | "prepend_features"
            | "extend_object"
            | "method_added"
            | "method_removed"
            | "method_undefined"
            | "singleton_method_added"
            | "singleton_method_removed"
            | "singleton_method_undefined"
            | "const_added"
            | "const_missing"
    )
}

/// Admit only literal requires whose resolved file is among the checked Ruby
/// files under this engine's `lib/`, plus the Rails engine bootstrap require.
fn engine_library_require_is_admitted<V: Vfs + ?Sized>(
    vfs: &V,
    grammar: &LibGrammar<'_>,
    file: &Path,
    call: &ruby_prism::CallNode<'_>,
) -> bool {
    if call.receiver().is_some() || call.block().is_some() {
        return false;
    }
    let method = super::util::constant_id_str(&call.name());
    let require_relative = match method {
        "require" => false,
        "require_relative" => true,
        _ => return false,
    };
    let Some(arguments) = call.arguments() else { return false };
    let arguments: Vec<_> = arguments.arguments().iter().collect();
    let Some(request) = (arguments.len() == 1)
        .then(|| super::util::string_value(&arguments[0]))
        .flatten()
    else {
        return false;
    };
    if !require_relative && matches!(request.as_str(), "rails/engine" | "rails/engine.rb") {
        return true;
    }
    let lib_dir = grammar.lib_dir;
    let base = if require_relative {
        let Some(parent) = file.parent() else { return false };
        parent
    } else {
        lib_dir
    };
    let in_lib = normalize_engine_library_require(lib_dir, base, &request).is_some_and(|mut target| {
        if target.extension().is_none() {
            target.set_extension("rb");
        }
        grammar.lib_files.contains(&target) && !path_has_symlink_component(vfs, lib_dir, &target) && vfs.exists(&target)
    });
    // Not this lib/'s file: Bundler or Rails loads that one anyway, and what it does at load is its own gem's boot.
    in_lib || (!require_relative && !grammar.lib_files.iter().any(|f| f.ends_with(format!("{request}.rb"))) && external_feature(&request, grammar.lock))
}

/// A feature of a gem the lockfile resolves (by its name, or its dashed
/// path), of Rails' own frameworks, or of Ruby's standard library.
fn external_feature(request: &str, lock: Option<&crate::gems::Lockfile>) -> bool {
    let root = request.split('/').next().unwrap_or(request);
    const FRAMEWORKS: &[&str] = &[
        "active_job", "active_record", "active_model", "active_support", "active_storage", "action_controller",
        "action_view", "action_mailer", "action_dispatch", "action_cable", "action_text", "action_mailbox", "rails",
    ];
    const STDLIB: &[&str] = &["irb", "set", "json", "securerandom", "digest", "time", "date", "uri", "erb", "logger", "forwardable", "singleton"];
    FRAMEWORKS.contains(&root)
        || STDLIB.contains(&root)
        || lock.is_some_and(|lock| {
            [root.to_string(), request.replace('/', "-"), root.replace('_', "")]
                .iter()
                .any(|name| lock.version_of(name).is_some())
        })
}

/// Normalize a literal require path while keeping every intermediate step
/// inside `lib/`, preventing an escape through an unchecked path or symlink
/// before a later `..` returns to an in-tree destination.
fn normalize_engine_library_require(
    lib_dir: &Path,
    base: &Path,
    request: &str,
) -> Option<PathBuf> {
    let request = Path::new(request);
    if request.is_absolute() {
        return None;
    }
    let mut normalized = base.to_path_buf();
    if !normalized.starts_with(lib_dir) {
        return None;
    }
    for component in request.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => normalized.push(part),
            Component::ParentDir => {
                // Keep every intermediate path inside the checked tree.
                // A lexical detour above lib/ could traverse an unchecked
                // symlink and then return to a path that starts with lib/.
                if normalized == lib_dir || !normalized.pop() {
                    return None;
                }
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
        if !normalized.starts_with(lib_dir) {
            return None;
        }
    }
    Some(normalized)
}

/// `<pkg>/app` for every Packwerk package that has an `app/`
/// directory. Nothing without a `packwerk.yml` or `packs.yml` at the
/// root.
fn packwerk_app_roots<V: Vfs + ?Sized>(vfs: &V, dir: &Path, roots: &mut Vec<PathBuf>) {
    let has_packwerk = vfs.exists(&dir.join("packwerk.yml")) || vfs.exists(&dir.join("packs.yml"));
    if !has_packwerk {
        return;
    }
    let package_paths = vfs
        .read(&dir.join("packwerk.yml"))
        .ok()
        .and_then(|bytes| parse_package_paths(&bytes));

    let mut package_dirs: Vec<PathBuf> = Vec::new();
    match package_paths {
        Some(globs) => {
            for glob in globs {
                expand_package_glob(vfs, dir, &glob, &mut package_dirs);
            }
        }
        // No `package_paths:` key (absent, or commented out — the
        // common case): Packwerk's own default, `**/` — every
        // directory, any depth, that carries a `package.yml`.
        None => default_package_scan(vfs, dir, &mut package_dirs),
    }
    package_dirs.sort();
    package_dirs.dedup();

    for pkg in package_dirs {
        let rel = pkg.strip_prefix(dir).unwrap_or(&pkg);
        // The root's own `package.yml` names the root package, whose
        // app root is already `app` above — not a second root.
        if rel.as_os_str().is_empty() {
            continue;
        }
        let app_dir = pkg.join("app");
        if vfs.is_dir(&app_dir) {
            roots.push(rel.join("app"));
        }
    }
}

/// `package_paths:` from a `packwerk.yml`'s bytes, as the raw glob
/// strings (Packwerk accepts either a single string or a list).
/// `None` when the key is absent (including commented out — YAML
/// never sees it) or the file doesn't parse as YAML; both cases fall
/// back to Packwerk's own default in [`app_roots`].
fn parse_package_paths(bytes: &[u8]) -> Option<Vec<String>> {
    #[derive(serde::Deserialize)]
    struct PackwerkYml {
        #[serde(default)]
        package_paths: Option<PackagePathsValue>,
    }
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum PackagePathsValue {
        One(String),
        Many(Vec<String>),
    }
    let text = String::from_utf8_lossy(bytes);
    let parsed: PackwerkYml = serde_yaml_ng::from_str(&text).ok()?;
    match parsed.package_paths? {
        PackagePathsValue::One(s) => Some(vec![s]),
        PackagePathsValue::Many(v) => Some(v),
    }
}

/// Directories under `dir` matching a `package_paths:` glob that
/// actually carry a `package.yml` — the candidates for
/// [`app_roots`]. Supports comma-separated brace alternatives, `*`
/// (one directory level), and `**` (any depth, capped at 4 levels
/// beyond the match point); a trailing `/` is insignificant.
fn expand_package_glob<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    glob: &str,
    out: &mut Vec<PathBuf>,
) {
    if let Some(open) = glob.find('{') {
        if let Some(close) = glob[open + 1..].find('}').map(|offset| open + 1 + offset) {
            for alternative in glob[open + 1..close].split(',') {
                let expanded = format!("{}{}{}", &glob[..open], alternative, &glob[close + 1..]);
                expand_package_glob(vfs, dir, &expanded, out);
            }
            return;
        }
    }

    let segments: Vec<&str> = glob.split('/').filter(|s| !s.is_empty()).collect();
    let mut candidates = Vec::new();
    expand_glob_segments(vfs, dir, &segments, 4, &mut candidates);
    for candidate in candidates {
        if vfs.exists(&candidate.join("package.yml")) {
            out.push(candidate);
        }
    }
}

fn expand_glob_segments<V: Vfs + ?Sized>(
    vfs: &V,
    base: &Path,
    segments: &[&str],
    depth_budget: usize,
    out: &mut Vec<PathBuf>,
) {
    let Some((seg, rest)) = segments.split_first() else {
        out.push(base.to_path_buf());
        return;
    };
    match *seg {
        "**" => {
            // Zero levels consumed by `**`, then the rest of the
            // pattern against `base` itself…
            expand_glob_segments(vfs, base, rest, depth_budget, out);
            // …or one more level consumed, `**` still pending against
            // each subdirectory, capped so a pathological tree can't
            // make this unbounded.
            if depth_budget == 0 {
                return;
            }
            if let Ok(entries) = vfs.read_dir(base) {
                for entry in entries {
                    if vfs.is_dir(&entry) {
                        expand_glob_segments(vfs, &entry, segments, depth_budget - 1, out);
                    }
                }
            }
        }
        "*" => {
            if let Ok(entries) = vfs.read_dir(base) {
                for entry in entries {
                    if vfs.is_dir(&entry) {
                        expand_glob_segments(vfs, &entry, rest, depth_budget, out);
                    }
                }
            }
        }
        literal => {
            let next = base.join(literal);
            if vfs.is_dir(&next) {
                expand_glob_segments(vfs, &next, rest, depth_budget, out);
            }
        }
    }
}

/// Packwerk's own default `package_paths` (`**/`, any directory at any
/// depth) when the app declares none: directories carrying a
/// `package.yml`, found by walking down from `dir`, at most 3 levels
/// deep, skipping directories that are never a Packwerk package tree
/// (VCS/dependency/build noise, test trees, and `app` itself — a
/// package never nests a `package.yml` under the layer this scan
/// exists to find roots for).
fn default_package_scan<V: Vfs + ?Sized>(vfs: &V, dir: &Path, out: &mut Vec<PathBuf>) {
    const SKIP: &[&str] = &[
        ".git", "node_modules", "vendor", "tmp", "log", "public", "storage", "spec", "test",
        "db", "config", "app",
    ];
    const MAX_DEPTH: usize = 3;

    fn scan<V: Vfs + ?Sized>(vfs: &V, current: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        let Ok(entries) = vfs.read_dir(current) else { return };
        for entry in entries {
            if !vfs.is_dir(&entry) {
                continue;
            }
            let Some(name) = entry.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if SKIP.contains(&name) {
                continue;
            }
            if vfs.exists(&entry.join("package.yml")) {
                out.push(entry.clone());
            }
            if depth < MAX_DEPTH {
                scan(vfs, &entry, depth + 1, out);
            }
        }
    }
    scan(vfs, dir, 1, out);
}

/// Roots an app adds to `config.autoload_paths`, `config.eager_load_paths`
/// or `config.autoload_once_paths` in `config/application.rb`, as paths
/// relative to the app root:
/// `config.eager_load_paths << Rails.root.join("extras")` → `extras`,
/// `config.autoload_paths += %w[app/lib]` → `app/lib`,
/// `config.autoload_once_paths << "#{root}/lib/shared"` → `lib/shared`.
///
/// Line-scanned rather than parsed, like the `autoload_lib` and
/// `time_zone` readers next to it: the file is railtie soup ingest does
/// not model, and the generator ships the `<<` form commented out, so
/// comment lines have to stay unmatched.
pub(super) fn extract_autoload_path_roots(source: &[u8]) -> Vec<String> {
    let source = String::from_utf8_lossy(source);
    let mut roots = Vec::new();
    for line in source.lines() {
        let t = line.trim_start();
        if t.starts_with('#') {
            continue;
        }
        if !AUTOLOAD_PATH_SETTINGS.iter().any(|setting| t.contains(setting)) {
            continue;
        }
        // `Rails.root.join("a", "b")` — the segments, joined.
        if let Some(rest) = t.split_once("Rails.root.join(").map(|(_, r)| r) {
            let Some(end) = rest.find(')') else { continue };
            let segments: Vec<&str> = rest[..end]
                .split(',')
                .filter_map(|seg| seg.trim().strip_prefix('"')?.strip_suffix('"'))
                .collect();
            if !segments.is_empty() {
                roots.push(segments.join("/"));
                continue;
            }
        }
        // `%w[app/lib extras]` / `"extras"` — plain relative strings.
        if let Some((_, rest)) = t.split_once("%w") {
            let mut chars = rest.chars();
            let close = match chars.next() {
                Some('[') => ']',
                Some('(') => ')',
                Some('{') => '}',
                _ => continue,
            };
            let inner = &rest[1..];
            let Some(end) = inner.find(close) else { continue };
            roots.extend(inner[..end].split_whitespace().map(str::to_string));
            continue;
        }
        if let Some((_, rest)) = t.split_once('"') {
            if let Some((value, _)) = rest.split_once('"') {
                if let Some(root) = app_relative_path(value) {
                    roots.push(root.to_string());
                }
            }
        }
    }
    roots
}

/// The constants a route file's `constraints` and helpers can name: those
/// its own top level defines and those the app's other inputs do.
fn route_file_constants<'a>(
    texts: impl Iterator<Item = &'a Vec<u8>>,
    route_inputs: &super::model::EnumConstants,
    path: &str,
) -> super::model::ClassConsts {
    let mut route_consts = super::model::ClassConsts::default();
    for text in texts {
        let parsed = ruby_prism::parse(text);
        route_consts.import(&[parsed.node()], route_inputs, &[]);
        // Not only other files' constants: a route file may define the one its own `constraints` names (lobsters' DOMAINS_IDENTIFIER)
        let top: Vec<ruby_prism::Node<'_>> = parsed
            .node()
            .as_program_node()
            .map(|program| program.statements().body().iter().collect())
            .unwrap_or_default();
        route_consts.merge(super::model::ClassConsts::collect(&top, path));
    }
    route_consts
}

/// The route files `config/application.rb` adds to
/// `config.paths["config/routes.rb"]`, as patterns relative to the app
/// root: `.unshift(…)` ahead of config/routes.rb, `.concat(…)` / `<<` /
/// `.push(…)` after it. An operand is a quoted path, `Rails.root.join("a",
/// "b")`, `"#{Rails.root}/a"`, `Dir[…]` / `Dir.glob(…)` of one, or an Array of
/// them. Only a statement the class body runs unconditionally counts (one
/// under an `if`, a `case`, a method or a loop may not run); one with an
/// operand of any other shape is left out whole.
#[derive(Default)]
pub(super) struct ConfiguredRoutePaths {
    pub(super) prepend: Vec<String>,
    pub(super) append: Vec<String>,
}

pub(super) fn configured_route_paths(source: &[u8]) -> ConfiguredRoutePaths {
    fn statements<'a>(node: ruby_prism::Node<'a>, out: &mut Vec<ruby_prism::Node<'a>>) {
        if let Some(stmts) = node.as_statements_node() {
            for s in stmts.body().iter() {
                statements(s, out);
            }
        } else if let Some(program) = node.as_program_node() {
            statements(program.statements().as_node(), out);
        } else if let Some(class) = node.as_class_node() {
            if let Some(body) = class.body() {
                statements(body, out);
            }
        } else if let Some(module) = node.as_module_node() {
            if let Some(body) = module.body() {
                statements(body, out);
            }
        } else if let Some(body) = node
            .as_call_node()
            .filter(|call| call.name().as_slice() == b"configure")
            .and_then(|call| call.block())
            .and_then(|b| b.as_block_node())
            .and_then(|block| block.body())
        {
            statements(body, out);
        } else if node.as_call_node().is_some() {
            out.push(node);
        }
    }
    fn routes_path(node: &ruby_prism::Node<'_>) -> bool {
        let Some(index) = node.as_call_node() else { return false };
        if index.name().as_slice() != b"[]" {
            return false;
        }
        let key = index.arguments().map(|a| a.arguments().iter().collect::<Vec<_>>()).unwrap_or_default();
        let [key] = key.as_slice() else { return false };
        key.as_string_node().is_some_and(|s| s.unescaped() == b"config/routes.rb")
            && index.receiver().and_then(|r| r.as_call_node()).is_some_and(|paths| {
                paths.name().as_slice() == b"paths"
                    && paths.receiver().and_then(|r| r.as_call_node()).is_some_and(|c| c.name().as_slice() == b"config" && c.receiver().is_none())
            })
    }
    fn string(node: &ruby_prism::Node<'_>) -> Option<String> {
        node.as_string_node().map(|s| String::from_utf8_lossy(s.unescaped()).into_owned())
    }
    fn operand(node: &ruby_prism::Node<'_>, out: &mut Vec<String>) -> Option<()> {
        if let Some(array) = node.as_array_node() {
            for element in array.elements().iter() {
                operand(&element, out)?;
            }
            return Some(());
        }
        if let Some(text) = string(node) {
            out.push(app_relative_path(&text)?.to_string());
            return Some(());
        }
        if let Some(interp) = node.as_interpolated_string_node() {
            let loc = interp.location();
            let text = String::from_utf8_lossy(loc.as_slice());
            let inner = text.strip_prefix('"')?.strip_suffix('"')?;
            let inner = inner.replace("#{Rails.root}", "#{root}");
            out.push(app_relative_path(&inner)?.to_string());
            return Some(());
        }
        let call = node.as_call_node()?;
        let args: Vec<ruby_prism::Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        let receiver_const = |name: &[u8]| call.receiver().and_then(|r| r.as_constant_read_node()).is_some_and(|c| c.name().as_slice() == name);
        match call.name().as_slice() {
            b"join" if call.receiver().and_then(|r| r.as_call_node()).is_some_and(|root| {
                root.name().as_slice() == b"root" && root.receiver().and_then(|r| r.as_constant_read_node()).is_some_and(|c| c.name().as_slice() == b"Rails")
            }) => {
                let parts: Option<Vec<String>> = args.iter().map(string).collect();
                let parts = parts?;
                (!parts.is_empty()).then_some(())?;
                out.push(parts.join("/"));
                Some(())
            }
            b"[]" | b"glob" if receiver_const(b"Dir") => {
                let [only] = args.as_slice() else { return None };
                operand(only, out)
            }
            _ => None,
        }
    }
    let parsed = ruby_prism::parse(source);
    let mut stmts = Vec::new();
    statements(parsed.node(), &mut stmts);
    let mut paths = ConfiguredRoutePaths::default();
    for stmt in stmts {
        let Some(call) = stmt.as_call_node() else { continue };
        if !call.receiver().is_some_and(|r| routes_path(&r)) {
            continue;
        }
        let args: Vec<ruby_prism::Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        let mut found = Vec::new();
        if args.iter().try_for_each(|arg| operand(arg, &mut found)).is_none() {
            continue;
        }
        match call.name().as_slice() {
            b"concat" | b"push" | b"<<" | b"append" => paths.append.extend(found),
            // `unshift(a, b)` puts both ahead of what is there, in their order; a later `unshift` goes ahead of an earlier one.
            b"unshift" | b"prepend" => paths.prepend.splice(0..0, found).for_each(drop),
            _ => {}
        }
    }
    paths
}

/// The `.rb` files a route pattern names, in `Dir[]`'s order: each
/// directory's entries by name, a subdirectory walked where its name
/// sorts (`admin/x.rb` before `admin.rb`), which is how `read_rb_files`
/// sorts its paths.
fn resolve_route_glob<V: Vfs + ?Sized>(vfs: &V, dir: &Path, pattern: &str) -> IngestResult<Vec<PathBuf>> {
    let segments: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let fixed: Vec<&str> = segments.iter().take_while(|s| !s.contains('*')).copied().collect();
    let root = if pattern.starts_with('/') { PathBuf::from("/") } else { dir.to_path_buf() };
    let base = fixed.iter().fold(root, |path, seg| path.join(seg));
    if fixed.len() == segments.len() {
        return Ok(if vfs.exists(&base) && !vfs.is_dir(&base) { vec![base] } else { Vec::new() });
    }
    if !vfs.is_dir(&base) {
        return Ok(Vec::new());
    }
    let rest = &segments[fixed.len()..];
    Ok(read_rb_files(vfs, &base)?
        .into_iter()
        .filter(|file| {
            let rel: Vec<String> = file
                .strip_prefix(&base)
                .map(|p| p.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect())
                .unwrap_or_default();
            // `**` does not descend into a linked directory (`Dir["x/**/*.rb"]`), though a pattern naming it does.
            let linked: Vec<bool> = (0..rel.len())
                .map(|i| i + 1 < rel.len() && vfs.is_symlink(&rel[..=i].iter().fold(base.clone(), |p, c| p.join(c))))
                .collect();
            glob_segments_match(rest, &rel.iter().map(String::as_str).collect::<Vec<_>>(), &linked)
        })
        .collect())
}

/// `**` spans any number of directories; `*` matches within one name. Not a name starting with `.` unless the
/// pattern's own piece does, as `Dir[]` leaves dotfiles and dot-directories out of `*` and `**`.
fn glob_segments_match(pattern: &[&str], path: &[&str], linked: &[bool]) -> bool {
    let hidden = |name: &&str| name.starts_with('.');
    match (pattern.first(), path.first()) {
        (None, None) => true,
        (Some(&"**"), _) => {
            glob_segments_match(&pattern[1..], path, linked)
                || (path.first().is_some_and(|n| !hidden(n))
                    && !linked.first().copied().unwrap_or(false)
                    && glob_segments_match(pattern, &path[1..], &linked[1..]))
        }
        (Some(p), Some(name)) => {
            (!hidden(name) || p.starts_with('.'))
                && glob_name_match(p.as_bytes(), name.as_bytes())
                && glob_segments_match(&pattern[1..], &path[1..], &linked[1..])
        }
        _ => false,
    }
}

fn glob_name_match(pattern: &[u8], name: &[u8]) -> bool {
    match pattern.first() {
        None => name.is_empty(),
        Some(b'*') => (0..=name.len()).any(|i| glob_name_match(&pattern[1..], &name[i..])),
        Some(c) => name.first() == Some(c) && glob_name_match(&pattern[1..], &name[1..]),
    }
}

const AUTOLOAD_PATH_SETTINGS: &[&str] =
    &["config.autoload_paths", "config.eager_load_paths", "config.autoload_once_paths"];

fn app_relative_path(value: &str) -> Option<&str> {
    let path = match value.strip_prefix("#{") {
        Some(interpolated) => match interpolated.split_once('}')? {
            ("root" | "Rails.root" | "config.root", path) => path.strip_prefix('/')?,
            _ => return None,
        },
        None => value,
    };
    (!path.is_empty()).then_some(path)
}

/// `get "up" => "rails/health#show"` — every `rails new` app's health
/// check (what a Kamal proxy probes) — names Rails' OWN
/// `Rails::HealthController`, which no app tree holds: the route
/// dispatched to nothing and `/up` answered 404. Written here as the
/// controller Rails ships (8.1: a `respond_to` answering the green page
/// to HTML and `{"status":"up","timestamp":"<iso8601>"}` to JSON; the
/// `rescue_from` → red 500 half needs a boot failure, which a one-shot
/// process reports by not answering at all). Synthesized only when a
/// route targets it and the app doesn't define its own. A namespaced
/// class, so only the targets that emit one receive it
/// (`project::target_files` drops it, with a warning, for the rest).
fn synthesize_rails_health_controller(app: &mut crate::App) {
    use super::routes::RAILS_HEALTH_CONTROLLER;
    let routed = crate::lower::routes::flatten_routes_reachable(app)
        .iter()
        .any(|r| r.controller.0.as_str() == RAILS_HEALTH_CONTROLLER);
    if !routed || app.controllers.iter().any(|c| c.name.0.as_str() == RAILS_HEALTH_CONTROLLER) {
        return;
    }
    // The JSON arm is Rails' `render json: { status: "up", timestamp:
    // Time.current.iso8601 }` written out as the encoded text it
    // renders: an inline `render json:` arm of a `respond_to` reaches
    // the runtime encoder, which only the CRuby breadth keeps, and the
    // Spinel emit would drop the arm.
    let src = r##"class Rails::HealthController < ActionController::Base
  def show
    respond_to do |format|
      format.html { render html: "<!DOCTYPE html><html><body style=\"background-color: green\"></body></html>".html_safe }
      format.json { render plain: "{\"status\":\"up\",\"timestamp\":\"#{Time.current.iso8601}\"}", content_type: "application/json" }
    end
  end
end
"##;
    if let Ok(Some(controller)) = super::controller::ingest_controller(src.as_bytes(), "<rails/health>") {
        app.controllers.push(controller);
    }
}

/// The controller the `to: redirect(...)` routes dispatch to: one
/// action per redirect, each answering the location Rails' routing
/// redirect would. The options form (`redirect(path: "/x")`) also
/// carries the request's query over, read off the action's `request`;
/// the positional `redirect("/x")` does not, in Rails either. How the
/// query is joined to the path is the one deliberate divergence; see
/// the comment in the body.
fn synthesize_redirect_controller(
    redirects: &[crate::dialect::RedirectRoute],
) -> crate::dialect::Controller {
    use crate::dialect::{Action, ControllerBodyItem, RenderTarget};
    use crate::expr::{Expr, ExprNode, Literal};
    use crate::span::Span;

    let mut body: Vec<_> = redirects
        .iter()
        .map(|redirect| {
            // Built from Ruby source so the action body is ingested the
            // way a hand-written `redirect_to` would be.
            let location = if let Some(expression) = redirect.location.strip_prefix('\u{0}') {
                expression.to_string()
            } else if redirect.location_is_expression {
                redirect.location.clone()
            } else if redirect.keep_query {
                // The options form keeps the request query, read off the
                // action's own `query_string` (set by every target's
                // dispatcher from the raw request query). An empty query
                // leaves the location unchanged; a path that already has a
                // `?` is joined with `&`; the query goes ahead of a
                // fragment, so `/login#step` plus `x=1` is `/login?x=1#step`.
                //
                // A deliberate divergence from Rails, which appends
                // `"?" + query` and nothing else (MEASURED, 8.1.4 and
                // main): `/a?b=1` plus `x=1` is `/a?b=1?x=1`, where `b` reads
                // as "1?x=1", and `/a#top` plus `x=1` is `/a#top?x=1`, where
                // the query sits inside the fragment and never reaches the
                // server. Neither is a URL the route's author could have
                // meant. Rails also re-encodes the query from the parsed
                // params (keys sorted, a space as `+`); this passes it
                // through as received.
                //
                // Only `path:` keeps the query, and its location is a
                // string literal, so the separator and the fragment are
                // decided here. A `%{name}` cannot bring a `?` or `#` of
                // its own: `redirect_location_source` path-escapes it.
                // Uses the controller attribute rather than
                // `request.query_string` so C# and Elixir (which do not
                // yet wire a full Request receiver) still preserve the
                // query.
                let (path, fragment) = redirect.location.split_once('#').unwrap_or((&redirect.location, ""));
                let separator = if path.contains('?') { '&' } else { '?' };
                let fragment = if fragment.is_empty() {
                    String::new()
                } else {
                    format!(" + {}", redirect_location_source(&format!("#{fragment}")))
                };
                format!(
                    "q = query_string\n    q == \"\" ? {} : {} + q{fragment}",
                    redirect_location_source(&redirect.location),
                    redirect_location_source(&format!("{path}{separator}")),
                )
            } else {
                redirect_location_source(&redirect.location)
            };
            let src = if location.contains('\n') || location.contains(';') {
                format!(
                    "def __redirect\n  location = begin\n    {location}\n  end\n  redirect_to(location, status: :{})\nend\n",
                    redirect_status_symbol(redirect.status),
                )
            } else {
                format!(
                    "def __redirect\n  redirect_to({}, status: :{})\nend\n",
                    location,
                    redirect_status_symbol(redirect.status),
                )
            };
            let body = crate::runtime_src::parse_methods(&src)
                .ok()
                .and_then(|m| m.into_iter().next())
                .map(|m| m.body)
                .expect("synthesized redirect action parses");
            let location_for_target = match &*body.node {
                ExprNode::Send { args, .. } => args[0].clone(),
                _ => Expr::new(
                    Span::synthetic(),
                    ExprNode::Lit { value: Literal::Str { value: redirect.location.clone() } },
                ),
            };
            ControllerBodyItem::Action {
                action: Action {
                    name: redirect.action.clone(),
                    params: crate::ty::Row::default(),
                    opt_params: Vec::new(),
                    kw_params: Vec::new(),
                    kwrest_param: None,
                    block_param: None,
                    rest_param: None,
                    anonymous_formal: None,
                    name_span: Span::synthetic(),
                    body,
                    // The action IS the redirect, which is what the
                    // render target says.
                    renders: RenderTarget::Redirect { to: location_for_target },
                    effects: crate::effect::EffectSet::pure(),
                },
                leading_comments: Vec::new(),
                leading_blank_line: false,
            }
        })
        .collect();

    // Routing redirects do not use ActionController's open-redirect policy.
    // Keep the exception on this controller instead of weakening redirect_to.
    // (Not the absolute Location as well: Rails' routing Redirect fills in the request's scheme and host too.)
    let policy = super::controller::ingest_controller(
        b"class RoundhouseRedirectsController < ActionController::Base\nprivate\ndef same_host_location(location)\n  location\nend\nend\n",
        "<routing-redirect>",
    )
    .expect("routing redirect policy parses")
    .expect("routing redirect policy is a controller");
    body.extend(policy.body);

    crate::dialect::Controller {
        name: crate::ident::ClassId(Symbol::from(super::routes::REDIRECT_CONTROLLER)),
        // `ActionController::Base`, not the app's `ApplicationController`:
        // a routing redirect never enters the app's controller stack, so
        // the synthesized action must not pick up its filters either. An
        // app that authenticates in `ApplicationController` would
        // otherwise start challenging a redirect Rails answers
        // unconditionally.
        parent: Some(crate::ident::ClassId(Symbol::from("ActionController::Base"))),
        parent_span: Default::default(),
        body,
        layout: crate::dialect::LayoutDecl::default(),
        sibling_classes: Vec::new(),
        csp_header: false,
        enclosing_nesting: Vec::new(),
        scope_const_barriers: Vec::new(),
    }
}

/// A routing redirect's target as a Ruby string literal. Rails'
/// `redirect("/~%{username}")` fills each `%{name}` from the matched
/// path parameters, path-escaped as Rails does
/// (`Journey::Router::Utils.escape_path`), so the placeholder becomes
/// `#{ActionDispatch::Router.escape_path(params[:name].to_s)}`. The
/// router decodes a capture (`Router.decode_capture`), so a `#` or `?`
/// in it is escaped back and stays in the path.
fn redirect_location_source(location: &str) -> String {
    let mut out = String::from("\"");
    let mut rest = location;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("%{") {
            if let Some(close) = after.find('}') {
                let name = &after[..close];
                if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                    out.push_str(&format!("#{{ActionDispatch::Router.escape_path(params[:{name}].to_s)}}"));
                    rest = &after[close + 1..];
                    continue;
                }
            }
        }
        let c = rest.chars().next().unwrap();
        match c {
            '"' | '\\' | '#' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
        rest = &rest[c.len_utf8()..];
    }
    out.push('"');
    out
}

/// The Rack symbol for a redirect status, so the synthesized
/// `redirect_to` passes the Symbol form `resolve_status` takes.
fn redirect_status_symbol(status: u16) -> &'static str {
    match status {
        300 => "multiple_choices",
        302 => "found",
        303 => "see_other",
        304 => "not_modified",
        307 => "temporary_redirect",
        308 => "permanent_redirect",
        _ => "moved_permanently",
    }
}

/// Does an initializer load this lib subdirectory itself?
///
/// The shape campfire writes, in `config/initializers/extensions.rb`:
///
/// ```ruby
/// %w[ rails_ext ].each do |extensions_dir|
///   Dir["#{Rails.root}/lib/#{extensions_dir}/*"].each { |path| require "#{extensions_dir}/#{File.basename(path)}" }
/// end
/// ```
///
/// The directory name and the `require` are both there, but neither is
/// reachable by matching a require's ARGUMENT — the path is built by
/// interpolation from a glob. So the test is per-STATEMENT and textual:
/// a top-level statement that both names the directory and calls
/// `require` is loading it.
///
/// Per-statement rather than per-file on purpose. `assets` and `tasks`
/// are named in the comment Rails' own generator writes directly above
/// the `autoload_lib` line, and a whole-file scan would read that as a
/// load. Statement scope also keeps an unrelated `require` elsewhere in
/// the same initializer from vouching for a directory it never mentions.
fn lib_dir_is_explicitly_required<V: Vfs + ?Sized>(vfs: &V, dir: &Path, subdir: &str) -> bool {
    let init_dir = dir.join("config/initializers");
    if !vfs.is_dir(&init_dir) {
        return false;
    }
    let Ok(entries) = read_rb_files(vfs, &init_dir) else { return false };
    for entry in entries {
        let Ok(bytes) = vfs.read(&entry) else { continue };
        let file = entry.display().to_string();
        let result = super::prism::parse(&bytes, &file);
        let src = String::from_utf8_lossy(&bytes).into_owned();
        let root = result.node();
        let stmts = root
            .as_program_node()
            .map(|p| p.statements().body().iter().collect::<Vec<_>>())
            .unwrap_or_default();
        for stmt in stmts {
            let loc = stmt.location();
            let text = &src[loc.start_offset()..loc.end_offset()];
            if text.contains("require") && text.contains(subdir) {
                return true;
            }
        }
    }
    false
}

/// Extract the `ignore:` list from a `config.autoload_lib(ignore:
/// %w[assets tasks])` call in config/application.rb. Same textual
/// line-scan contract as `extract_config_time_zone` (railtie soup is
/// deliberately not parsed); commented lines don't match. Absent call
/// or unrecognized shape → empty list (walk everything, the prior
/// behavior).
pub(super) fn extract_autoload_lib_ignores(source: &[u8]) -> Vec<String> {
    let source = String::from_utf8_lossy(source);
    for line in source.lines() {
        let t = line.trim_start();
        if t.starts_with('#') {
            continue;
        }
        let Some(rest) = t.strip_prefix("config.autoload_lib") else {
            continue;
        };
        let Some(start) = rest.find("%w") else {
            return Vec::new();
        };
        let rest = &rest[start + 2..];
        let close = match rest.chars().next() {
            Some('[') => ']',
            Some('(') => ')',
            Some('{') => '}',
            _ => return Vec::new(),
        };
        let inner = &rest[1..];
        let Some(end) = inner.find(close) else {
            return Vec::new();
        };
        return inner[..end]
            .split_whitespace()
            .map(str::to_string)
            .collect();
    }
    Vec::new()
}

/// Extract the string value of a `config.time_zone = "..."` assignment
/// from config/application.rb. A textual line scan, not a parse: the
/// file is railtie soup ingest deliberately does not model, and this
/// one assignment is load-bearing for render parity (Rails presents
/// every ActiveRecord temporal value in this zone). Commented lines —
/// the `rails new` template ships `# config.time_zone = …` — don't
/// match.
/// App-defined `config.<name> = <expr>` assignments, as (name, the
/// value's SOURCE TEXT).
///
/// Rails' config object takes arbitrary keys — campfire's
/// `config/initializers/version.rb` writes `Rails.application.config
/// .app_version = ENV["APP_VERSION"].presence || … || "0"` and two call
/// sites read it back. There is nothing to model structurally: the
/// assignment IS the definition, and the read is a method call on the
/// application. So each becomes a method on the `Rails::Application`
/// reopen, carrying the value expression verbatim — the config object
/// is a compile-time fiction, and `lower::config_reader` rewrites the
/// reads to match.
///
/// Only assignments whose receiver chain is `config` or
/// `Rails.application.config`, and only a leaf name (`config.i18n
/// .fallbacks` is a framework namespace, not an app key). Names Rails
/// itself defines are left to the railtie noise they are: the caller
/// filters against what it already synthesized.
/// Rails' own config surface. An assignment to one of these is
/// railtie configuration the emitted app has no use for — either a
/// reader is synthesized for it explicitly (`time_zone`) or it
/// configures machinery that does not exist here.
pub(super) const FRAMEWORK_CONFIG_KEYS: &[&str] = &[
    "time_zone",
    "session_store",
    "load_defaults",
    "eager_load",
    "cache_classes",
    "autoload_lib",
    "active_record",
    "action_controller",
    "action_view",
    "action_mailer",
    "active_job",
    "active_storage",
    "action_cable",
    "active_support",
    "action_dispatch",
    "i18n",
    "assets",
    "generators",
    "hosts",
    "logger",
    "log_level",
    "force_ssl",
    "consider_all_requests_local",
];

/// The keys an initializer assigns in `Date::DATE_FORMATS`, the Date's
/// own `to_fs` table (`Date::DATE_FORMATS[:default] = "%Y"`), whatever
/// the value. A Date reads it where a Time reads `Time::DATE_FORMATS`.
pub(super) fn extract_date_format_names(source: &[u8], file: &str) -> Vec<String> {
    let result = super::prism::parse(source, file);
    let root = result.node();
    let src = String::from_utf8_lossy(source).into_owned();
    let stmts = root
        .as_program_node()
        .map(|p| p.statements().body().iter().collect::<Vec<_>>())
        .unwrap_or_default();
    let mut out = Vec::new();
    for stmt in stmts {
        let Some(call) = stmt.as_call_node() else { continue };
        if super::util::constant_id_str(&call.name()) != "[]=" {
            continue;
        }
        let Some(path) = call.receiver().and_then(|r| r.as_constant_path_node()) else { continue };
        let loc = path.location();
        let text = &src[loc.start_offset()..loc.end_offset()];
        if text.strip_prefix("::").unwrap_or(text) != "Date::DATE_FORMATS" {
            continue;
        }
        let Some(key) = call.arguments().and_then(|a| a.arguments().iter().next()) else { continue };
        let Some(key) = key.as_symbol_node() else { continue };
        out.push(String::from_utf8_lossy(key.unescaped()).into_owned());
    }
    out
}

/// An app-registered `to_fs` format, in either spelling Rails accepts:
///
/// ```ruby
/// ActiveSupport::TimeFormats.register(:month_and_year, "%B %Y")   # current
/// Time::DATE_FORMATS[:epoch] = ->(time) { … }                     # deprecated
/// ```
///
/// The bracket form is DEPRECATED as of Rails main (`Time` carries a
/// `deprecate_constant :DATE_FORMATS` pointing at
/// `ActiveSupport::TimeFormats.register`), and campfire — which tracks
/// Rails main — still writes it. Both are read, because an app moving
/// to the new spelling must not silently lose its format.
///
/// Worth ingesting at all because the alternative is SILENTLY WRONG:
/// `Time#to_fs` falls back to `to_s` for a format it does not know, so
/// an app that registers `:epoch` (campfire,
/// `(time.to_f * 1000).to_i` — the millisecond stamp three of its
/// `data-` attributes are sorted by) would otherwise render a
/// human-readable date into a JS number field, reported by nothing.
///
/// Top level of an initializer only, which is where Rails' own docs put
/// it — the same discipline `extract_config_assignments` draws below.
/// `ActiveSupport::DateFormats` is a SEPARATE registry whose strings
/// differ for the same names (`:number` is `"%Y%m%d"` there against
/// `"%Y%m%d%H%M%S"` here), so it is deliberately not folded in:
/// Date's format registry keeps only its names (`extract_date_format_names`),
/// and sharing Time's table would render a full timestamp where Rails
/// renders eight digits.
pub(super) fn extract_time_formats(source: &[u8], file: &str) -> Vec<(String, TimeFormatSource)> {
    let result = super::prism::parse(source, file);
    let root = result.node();
    let src = String::from_utf8_lossy(source).into_owned();
    let stmts = root
        .as_program_node()
        .map(|p| p.statements().body().iter().collect::<Vec<_>>())
        .unwrap_or_default();
    let mut out = Vec::new();
    for stmt in stmts {
        let Some(call) = stmt.as_call_node() else { continue };
        let Some(recv) = call.receiver() else { continue };
        let Some(path) = recv.as_constant_path_node() else { continue };
        let recv_loc = path.location();
        let receiver = &src[recv_loc.start_offset()..recv_loc.end_offset()];
        // `a[k] = v` parses as a call named `[]=` taking (k, v), so both
        // spellings arrive as a two-argument call and differ only in the
        // receiver and method name.
        let recognized = match super::util::constant_id_str(&call.name()) {
            "[]=" => receiver == "Time::DATE_FORMATS",
            "register" => receiver == "ActiveSupport::TimeFormats",
            _ => false,
        };
        if !recognized {
            continue;
        }
        let Some(args) = call.arguments() else { continue };
        let mut args = args.arguments().iter();
        let (Some(key), Some(value)) = (args.next(), args.next()) else {
            continue;
        };
        let Some(key) = key.as_symbol_node() else { continue };
        let name = String::from_utf8_lossy(key.unescaped()).into_owned();

        // A String format is a strftime string; a lambda is inlined.
        // Rails picks between them at run time with `respond_to?(:call)`.
        if let Some(string) = value.as_string_node() {
            out.push((
                name,
                TimeFormatSource::Strftime(
                    String::from_utf8_lossy(string.unescaped()).into_owned(),
                ),
            ));
            continue;
        }
        let Some(lambda) = value.as_lambda_node() else { continue };
        let Some(params) = lambda
            .parameters()
            .and_then(|p| p.as_block_parameters_node())
            .and_then(|p| p.parameters())
        else {
            continue;
        };
        let requireds: Vec<_> = params.requireds().iter().collect();
        let [param] = requireds.as_slice() else { continue };
        let Some(param) = param.as_required_parameter_node() else { continue };
        let Some(body) = lambda.body() else { continue };
        let body_loc = body.location();
        out.push((
            name,
            TimeFormatSource::Lambda {
                param: super::util::constant_id_str(&param.name()).to_string(),
                body: src[body_loc.start_offset()..body_loc.end_offset()].to_string(),
            },
        ));
    }
    out
}

/// `X.prepend Y` / `X.include Y` in a `config/initializers/` file.
///
/// THE ONE INITIALIZER SHAPE THAT CHANGES METHOD LOOKUP. Everything
/// else an initializer does is configuration a lowering reads (time
/// formats, session store, autoload ignores); this one rewrites an
/// ancestor chain, so dropping it leaves a module defined and
/// unreachable. campfire's `turbo_streams_authorization.rb` is the
/// case: `Turbo::StreamsChannel.prepend RoomStreamsAreAuthorized` is
/// what makes `RoomMessagesChannel` the only door onto a room's message
/// stream, and without it the guard is in the tree but not in the
/// lookup.
///
/// TWO NESTINGS, because Rails apps write both: the call bare at the
/// top level, and wrapped in `Rails.application.config.to_prepare do …
/// end` (campfire's spelling — reloading in development re-runs it).
/// `to_run` is the same shape. The block is UNWRAPPED rather than
/// modeled: its body is a list of statements, and what it means to a
/// tree that boots once is exactly that list.
///
/// Deliberately NOT a general initializer evaluator. A call is
/// recognized only when the receiver is a constant, the method is
/// `prepend`/`include`, and the single argument is a constant — three
/// facts readable off the parse with nothing resolved. Anything else in
/// the file is ignored, exactly as it is today.
pub(super) fn extract_module_mixins(source: &[u8], file: &str) -> Vec<crate::app::ModuleMixin> {
    use crate::app::{MixinKind, ModuleMixin};

    let result = super::prism::parse(source, file);
    let root = result.node();
    let src = String::from_utf8_lossy(source).into_owned();
    let Some(program) = root.as_program_node() else { return Vec::new() };

    let mut out = Vec::new();
    for stmt in initializer_statements(&program) {
        let Some(call) = stmt.as_call_node() else { continue };
        let kind = match super::util::constant_id_str(&call.name()) {
            "prepend" => MixinKind::Prepend,
            "include" => MixinKind::Include,
            _ => continue,
        };
        // A RECEIVER is required. `include Foo` with none is a mixin
        // into `main`, which is not a lookup change this tree can carry.
        let Some(recv) = call.receiver() else { continue };
        let Some(target) = constant_text(&recv, &src) else { continue };

        // Exactly one argument. `prepend A, B` is legal Ruby and the
        // corpus has never written it; taking only the single-argument
        // form keeps the recorded fact unambiguous.
        let Some(args) = call.arguments() else { continue };
        let args: Vec<_> = args.arguments().iter().collect();
        let [arg] = args.as_slice() else { continue };
        let Some(module) = constant_text(arg, &src) else { continue };

        out.push(ModuleMixin { target: Symbol::from(target), module: Symbol::from(module), kind });
    }
    out
}

/// What the app's boot adds to `ActionText::ContentHelper.allowed_attributes`
/// — the list Action Text's sanitizer (and campfire's `SanitizeAttributes`,
/// which reads it) allows — as literals, in the order Rails' unions leave
/// them.
///
/// Two contributors, read at compile time rather than replayed:
///
/// * The `lexxy` gem, when the lockfile has it: its engine's
///   `lexxy.sanitization` initializer (0.9.24) sets the list to the
///   defaults plus `controls poster data-language style value start`.
/// * The app's own assignment, in a `config/initializers/` or `lib/` file
///   (campfire's `lib/rails_ext/action_text_allowed_tags.rb`, required by
///   an initializer), bare or inside `to_prepare`:
///
///   ```ruby
///   ActionText::ContentHelper.allowed_attributes =
///     (ActionText::ContentHelper.allowed_attributes || defaults.sanitizer_allowed_attributes) |
///     ContentFilters::EDITOR_FORMATTING_ATTRIBUTES
///   ```
///
///   The CURRENT value and the defaults are what the runtime already
///   has; each other operand of `|` / `+` must be an Array literal or a
///   constant holding one. Anything else is a survey gap — the addition
///   is a computation this does not evaluate — rather than a guess.
///
fn content_helper_attribute_additions<V: Vfs + ?Sized>(vfs: &V, dir: &Path, app: &App) -> Vec<String> {
    let mut out = content_helper_allow_list_additions(
        vfs,
        dir,
        app,
        "allowed_attributes=",
        &["allowed_attributes", "sanitizer_allowed_attributes"],
        "allowed_attributes",
    );
    if app.gem_lock.as_ref().is_some_and(|l| l.has("lexxy")) {
        for n in ["controls", "poster", "data-language", "style", "value", "start"] {
            if !out.iter().any(|x| x == n) {
                out.push(n.to_string());
            }
        }
    }
    out
}

/// Same shape as attributes: campfire unions
/// `ContentFilters::EDITOR_FORMATTING_TAGS` into `allowed_tags` at boot.
/// Sanitize-on-render consults this list, so the additions must land in
/// the emitted runtime (unlike the prior storage-only path).
fn content_helper_tag_additions<V: Vfs + ?Sized>(vfs: &V, dir: &Path, app: &App) -> Vec<String> {
    content_helper_allow_list_additions(
        vfs,
        dir,
        app,
        "allowed_tags=",
        &["allowed_tags", "sanitizer_allowed_tags"],
        "allowed_tags",
    )
}

fn append_marker_concerns(
    classes: &mut Vec<crate::dialect::LibraryClass>,
    source: &[u8],
    path_str: &str,
) {
    if let Ok(markers) = super::library_class::ingest_marker_concerns(source, path_str) {
        let markers: Vec<_> = markers
            .into_iter()
            .filter(|m| !classes.iter().any(|c| c.name == m.name))
            .collect();
        classes.extend(markers);
    }
}

fn content_helper_allow_list_additions<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    app: &App,
    assignment: &str,
    base_methods: &[&str],
    field: &str,
) -> Vec<String> {
    use crate::expr::{ExprNode, Literal};

    let mut out: Vec<String> = Vec::new();
    let add = |names: Vec<String>, out: &mut Vec<String>| {
        for n in names {
            if !out.contains(&n) {
                out.push(n);
            }
        }
    };

    fn string_list(e: &crate::expr::Expr) -> Option<Vec<String>> {
        let ExprNode::Array { elements, .. } = &*e.node else { return None };
        elements
            .iter()
            .map(|el| match &*el.node {
                ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
                _ => None,
            })
            .collect()
    }
    // The current value or the framework defaults — what the runtime's
    // own list already is.
    fn is_base(e: &crate::expr::Expr, base_methods: &[&str]) -> bool {
        match &*e.node {
            ExprNode::Send { method, .. } => base_methods.iter().any(|m| method.as_str() == *m),
            ExprNode::BoolOp { left, right, .. } => {
                is_base(left, base_methods) && is_base(right, base_methods)
            }
            ExprNode::Seq { exprs } if exprs.len() == 1 => is_base(&exprs[0], base_methods),
            _ => false,
        }
    }
    fn operands<'a>(e: &'a crate::expr::Expr, acc: &mut Vec<&'a crate::expr::Expr>) {
        match &*e.node {
            ExprNode::Send { recv: Some(l), method, args, block: None, .. }
                if matches!(method.as_str(), "|" | "+") && args.len() == 1 =>
            {
                operands(l, acc);
                operands(&args[0], acc);
            }
            ExprNode::Seq { exprs } if exprs.len() == 1 => operands(&exprs[0], acc),
            _ => acc.push(e),
        }
    }
    let resolve = |e: &crate::expr::Expr| -> Option<Vec<String>> {
        if let Some(list) = string_list(e) {
            return Some(list);
        }
        let ExprNode::Const { path } = &*e.node else { return None };
        let (last, owner) = path.split_last()?;
        let owner = owner.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
        // Not the first opening alone: the constant may be in another (one settlement left without it).
        let value = app
            .library_classes
            .iter()
            .filter(|lc| lc.name.0.as_str() == owner)
            .find_map(|lc| lc.constants.iter().find(|(n, _)| n == last).map(|(_, v)| v))?;
        string_list(value)
    };

    let mut files: Vec<PathBuf> = Vec::new();
    for sub in ["config/initializers", "lib"] {
        let d = dir.join(sub);
        if vfs.is_dir(&d) {
            files.extend(read_rb_files(vfs, &d).unwrap_or_default());
        }
    }
    for entry in files {
        let Ok(bytes) = vfs.read(&entry) else { continue };
        let file = entry.display().to_string();
        let result = super::prism::parse(&bytes, &file);
        let src = String::from_utf8_lossy(&bytes).into_owned();
        let root = result.node();
        let Some(program) = root.as_program_node() else { continue };
        for stmt in initializer_statements(&program) {
            let Some(call) = stmt.as_call_node() else { continue };
            if super::util::constant_id_str(&call.name()) != assignment {
                continue;
            }
            let Some(recv) = call.receiver() else { continue };
            if constant_text(&recv, &src).as_deref() != Some("ActionText::ContentHelper") {
                continue;
            }
            let Some(args) = call.arguments() else { continue };
            let args: Vec<_> = args.arguments().iter().collect();
            let [arg] = args.as_slice() else { continue };
            let Ok(value) = super::expr::ingest_expr(arg, &file) else { continue };
            let mut ops = Vec::new();
            operands(&value, &mut ops);
            for op in ops {
                if is_base(op, base_methods) {
                    continue;
                }
                match resolve(op) {
                    Some(list) => add(list, &mut out),
                    None => survey::record(&IngestError::Unsupported {
                        file: file.clone(),
                        message: format!(
                            "ActionText::ContentHelper.{field} addition is not a literal list or a constant holding one; the {field} it adds are not allowed by the emitted sanitizer"
                        ),
                    }),
                }
            }
        }
    }
    out
}

/// Does a layout write `stylesheet_link_tag :all` — the expansion that
/// walks the whole asset path, gems' stylesheets included? Read off the
/// layout SOURCES: views are not ingested yet where the stylesheet list
/// is built, and the call is a literal wherever an app writes it.
fn layouts_link_all_stylesheets<V: Vfs + ?Sized>(vfs: &V, dir: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| {
        let layouts = dir.join(root).join("views/layouts");
        if !vfs.is_dir(&layouts) {
            return false;
        }
        let Ok(entries) = vfs.read_dir(&layouts) else { return false };
        entries.iter().any(|entry| {
            vfs.read_to_string(entry)
                .map(|src| {
                    src.contains("stylesheet_link_tag :all")
                        || src.contains("stylesheet_link_tag(:all")
                })
                .unwrap_or(false)
        })
    })
}

/// Top-level statements, plus the body of any `to_prepare`/`to_run`
/// block, flattened into one list. One level of unwrapping is enough:
/// nesting a second config block inside the first is not a shape
/// Rails apps write, and guessing at it would be inventing a need.
pub(super) fn initializer_statements<'a>(program: &ruby_prism::ProgramNode<'a>) -> Vec<Node<'a>> {
    let mut stmts: Vec<Node> = Vec::new();
    for stmt in program.statements().body().iter() {
        match initializer_statements_of(&stmt) {
            Some(body) => stmts.extend(body),
            None => stmts.push(stmt),
        }
    }
    stmts
}

/// The statements of a top-level `to_prepare` / `to_run` block.
pub(super) fn initializer_statements_of<'a>(stmt: &Node<'a>) -> Option<Vec<Node<'a>>> {
    let call = stmt.as_call_node()?;
    let name = super::util::constant_id_str(&call.name());
    if !matches!(name, "to_prepare" | "to_run") {
        return None;
    }
    let body = call.block()?.as_block_node()?.body()?.as_statements_node()?;
    Some(body.body().iter().collect())
}

/// `def name` at an initializer's top level (lobsters'
/// `do_heinous_inline_partial_replacement`).
pub(super) fn extract_initializer_defs(source: &[u8], file: &str) -> Vec<crate::ident::Symbol> {
    let result = super::prism::parse(source, file);
    let root = result.node();
    let Some(program) = root.as_program_node() else { return Vec::new() };
    initializer_statements(&program)
        .iter()
        .filter_map(|stmt| stmt.as_def_node())
        .filter(|def| def.receiver().is_none())
        .map(|def| crate::ident::Symbol::from(super::util::constant_id_str(&def.name())))
        .collect()
}

/// `X.before_action :m[, only: :a | %i[a b]]` in a `config/initializers/`
/// file — the mixin's companion (see `extract_module_mixins`): a guard
/// mixed into a framework controller does nothing until that
/// controller is told to run it, and campfire writes the two lines
/// together in `active_storage_authentication.rb`.
///
/// The same discipline as the mixin reader: a constant receiver, a
/// Symbol method, and at most an `only:` of Symbols, all readable off
/// the parse. `except:`, a block, an `if:` — anything else — is not
/// recorded, and the lowering reports the target it never sees a
/// filter for.
pub(super) fn extract_initializer_filters(source: &[u8], file: &str) -> Vec<crate::app::InitializerFilter> {
    use crate::app::InitializerFilter;

    let result = super::prism::parse(source, file);
    let root = result.node();
    let src = String::from_utf8_lossy(source).into_owned();
    let Some(program) = root.as_program_node() else { return Vec::new() };

    let mut out = Vec::new();
    for stmt in initializer_statements(&program) {
        let Some(call) = stmt.as_call_node() else { continue };
        if super::util::constant_id_str(&call.name()) != "before_action" {
            continue;
        }
        let Some(recv) = call.receiver() else { continue };
        let Some(target) = constant_text(&recv, &src) else { continue };
        let Some(args) = call.arguments() else { continue };
        let args: Vec<_> = args.arguments().iter().collect();
        let (method, options) = match args.as_slice() {
            [m] => (m, None),
            [m, o] => (m, Some(o)),
            _ => continue,
        };
        let Some(method) = super::util::symbol_value(method) else { continue };
        let only = match options {
            Some(options) => match filter_only(options) {
                Some(only) => only,
                None => continue,
            },
            None => Vec::new(),
        };
        out.push(InitializerFilter { target: Symbol::from(target), method: Symbol::from(method), only });
    }
    out
}

/// The `only:` of a filter's options, `None` when the options say
/// anything else (`except:`, `if:`, a computed list): a filter recorded
/// without them would run where the app said it must not.
fn filter_only(options: &Node<'_>) -> Option<Vec<Symbol>> {
    let hash = options.as_keyword_hash_node()?;
    let mut only = Vec::new();
    for element in hash.elements().iter() {
        let pair = element.as_assoc_node()?;
        if super::util::symbol_value(&pair.key()).as_deref() != Some("only") {
            return None;
        }
        let value = pair.value();
        if let Some(one) = super::util::symbol_value(&value) {
            only.push(Symbol::from(one));
        } else {
            for e in value.as_array_node()?.elements().iter() {
                only.push(Symbol::from(super::util::symbol_value(&e)?));
            }
        }
    }
    (!only.is_empty()).then_some(only)
}

/// `X.after_action[(only: …)] { response.set_header("K", "v") }` in a
/// `config/initializers/` file, bare, inside `to_prepare`, or inside
/// `ActiveSupport.on_load(:hook) { … }` (which runs once the hook's class
/// loads, before any request). campfire's `active_storage.rb` marks the
/// disk service's file responses cacheable this way.
///
/// Only a block whose every statement writes one literal header is read
/// (`response.set_header`, `response.headers[…] =`, `headers[…] =`):
/// the runtime writes those itself, so nothing in the block goes
/// unexecuted. An `on_load` block is read only when every statement in
/// it is such a filter.
pub(super) fn extract_initializer_response_headers(
    source: &[u8],
    file: &str,
) -> Vec<crate::app::InitializerResponseHeader> {
    let result = super::prism::parse(source, file);
    let root = result.node();
    let src = String::from_utf8_lossy(source).into_owned();
    let Some(program) = root.as_program_node() else { return Vec::new() };
    let mut out = Vec::new();
    for stmt in initializer_statements(&program) {
        if let Some(body) = on_load_body(&stmt) {
            let mut inner = Vec::new();
            if body.iter().all(|s| response_header_filter(s, &src, &mut inner)) {
                out.extend(inner);
            }
        } else {
            response_header_filter(&stmt, &src, &mut out);
        }
    }
    out
}

/// The statements of `ActiveSupport.on_load(:sym) do … end`.
fn on_load_body<'a>(node: &Node<'a>) -> Option<Vec<Node<'a>>> {
    let call = node.as_call_node()?;
    if super::util::constant_id_str(&call.name()) != "on_load" {
        return None;
    }
    let recv = call.receiver()?;
    if super::util::constant_path_of(&recv)? != ["ActiveSupport"] {
        return None;
    }
    let args: Vec<_> = call.arguments()?.arguments().iter().collect();
    if args.len() != 1 || super::util::symbol_value(&args[0]).is_none() {
        return None;
    }
    let body = call.block()?.as_block_node()?.body()?.as_statements_node()?;
    Some(body.body().iter().collect())
}

/// Append the headers of one `X.after_action { … }` to `out`; false (and
/// nothing appended) when `node` is not one this reader takes whole.
fn response_header_filter(
    node: &Node<'_>,
    src: &str,
    out: &mut Vec<crate::app::InitializerResponseHeader>,
) -> bool {
    let Some(call) = node.as_call_node() else { return false };
    if super::util::constant_id_str(&call.name()) != "after_action" {
        return false;
    }
    let Some(target) = call.receiver().and_then(|r| constant_text(&r, src)) else { return false };
    let args: Vec<_> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
    let only = match args.as_slice() {
        [] => Vec::new(),
        [options] => match filter_only(options) {
            Some(only) => only,
            None => return false,
        },
        _ => return false,
    };
    let Some(block) = call.block().and_then(|b| b.as_block_node()) else { return false };
    if block.parameters().is_some() {
        return false;
    }
    let Some(body) = block.body().and_then(|b| b.as_statements_node()) else { return false };
    let mut headers = Vec::new();
    for stmt in body.body().iter() {
        match literal_header_write(&stmt) {
            Some(pair) => headers.push(pair),
            None => return false,
        }
    }
    if headers.is_empty() {
        return false;
    }
    for (name, value) in headers {
        out.push(crate::app::InitializerResponseHeader {
            target: Symbol::from(target.as_str()),
            only: only.clone(),
            name,
            value,
        });
    }
    true
}

/// `response.set_header("K", "v")`, `response.headers["K"] = "v"` or
/// `headers["K"] = "v"`, with both Strings literal.
fn literal_header_write(node: &Node<'_>) -> Option<(String, String)> {
    let call = node.as_call_node()?;
    let args: Vec<_> = call.arguments()?.arguments().iter().collect();
    let [name, value] = args.as_slice() else { return None };
    let is_response = |n: &Node<'_>| {
        n.as_call_node().is_some_and(|c| {
            c.receiver().is_none()
                && c.arguments().is_none()
                && c.block().is_none()
                && super::util::constant_id_str(&c.name()) == "response"
        })
    };
    let is_headers = |n: &Node<'_>| {
        n.as_call_node().is_some_and(|c| {
            c.arguments().is_none()
                && c.block().is_none()
                && super::util::constant_id_str(&c.name()) == "headers"
                && c.receiver().is_none_or(|r| is_response(&r))
        })
    };
    let recv = call.receiver()?;
    let shape = match super::util::constant_id_str(&call.name()) {
        "set_header" => is_response(&recv),
        "[]=" => is_headers(&recv),
        _ => false,
    };
    if !shape {
        return None;
    }
    Some((super::util::string_value(name)?, super::util::string_value(value)?))
}

/// `ActionView::PartialRenderer.collection_cache = <Const>.<reader>` in a
/// `config/initializers/` file, bare or inside `to_prepare` (campfire's
/// `fragment_cache.rb` points it at `FragmentCache.store`). The same
/// discipline as the mixin reader: a constant receiver and an
/// argument-less, blockless method on it, readable off the parse.
/// Anything else (a computed store, `ActiveSupport::Cache.lookup_store`
/// with arguments) is not recorded, and the initializer ledger reports
/// the statement. The last assignment wins, as at boot.
pub(super) fn extract_collection_cache_store(source: &[u8], file: &str) -> Option<crate::app::CollectionCacheStore> {
    let result = super::prism::parse(source, file);
    let root = result.node();
    let src = String::from_utf8_lossy(source).into_owned();
    let program = root.as_program_node()?;

    let mut out = None;
    for stmt in initializer_statements(&program) {
        let Some(call) = stmt.as_call_node() else { continue };
        if super::util::constant_id_str(&call.name()) != "collection_cache=" {
            continue;
        }
        let Some(recv) = call.receiver() else { continue };
        if constant_text(&recv, &src).as_deref() != Some("ActionView::PartialRenderer") {
            continue;
        }
        let Some(args) = call.arguments() else { continue };
        let args: Vec<_> = args.arguments().iter().collect();
        let [value] = args.as_slice() else { continue };
        let Some(read) = value.as_call_node() else { continue };
        if read.arguments().is_some() || read.block().is_some() {
            continue;
        }
        let Some(store_recv) = read.receiver() else { continue };
        let Some(receiver) = constant_text(&store_recv, &src) else { continue };
        out = Some(crate::app::CollectionCacheStore {
            receiver: Symbol::from(receiver),
            reader: Symbol::from(super::util::constant_id_str(&read.name())),
        });
    }
    out
}

/// The source text of a node that is a constant or a constant path
/// (`Foo`, `Turbo::StreamsChannel`), or None for anything else. Read as
/// TEXT rather than resolved: the receiver may name a class this tree
/// does not define, and reporting that gap needs the app's spelling.
pub(super) fn constant_text(node: &Node, src: &str) -> Option<String> {
    if node.as_constant_read_node().is_none() && node.as_constant_path_node().is_none() {
        return None;
    }
    let loc = node.location();
    Some(src[loc.start_offset()..loc.end_offset()].to_string())
}

/// A registered format as its initializer spells it, before the lambda
/// form is parsed into IR.
pub(super) enum TimeFormatSource {
    Strftime(String),
    Lambda { param: String, body: String },
}

/// Each assignment as its PATH SEGMENTS plus the value's source text —
/// `config.x.vapid.private_key = …` is `(["x", "vapid", "private_key"],
/// "ENV.fetch(…)")`. The path rather than the joined reader name because
/// the caller synthesizes a reader for an intermediate node too
/// (`config.x.vapid` read as a whole is an OrderedOptions in Rails), and
/// `x_vapid_private_key` cannot be split back into its segments — the
/// leaf has an underscore of its own.
/// A framework setting the app itself reads back (lobsters'
/// `Routes.default_url_options` is `Rails.application.config
/// .action_mailer.default_url_options`) becomes a `Rails::Application`
/// reader answering what the running environment's file assigned, over
/// application.rb, or what an initializer assigned, in every environment.
/// Only a READ setting is lifted:
/// every other framework assignment configures machinery the emit replaces.
fn lift_read_framework_settings<V: Vfs + ?Sized>(vfs: &V, dir: &Path, app: &mut App) {
    let mut reads = framework_config_reads(app);
    // Not only what the app's bodies read: ActionMailer's delivery reads these for each mail (runtime/ruby/action_mailer.rb).
    for leaf in ["delivery_method", "smtp_settings", "raise_delivery_errors", "perform_deliveries"] {
        reads.insert(("action_mailer".to_string(), leaf.to_string()));
    }
    let application_rb = dir.join("config/application.rb");
    let application = vfs.read(&application_rb).ok().map(|bytes| (application_rb.display().to_string(), bytes));
    let mut initializers: Vec<(String, Vec<u8>)> = Vec::new();
    let init_dir = dir.join("config/initializers");
    if vfs.is_dir(&init_dir) {
        for entry in read_rb_files(vfs, &init_dir).unwrap_or_default() {
            if let Ok(bytes) = vfs.read(&entry) {
                initializers.push((entry.display().to_string(), bytes));
            }
        }
    }
    let env_dir = dir.join("config/environments");
    let mut environments: Vec<(String, std::path::PathBuf)> = if vfs.is_dir(&env_dir) {
        read_rb_files(vfs, &env_dir)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|path| Some((path.file_stem()?.to_str()?.to_string(), path)))
            .collect()
    } else {
        Vec::new()
    };
    environments.sort();
    // Each setting's build body, and the methods it calls: one per source file, so each file's locals stay its own, as
    // Rails loads each file in a scope of its own.
    let mut assignments: Vec<(Vec<String>, String, String)> = Vec::new();
    for (framework, leaf) in reads {
        let wanted = [framework.clone(), leaf.clone()];
        let method = format!("{framework}_{leaf}");
        let mut helpers = String::new();
        let mut source_call = |program: String| {
            let index = helpers.matches("\ndef ").count() + usize::from(helpers.starts_with("def "));
            helpers.push_str(&format!("def {method}__from_{index}(__value)\n{program}__value\nend\n"));
            format!("__value = {method}__from_{index}(__value)\n")
        };
        let program = |bytes: &[u8], path: &str| setting_program(bytes, path, &wanted);
        let from_application = application.as_ref().and_then(|(path, bytes)| program(bytes, path)).map(&mut source_call);
        // Not before the environment's: Rails loads config/initializers after config/environments.
        let from_initializers: Vec<String> =
            initializers.iter().filter_map(|(path, bytes)| program(bytes, path)).map(&mut source_call).collect();
        let mut arms = String::new();
        for (env, file) in &environments {
            let Ok(bytes) = vfs.read(file) else { continue };
            let from_env = program(&bytes, &file.display().to_string()).map(&mut source_call);
            // Not the assignment alone: ActionMailer's railtie adds `protocol: "https"` (`||=`) where `force_ssl` is on, whoever assigned the options.
            let force_ssl = framework == "action_mailer"
                && leaf == "default_url_options"
                && extract_framework_config_assignments(&bytes, &file.display().to_string())
                    .into_iter()
                    .any(|(segments, value)| segments == ["force_ssl"] && value.trim() == "true");
            if from_env.is_none() && !force_ssl {
                continue;
            }
            let https = if force_ssl { "__value = { protocol: \"https\" }.merge(__value || {})\n" } else { "" };
            arms.push_str(&format!("when {env:?}\n{}{https}", from_env.unwrap_or_default()));
        }
        if from_application.is_none() && from_initializers.is_empty() && arms.is_empty() {
            continue;
        }
        // Not nil where Rails has a default of its own: an environment that assigns none sends with it.
        let default = framework_setting_default(&framework, &leaf).unwrap_or("nil");
        let mut value = format!("__value = {default}\n{}", from_application.unwrap_or_default());
        if !arms.is_empty() {
            value.push_str(&format!("case Rails.env.to_s\n{arms}end\n"));
        }
        for init in &from_initializers {
            value.push_str(init);
        }
        value.push_str("__value");
        assignments.push((wanted.to_vec(), value, helpers));
    }
    if assignments.is_empty() {
        return;
    }
    let rails_application = app.rails_application.get_or_insert_with(crate::ingest::rails_application_class);
    let mut constants = String::new();
    if !rails_application.constants.iter().any(|(name, _)| name.as_str() == "CONFIG_LOCK") {
        constants.push_str("CONFIG_LOCK = Mutex.new\n");
    }
    for (segments, value, helpers) in &assignments {
        let name = segments.join("_");
        if rails_application.methods.iter().any(|m| m.name.as_str() == name) {
            continue;
        }
        let slot = format!("{}_SLOT", name.to_uppercase());
        // Not a plain `synchronize`: a configure body may read another lifted setting while this one builds, and the
        // lock is one Mutex, which is not reentrant.
        if let Ok(mut synth) = crate::runtime_src::parse_methods(&format!(
            "{helpers}def {name}__build\n  {value}\nend\n\
             def {name}\n  slot = {slot}\n  if slot.empty?\n    if CONFIG_LOCK.owned?\n      slot.push({name}__build)\n    else\n      CONFIG_LOCK.synchronize do\n        slot.push({name}__build) if slot.empty?\n      end\n    end\n  end\n  slot[0]\nend\n"
        )) {
            rails_application.methods.append(&mut synth);
            constants.push_str(&format!("{slot} = []\n"));
        }
    }
    if let Ok(mut synth) = crate::runtime_src::parse_module_constant_exprs(&constants) {
        rails_application.constants.append(&mut synth);
    }
}

/// Rails' own value of a framework setting an environment leaves unassigned, as runtime/ruby/rails.rb answers it.
fn framework_setting_default(framework: &str, leaf: &str) -> Option<&'static str> {
    match (framework, leaf) {
        ("action_mailer", "delivery_method") => Some(":smtp"),
        ("action_mailer", "raise_delivery_errors") | ("action_mailer", "perform_deliveries") => Some("true"),
        ("action_mailer", "smtp_settings") => Some(
            "{ address: \"localhost\", port: 25, domain: \"localhost.localdomain\", user_name: nil, password: nil, authentication: nil, enable_starttls_auto: true }",
        ),
        _ => None,
    }
}

pub(super) fn extract_config_assignments(source: &[u8], file: &str) -> Vec<(Vec<String>, String)> {
    config_assignments(source, file, false)
}

/// The statements of a file's configure blocks (and Application class body) as one setting's reader runs them: in
/// order, under the conditions written, an assignment of `wanted` as `__value = …`, every other `config.*` statement
/// left out, and every other statement that touches a local kept, so a local the value reads holds what Ruby gives it
/// there. None when the file assigns `wanted` nowhere.
fn setting_program(source: &[u8], file: &str, wanted: &[String]) -> Option<String> {
    // Not every local named: a block's own end with it, so `%w[a b].each { |e| … }` changes none the value reads.
    struct Touches {
        nesting: u32,
        found: bool,
    }
    impl<'pr> ruby_prism::Visit<'pr> for Touches {
        fn visit_block_node(&mut self, node: &ruby_prism::BlockNode<'pr>) {
            self.nesting += 1;
            ruby_prism::visit_block_node(self, node);
            self.nesting -= 1;
        }
        fn visit_lambda_node(&mut self, node: &ruby_prism::LambdaNode<'pr>) {
            self.nesting += 1;
            ruby_prism::visit_lambda_node(self, node);
            self.nesting -= 1;
        }
        fn visit_local_variable_read_node(&mut self, node: &ruby_prism::LocalVariableReadNode<'pr>) {
            self.found |= node.depth() >= self.nesting;
        }
        fn visit_local_variable_target_node(&mut self, node: &ruby_prism::LocalVariableTargetNode<'pr>) {
            self.found |= node.depth() >= self.nesting;
        }
        fn visit_local_variable_write_node(&mut self, node: &ruby_prism::LocalVariableWriteNode<'pr>) {
            self.found |= node.depth() >= self.nesting;
            ruby_prism::visit_local_variable_write_node(self, node);
        }
        fn visit_local_variable_operator_write_node(&mut self, node: &ruby_prism::LocalVariableOperatorWriteNode<'pr>) {
            self.found |= node.depth() >= self.nesting;
            ruby_prism::visit_local_variable_operator_write_node(self, node);
        }
        fn visit_local_variable_and_write_node(&mut self, node: &ruby_prism::LocalVariableAndWriteNode<'pr>) {
            self.found |= node.depth() >= self.nesting;
            ruby_prism::visit_local_variable_and_write_node(self, node);
        }
        fn visit_local_variable_or_write_node(&mut self, node: &ruby_prism::LocalVariableOrWriteNode<'pr>) {
            self.found |= node.depth() >= self.nesting;
            ruby_prism::visit_local_variable_or_write_node(self, node);
        }
    }
    fn touches_local(node: &ruby_prism::Node<'_>) -> bool {
        let mut found = Touches { nesting: 0, found: false };
        ruby_prism::Visit::visit(&mut found, node);
        found.found
    }
    fn roots_at_config(node: &ruby_prism::Node<'_>, depth: usize) -> bool {
        if depth > 12 {
            return false;
        }
        let Some(call) = node.as_call_node() else { return false };
        if config_path_of(node, 0).is_some() {
            return true;
        }
        call.receiver().is_some_and(|r| roots_at_config(&r, depth + 1))
    }
    // A node's source with each read of `wanted` itself as `__value`: the value assigned so far, where the getter would
    // build the setting it is building.
    fn text(src: &str, node: &ruby_prism::Node<'_>, wanted: &[String]) -> String {
        struct Reads<'w> {
            wanted: &'w [String],
            spans: Vec<(usize, usize)>,
        }
        impl<'pr> ruby_prism::Visit<'pr> for Reads<'_> {
            fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
                if config_path_of(&node.as_node(), 0).is_some_and(|p| p.as_slice() == self.wanted) {
                    let loc = node.location();
                    self.spans.push((loc.start_offset(), loc.end_offset()));
                    return;
                }
                ruby_prism::visit_call_node(self, node);
            }
        }
        let loc = node.location();
        let mut reads = Reads { wanted, spans: Vec::new() };
        ruby_prism::Visit::visit(&mut reads, node);
        let mut out = String::new();
        let mut at = loc.start_offset();
        // Not every read the visit finds: a heredoc's body lies past the node's own span.
        reads.spans.sort();
        for (start, end) in reads.spans {
            if start < at || end > loc.end_offset() {
                continue;
            }
            out.push_str(&src[at..start]);
            out.push_str("__value");
            at = end;
        }
        out.push_str(&src[at..loc.end_offset()]);
        out
    }
    fn body_of(stmts: Option<ruby_prism::StatementsNode<'_>>) -> Vec<ruby_prism::Node<'_>> {
        stmts.map(|s| s.body().iter().collect()).unwrap_or_default()
    }
    fn emit(stmts: Vec<ruby_prism::Node<'_>>, src: &str, wanted: &[String], out: &mut String, assigns: &mut bool) {
        for stmt in stmts {
            if let Some(class) = stmt.as_class_node() {
                emit(class.body().map(super::util::flatten_statements).unwrap_or_default(), src, wanted, out, assigns);
            } else if let Some(module) = stmt.as_module_node() {
                emit(module.body().map(super::util::flatten_statements).unwrap_or_default(), src, wanted, out, assigns);
            } else if let Some(call) = stmt.as_call_node()
                && super::util::constant_id_str(&call.name()) == "configure"
                && let Some(body) = call.block().and_then(|b| b.as_block_node()).and_then(|b| b.body())
            {
                let mut inner = String::new();
                emit(super::util::flatten_statements(body), src, wanted, &mut inner, assigns);
                // In a block of its own, as the configure block is: a sibling block's locals are not this one's.
                if !inner.is_empty() {
                    out.push_str(&format!("1.times do
{inner}end
"));
                }
            } else if let Some(branch) = stmt.as_if_node() {
                let mut inner = String::new();
                // Not the file's flag: an earlier assignment set it, and this branch may still hold one.
                let mut here = false;
                emit(body_of(branch.statements()), src, wanted, &mut inner, &mut here);
                let mut other = String::new();
                if let Some(next) = branch.subsequent() {
                    match next.as_else_node() {
                        Some(e) => emit(body_of(e.statements()), src, wanted, &mut other, &mut here),
                        None => emit(vec![next], src, wanted, &mut other, &mut here),
                    }
                }
                *assigns |= here;
                if here || touches_local(&stmt) {
                    out.push_str(&format!("if {}\n{inner}else\n{other}end\n", text(src, &branch.predicate(), wanted)));
                }
            } else if let Some(branch) = stmt.as_case_node() {
                // `case`/`when`, kept whole as `if` is: each arm's assignments under its own conditions.
                let mut here = false;
                let mut arms = String::new();
                for when in branch.conditions().iter() {
                    let Some(when) = when.as_when_node() else { continue };
                    let mut inner = String::new();
                    emit(body_of(when.statements()), src, wanted, &mut inner, &mut here);
                    let conditions: Vec<String> = when.conditions().iter().map(|c| text(src, &c, wanted)).collect();
                    arms.push_str(&format!("when {}\n{inner}", conditions.join(", ")));
                }
                let mut other = String::new();
                if let Some(e) = branch.else_clause() {
                    emit(body_of(e.statements()), src, wanted, &mut other, &mut here);
                }
                *assigns |= here;
                if here || touches_local(&stmt) {
                    let subject = branch.predicate().map(|p| text(src, &p, wanted)).unwrap_or_default();
                    out.push_str(&format!("case {subject}\n{arms}else\n{other}end\n"));
                }
            } else if let Some(branch) = stmt.as_unless_node() {
                let mut inner = String::new();
                let mut here = false;
                emit(body_of(branch.statements()), src, wanted, &mut inner, &mut here);
                let mut other = String::new();
                if let Some(e) = branch.else_clause() {
                    emit(body_of(e.statements()), src, wanted, &mut other, &mut here);
                }
                *assigns |= here;
                if here || touches_local(&stmt) {
                    out.push_str(&format!("unless {}\n{inner}else\n{other}end\n", text(src, &branch.predicate(), wanted)));
                }
            } else if let Some(call) = stmt.as_call_node()
                && let Some(base) = super::util::constant_id_str(&call.name()).strip_suffix('=').map(str::to_string)
                && let Some(mut path) = call.receiver().as_ref().and_then(|r| config_path_of(r, 0))
            {
                path.push(base);
                if path.as_slice() == wanted
                    && let Some(value) = call.arguments().and_then(|args| args.arguments().iter().next())
                {
                    out.push_str(&format!("__value = ({})\n", text(src, &value, wanted)));
                    *assigns = true;
                }
            } else if roots_at_config(&stmt, 0) {
                // Another setting's statement: this reader neither sets nor reads it.
            } else if touches_local(&stmt) {
                out.push_str(&text(src, &stmt, wanted));
                out.push('\n');
            }
        }
    }
    let result = super::prism::parse(source, file);
    let root = result.node();
    let src = String::from_utf8_lossy(source).into_owned();
    let stmts = root.as_program_node().map(|p| p.statements().body().iter().collect::<Vec<_>>()).unwrap_or_default();
    let mut out = String::new();
    let mut assigns = false;
    emit(stmts, &src, wanted, &mut out, &mut assigns);
    assigns.then_some(out)
}

/// [`extract_config_assignments`] with the framework subsections kept
/// (`config.action_mailer.default_url_options = …`).
fn extract_framework_config_assignments(source: &[u8], file: &str) -> Vec<(Vec<String>, String)> {
    config_assignments(source, file, true)
}

/// Every `Rails.application.config.<framework>.<setting>` an app body reads.
fn framework_config_reads(app: &App) -> std::collections::BTreeSet<(String, String)> {
    use crate::expr::ExprNode;
    fn is_config_root(e: &crate::expr::Expr) -> bool {
        let ExprNode::Send { recv: Some(r), method, args, .. } = &*e.node else { return false };
        if !args.is_empty() {
            return false;
        }
        let rails = |e: &crate::expr::Expr| matches!(&*e.node, ExprNode::Const { path } if path.last().is_some_and(|p| p.as_str() == "Rails"));
        match method.as_str() {
            "config" => matches!(&*r.node, ExprNode::Send { recv: Some(rr), method, .. } if method.as_str() == "application" && rails(rr)),
            "configuration" => rails(r),
            _ => false,
        }
    }
    fn visit(e: &crate::expr::Expr, out: &mut std::collections::BTreeSet<(String, String)>) {
        if let ExprNode::Send { recv: Some(r), method: leaf, args, .. } = &*e.node
            && args.is_empty()
            && let ExprNode::Send { recv: Some(root), method: framework, args: fargs, .. } = &*r.node
            && fargs.is_empty()
            && FRAMEWORK_CONFIG_KEYS.contains(&framework.as_str())
            && is_config_root(root)
        {
            out.insert((framework.as_str().to_string(), leaf.as_str().to_string()));
        }
        e.node.for_each_child(&mut |c| visit(c, out));
    }
    let mut out = std::collections::BTreeSet::new();
    crate::lower::for_each_emit_body_ref(app, &mut |e| visit(e, &mut out));
    out
}

fn config_assignments(source: &[u8], file: &str, framework: bool) -> Vec<(Vec<String>, String)> {
    // Not a conditional one: these callers lift a value as written, and a condition they cannot keep would misstate it.
    conditional_config_assignments(source, file, framework).into_iter().filter(|a| a.condition.is_none()).map(|a| (a.path, a.value)).collect()
}

/// A config assignment as written: its path, its value (with the writes of the locals it reads), and the condition
/// it runs under (`… if cond`, an `unless`, an `if`/`else` branch), if any.
pub(super) struct ConfigAssignment {
    pub path: Vec<String>,
    pub value: String,
    pub condition: Option<String>,
}

pub(super) fn conditional_config_assignments(source: &[u8], file: &str, framework: bool) -> Vec<ConfigAssignment> {
    struct Reads(std::collections::BTreeSet<String>);
    impl<'pr> ruby_prism::Visit<'pr> for Reads {
        fn visit_local_variable_read_node(&mut self, node: &ruby_prism::LocalVariableReadNode<'pr>) {
            self.0.insert(super::util::constant_id_str(&node.name()).to_string());
        }
        fn visit_local_variable_write_node(&mut self, node: &ruby_prism::LocalVariableWriteNode<'pr>) {
            self.0.insert(super::util::constant_id_str(&node.name()).to_string());
            ruby_prism::visit_local_variable_write_node(self, node);
        }
        fn visit_local_variable_operator_write_node(&mut self, node: &ruby_prism::LocalVariableOperatorWriteNode<'pr>) {
            self.0.insert(super::util::constant_id_str(&node.name()).to_string());
            ruby_prism::visit_local_variable_operator_write_node(self, node);
        }
    }
    struct Writes(std::collections::BTreeSet<String>);
    impl<'pr> ruby_prism::Visit<'pr> for Writes {
        fn visit_local_variable_write_node(&mut self, node: &ruby_prism::LocalVariableWriteNode<'pr>) {
            self.0.insert(super::util::constant_id_str(&node.name()).to_string());
            ruby_prism::visit_local_variable_write_node(self, node);
        }
    }
    /// The locals a node writes (`(settings = Global.settings).present?`).
    fn writes(node: &ruby_prism::Node<'_>) -> std::collections::BTreeSet<String> {
        let mut found = Writes(Default::default());
        ruby_prism::Visit::visit(&mut found, node);
        found.0
    }
    /// The locals a node reads or writes.
    fn touches(node: &ruby_prism::Node<'_>) -> std::collections::BTreeSet<String> {
        let mut found = Reads(Default::default());
        ruby_prism::Visit::visit(&mut found, node);
        found.0
    }
    #[derive(Clone)]
    struct Scope {
        // Each earlier statement of the scope that is no config assignment: its text and the locals it touches.
        prior: Vec<(String, std::collections::BTreeSet<String>)>,
    }
    fn text<'a>(src: &'a str, node: &ruby_prism::Node<'_>) -> &'a str {
        let loc = node.location();
        &src[loc.start_offset()..loc.end_offset()]
    }
    // The earlier statements of the scope a read of `locals` needs, in order, with the ones those need.
    fn prelude<'s>(scope: &'s Scope, locals: std::collections::BTreeSet<String>) -> Vec<&'s str> {
        let mut needed = locals;
        let mut out: Vec<&str> = Vec::new();
        for (statement, its) in scope.prior.iter().rev() {
            if its.iter().any(|l| needed.contains(l)) {
                needed.extend(its.iter().cloned());
                out.push(statement);
            }
        }
        out.reverse();
        out
    }
    // A condition as the lifted reader evaluates it: after the writes of the locals it reads (`enabled = false` before
    // `… if enabled`), which the reader's body does not otherwise see.
    fn predicate_text(src: &str, predicate: &ruby_prism::Node<'_>, scope: &Scope) -> String {
        let written = text(src, predicate).to_string();
        let before = prelude(scope, touches(predicate));
        if before.is_empty() {
            return written;
        }
        format!("(\n{}\n{written}\n)", before.join("\n"))
    }
    fn both(outer: &Option<String>, inner: String) -> Option<String> {
        Some(match outer {
            Some(o) => format!("({o}) && ({inner})"),
            None => inner,
        })
    }
    fn walk(
        stmts: Vec<ruby_prism::Node<'_>>,
        src: &str,
        framework: bool,
        condition: &Option<String>,
        // Locals the enclosing conditions write: the value sees the condition's write, not an earlier one.
        bound: &std::collections::BTreeSet<String>,
        scope: &mut Scope,
        out: &mut Vec<ConfigAssignment>,
    ) {
        for stmt in stmts {
            // Config lines sit at the top level of an initializer and
            // inside the Application class body; descend through both
            // rather than the whole expression tree, which is where
            // every other config reader in this file draws the line.
            if let Some(class) = stmt.as_class_node() {
                let mut inner = Scope { prior: Vec::new() };
                walk(class.body().map(super::util::flatten_statements).unwrap_or_default(), src, framework, condition, bound, &mut inner, out);
                continue;
            }
            if let Some(module) = stmt.as_module_node() {
                let mut inner = Scope { prior: Vec::new() };
                walk(module.body().map(super::util::flatten_statements).unwrap_or_default(), src, framework, condition, bound, &mut inner, out);
                continue;
            }
            // The third home, and the one Rails' own generator writes:
            // `Rails.application.configure do … end`. Descending into the
            // block keeps the same discipline as the two above — named
            // containers only, not the whole expression tree.
            if let Some(call) = stmt.as_call_node() {
                if super::util::constant_id_str(&call.name()) == "configure" {
                    if let Some(body) = call
                        .block()
                        .and_then(|b| b.as_block_node())
                        .and_then(|b| b.body())
                    {
                        let mut inner = Scope { prior: Vec::new() };
                        walk(super::util::flatten_statements(body), src, framework, condition, bound, &mut inner, out);
                        continue;
                    }
                }
            }
            // `x.y = v if cond`, `unless`, and an `if`/`else`: the branches' assignments, each under its condition.
            let found_before = out.len();
            if let Some(branch) = stmt.as_if_node() {
                let predicate = predicate_text(src, &branch.predicate(), scope);
                let inner_bound: std::collections::BTreeSet<String> = bound.iter().cloned().chain(writes(&branch.predicate())).collect();
                let bound = &inner_bound;
                let then: Vec<_> = branch.statements().map(|s| s.body().iter().collect()).unwrap_or_default();
                walk(then, src, framework, &both(condition, predicate.clone()), bound, &mut scope.clone(), out);
                if let Some(other) = branch.subsequent() {
                    let negated = both(condition, format!("!({predicate})"));
                    if let Some(e) = other.as_else_node() {
                        let stmts: Vec<_> = e.statements().map(|s| s.body().iter().collect()).unwrap_or_default();
                        walk(stmts, src, framework, &negated, bound, &mut scope.clone(), out);
                    } else {
                        walk(vec![other], src, framework, &negated, bound, &mut scope.clone(), out);
                    }
                }
            } else if let Some(branch) = stmt.as_unless_node() {
                let predicate = predicate_text(src, &branch.predicate(), scope);
                let inner_bound: std::collections::BTreeSet<String> = bound.iter().cloned().chain(writes(&branch.predicate())).collect();
                let bound = &inner_bound;
                let then: Vec<_> = branch.statements().map(|s| s.body().iter().collect()).unwrap_or_default();
                walk(then, src, framework, &both(condition, format!("!({predicate})")), bound, &mut scope.clone(), out);
                if let Some(e) = branch.else_clause() {
                    let stmts: Vec<_> = e.statements().map(|s| s.body().iter().collect()).unwrap_or_default();
                    walk(stmts, src, framework, &both(condition, predicate), bound, &mut scope.clone(), out);
                }
            } else if let Some(call) = stmt.as_call_node()
                // `x.y = v` parses as a call named `y=`.
                && let Some(base) = super::util::constant_id_str(&call.name()).strip_suffix('=').map(str::to_string)
                && let Some(prefix) = if framework {
                    call.receiver().as_ref().and_then(|r| config_path_of(r, 0))
                } else {
                    config_receiver_path(&call.receiver())
                }
                && let Some(value) = call.arguments().and_then(|args| args.arguments().iter().next())
            {
                let mut path = prefix;
                path.push(base);
                // Not the value alone: a local it reads is the scope's, which the lifted reader does not see; the
                // statements that write or change it (`settings[:port] = …`) go with it, in order.
                let before = prelude(scope, touches(&value).into_iter().filter(|l| !bound.contains(l)).collect());
                out.push(ConfigAssignment {
                    path,
                    value: before.iter().map(|w| format!("{w}\n")).collect::<String>() + text(src, &value),
                    condition: condition.clone(),
                });
            }
            if out.len() == found_before {
                let t = text(src, &stmt).to_string();
                scope.prior.push((t, touches(&stmt)));
            }
        }
    }

    let result = super::prism::parse(source, file);
    let root = result.node();
    let src = String::from_utf8_lossy(source).into_owned();
    let mut out = Vec::new();
    let stmts = root
        .as_program_node()
        .map(|p| p.statements().body().iter().collect::<Vec<_>>())
        .unwrap_or_default();
    walk(stmts, &src, framework, &None, &Default::default(), &mut Scope { prior: Vec::new() }, &mut out);
    out
}

/// The receiver chain of a config assignment, as the segments BETWEEN
/// `config` and the assigned key — or `None` when this is not a config
/// assignment at all.
///
/// `config.app_version = …` and `Rails.application.config.app_version =
/// …` (the two spellings, depending on whether the line sits in the
/// Application class body or an initializer) both yield `[]`.
///
/// `config.x.vapid.public_key = …` yields `["x", "vapid"]`. Rails' `x`
/// is an open namespace of nested OrderedOptions — arbitrarily deep, and
/// every level springs into existence on read. Modelling that as objects
/// would mean a nested dynamic bag; FLATTENING the path into one reader
/// name (`x_vapid_public_key`) keeps the lift's whole premise intact —
/// an assignment IS the definition, and every application-level value
/// reads back the same way, as a plain method on `Rails::Application`.
/// `config_reader` flattens the read side identically, so the two halves
/// meet at the same name.
fn config_receiver_path(recv: &Option<ruby_prism::Node<'_>>) -> Option<Vec<String>> {
    let path = config_path_of(recv.as_ref()?, 0)?;
    // Only `config.<key>` and the `x` namespace. A deeper chain that is
    // NOT `x` is a framework subsection (`config.action_mailer.
    // delivery_method`, `config.active_record.*`), and lifting those
    // would contradict this lift's premise: `x` is the namespace Rails
    // documents as the app's own, where an assignment IS the definition.
    // Framework config stays unlifted so a read of it fails visibly
    // rather than resolving to a reader we invented — the same rule
    // `lower::config_reader` states for the read side.
    if path.first().is_some_and(|s| s != "x") {
        return None;
    }
    Some(path)
}

/// Recursive because prism's `Node` is not `Clone` — each hop's receiver
/// is a fresh owned node, so the walk borrows down the stack rather than
/// reassigning a cursor. Depth-bounded; Rails' `x` namespace is
/// arbitrarily deep in principle, two levels in practice.
fn config_path_of(node: &ruby_prism::Node<'_>, depth: usize) -> Option<Vec<String>> {
    if depth > 8 {
        return None;
    }
    let call = node.as_call_node()?;
    let name = super::util::constant_id_str(&call.name()).to_string();
    // `Rails.configuration` is `Rails.application.config`.
    if name == "configuration"
        && call.receiver().is_some_and(|r| r.as_constant_read_node().is_some_and(|c| super::util::constant_id_str(&c.name()) == "Rails"))
    {
        return Some(Vec::new());
    }
    if name == "config" {
        // Anchored: bare `config`, or `<recv>.application.config`.
        let anchored = match call.receiver() {
            None => true,
            Some(inner) => inner
                .as_call_node()
                .is_some_and(|c| super::util::constant_id_str(&c.name()) == "application"),
        };
        return anchored.then(Vec::new);
    }
    // A non-`config` hop counts only if the chain below it reaches
    // `config` — and only as a bare reader, never a call with arguments.
    if call.arguments().is_some_and(|a| a.arguments().iter().count() > 0) {
        return None;
    }
    let inner = call.receiver()?;
    let mut segments = config_path_of(&inner, depth + 1)?;
    segments.push(name);
    Some(segments)
}

/// A Symbol source as Rails' `ContentSecurityPolicy::MAPPINGS` writes it
/// (actionpack 8.1.4).
pub(crate) fn csp_source_mapping(symbol: &str) -> Option<&'static str> {
    Some(match symbol {
        "self" => "'self'",
        "unsafe_eval" => "'unsafe-eval'",
        "wasm_unsafe_eval" => "'wasm-unsafe-eval'",
        "unsafe_hashes" => "'unsafe-hashes'",
        "unsafe_inline" => "'unsafe-inline'",
        "none" => "'none'",
        "http" => "http:",
        "https" => "https:",
        "data" => "data:",
        "mediastream" => "mediastream:",
        "allow_duplicates" => "'allow-duplicates'",
        "blob" => "blob:",
        "filesystem" => "filesystem:",
        "report_sample" => "'report-sample'",
        "script" => "'script'",
        "strict_dynamic" => "'strict-dynamic'",
        "ws" => "ws:",
        "wss" => "wss:",
        _ => return None,
    })
}

/// `config.content_security_policy_nonce_generator = ->(request) { … }` and `config.content_security_policy_nonce_directives
/// = %w[…]`: the application methods the request's nonce reads (runtime/ruby/rails.rb has Rails' defaults: no generator,
/// `script-src` and `style-src`). A generator that is not a one-parameter lambda literal, or directives that are not a
/// literal list of strings, leaves the defaults, as the ledger reports the line.
pub(super) fn content_security_policy_nonce_methods(source: &[u8], file: &str) -> Option<String> {
    let mut out = String::new();
    for (segments, value) in extract_framework_config_assignments(source, file) {
        match segments.as_slice() {
            [key] if key == "content_security_policy_nonce_generator" => {
                let parsed = super::prism::parse_silent(value.as_bytes());
                let node = parsed.node().as_program_node()?.statements().body().iter().next()?;
                let (param, body) = if let Some(lambda) = node.as_lambda_node() {
                    let params = lambda.parameters()?.as_block_parameters_node()?.parameters()?;
                    let requireds: Vec<_> = params.requireds().iter().collect();
                    let [param] = requireds.as_slice() else { continue };
                    let name = super::util::constant_id_str(&param.as_required_parameter_node()?.name()).to_string();
                    let loc = lambda.body()?.location();
                    (name, value[loc.start_offset()..loc.end_offset()].to_string())
                } else {
                    continue;
                };
                out.push_str("def content_security_policy_nonce_generator?\n  true\nend\n");
                out.push_str(&format!("def content_security_policy_nonce_generated({param})\n  ({body}).to_s\nend\n"));
            }
            [key] if key == "content_security_policy_nonce_directives" => {
                let parsed = super::prism::parse_silent(value.as_bytes());
                let node = parsed.node().as_program_node()?.statements().body().iter().next()?;
                let array = node.as_array_node()?;
                let names: Option<Vec<String>> = array
                    .elements()
                    .iter()
                    .map(|e| e.as_string_node().map(|s| String::from_utf8_lossy(s.unescaped()).into_owned()))
                    .collect();
                let Some(names) = names else { continue };
                let list = names.iter().map(|n| format!("{n:?}")).collect::<Vec<_>>().join(", ");
                out.push_str(&format!("def content_security_policy_nonce_directives\n  [{list}]\nend\n"));
            }
            _ => {}
        }
    }
    (!out.is_empty()).then_some(out)
}

/// `config.content_security_policy do |policy| policy.script_src :self end`,
/// including the `unless ENV["DISABLE_CONTENT_SECURITY_POLICY"]` guard
/// when the file has one. `None` when the block names no literal source.
pub(super) fn content_security_policy_method(source: &str) -> Option<String> {
    let start = source.find("content_security_policy")?;
    let mut directives: Vec<(String, Vec<String>)> = Vec::new();
    for line in source[start..].lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        if line.starts_with("end") {
            break;
        }
        let Some(rest) = line.strip_prefix("policy.") else { continue };
        let name_end = rest.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(rest.len());
        let name = &rest[..name_end];
        if name.is_empty() {
            continue;
        }
        let args = rest[name_end..].trim().trim_end_matches(')');
        let mut sources = Vec::new();
        for arg in args.split(',') {
            let arg = arg.trim().trim_end_matches(',');
            if arg.is_empty() {
                continue;
            }
            let quoted = if let Some(sym) = arg.strip_prefix(':') {
                match csp_source_mapping(sym) {
                    Some(source) => source.to_string(),
                    // An unknown symbol is not a source we can quote.
                    // Dropping it keeps the directive honest; inventing
                    // the bare word would ship a policy the app did not write.
                    None => continue,
                }
            } else if arg.len() >= 2
                && ((arg.starts_with('"') && arg.ends_with('"'))
                    || (arg.starts_with('\'') && arg.ends_with('\'')))
            {
                arg[1..arg.len() - 1].to_string()
            } else {
                continue;
            };
            sources.push(quoted);
        }
        if !sources.is_empty() {
            directives.push((name.replace('_', "-"), sources));
        }
    }
    if directives.is_empty() {
        return None;
    }
    let guarded = source.contains("DISABLE_CONTENT_SECURITY_POLICY");
    let mut body = String::from("def content_security_policy\n");
    if guarded {
        body.push_str("  return nil if ENV[\"DISABLE_CONTENT_SECURITY_POLICY\"] == \"true\"\n");
    }
    body.push_str("  policy = ActionDispatch::ContentSecurityPolicy.new\n");
    for (name, sources) in directives {
        let list = sources.iter().map(|s| format!("{s:?}")).collect::<Vec<_>>().join(", ");
        body.push_str(&format!("  policy.set_directive({name:?}, [{list}])\n"));
    }
    body.push_str("  policy\nend\n");
    Some(body)
}

/// Pretty `{"imports":{…}}` for `Rails.application.importmap_json`.
///
/// The bytes are the script body `javascript_importmap_tags` embeds
/// (`action_view/view_helpers.rb`: 2-space indent, one pin per line,
/// `": "` between name and path). Campfire hashes that body into
/// `script-src`. A compact encoding is a different hash, and the
/// browser then blocks the page's own import map. Pin paths are
/// already `/assets/…` from importmap ingest, in the same order
/// `Importmap.pins` emits.
pub(super) fn importmap_json_method(pins: &[crate::app::ImportmapPin]) -> Option<String> {
    if pins.is_empty() {
        return None;
    }
    let mut json = String::from("{\n  \"imports\": {\n");
    for (i, pin) in pins.iter().enumerate() {
        if i > 0 {
            json.push_str(",\n");
        }
        json.push_str("    \"");
        json.push_str(&json_escape(&pin.name));
        json.push_str("\": \"");
        json.push_str(&json_escape(&pin.path));
        json.push('"');
    }
    json.push_str("\n  }\n}");
    Some(format!("def importmap_json\n  {json:?}\nend\n"))
}

fn json_escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

/// Result of scanning an initializer for `video_preview_arguments`.
pub(super) enum VideoPreviewArgsExtract {
    Absent,
    Value(String),
    /// Assignment present but not a pure string-literal concatenation.
    Unsupported,
}

/// `config.active_storage.video_preview_arguments = "…" \ "…"` —
/// concatenated quoted string literals after the `=` (double or single),
/// the way campfire tip writes the `-vf … -frames:v 1 -f image2` argv.
/// Returns the joined runtime string. Computed RHS forms (`+ ENV…`) are
/// `Unsupported` rather than a wrong joined literal.
pub(super) fn extract_video_preview_arguments(source: &[u8]) -> VideoPreviewArgsExtract {
    let source = String::from_utf8_lossy(source);
    let mut lines = source.lines().peekable();
    while let Some(line) = lines.next() {
        let t = line.trim_start();
        if t.starts_with('#') {
            continue;
        }
        let Some(idx) = t.find("active_storage.video_preview_arguments") else {
            continue;
        };
        let rest = t[idx + "active_storage.video_preview_arguments".len()..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        let mut text = rest.to_string();
        // Line continuations (`\`), RHS starting on the next line, and
        // further quoted pieces until a blank / next config assignment.
        while text.trim_end().ends_with('\\')
            || ruby_string_literals_unclosed(&text)
            || (!text.contains('"') && !text.contains('\'') && lines.peek().is_some())
        {
            let Some(next) = lines.next() else { break };
            let n = next.trim();
            if n.is_empty() || n.starts_with("config.") {
                break;
            }
            text.push(' ');
            text.push_str(n);
        }
        if !rhs_is_only_string_literals_and_continuations(&text) {
            return VideoPreviewArgsExtract::Unsupported;
        }
        let out = join_ruby_string_literals(&text);
        if !out.is_empty() {
            return VideoPreviewArgsExtract::Value(out);
        }
        // Recognized the assignment but found no quoted pieces.
        return VideoPreviewArgsExtract::Unsupported;
    }
    VideoPreviewArgsExtract::Absent
}

/// True when `text` is only `'…'` / `"…"` literals, whitespace, and `\`.
fn rhs_is_only_string_literals_and_continuations(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut saw_literal = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() || b == b'\\' {
            i += 1;
            continue;
        }
        if b != b'"' && b != b'\'' {
            return false;
        }
        saw_literal = true;
        let q = b;
        i += 1;
        while i < bytes.len() {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if bytes[i] == q {
                i += 1;
                break;
            }
            i += 1;
        }
    }
    saw_literal
}

/// True when `text` ends inside an unclosed `'…'` or `"…"` literal.
fn ruby_string_literals_unclosed(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut open: Option<u8> = None;
    while i < bytes.len() {
        if let Some(q) = open {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if bytes[i] == q {
                open = None;
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            open = Some(bytes[i]);
        }
        i += 1;
    }
    open.is_some()
}

/// Join adjacent `'…'` / `"…"` literals in an RHS.
/// Double-quoted: `\\X` → `X`. Single-quoted: only `\\` → `\` and
/// `\'` → `'`; other backslashes (e.g. `\,` in ffmpeg filters) stay.
fn join_ruby_string_literals(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        let q = bytes[i];
        if q != b'"' && q != b'\'' {
            i += 1;
            continue;
        }
        i += 1;
        while i < bytes.len() {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                let next = bytes[i + 1];
                if q == b'\'' {
                    if next == b'\\' || next == b'\'' {
                        out.push(next as char);
                        i += 2;
                        continue;
                    }
                    out.push('\\');
                    out.push(next as char);
                    i += 2;
                    continue;
                }
                out.push(next as char);
                i += 2;
                continue;
            }
            if bytes[i] == q {
                i += 1;
                break;
            }
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

/// Replacement Const from
/// `config.active_storage.previewers = ….map` that swaps
/// `ActiveStorage::Previewer::VideoPreviewer` for another class
/// (`previewer == …VideoPreviewer ? Replacement : previewer`).
/// Returns the replacement's written name (e.g. `TimeLimitedVideoPreviewer`).
/// Full-line comments are stripped so a commented-out swap cannot match;
/// the assignment + `.map` form is required (not a bare class mention).
pub(super) fn extract_video_previewer_replacement(source: &[u8]) -> Option<String> {
    let source = String::from_utf8_lossy(source);
    let active: String = source
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    let Some(assign_at) = active.find("active_storage.previewers") else {
        return None;
    };
    let after_name = active[assign_at + "active_storage.previewers".len()..].trim_start();
    let Some(after_eq) = after_name.strip_prefix('=') else {
        return None;
    };
    if !after_eq.contains(".map") {
        return None;
    }
    let marker = "ActiveStorage::Previewer::VideoPreviewer";
    let Some(idx) = after_eq.find(marker) else {
        return None;
    };
    let after = after_eq[idx + marker.len()..].trim_start();
    let after = after.strip_prefix('?')?.trim_start();
    // `? TimeLimitedVideoPreviewer : previewer` or multiline.
    let name: String = after
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == ':' || *c == '_')
        .collect();
    if name.is_empty() || name == "previewer" {
        return None;
    }
    Some(name)
}

/// The MIME types a `config.active_storage.variable_content_types -=
/// %w[…]` line subtracts, in source order. Line-scanned like the
/// other config reads; the `%w[` literal may start on the next line
/// (campfire breaks after the `-=`), so the scan continues to the
/// closing bracket. Only the subtractive form: an app REPLACING the
/// list (`= %w[…]`) is not read, and keeps Rails' default.
pub(super) fn extract_variable_content_type_exclusions(source: &[u8]) -> Vec<String> {
    let source = String::from_utf8_lossy(source);
    let mut out = Vec::new();
    let mut lines = source.lines();
    while let Some(line) = lines.next() {
        let t = line.trim_start();
        if t.starts_with('#') {
            continue;
        }
        let Some(idx) = t.find("active_storage.variable_content_types") else { continue };
        let rest = t[idx + "active_storage.variable_content_types".len()..].trim_start();
        let Some(rest) = rest.strip_prefix("-=") else { continue };
        let mut text = rest.to_string();
        while !text.contains(']') {
            let Some(next) = lines.next() else { break };
            text.push(' ');
            text.push_str(next.trim());
        }
        let Some(open) = text.find("%w[") else { continue };
        let body = &text[open + 3..];
        let Some(close) = body.find(']') else { continue };
        out.extend(body[..close].split_whitespace().map(|s| s.to_string()));
    }
    out
}

/// One `config.filter_parameters` statement, as
/// [`extract_filter_parameters`] reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FilterParametersLine {
    /// `+= [...]` (`replace: false`) or `= [...]` (`replace: true`) of
    /// Symbol, String and Regexp literals, each as the Ruby source of the
    /// filter: a Symbol or String as its String literal (`"passw"`), a
    /// Regexp as written (`/\bapi_key/i`).
    Literal { replace: bool, filters: Vec<String> },
    /// Any other operand: an interpolated Regexp, a Proc, a computed
    /// list. `replace` is true for a plain `=`, which still discards the
    /// filters before it.
    Computed { replace: bool },
}

/// The `config.filter_parameters` statements of a file, in source order
/// (`Rails.application.config.filter_parameters += [:passw, :email]` in
/// `filter_parameter_logging.rb`, or `config.filter_parameters += [...]`
/// in the Application body). Line-scanned like the other config reads;
/// the operand may span lines, so it grows a line at a time until Prism
/// parses it whole (comments and trailing commas inside the list are
/// Ruby's to skip). `%i[...]` and `%w[...]` lists count as literals.
pub(crate) fn extract_filter_parameters(source: &[u8]) -> Vec<FilterParametersLine> {
    let source = String::from_utf8_lossy(source);
    let lines: Vec<&str> = source.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i].trim_start();
        i += 1;
        if t.starts_with('#') {
            continue;
        }
        let Some(idx) = t.find("config.filter_parameters") else { continue };
        let rest = t[idx + "config.filter_parameters".len()..].trim_start();
        let (replace, rest) = if let Some(r) = rest.strip_prefix("+=") {
            (false, r)
        } else if let Some(r) = rest.strip_prefix('=').filter(|r| !r.starts_with('=')) {
            (true, r)
        } else if filter_parameters_mutation(rest) {
            out.push(FilterParametersLine::Computed { replace: false });
            continue;
        } else {
            // Not a write: an initializer that only reads the list (lobsters' lograge `ParameterFilter.new(…filter_parameters)`)
            continue;
        };
        // The shortest run of lines that parses as one operand. Blank
        // and comment-only lines before it (`+=` ending its line) parse
        // cleanly but hold no operand, so the run grows past them. A
        // statement that never parses stays Computed, and the scan goes
        // on from the next line.
        let mut text = rest.to_string();
        let mut filters = None;
        for end in i..=lines.len() {
            let found = {
                let parsed = ruby_prism::parse(text.as_bytes());
                let has_operand = parsed
                    .node()
                    .as_program_node()
                    .is_some_and(|p| p.statements().body().iter().next().is_some());
                (has_operand && parsed.errors().next().is_none())
                    .then(|| filter_parameter_list(&parsed, &text))
            };
            if found.is_some() {
                filters = found;
                i = end;
                break;
            }
            if end < lines.len() {
                text.push('\n');
                text.push_str(lines[end]);
            }
        }
        out.push(match filters.flatten() {
            Some(filters) => FilterParametersLine::Literal { replace, filters },
            None => FilterParametersLine::Computed { replace },
        });
    }
    out
}

/// Whether what follows `config.filter_parameters` changes the list in
/// place (`<<`, `.push(…)`, `.concat(…)`, a bang method) rather than reads it.
fn filter_parameters_mutation(rest: &str) -> bool {
    if rest.starts_with("<<") {
        return true;
    }
    let Some(call) = rest.strip_prefix('.') else { return false };
    let name: String = call.chars().take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '!' | '?')).collect();
    name.ends_with('!')
        || matches!(name.as_str(), "push" | "append" | "concat" | "unshift" | "prepend" | "insert" | "replace" | "clear" | "delete" | "delete_at" | "delete_if" | "keep_if" | "pop" | "shift" | "fill")
}

/// The filters of an operand that is one `[...]`, `%i[...]` or `%w[...]`
/// literal of Symbols, Strings and plain Regexps, as Ruby source. A
/// Symbol or String is kept only when it is a plain name (letters,
/// digits, `_`, `.`), since it is written back as a String literal.
fn filter_parameter_list(parsed: &ruby_prism::ParseResult<'_>, text: &str) -> Option<Vec<String>> {
    let program = parsed.node();
    let statements: Vec<_> = program.as_program_node()?.statements().body().iter().collect();
    let [operand] = statements.as_slice() else { return None };
    let array = operand.as_array_node()?;
    array
        .elements()
        .iter()
        .map(|element| {
            if element.as_regular_expression_node().is_some() {
                let loc = element.location();
                return Some(text[loc.start_offset()..loc.end_offset()].to_string());
            }
            let name = super::util::symbol_or_string_value(&element)?;
            let plain = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
            plain.then(|| format!("{name:?}"))
        })
        .collect()
}

/// `(Vips.block_untrusted(true) seen, operations named by Vips.block(
/// "<name>", true))` from an initializer. Line-shaped like the
/// content-type trim above: the two calls are one statement each, and
/// only the `true` arms are policy (`false` is libvips' default).
/// Parens are optional (`Vips.block_untrusted true`); a `#` comment
/// does not count. Named blocks accept double or single quotes.
pub(super) fn extract_vips_loader_policy(source: &[u8]) -> (bool, Vec<String>) {
    let source = String::from_utf8_lossy(source);
    let mut untrusted = false;
    let mut blocked = Vec::new();
    for line in source.lines() {
        let t = line.trim_start();
        if t.starts_with('#') {
            continue;
        }
        if let Some(rest) = t.strip_prefix("Vips.block_untrusted") {
            let arg = rest.trim().trim_start_matches('(').trim_end_matches(')').trim();
            if arg.starts_with("true") {
                untrusted = true;
            }
            continue;
        }
        if let Some(rest) = t.strip_prefix("Vips.block") {
            let rest = rest.trim_start();
            let Some(rest) = rest.strip_prefix('(') else { continue };
            let Some(close) = rest.find(')') else { continue };
            let mut parts = rest[..close].splitn(2, ',');
            let name = parts.next().unwrap_or("").trim().trim_matches('"').trim_matches('\'');
            let state = parts.next().unwrap_or("").trim();
            if !name.is_empty() && state == "true" {
                blocked.push(name.to_string());
            }
        }
    }
    (untrusted, blocked)
}

/// `<param>.default_per_page = N` inside a `Kaminari.configure do
/// |<param>| … end` block (top level or under `to_prepare`), the last
/// one winning as it does when Ruby runs the block. `Kaminari.configure`
/// is an input spelling of the default page size, not the feature name.
/// Read off the parse rather than the lines, so an assignment in another
/// config block of the same file (`Rails.application.configure do
/// |config|`) is not mistaken for this default.
///
/// A value that is not a positive Integer literal (a constant, an ENV
/// read) is recognized but not evaluated: it is a survey gap, and this
/// file contributes no page size rather than a guessed one.
fn extract_default_per_page(source: &[u8], file: &str) -> Option<u64> {
    kaminari_default_per_page(source, file).1
}

/// `(recognized, value)`: `recognized` is true when the source holds a
/// `Kaminari.configure do |c| … c.default_per_page = … end` this reader
/// reads (the initializer ledger's definition of "consumed"), whether or
/// not its value is a positive Integer literal.
pub(super) fn kaminari_default_per_page(source: &[u8], file: &str) -> (bool, Option<u64>) {
    let src = String::from_utf8_lossy(source);
    // Cheap skip before parsing: this runs over every initializer, and
    // most never name Kaminari.
    if !src.contains("Kaminari") {
        return (false, None);
    }
    let result = super::prism::parse(source, file);
    let root = result.node();
    let Some(program) = root.as_program_node() else { return (false, None) };
    let mut found = None;
    let mut recognized = false;
    for stmt in initializer_statements(&program) {
        let Some(call) = stmt.as_call_node() else { continue };
        if super::util::constant_id_str(&call.name()) != "configure" {
            continue;
        }
        let Some(recv) = call.receiver() else { continue };
        if !matches!(constant_text(&recv, &src).as_deref(), Some("Kaminari" | "::Kaminari")) {
            continue;
        }
        let Some(block) = call.block().and_then(|b| b.as_block_node()) else { continue };
        let Some(param) = block
            .parameters()
            .and_then(|p| p.as_block_parameters_node())
            .and_then(|p| p.parameters())
            .and_then(|p| p.requireds().iter().next())
            .and_then(|p| p.as_required_parameter_node())
        else {
            continue;
        };
        let param = super::util::constant_id_str(&param.name());
        let Some(body) = block.body().and_then(|b| b.as_statements_node()) else { continue };
        for inner in body.body().iter() {
            let Some(assign) = inner.as_call_node() else { continue };
            if super::util::constant_id_str(&assign.name()) != "default_per_page=" {
                continue;
            }
            let on_param = assign
                .receiver()
                .and_then(|r| r.as_local_variable_read_node())
                .is_some_and(|r| super::util::constant_id_str(&r.name()) == param);
            if !on_param {
                continue;
            }
            recognized = true;
            let Some(args) = assign.arguments() else { continue };
            let args: Vec<_> = args.arguments().iter().collect();
            let [value] = args.as_slice() else { continue };
            let literal = value
                .as_integer_node()
                .and_then(|i| super::util::integer_i64(&i.value()))
                .and_then(|n| u64::try_from(n).ok())
                .filter(|&n| n > 0);
            if literal.is_none() {
                let loc = value.location();
                survey::record(&IngestError::Unsupported {
                    file: file.to_string(),
                    message: format!(
                        "default_per_page is not a positive Integer literal (`{}`); the emitted app does not apply it",
                        &src[loc.start_offset()..loc.end_offset()]
                    ),
                });
            }
            found = literal;
        }
    }
    (recognized, found)
}

/// `forgery_protection_verification_strategy`, app-wide, in Rails'
/// precedence: `config.load_defaults` 8.2+ sets `:header_only`; an
/// explicit `config.action_controller.forgery_protection_verification_
/// strategy = :x` wins over that; and `protect_from_forgery using: :x`
/// in a controller or concern sets it for the controllers that run it.
///
/// Rails keeps the last as a per-controller class attribute. This
/// runtime has one forgery check, so the lift is app-wide: it is
/// exact for the shape apps write (ApplicationController, or a concern
/// it includes — campfire's `Authentication`), and two controllers
/// asking for different strategies leave the default in place rather
/// than pick one. Framework controllers configured from an initializer
/// (`ActiveStorage::BaseController.forgery_…= :x`) are not the app's
/// controllers and are not read.
///
/// `None` = Rails' class default (`header_or_legacy_token`).
/// Does a module under `app/helpers` define `token_tag` as exactly `""`?
fn app_helpers_blank_token_tag<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> bool {
    fn blank_token_tag(node: &ruby_prism::Node<'_>) -> bool {
        if let Some(def) = node.as_def_node() {
            if def.name().as_slice() == b"token_tag" {
                let Some(body) = def.body() else { return false };
                let stmts: Vec<_> = match body.as_statements_node() {
                    Some(s) => s.body().iter().collect(),
                    None => vec![body],
                };
                return stmts.len() == 1
                    && stmts[0].as_string_node().is_some_and(|s| s.unescaped().is_empty());
            }
            return false;
        }
        let mut found = false;
        if let Some(m) = node.as_module_node() {
            if let Some(b) = m.body() {
                found = blank_token_tag(&b);
            }
        } else if let Some(c) = node.as_class_node() {
            if let Some(b) = c.body() {
                found = blank_token_tag(&b);
            }
        } else if let Some(s) = node.as_statements_node() {
            found = s.body().iter().any(|n| blank_token_tag(&n));
        } else if let Some(p) = node.as_program_node() {
            found = blank_token_tag(&p.statements().as_node());
        }
        found
    }
    let helpers = dir.join("app/helpers");
    if !vfs.is_dir(&helpers) {
        return false;
    }
    let Ok(files) = read_rb_files(vfs, &helpers) else { return false };
    files.iter().any(|file| {
        let Ok(source) = vfs.read(file) else { return false };
        let result = super::prism::parse(&source, &file.display().to_string());
        blank_token_tag(&result.node())
    })
}

/// `:header_only` / `:header_or_legacy_token` at the start of `text`.
fn forgery_strategy_value(text: &str) -> Option<String> {
    let v = text.trim().trim_start_matches(':');
    let name: String =
        v.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
    matches!(name.as_str(), "header_only" | "header_or_legacy_token").then_some(name)
}

/// The strategy an explicit `config.action_controller.forgery_protection_
/// verification_strategy = :x` line (already trimmed, not a comment) sets.
pub(super) fn forgery_strategy_line(line: &str) -> Option<String> {
    let rest =
        line.strip_prefix("config.action_controller.forgery_protection_verification_strategy")?;
    rest.trim().strip_prefix('=').and_then(forgery_strategy_value)
}

/// [`App::yjit`](crate::App::yjit), in the order Rails boots: `config/application.rb` in source order
/// (`config.load_defaults` sets the default, `config.yjit = …` replaces it), then
/// `config/environments/<name>.rb` for its own environment, then the initializers, which run after both and so set
/// every environment. Read from the parsed source ([`yjit_steps`]), so comments and strings say nothing.
fn read_yjit<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> crate::app::Yjit {
    use crate::app::{Yjit, YjitDefault};
    let steps = |path: &Path| vfs.read(path).map(|source| yjit_steps(&source)).unwrap_or_default();
    let assigned = |on: Option<bool>| if on == Some(true) { YjitDefault::On } else { YjitDefault::Off };
    let last_set = |steps: Vec<YjitStep>| steps.into_iter().rev().find_map(|step| match step {
        YjitStep::Set(on) => Some(on),
        YjitStep::Defaults(_) => None,
    });
    let mut yjit = Yjit::default();
    for step in steps(&dir.join("config/application.rb")) {
        yjit.default = match step {
            YjitStep::Defaults(v) if v >= 8.1 => YjitDefault::OutsideLocal,
            YjitStep::Defaults(v) if v >= 7.2 => YjitDefault::On,
            YjitStep::Defaults(_) => YjitDefault::Off,
            YjitStep::Set(on) => assigned(on),
        };
    }
    if let Ok(entries) = vfs.read_dir(&dir.join("config/environments")) {
        for path in entries.iter().filter(|p| p.extension().is_some_and(|e| e == "rb")) {
            let Some(name) = path.file_stem().map(|s| s.to_string_lossy().to_string()) else { continue };
            // An unreadable file may turn YJIT off, and off is what the app had before the emitted boot carried it.
            let Ok(source) = vfs.read(path) else {
                yjit.environments.push((name, false));
                continue;
            };
            if let Some(on) = last_set(yjit_steps(&source)) {
                yjit.environments.push((name, on == Some(true)));
            }
        }
        yjit.environments.sort();
    }
    let init_dir = dir.join("config/initializers");
    if vfs.is_dir(&init_dir)
        && let Ok(paths) = read_rb_files(vfs, &init_dir)
    {
        for path in paths {
            if let Some(on) = last_set(steps(&path)) {
                yjit.default = assigned(on);
                yjit.environments.clear();
            }
        }
    }
    yjit
}

/// A statement of one config file that [`read_yjit`] replays.
enum YjitStep {
    /// `config.load_defaults <version>`, outside any condition.
    Defaults(f64),
    /// `config.yjit = <value>`: `Some` for a literal `true` or `false` outside any condition, `None` for any other
    /// value (an options Hash, `ENV[…]`) or any assignment under an `if`, `unless` or `case`, which reads as off: what
    /// the app had before the emitted boot carried the setting.
    Set(Option<bool>),
}

/// The `config.load_defaults` and `config.yjit =` calls of one file, in source order. Only Rails' own receivers
/// count: `config` (`self.config`), `Rails.application.config`, `Rails.configuration`; `config.x.….yjit` is the app's.
fn yjit_steps(source: &[u8]) -> Vec<YjitStep> {
    struct Steps<'s> {
        src: &'s [u8],
        branches: usize,
        out: Vec<YjitStep>,
    }
    impl Steps<'_> {
        fn text(&self, node: &ruby_prism::Node<'_>) -> String {
            let loc = node.location();
            String::from_utf8_lossy(&self.src[loc.start_offset()..loc.end_offset()]).split_whitespace().collect()
        }
        fn receiver_is(&self, call: &ruby_prism::CallNode<'_>, names: &[&str]) -> bool {
            call.receiver().is_some_and(|r| names.contains(&self.text(&r).trim_start_matches("::")))
        }
        fn loop_steps<'pr>(&mut self, predicate: ruby_prism::Node<'pr>, body: Option<ruby_prism::Node<'pr>>, post_test: bool) {
            let (first, rest) = if post_test { (body, Some(predicate)) } else { (Some(predicate), body) };
            if let Some(first) = first {
                ruby_prism::Visit::visit(self, &first);
            }
            self.branches += 1;
            if let Some(rest) = rest {
                ruby_prism::Visit::visit(self, &rest);
            }
            self.branches -= 1;
        }
    }
    impl<'pr> ruby_prism::Visit<'pr> for Steps<'_> {
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            let args: Vec<ruby_prism::Node<'pr>> = node.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
            const CONFIG: &[&str] = &["config", "self.config", "Rails.application.config"];
            match super::util::constant_id_str(&node.name()) {
                "yjit=" if args.len() == 1 && (self.receiver_is(node, CONFIG) || self.receiver_is(node, &["Rails.configuration"])) => {
                    let literal = if args[0].as_true_node().is_some() {
                        Some(true)
                    } else if args[0].as_false_node().is_some() {
                        Some(false)
                    } else {
                        None
                    };
                    self.out.push(YjitStep::Set(literal.filter(|_| self.branches == 0)));
                }
                "load_defaults" if args.len() == 1 && self.branches == 0 && self.receiver_is(node, CONFIG) => {
                    if let Ok(v) = self.text(&args[0]).trim_matches(|c| c == '"' || c == '\'').parse::<f64>() {
                        self.out.push(YjitStep::Defaults(v));
                    }
                }
                _ => {}
            }
            ruby_prism::visit_call_node(self, node);
        }
        fn visit_if_node(&mut self, node: &ruby_prism::IfNode<'pr>) {
            self.branches += 1;
            ruby_prism::visit_if_node(self, node);
            self.branches -= 1;
        }
        fn visit_unless_node(&mut self, node: &ruby_prism::UnlessNode<'pr>) {
            self.branches += 1;
            ruby_prism::visit_unless_node(self, node);
            self.branches -= 1;
        }
        fn visit_case_node(&mut self, node: &ruby_prism::CaseNode<'pr>) {
            self.branches += 1;
            ruby_prism::visit_case_node(self, node);
            self.branches -= 1;
        }
        fn visit_and_node(&mut self, node: &ruby_prism::AndNode<'pr>) {
            self.visit(&node.left());
            self.branches += 1;
            self.visit(&node.right());
            self.branches -= 1;
        }
        fn visit_or_node(&mut self, node: &ruby_prism::OrNode<'pr>) {
            self.visit(&node.left());
            self.branches += 1;
            self.visit(&node.right());
            self.branches -= 1;
        }
        fn visit_rescue_modifier_node(&mut self, node: &ruby_prism::RescueModifierNode<'pr>) {
            self.visit(&node.expression());
            self.branches += 1;
            self.visit(&node.rescue_expression());
            self.branches -= 1;
        }
        fn visit_rescue_node(&mut self, node: &ruby_prism::RescueNode<'pr>) {
            self.branches += 1;
            ruby_prism::visit_rescue_node(self, node);
            self.branches -= 1;
        }
        // A `begin … end while` body runs first and may `break` before its predicate, which is then read as conditional.
        fn visit_while_node(&mut self, node: &ruby_prism::WhileNode<'pr>) {
            let body = node.statements().map(|b| b.as_node());
            self.loop_steps(node.predicate(), body, node.is_begin_modifier());
        }
        fn visit_until_node(&mut self, node: &ruby_prism::UntilNode<'pr>) {
            let body = node.statements().map(|b| b.as_node());
            self.loop_steps(node.predicate(), body, node.is_begin_modifier());
        }
        // Not descended into: boot defines a method or lambda without calling it, so its body sets nothing.
        fn visit_def_node(&mut self, _: &ruby_prism::DefNode<'pr>) {}
        fn visit_lambda_node(&mut self, _: &ruby_prism::LambdaNode<'pr>) {}
    }
    let result = super::prism::parse_silent(source);
    let mut steps = Steps { src: source, branches: 0, out: Vec::new() };
    ruby_prism::Visit::visit(&mut steps, &result.node());
    steps.out
}

/// The version a `config.load_defaults 8.1` / `config.load_defaults(8.1)`
/// line (already trimmed, not a comment) names.
pub(super) fn load_defaults_version(line: &str) -> Option<f64> {
    let rest = line.strip_prefix("config.load_defaults")?;
    let version: String = rest
        .trim()
        .trim_start_matches('(')
        .trim_matches(|c| c == '"' || c == '\'')
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    version.parse::<f64>().ok()
}

fn read_forgery_verification_strategy<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> Option<String> {
    let strategy_value = forgery_strategy_value;
    let code_lines = |bytes: &[u8]| -> Vec<String> {
        String::from_utf8_lossy(bytes)
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.starts_with('#'))
            .collect()
    };
    let mut strategy: Option<String> = None;
    let mut config_files: Vec<Vec<String>> = Vec::new();
    if let Ok(source) = vfs.read(&dir.join("config/application.rb")) {
        let lines = code_lines(&source);
        for line in &lines {
            if let Some(v) = load_defaults_version(line) {
                strategy = (v >= 8.2).then(|| "header_only".to_string());
            }
        }
        config_files.push(lines);
    }
    for sub in ["config/environments/production.rb", "config/initializers"] {
        let path = dir.join(sub);
        let paths = if vfs.is_dir(&path) {
            read_rb_files(vfs, &path).unwrap_or_default()
        } else {
            vec![path]
        };
        for p in paths {
            if let Ok(source) = vfs.read(&p) {
                config_files.push(code_lines(&source));
            }
        }
    }
    for line in config_files.iter().flatten() {
        if let Some(v) = forgery_strategy_line(line) {
            strategy = Some(v);
        }
    }
    let controllers = dir.join("app/controllers");
    if vfs.is_dir(&controllers) {
        let mut asked: Option<String> = None;
        for p in read_rb_files(vfs, &controllers).unwrap_or_default() {
            let Ok(source) = vfs.read(&p) else { continue };
            for line in code_lines(&source) {
                if !line.starts_with("protect_from_forgery") {
                    continue;
                }
                let Some(at) = line.find("using:") else { continue };
                let Some(v) = strategy_value(&line[at + "using:".len()..]) else { continue };
                match &asked {
                    Some(prev) if *prev != v => return strategy.filter(|s| s != "header_or_legacy_token"),
                    _ => asked = Some(v),
                }
            }
        }
        if asked.is_some() {
            strategy = asked;
        }
    }
    strategy.filter(|s| s != "header_or_legacy_token")
}

/// Whether Rails wraps a JSON body for every controller by default
/// (`App::wrap_parameters_by_default`). Railtie soup, read by line scan
/// as `extract_config_time_zone` reads it, in Rails' own precedence:
/// `config.load_defaults` 7.0+ switches the key on; an explicit
/// `config.action_controller.wrap_parameters_by_default = …` (application
/// or an initializer) wins over that; and the pre-7.0 generator's
/// initializer, `wrap_parameters format: [:json]` inside
/// `on_load(:action_controller)`, wraps for every controller too.
fn read_wrap_parameters_by_default<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> bool {
    let code_lines = |bytes: &[u8]| -> Vec<String> {
        String::from_utf8_lossy(bytes)
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.starts_with('#'))
            .collect()
    };
    let mut files: Vec<Vec<String>> = Vec::new();
    let mut default = false;
    if let Ok(source) = vfs.read(&dir.join("config/application.rb")) {
        let lines = code_lines(&source);
        for line in &lines {
            // `config.load_defaults 8.1` and `config.load_defaults(8.1)`.
            if let Some(v) = load_defaults_version(line) {
                default = v >= 7.0;
            }
        }
        files.push(lines);
    }
    let init_dir = dir.join("config/initializers");
    if vfs.is_dir(&init_dir) {
        if let Ok(paths) = read_rb_files(vfs, &init_dir) {
            for path in paths {
                if let Ok(source) = vfs.read(&path) {
                    files.push(code_lines(&source));
                }
            }
        }
    }
    for line in files.iter().flatten() {
        if let Some(v) = wrap_parameters_line(line) {
            default = v;
        }
    }
    default
}

/// The adapter a trimmed, non-comment config line sets
/// `config.active_job.queue_adapter` to, as a name: `= :sidekiq` and
/// `= "sidekiq"` both give `"sidekiq"`. `Some(None)` when the line sets
/// it to something that isn't a literal (`ENV.fetch(...)`), `None` when
/// the line doesn't set it. One definition for the lift and the
/// initializer ledger.
pub(super) fn queue_adapter_line(line: &str) -> Option<Option<String>> {
    let rest = line
        .strip_prefix("Rails.application.config.active_job.queue_adapter")
        .or_else(|| line.strip_prefix("config.active_job.queue_adapter"))?;
    // An assignment, not the `==` or `=~` operators or a rightward
    // assignment (`=> name`), which reads the setting.
    let value = rest.trim_start().strip_prefix('=')?;
    if value.starts_with(['=', '~', '>']) {
        return None;
    }
    let value = value.trim();
    // Drop a trailing comment, with or without a space before its `#`,
    // but not a `#` inside a quoted value.
    let value = match value.chars().next() {
        Some(q @ ('"' | '\'')) => match value[1..].find(q) {
            Some(at) => {
                let (quoted, after) = value.split_at(at + 2);
                let after = after.trim_start();
                if !after.is_empty() && !after.starts_with('#') {
                    return Some(None);
                }
                quoted
            }
            None => value,
        },
        _ => match value.find('#') {
            Some(at) => value[..at].trim(),
            None => value,
        },
    };
    let name = if let Some(sym) = value.strip_prefix(':') {
        sym
    } else if value.len() >= 2
        && ((value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\'')))
    {
        &value[1..value.len() - 1]
    } else {
        return Some(None);
    };
    let literal = !name.is_empty()
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    Some(literal.then(|| name.to_string()))
}

/// The grammar the app's CHECKs are read under, for every reader of its
/// schema. SQLite's own needs `config/database.yml`, as
/// `database_configurations` resolves it, to say SQLite throughout: the
/// test environment has a primary, every configuration names sqlite3, and
/// none was left out as unresolved or takes a computed `url:`. A file that
/// says less, or no file, keeps the portable grammar, since some database
/// of the app may not be SQLite. So does a file whose pragmas may set
/// `case_sensitive_like`, to either value: Rails runs it on connect, and
/// it decides what `LIKE` matches.
///
/// A file that names another adapter for any configuration (postgresql,
/// mysql2, trilogy, ...) gives `OtherDatabase`: the portable grammar, with
/// what it can't read left out of the schema and warned about rather than
/// refused, since that text may be the other database's own SQL.
fn schema_expression_dialect<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> crate::schema::generated::GeneratedExpressionDialect {
    use crate::schema::generated::GeneratedExpressionDialect::{OtherDatabase, Portable, Sqlite};
    // Not only `database.yml`: an app that ships its configuration as a sample (lobsters' `database.yml.sample`) names
    // the database it is deployed on there.
    let Some(text) = ["config/database.yml", "config/database.yml.sample", "config/database.yml.example"]
        .iter()
        .find_map(|name| vfs.read_to_string(&dir.join(name)).ok())
    else {
        return Portable;
    };
    let read = super::database_yml::database_configurations(&text, crate::span::FileId(0));
    let sqlite = read.refusals.is_empty()
        && !read.computed_url
        && !read.case_sensitive_like
        && read.databases.iter().any(|d| d.env == "test" && d.primary)
        && read.databases.iter().all(|d| d.adapter == crate::database::DatabaseAdapter::Sqlite3);
    if sqlite {
        Sqlite
    } else if read.databases.iter().any(|d| d.adapter != crate::database::DatabaseAdapter::Sqlite3) {
        OtherDatabase
    } else {
        Portable
    }
}

/// Use the ordinary schema readers for selection too. The normal primary schema
/// pass remains the owner of its facts and diagnostics, including survey gaps.
fn primary_schema_has_queue<V: Vfs + ?Sized>(vfs: &V, dir: &Path, named: Option<&Result<(PathBuf, bool), ()>>) -> bool {
    // A named file is read in the format it was resolved in (`.rb` alone has no extension).
    let (path, sql) = match named {
        Some(Ok((path, sql))) => (path.clone(), *sql),
        Some(Err(())) => return false,
        None => {
            let Some(path) = ["db/schema.rb", "db/structure.sql"].iter()
                .map(|name| dir.join(name)).find(|path| vfs.exists(path)) else { return false };
            let sql = path.extension().is_none_or(|ext| ext != "rb");
            (path, sql)
        }
    };
    let Ok(source) = vfs.read(&path) else { return false };
    let marks = (super::survey::mark(), super::prism::mark());
    let file = path.display().to_string();
    let schema = if sql {
        ingest_structure_sql(&source, &file)
    } else {
        ingest_schema_with_generated_expression_dialect(&source, &file, schema_expression_dialect(vfs, dir))
    };
    let has_queue = schema.is_ok_and(|schema| schema.tables.contains_key(&Symbol::from("solid_queue_jobs")));
    super::survey::rewind(marks.0);
    super::prism::rewind(marks.1);
    has_queue
}

/// Whether the app's own code, or a source gem's, writes `SolidQueue::`.
fn names_solid_queue<V: Vfs + ?Sized>(vfs: &V, dir: &Path, source_gems: &[super::source_gems::SourceGem]) -> bool {
    let mut dirs: Vec<PathBuf> = ["app", "lib", "config"].iter().map(|d| dir.join(d)).collect();
    dirs.extend(source_gems.iter().flat_map(|gem| gem.source_dirs()));
    dirs.iter().any(|root| {
        vfs.is_dir(root)
            && read_rb_files(vfs, root).unwrap_or_default().iter().any(|file| {
                vfs.read(file).is_ok_and(|text| text.windows(12).any(|w| w == b"SolidQueue::"))
            })
    })
}

/// `App::queue_adapter`: `config/application.rb`, then
/// `config/environments/production.rb`, then `config/initializers`, by
/// line scan as `read_forgery_verification_strategy` reads them. The
/// last setting wins, and a last setting that isn't a literal leaves the
/// adapter unknown (`None`) rather than falling back to an earlier one.
fn read_queue_adapter<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> Option<String> {
    let mut adapter: Option<String> = None;
    for sub in ["config/application.rb", "config/environments/production.rb", "config/initializers"] {
        let path = dir.join(sub);
        let paths = if vfs.is_dir(&path) {
            read_rb_files(vfs, &path).unwrap_or_default()
        } else {
            vec![path]
        };
        for p in paths {
            let Ok(source) = vfs.read(&p) else { continue };
            for line in String::from_utf8_lossy(&source).lines() {
                let line = line.trim();
                if line.starts_with('#') {
                    continue;
                }
                if let Some(set) = queue_adapter_line(line) {
                    adapter = set;
                }
            }
        }
    }
    adapter
}

/// The adapter `apply_application_job_queue_adapter` will settle on, read
/// before ingest: ApplicationJob's own literal `self.queue_adapter =`, the
/// last one winning, over the config files'.
fn effective_queue_adapter<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> Option<String> {
    let mut set: Option<Option<String>> = None;
    if let Ok(source) = vfs.read(&dir.join("app/jobs/application_job.rb")) {
        let parsed = super::prism::parse_silent(&source);
        for (_, class) in super::util::find_all_classes_with_scope(&parsed.node()) {
            if super::util::constant_path_of(&class.constant_path()).as_deref() != Some(&["ApplicationJob".to_string()]) {
                continue;
            }
            let Some(body) = class.body() else { continue };
            for stmt in super::util::flatten_statements(body) {
                let Some(call) = stmt.as_call_node() else { continue };
                if super::util::constant_id_str(&call.name()) != "queue_adapter="
                    || !call.receiver().is_some_and(|r| r.as_self_node().is_some())
                {
                    continue;
                }
                let args: Vec<_> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
                set = Some(match args.as_slice() {
                    [arg] => super::util::symbol_value(arg)
                        .or_else(|| arg.as_string_node().map(|s| String::from_utf8_lossy(s.unescaped()).into_owned())),
                    _ => None,
                });
            }
        }
    }
    set.unwrap_or_else(|| read_queue_adapter(vfs, dir))
}

/// `self.queue_adapter = :name` in `ApplicationJob`'s class body. Rails
/// keeps the adapter per job class, and ApplicationJob's covers every
/// job that inherits it, so it overrides the config files' setting, the
/// last assignment winning, and a value that isn't a literal leaves the
/// adapter unknown, as in `read_queue_adapter`. Another job class's own
/// durable setting is not honored yet: its jobs follow the app's adapter,
/// with a warning. The class-side lowering honors literal inline/test adapters.
fn apply_application_job_queue_adapter(app: &mut App) {
    let mut set: Option<Option<String>> = None;
    for lc in &app.library_classes {
        let name = lc.name.0.as_str();
        for call in &lc.unknown_calls {
            let Some(value) = job_queue_adapter(call) else { continue };
            if name == "ApplicationJob" {
                set = Some(value);
            } else if !matches!(value.as_deref(), Some("inline" | "test")) {
                warn_sidekiq(format!(
                    "`self.queue_adapter =` in {name} is not honored yet (only ApplicationJob's is read); its jobs use the app's adapter"
                ));
            } else if let Some(heir) = app.library_classes.iter().find(|other| {
                other.parent.as_ref().is_some_and(|p| p.0.as_str().trim_start_matches("::") == name)
                    && !app.library_classes.iter().any(|same| {
                        same.name == other.name && same.unknown_calls.iter().any(|c| job_queue_adapter(c).is_some())
                    })
            }) {
                // The class-side lowering honors a literal inline/test
                // adapter on the job that sets it, not on a subclass that
                // inherits it: that subclass's jobs still use the app's.
                warn_sidekiq(format!(
                    "`self.queue_adapter =` in {name} is honored for {name} only; {} inherits it and its jobs use the app's adapter",
                    heir.name.0.as_str()
                ));
            }
        }
    }
    if let Some(value) = set {
        app.queue_adapter = value;
    }
}

/// The adapter a job class-body `self.queue_adapter = …` names: the
/// literal's name, `Some(None)` for a value that isn't a Symbol or
/// String literal, `None` for any other call.
fn job_queue_adapter(call: &crate::expr::Expr) -> Option<Option<String>> {
    use crate::expr::{ExprNode, Literal};
    let ExprNode::Send { method, args, .. } = &*call.node else { return None };
    if method.as_str() != "queue_adapter=" || args.len() != 1 {
        return None;
    }
    Some(match &*args[0].node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        _ => None,
    })
}

/// `App::sidekiq_redis`: the `Sidekiq.configure_client` Redis settings
/// in `config/initializers`, the last block that sets them winning, as it
/// does when Rails runs the initializers in order.
///
/// Also the settings that block gives that can't be honored, each a
/// message: errors on a tree that ends up on `:sidekiq`, warnings on any
/// other.
fn read_sidekiq_redis<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> (crate::app::SidekiqRedisConfig, Vec<String>) {
    let mut config = (crate::app::SidekiqRedisConfig::default(), Vec::new());
    let init = dir.join("config/initializers");
    if !vfs.is_dir(&init) {
        return config;
    }
    for path in read_rb_files(vfs, &init).unwrap_or_default() {
        let Ok(source) = vfs.read(&path) else { continue };
        if let Some(found) = sidekiq_client_redis(&source, &path.display().to_string()) {
            config = found;
        }
    }
    config
}

/// The Redis settings a file's `Sidekiq.configure_client do |config|
/// config.redis = { … } end` gives, `None` when the file has no such
/// assignment, with the messages for the keys that can't be honored
/// (`sidekiq_redis_key` says which key does what). A key that changes
/// nothing here, an unknown key, a `url:` or `password:` in a form
/// ingest doesn't read, or a `config.redis =` that isn't a Hash literal
/// is a warning. A tree on `:sidekiq` whose blocks leave it no `url:` is
/// an error (`require_sidekiq_redis_url`): there is no environment
/// fallback.
pub(super) fn sidekiq_client_redis(source: &[u8], file: &str) -> Option<(crate::app::SidekiqRedisConfig, Vec<String>)> {
    let src = String::from_utf8_lossy(source);
    // Cheap skip before parsing, as `kaminari_default_per_page` does.
    if !src.contains("configure_client") {
        return None;
    }
    let result = super::prism::parse(source, file);
    let root = result.node();
    let program = root.as_program_node()?;
    let text = |node: &Node<'_>| {
        let loc = node.location();
        src[loc.start_offset()..loc.end_offset()].to_string()
    };
    let mut found = None;
    for stmt in initializer_statements(&program) {
        let Some(call) = stmt.as_call_node() else { continue };
        if super::util::constant_id_str(&call.name()) != "configure_client" {
            continue;
        }
        let Some(recv) = call.receiver() else { continue };
        if !matches!(constant_text(&recv, &src).as_deref(), Some("Sidekiq" | "::Sidekiq")) {
            continue;
        }
        let Some(block) = call.block().and_then(|b| b.as_block_node()) else { continue };
        let Some(param) = block
            .parameters()
            .and_then(|p| p.as_block_parameters_node())
            .and_then(|p| p.parameters())
            .and_then(|p| p.requireds().iter().next())
            .and_then(|p| p.as_required_parameter_node())
        else {
            continue;
        };
        let param = super::util::constant_id_str(&param.name());
        let Some(body) = block.body().and_then(|b| b.as_statements_node()) else { continue };
        for inner in body.body().iter() {
            let Some(assign) = inner.as_call_node() else { continue };
            if super::util::constant_id_str(&assign.name()) != "redis=" {
                continue;
            }
            let on_param = assign
                .receiver()
                .and_then(|r| r.as_local_variable_read_node())
                .is_some_and(|r| super::util::constant_id_str(&r.name()) == param);
            if !on_param {
                continue;
            }
            let Some(args) = assign.arguments() else { continue };
            let args: Vec<_> = args.arguments().iter().collect();
            let [value] = args.as_slice() else { continue };
            let mut config = crate::app::SidekiqRedisConfig::default();
            let mut refused = Vec::new();
            let Some(hash) = value.as_hash_node() else {
                warn_sidekiq(format!(
                    "`{param}.redis = {}` in {file} is not a Hash literal, so it is not read",
                    text(value)
                ));
                found = Some((config, refused));
                continue;
            };
            // Sidekiq maps `network_timeout:` onto `timeout:` after its
            // own `timeout ||= 3`, so it wins wherever it is written.
            let mut network_timeout = None;
            for element in hash.elements().iter() {
                let Some(pair) = element.as_assoc_node() else {
                    warn_sidekiq(format!("`{}` in {file}'s Sidekiq Redis settings is not read", text(&element)));
                    continue;
                };
                let Some(key) = super::util::symbol_value(&pair.key()) else {
                    warn_sidekiq(format!("`{}` in {file}'s Sidekiq Redis settings is not read", text(&element)));
                    continue;
                };
                let value = pair.value();
                let shown = format!("`{key}: {}` in {file}", text(&value));
                match sidekiq_redis_key(&key, &value, &src) {
                    RedisKey::Url(setting) => config.url = Some(setting),
                    RedisKey::Password(setting) => config.password = Some(setting),
                    RedisKey::Username(setting) => config.username = Some(setting),
                    RedisKey::Db(setting) => config.db = Some(setting),
                    RedisKey::Timeout(seconds) => config.timeout = Some(seconds),
                    RedisKey::NetworkTimeout(seconds) => network_timeout = Some(seconds),
                    RedisKey::ConnectTimeout(seconds) => config.connect_timeout = Some(seconds),
                    RedisKey::ReadTimeout(seconds) => config.read_timeout = Some(seconds),
                    RedisKey::ReconnectAttempts(delays) => config.reconnect_attempts = delays,
                    RedisKey::AsHere => {}
                    RedisKey::Unread(why) => {
                        warn_sidekiq(format!("Sidekiq Redis {shown} is not read: {why}; it is ignored"));
                    }
                    RedisKey::Ignored(why) => {
                        warn_sidekiq(format!("Sidekiq Redis setting `{key}:` in {file} is ignored: {why}"));
                    }
                    RedisKey::Refused(why) => {
                        refused.push(format!("Sidekiq Redis setting `{key}:` in {file} can't be honored: {why}"));
                    }
                    RedisKey::Unknown => warn_sidekiq(format!(
                        "Sidekiq Redis setting `{key}:` in {file} is not supported; it is ignored"
                    )),
                }
            }
            if network_timeout.is_some() {
                config.timeout = network_timeout;
            }
            found = Some((config, refused));
        }
    }
    found
}

/// What one key of a `configure_client` `config.redis = { … }` Hash
/// does here, keyed as Sidekiq 8.1.7 hands it to redis-client.
enum RedisKey {
    /// `url:` and `password:`, each a String literal or a variable.
    Url(crate::app::RedisSetting),
    Password(crate::app::RedisSetting),
    Username(crate::app::RedisSetting),
    Db(crate::app::RedisSetting),
    Timeout(f64),
    NetworkTimeout(f64),
    ConnectTimeout(f64),
    ReadTimeout(f64),
    /// `None` keeps Sidekiq's default of one retry.
    ReconnectAttempts(Option<Vec<f64>>),
    /// A value that asks for what the push already does (`id: nil`,
    /// `ssl: false`, `protocol: 3`).
    AsHere,
    /// A key that is read but changes nothing here, with the reason.
    Ignored(&'static str),
    /// A key this pipeline can't honor: an error on `:sidekiq`, where
    /// ignoring it would connect somewhere, or some way, the app didn't
    /// ask for.
    Refused(String),
    /// A `url:` or `password:` in a form ingest doesn't read.
    Unread(&'static str),
    Unknown,
}

fn sidekiq_redis_key(key: &str, value: &Node<'_>, src: &str) -> RedisKey {
    const STRING_FORMS: &str = "it is not a String literal, ENV[\"NAME\"] or ENV.fetch(\"NAME\"[, \"default\"])";
    const TLS: &str = "TLS is not supported, since Spinel's sp_net has no TLS yet (matz/spinel#1054); \
                       use a redis:// URL, through a local TLS proxy such as stunnel if the server needs TLS";
    const SENTINEL: &str = "Redis Sentinel is not supported: the client connects to the one host in url:";
    let seconds = |key: &str| match number_value(value) {
        Some(n) if n > 0.0 => Ok(n),
        _ => Err(RedisKey::Refused(format!(
            "`{key}:` must be a positive Integer or Float literal, or a Duration literal such as 5.seconds"
        ))),
    };
    let nil_or_false = value.as_nil_node().is_some() || value.as_false_node().is_some();
    match key {
        "url" | "password" => {
            let Some(setting) = redis_setting(value, src) else { return RedisKey::Unread(STRING_FORMS) };
            if key == "url" { RedisKey::Url(setting) } else { RedisKey::Password(setting) }
        }
        "username" => match redis_setting(value, src) {
            Some(setting) => RedisKey::Username(setting),
            None => RedisKey::Refused(
                "`username:` must be a String literal, ENV[\"NAME\"] or ENV.fetch(\"NAME\"[, \"default\"])".to_string(),
            ),
        },
        "db" => match super::util::integer_value(value) {
            Some(n) if n >= 0 => RedisKey::Db(crate::app::RedisSetting::Literal(n.to_string())),
            Some(_) => RedisKey::Refused("`db:` must not be negative".to_string()),
            None => match redis_setting(value, src) {
                // A String literal is emitted as an Integer literal, so it
                // must read as one in plain decimal: `"08"` would emit `08`,
                // which Ruby refuses, and `"010"` would be octal.
                Some(crate::app::RedisSetting::Literal(text)) => match decimal_db(&text) {
                    Some(n) => RedisKey::Db(crate::app::RedisSetting::Literal(n.to_string())),
                    None => RedisKey::Refused(
                        "`db:` must be an Integer, written in decimal without leading zeros".to_string(),
                    ),
                },
                Some(setting) => RedisKey::Db(setting),
                None => RedisKey::Refused(
                    "`db:` is read only as an Integer literal, ENV[\"NAME\"] or ENV.fetch(\"NAME\"[, \"default\"])".to_string(),
                ),
            },
        },
        "timeout" => seconds(key).map_or_else(|e| e, RedisKey::Timeout),
        "network_timeout" => seconds(key).map_or_else(|e| e, RedisKey::NetworkTimeout),
        "connect_timeout" => seconds(key).map_or_else(|e| e, RedisKey::ConnectTimeout),
        "read_timeout" => seconds(key).map_or_else(|e| e, RedisKey::ReadTimeout),
        // Sidekiq's `reconnect_attempts ||= 1` turns `nil` and `false`
        // into one retry; only 0 (or `[]`) turns retrying off.
        "reconnect_attempts" => {
            if nil_or_false {
                return RedisKey::ReconnectAttempts(None);
            }
            if let Some(n) = super::util::integer_value(value).filter(|n| (0..=100).contains(n)) {
                return RedisKey::ReconnectAttempts(Some(vec![0.0; n as usize]));
            }
            let delays: Option<Vec<f64>> = value
                .as_array_node()
                .and_then(|array| array.elements().iter().map(|e| number_value(&e).filter(|n| *n >= 0.0)).collect());
            match delays {
                Some(delays) => RedisKey::ReconnectAttempts(Some(delays)),
                None => RedisKey::Refused(
                    "`reconnect_attempts:` must be an Integer literal from 0 to 100 or an Array of literal delays in seconds".to_string(),
                ),
            }
        }
        // redis-client names the connection with `CLIENT SETNAME`, which
        // the push doesn't send. `id: nil` (the old way to turn Sidekiq 6's
        // naming off) asks for exactly that.
        "id" if value.as_nil_node().is_some() => RedisKey::AsHere,
        "id" => RedisKey::Refused(
            "naming the connection needs CLIENT SETNAME, which spinel-redis does not send yet; leave `id:` out or set it to nil".to_string(),
        ),
        "ssl" if nil_or_false => RedisKey::AsHere,
        "ssl" | "ssl_params" => RedisKey::Refused(TLS.to_string()),
        "sentinels" | "role" | "name" | "master_name" | "sentinel_username" | "sentinel_password" => {
            RedisKey::Refused(SENTINEL.to_string())
        }
        "path" => RedisKey::Refused("unix sockets are not supported; use a redis://host:port URL".to_string()),
        // redis-client lets an explicit `host:` or `port:` win over the
        // URL's, so ignoring one would connect to another server.
        "host" | "port" => RedisKey::Refused(format!("`{key}:` overrides url:'s, and is not read; put it in url:")),
        "namespace" => RedisKey::Refused("Sidekiq 7 and later raise for a namespace; drop it".to_string()),
        "nodes" => RedisKey::Refused("Redis Cluster is not supported, as Sidekiq itself refuses it".to_string()),
        "protocol" if super::util::integer_value(value) == Some(3) => RedisKey::AsHere,
        "protocol" => RedisKey::Refused("Sidekiq 7 and later speak only RESP3 (`protocol: 3`)".to_string()),
        "size" | "pool_timeout" | "pool_name" => RedisKey::Ignored(
            "there is no connection pool: pushes share one connection per process, and the worker opens one per thread",
        ),
        "driver" => RedisKey::Ignored("the client is spinel-redis on spinel and redis-rb on ruby and jruby"),
        "write_timeout" => RedisKey::Ignored("spinel-redis has no write timeout, so a write waits until the socket takes it"),
        "logger" => RedisKey::Ignored("the boot line is the only connection log"),
        _ => RedisKey::Unknown,
    }
}

/// A number literal: an Integer, a Float, or a Duration literal's seconds.
fn number_value(node: &Node<'_>) -> Option<f64> {
    if let Some(n) = super::util::integer_value(node) {
        return Some(n as f64);
    }
    if let Some(n) = node.as_float_node().map(|f| f.value()).filter(|n| n.is_finite()) {
        return Some(n);
    }
    super::util::duration_seconds(node).map(|n| n as f64)
}

/// A Redis setting's value as `RedisSetting` reads it.
/// A `db:` given as a String literal, read as the Integer it names: plain
/// decimal digits, `"0"` or no leading zero, and small enough for an i64.
fn decimal_db(text: &str) -> Option<i64> {
    let decimal = !text.is_empty()
        && text.bytes().all(|b| b.is_ascii_digit())
        && (text == "0" || !text.starts_with('0'));
    if decimal { text.parse().ok() } else { None }
}

fn redis_setting(node: &Node<'_>, src: &str) -> Option<crate::app::RedisSetting> {
    use crate::app::RedisSetting;
    if let Some(literal) = string_literal_value(node) {
        return Some(RedisSetting::Literal(literal));
    }
    let call = node.as_call_node()?;
    let recv = call.receiver()?;
    if !matches!(constant_text(&recv, src).as_deref(), Some("ENV" | "::ENV")) {
        return None;
    }
    if call.block().is_some() {
        return None;
    }
    let args: Vec<_> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
    let strings: Option<Vec<String>> = args.iter().map(string_literal_value).collect();
    let strings = strings?;
    match (super::util::constant_id_str(&call.name()), strings.as_slice()) {
        ("[]", [name]) => Some(RedisSetting::Env(name.clone())),
        ("fetch", [name]) => Some(RedisSetting::EnvFetch { name: name.clone(), default: None }),
        ("fetch", [name, default]) => {
            Some(RedisSetting::EnvFetch { name: name.clone(), default: Some(default.clone()) })
        }
        _ => None,
    }
}

/// An app on `:sidekiq` names its Redis in `Sidekiq.configure_client`.
/// Without a `url:` ingest reads, the push would have nowhere to go:
/// that is an error, not a fallback to `REDIS_PROVIDER`, `REDIS_URL` or
/// localhost, so the app's own config stays the only source of where
/// jobs land.
fn require_sidekiq_redis_url(app: &App) {
    // `url: ""` names nothing: the push would raise at run time, so it
    // is refused here with the rest.
    let empty = matches!(&app.sidekiq_redis.url, Some(crate::app::RedisSetting::Literal(url)) if url.is_empty());
    if app.sidekiq_redis.url.is_some() && !empty {
        return;
    }
    let detail = "an app on `queue_adapter :sidekiq` must name its Redis in config/initializers: \
                  `Sidekiq.configure_client do |config| config.redis = { url: ... } end`, the URL a String \
                  literal, ENV[\"NAME\"] or ENV.fetch(\"NAME\"[, \"default\"]); there is no fallback to \
                  REDIS_PROVIDER, REDIS_URL or localhost";
    super::prism::push(crate::diagnostic::Diagnostic::unsupported(
        crate::span::Span::synthetic(),
        None,
        "Sidekiq",
        detail,
    ));
}

/// An error for a Sidekiq setting, on a tree on `:sidekiq`, that can't
/// be honored.
fn refuse_sidekiq(detail: String) {
    super::prism::push(crate::diagnostic::Diagnostic::unsupported(crate::span::Span::synthetic(), None, "Sidekiq", detail));
}

/// config/cable.yml's solid_cable database, as the file that
/// config/database.yml's production configuration names: the one
/// `connects_to` writes to, else the primary, as `SolidCable::Record`
/// connects. Only a SQLite configuration with a literal file is carried;
/// any other keeps broadcasts in each process, with a warning.
fn resolve_solid_cable(databases: &[crate::database::Database], mut config: crate::app::CableSolidConfig) -> Option<crate::app::CableSolidConfig> {
    let found = databases.iter().find(|d| {
        d.env == "production" && config.database.as_ref().map_or(d.primary, |name| &d.name == name)
    });
    let named = config.database.as_ref().map_or_else(|| "the primary".to_string(), |name| format!("`{name}`"));
    let file = found.filter(|d| d.adapter == crate::database::DatabaseAdapter::Sqlite3).and_then(|d| d.database.clone());
    match file {
        Some(file) if !file.is_empty() && file != ":memory:" && !file.starts_with("file:") => {
            config.database_file = file;
            Some(config)
        }
        _ => {
            warn_solid_cable(format!(
                "config/cable.yml's solid_cable writes to {named}, which config/database.yml's production section does not name as a SQLite file: broadcasts stay in the process that makes them"
            ));
            None
        }
    }
}

/// A warning about what ingest reads from config/cable.yml's solid_cable.
fn warn_solid_cable(detail: String) {
    let mut d = crate::diagnostic::Diagnostic::unsupported(crate::span::Span::synthetic(), None, "solid_cable", detail);
    d.severity = crate::diagnostic::Severity::Warning;
    super::prism::push(d);
}

/// A warning about what ingest reads from the app's Sidekiq settings.
fn warn_sidekiq(detail: String) {
    let mut d = crate::diagnostic::Diagnostic::unsupported(crate::span::Span::synthetic(), None, "Sidekiq", detail);
    d.severity = crate::diagnostic::Severity::Warning;
    super::prism::push(d);
}

/// `ActiveJob::Base.retry_jitter` app-wide (`App::active_job_retry_jitter`),
/// read by line scan in Rails' precedence: `config.load_defaults` 6.1+
/// sets 0.15 (Rails' `new_framework_defaults_6_1`), and an explicit
/// `config.active_job.retry_jitter = <number>` (or
/// `ActiveJob::Base.retry_jitter = <number>`) in config/application.rb,
/// config/environments/production.rb or an initializer wins over that.
fn read_active_job_retry_jitter<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> f64 {
    let code_lines = |bytes: &[u8]| -> Vec<String> {
        String::from_utf8_lossy(bytes)
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.starts_with('#'))
            .collect()
    };
    let mut jitter = 0.0;
    let mut files: Vec<Vec<String>> = Vec::new();
    if let Ok(source) = vfs.read(&dir.join("config/application.rb")) {
        let lines = code_lines(&source);
        for line in &lines {
            if let Some(v) = load_defaults_version(line) {
                jitter = if v >= 6.1 { 0.15 } else { 0.0 };
            }
        }
        files.push(lines);
    }
    for sub in ["config/environments/production.rb", "config/initializers"] {
        let path = dir.join(sub);
        let paths = if vfs.is_dir(&path) { read_rb_files(vfs, &path).unwrap_or_default() } else { vec![path] };
        for p in paths {
            if let Ok(source) = vfs.read(&p) {
                files.push(code_lines(&source));
            }
        }
    }
    for line in files.iter().flatten() {
        let Some(i) = line.find("active_job.retry_jitter").or_else(|| line.find("ActiveJob::Base.retry_jitter")) else {
            continue;
        };
        let Some((_, v)) = line[i..].split_once('=') else { continue };
        // The whole numeric literal: `0.15`, `1e-2`, `1_0.0`.
        let v: String = v
            .trim()
            .chars()
            .take_while(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '-' | '+' | '_'))
            .filter(|c| *c != '_')
            .collect();
        if let Ok(v) = v.parse::<f64>() {
            jitter = v;
        }
    }
    jitter
}

/// What a trimmed, non-comment config line sets the app-wide
/// `wrap_parameters_by_default` to, or `None` when the line says nothing
/// about it. One definition for the lift and the initializer ledger.
/// `ActionView::Base.remove_hidden_field_autocomplete`, read as `read_wrap_parameters_by_default` reads its key:
/// `config.load_defaults` 8.1+ turns it on, and an explicit `config.action_view.remove_hidden_field_autocomplete = …`
/// (application, production or an initializer, such as the upgrade's `new_framework_defaults_8_1.rb`) wins.
fn read_remove_hidden_field_autocomplete<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> bool {
    read_framework_default(vfs, dir, "action_view.remove_hidden_field_autocomplete", 8.1)
}

/// A boolean framework default `config.load_defaults` `since` or later turns on, which an explicit `config.<key> = …`
/// (application, production or an initializer) overrides.
fn read_framework_default<V: Vfs + ?Sized>(vfs: &V, dir: &Path, key: &str, since: f64) -> bool {
    // Not a trailing comment's assignment (`config.eager_load = true# config.action_view.… = false`).
    let code = |line: &str| -> String {
        let mut quote: Option<char> = None;
        for (i, c) in line.char_indices() {
            match (quote, c) {
                (None, '#') => return line[..i].trim().to_string(),
                (None, '"' | '\'') => quote = Some(c),
                (Some(q), c) if c == q => quote = None,
                _ => {}
            }
        }
        line.trim().to_string()
    };
    let code_lines = |bytes: &[u8]| -> Vec<String> {
        String::from_utf8_lossy(bytes).lines().map(code).filter(|l| !l.is_empty()).collect()
    };
    let mut files: Vec<Vec<String>> = Vec::new();
    let mut on = false;
    let read_application = vfs.read(&dir.join("config/application.rb")).ok();
    let has_application = read_application.is_some();
    if let Some(source) = read_application {
        files.push(code_lines(&source));
    }
    if let Ok(source) = vfs.read(&dir.join("config/environments/production.rb")) {
        files.push(code_lines(&source));
    }
    let init_dir = dir.join("config/initializers");
    if vfs.is_dir(&init_dir)
        && let Ok(paths) = read_rb_files(vfs, &init_dir)
    {
        for path in paths {
            if let Ok(source) = vfs.read(&path) {
                files.push(code_lines(&source));
            }
        }
    }
    // In source order: an assignment ahead of `load_defaults` is replaced by it.
    for (at, line) in files.iter().enumerate().flat_map(|(at, lines)| lines.iter().map(move |l| (at, l))) {
        if at == 0
            && has_application
            && let Some(v) = load_defaults_version(line)
        {
            // Not `on = v >= since`: older defaults never assign the setting, so an explicit one ahead of them stands.
            if v >= since {
                on = true;
            }
            continue;
        }
        // Not `config.x.<key>`: a custom setting of that name is not the framework's.
        if let Some(i) = line.find(key).filter(|&i| line[..i].ends_with("config.")) {
            let rest = line[i..].split_once('=').map(|(_, v)| v.trim()).unwrap_or("");
            // Not a prefix: `= false if ENV[…]` is set only when its condition holds, which is not known here.
            match rest.strip_suffix(';').unwrap_or(rest).trim_end() {
                "true" => on = true,
                "false" => on = false,
                _ => {}
            }
        }
    }
    on
}

pub(super) fn wrap_parameters_line(line: &str) -> Option<bool> {
    if let Some(i) = line.find("action_controller.wrap_parameters_by_default") {
        let rest = line[i..].split_once('=').map(|(_, v)| v.trim()).unwrap_or("");
        if rest.starts_with("true") {
            return Some(true);
        }
        if rest.starts_with("false") {
            return Some(false);
        }
        return None;
    }
    let rest = line.strip_prefix("wrap_parameters format:")?;
    // Receiverless only — `WidgetsController.wrap_parameters …` is
    // that controller's call, not the app-wide on_load default.
    // Format alone (the pre-7 generator); `include:` / `exclude:` /
    // `name:` on the same line are not modeled as the app default.
    if rest.contains("include:") || rest.contains("exclude:") || rest.contains("name:") {
        return None;
    }
    // Exact `:json` / `json` entry — not a substring of `:json_api`.
    Some(wrap_parameters_format_includes_json(rest))
}

/// Whether a `wrap_parameters format: …` argument list names `:json`
/// exactly (Rails' ParamsWrapper check), not a longer synonym such as
/// `:json_api`.
fn wrap_parameters_format_includes_json(rest: &str) -> bool {
    rest.split(|c: char| matches!(c, ',' | '[' | ']' | '(' | ')' | ' ' | '\t'))
        .map(|tok| tok.trim().trim_matches(|c| c == '"' || c == '\''))
        .any(|tok| tok == ":json" || tok == "json")
}

/// `config.action_dispatch.show_exceptions` as the test environment's file
/// sets it: the reader runs that file's assignments of the setting, under the
/// conditions written and with the locals they read, from Rails' default
/// (`:all`), then names the mode: a Symbol names it, `true` is `:all` and
/// `false` is `:none` (the pre-7.1 booleans). None when the file assigns it
/// nowhere, which leaves the runtime's default.
pub(super) fn show_exceptions_method(source: &[u8], file: &str) -> Option<String> {
    let wanted = ["action_dispatch".to_string(), "show_exceptions".to_string()];
    let program = setting_program(source, file, &wanted)?;
    Some(format!(
        "def config_test_show_exceptions\n__value = :all\n{program}case __value\nwhen :none, false then \"none\"\nwhen :rescuable then \"rescuable\"\nelse \"all\"\nend\nend\n"
    ))
}

pub(super) fn extract_config_time_zone(source: &[u8]) -> Option<String> {
    let source = String::from_utf8_lossy(source);
    for line in source.lines() {
        let t = line.trim_start();
        if t.starts_with('#') {
            continue;
        }
        let Some(rest) = t.strip_prefix("config.time_zone") else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        let rest = rest.trim_start();
        let quote = rest.chars().next()?;
        if quote != '"' && quote != '\'' {
            return None;
        }
        let inner = &rest[1..];
        if let Some(end) = inner.find(quote) {
            return Some(inner[..end].to_string());
        }
    }
    None
}

/// Shared test-support modules under `test/test_helpers/`, keyed by
/// module name, filtered to the ones the app's own
/// `test/test_helper.rb` mixes into every test case.
///
/// The filter matters. campfire ships four such modules but includes
/// only three; the fourth, `SystemTestHelper`, is included by
/// `application_system_test_case.rb` and is Capybara all the way down
/// (`visit`, `find`, `fill_in`). Splicing it into every test class
/// would put a pile of permanently-unresolvable dispatch into the
/// emit for methods nothing calls — `test/system/` is out of scope
/// (see the test-file loop above), so nothing would ever reach them.
///
/// Reading the include list rather than globbing the directory is also
/// what makes this track the app: a module the app stops mixing in
/// stops being spliced.
/// Directories where Rails apps place shared test-support modules.
const TEST_HELPER_DIRS: &[&str] = &["test/test_helpers", "test/support"];

fn test_helper_dir_files<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> IngestResult<Vec<PathBuf>> {
    let mut files = Vec::new();
    for rel in TEST_HELPER_DIRS {
        let sub = dir.join(rel);
        if vfs.is_dir(&sub) {
            files.extend(read_rb_files(vfs, &sub)?);
        }
    }
    Ok(files)
}

/// The modules `test/test_helper.rb` mixes into every test case: what
/// its `ActiveSupport::TestCase` reopen includes, and what a
/// `test/test_helpers/` or `test/support/` file includes through an `on_load` hook.
fn test_case_wide_includes<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> IngestResult<Vec<Symbol>> {
    // Which modules get mixed into every test case. `test/test_helper.rb`
    // reopens `ActiveSupport::TestCase` and includes them there; ingest
    // the file as library classes and read that class's include list.
    // An app whose helper file we can't read (or that includes nothing)
    // splices nothing — the tests still ingest, they just don't gain
    // the helper methods, which is the pre-existing behavior.
    let mut wanted: Vec<Symbol> = Vec::new();
    let helper_rb = dir.join("test/test_helper.rb");
    if vfs.exists(&helper_rb) {
        if let Some(source) = read_or_ledger(vfs, &helper_rb)? {
            if let Some(classes) = unwrap_or_record(ingest_library_classes(
                &source,
                &helper_rb.display().to_string(),
            ))? {
                for lc in classes {
                    wanted.extend(lc.includes.iter().map(|c| c.0.clone()));
                }
            }
        }
    }
    // The Rails 8 authentication generator's spelling: the helper file
    // includes ITSELF, at its foot —
    //   ActiveSupport.on_load(:action_dispatch_integration_test) do
    //     include SessionTestHelper
    //   end
    // — and `test/test_helper.rb` only `require_relative`s it.
    for entry in test_helper_dir_files(vfs, dir)? {
        let Some(source) = read_or_ledger(vfs, &entry)? else { continue };
        for name in on_load_test_includes(&source, &entry.display().to_string()) {
            if !wanted.contains(&name) {
                wanted.push(name);
            }
        }
    }
    Ok(wanted)
}

/// Rails' test-case bases, each with the Rails base it inherits from
/// (actionpack, actionmailer, activejob, actionview, actioncable 8.1).
/// `ActiveSupport::TestCase` is the root a reopen can reach.
const RAILS_TEST_BASES: &[(&str, &str)] = &[
    ("ActionDispatch::IntegrationTest", "ActiveSupport::TestCase"),
    ("ActionDispatch::SystemTestCase", "ActiveSupport::TestCase"),
    ("ActionController::TestCase", "ActiveSupport::TestCase"),
    ("ActionMailer::TestCase", "ActiveSupport::TestCase"),
    ("ActiveJob::TestCase", "ActiveSupport::TestCase"),
    ("ActionView::TestCase", "ActiveSupport::TestCase"),
    ("ActionCable::Channel::TestCase", "ActiveSupport::TestCase"),
    ("ActionCable::Connection::TestCase", "ActiveSupport::TestCase"),
    ("ActiveSupport::TestCase", ""),
];

struct ReopenedTestBases {
    bases: Vec<LibraryClass>,
    /// Nested classes/structs declared inside a reopened Rails test base
    /// (e.g. `FakeSamlResponse = Struct.new(:nameid) { ... }` inside
    /// `class ActionDispatch::IntegrationTest`), keyed by the enclosing base
    /// name with the `<Base>::` prefix stripped from the class's name/parent.
    nested: Vec<(String, LibraryClass)>,
}

/// The instance methods, constants, and nested classes `test/test_helper.rb`
/// defines on a Rails test base it reopens (no superclass):
/// `class ActiveSupport::TestCase; def capture_sql` and
/// `class ActionDispatch::IntegrationTest; def sign_in_as(user)`.
fn reopened_test_base_methods<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> IngestResult<ReopenedTestBases> {
    let helper_rb = dir.join("test/test_helper.rb");
    if !vfs.exists(&helper_rb) {
        return Ok(ReopenedTestBases { bases: Vec::new(), nested: Vec::new() });
    }
    let Some(source) = read_or_ledger(vfs, &helper_rb)? else {
        return Ok(ReopenedTestBases { bases: Vec::new(), nested: Vec::new() });
    };
    let Some(classes) = unwrap_or_record(ingest_library_classes(&source, &helper_rb.display().to_string()))? else {
        return Ok(ReopenedTestBases { bases: Vec::new(), nested: Vec::new() });
    };
    let mut reopened: Vec<LibraryClass> = Vec::new();
    let mut nested: Vec<(String, LibraryClass)> = Vec::new();
    for lc in classes {
        let name = lc.name.0.as_str().trim_start_matches("::").to_string();
        if !lc.is_module
            && lc.parent.is_none()
            && RAILS_TEST_BASES.iter().any(|(base, _)| *base == name.as_str())
        {
            if lc.methods.iter().any(|m| m.receiver == MethodReceiver::Instance) || !lc.constants.is_empty() {
                reopened.push(lc);
            }
            continue;
        }
        if let Some((base, _)) = RAILS_TEST_BASES
            .iter()
            .find(|(base, _)| name.starts_with(base) && name[base.len()..].starts_with("::"))
        {
            let prefix = format!("{base}::");
            let short = name.strip_prefix(&prefix).unwrap_or(&name).to_string();
            let mut inner = lc;
            inner.name = crate::ident::ClassId(Symbol::from(short.as_str()));
            if let Some(parent) = &inner.parent {
                let p = parent.0.as_str().trim_start_matches("::");
                if let Some(rest) = p.strip_prefix(&prefix) {
                    inner.parent = Some(crate::ident::ClassId(Symbol::from(rest)));
                }
            }
            for m in &mut inner.methods {
                restore_source_keywords(&mut m.params);
            }
            nested.push(((*base).to_string(), inner));
        }
    }
    // A reopened method whose `super` reaches a farther reopened base's
    // definition of the name (`IntegrationTest#value` calling
    // `ActiveSupport::TestCase#value`): the splice copies the nearer one
    // alone onto the test, so its `super` would have no target.
    let base = |lc: &LibraryClass| lc.name.0.as_str().trim_start_matches("::").to_string();
    // Only the definition the splice keeps: a base's last `def` of a name,
    // across its openings (`reopened` is in source order). A default runs
    // `super` too when a call leaves its argument out.
    let reaches_super = |m: &crate::dialect::MethodDef| {
        calls_super(&m.body) || m.params.iter().filter_map(|p| p.default.as_ref()).any(calls_super)
    };
    for (i, lc) in reopened.iter().enumerate() {
        for (j, m) in lc.methods.iter().enumerate().filter(|(_, m)| m.receiver == MethodReceiver::Instance && reaches_super(m)) {
            let redefined = lc.methods[j + 1..].iter().any(|later| later.receiver == MethodReceiver::Instance && later.name == m.name)
                || reopened[i + 1..].iter().any(|later| {
                    base(later) == base(lc) && later.methods.iter().any(|l| l.receiver == MethodReceiver::Instance && l.name == m.name)
                });
            if redefined {
                continue;
            }
            let mut current = RAILS_TEST_BASES.iter().find(|(b, _)| *b == base(lc)).map(|(_, parent)| parent.to_string());
            while let Some(name) = current.filter(|n| !n.is_empty()) {
                if reopened.iter().any(|far| base(far) == name && far.methods.iter().any(|f| f.receiver == MethodReceiver::Instance && f.name == m.name)) {
                    super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                        m.name_span,
                        None,
                        "test helper super",
                        format!(
                            "`{}#{}` calls `super` into `{name}#{}`, which test_helper.rb also reopens: each test gets the nearer method alone, so its `super` would reach nothing",
                            base(lc),
                            m.name.as_str(),
                            m.name.as_str()
                        ),
                    ));
                    break;
                }
                current = RAILS_TEST_BASES.iter().find(|(b, _)| *b == name).map(|(_, parent)| parent.to_string());
            }
        }
    }
    Ok(ReopenedTestBases { bases: reopened, nested })
}

/// Carry nested classes/structs defined inside reopened Rails test bases
/// (e.g. `FakeSamlResponse` on `ActionDispatch::IntegrationTest`) onto test
/// classes that inherit from that base and reference them.
fn carry_reopened_base_nested_classes(
    tm: &mut TestModule,
    bases: &[TestModule],
    nested: &[(String, LibraryClass)],
) {
    if nested.is_empty() {
        return;
    }
    let mut ancestors: Vec<String> = Vec::new();
    let mut current = tm.parent.as_ref().map(|p| p.0.as_str().trim_start_matches("::").to_string());
    while let Some(name) = current {
        if ancestors.contains(&name) {
            break;
        }
        ancestors.push(name.clone());
        current = match bases.iter().find(|b| b.name.0.as_str() == name) {
            Some(base) => base.parent.as_ref().map(|p| p.0.as_str().trim_start_matches("::").to_string()),
            None => RAILS_TEST_BASES
                .iter()
                .find(|(base, _)| *base == name)
                .map(|(_, parent)| parent.to_string())
                .filter(|p| !p.is_empty()),
        };
    }
    let candidates: Vec<(&str, &LibraryClass)> = nested
        .iter()
        .filter(|(base, _)| ancestors.iter().any(|a| a == base))
        .map(|(base, lc)| (base.as_str(), lc))
        .collect();
    if candidates.is_empty() {
        return;
    }
    let mut ignored = crate::det::HashSet::default();
    let mut needed = crate::det::HashSet::default();
    collect_test_module_consts(tm, &mut ignored, &mut needed);
    let mut chosen: Vec<usize> = Vec::new();
    loop {
        let mut grew = false;
        for (i, (_, lc)) in candidates.iter().enumerate() {
            if chosen.contains(&i) || !needed.contains(&lc.name.0) {
                continue;
            }
            if let Some(parent) = &lc.parent {
                needed.insert(parent.0.clone());
            }
            for m in &lc.methods {
                collect_referenced_names(&m.body, &mut ignored, &mut needed);
            }
            for (_, v) in &lc.constants {
                collect_referenced_names(v, &mut ignored, &mut needed);
            }
            chosen.push(i);
            grew = true;
        }
        if !grew {
            break;
        }
    }
    // Preserve declaration order from `candidates` so struct base classes stay
    // ahead of the struct class that inherits from them.
    chosen.sort_unstable();
    let mut rewrites: Vec<(Vec<Symbol>, Vec<Symbol>)> = Vec::new();
    for i in chosen {
        let (base, lc) = candidates[i];
        if !tm.inner_classes.iter().any(|c| c.name == lc.name) {
            tm.inner_classes.push(lc.clone());
        }
        let mut from: Vec<Symbol> = base.split("::").map(Symbol::from).collect();
        let to: Vec<Symbol> = lc.name.0.as_str().split("::").map(Symbol::from).collect();
        from.extend(to.iter().cloned());
        rewrites.push((from, to));
    }
    if !rewrites.is_empty() {
        fn rewrite_const_paths(e: &mut crate::expr::Expr, rewrites: &[(Vec<Symbol>, Vec<Symbol>)]) {
            if let crate::expr::ExprNode::Const { path } = &mut *e.node {
                let normalized: Vec<&str> = path
                    .iter()
                    .flat_map(|s| s.as_str().split("::"))
                    .filter(|s| !s.is_empty())
                    .collect();
                if let Some((_, to)) = rewrites.iter().find(|(from, to)| {
                    (from.len() == normalized.len()
                        && from.iter().zip(&normalized).all(|(a, b)| a.as_str() == *b))
                        || (to.len() == normalized.len()
                            && to.iter().zip(&normalized).all(|(a, b)| a.as_str() == *b))
                }) {
                    *path = to.clone();
                    // Detach the span from `test/test_helper.rb` so `const_resolver`
                    // does not re-qualify it under the reopened Rails base class.
                    e.span = crate::span::Span::synthetic();
                }
            }
            e.node.for_each_child_mut(&mut |c| rewrite_const_paths(c, rewrites));
        }
        for t in &mut tm.tests {
            rewrite_const_paths(&mut t.body, &rewrites);
        }
        if let Some(setup) = tm.setup.as_mut() {
            rewrite_const_paths(setup, &rewrites);
        }
        for h in &mut tm.helpers {
            rewrite_const_paths(&mut h.body, &rewrites);
            for p in &mut h.params {
                if let Some(d) = p.default.as_mut() {
                    rewrite_const_paths(d, &rewrites);
                }
            }
        }
        for ic in &mut tm.inner_classes {
            for m in &mut ic.methods {
                rewrite_const_paths(&mut m.body, &rewrites);
            }
            for (_, v) in &mut ic.constants {
                rewrite_const_paths(v, &rewrites);
            }
        }
        for (_, v) in &mut tm.constants {
            rewrite_const_paths(v, &rewrites);
        }
    }
}

fn collect_test_module_consts(
    tm: &TestModule,
    ignored: &mut crate::det::HashSet<Symbol>,
    needed: &mut crate::det::HashSet<Symbol>,
) {
    for t in &tm.tests {
        collect_referenced_names(&t.body, ignored, needed);
    }
    if let Some(setup) = &tm.setup {
        collect_referenced_names(setup, ignored, needed);
    }
    for h in &tm.helpers {
        collect_referenced_names(&h.body, ignored, needed);
        for p in &h.params {
            if let Some(d) = &p.default {
                collect_referenced_names(d, ignored, needed);
            }
        }
    }
    for ic in &tm.inner_classes {
        for m in &ic.methods {
            collect_referenced_names(&m.body, ignored, needed);
        }
        for (_, v) in &ic.constants {
            collect_referenced_names(v, ignored, needed);
        }
    }
    for (_, v) in &tm.constants {
        collect_referenced_names(v, ignored, needed);
    }
}

/// What a test class gains from the helper: the methods reopened onto
/// each Rails base it descends from, the nearest first (Ruby's lookup
/// order), then the modules mixed into every test case. Its ancestry
/// runs through bases the helper itself defines (`class
/// GemCompat::TestCase < ActiveSupport::TestCase`), then Rails' own.
fn test_case_helpers(
    tm: &TestModule,
    bases: &[TestModule],
    reopened: &[LibraryClass],
    shared: &[LibraryClass],
    modules: &[&LibraryClass],
) -> Vec<LibraryClass> {
    // The instance methods of the modules a class includes: they answer
    // ahead of its superclass, the reopened Rails bases and the modules
    // every test case includes, so those do not copy a name over them.
    let included = |owner: &TestModule| -> Vec<Symbol> {
        owner
            .includes
            .iter()
            .filter_map(|i| {
                owner.inner_classes.iter().find(|c| &c.name == i).or_else(|| modules.iter().copied().find(|c| c.is_module && &c.name == i))
            })
            .flat_map(|c| c.methods.iter().filter(|m| m.receiver == MethodReceiver::Instance).map(|m| m.name.clone()))
            .collect()
    };
    let mut shadowed: Vec<Symbol> = included(tm);
    let mut out: Vec<LibraryClass> = Vec::new();
    if !reopened.is_empty() {
        let mut current = tm.parent.as_ref().map(|p| p.0.as_str().trim_start_matches("::").to_string());
        let mut seen: Vec<String> = Vec::new();
        while let Some(name) = current {
            if seen.contains(&name) {
                break;
            }
            // Every opening of the base, the later first: Ruby's last `def`
            // of a name is the method, and the splice takes the first it
            // meets. A name a nearer, app-defined base already defines is
            // that base's, inherited as it is, so the farther one is not
            // copied over it.
            for lc in reopened.iter().rev().filter(|lc| lc.name.0.as_str().trim_start_matches("::") == name) {
                let mut lc = lc.clone();
                lc.methods.retain(|m| !shadowed.contains(&m.name));
                out.push(lc);
            }
            current = match bases.iter().find(|b| b.name.0.as_str() == name) {
                Some(base) => {
                    shadowed.extend(base.helpers.iter().map(|h| h.name.clone()));
                    shadowed.extend(included(base));
                    base.parent.as_ref().map(|p| p.0.as_str().trim_start_matches("::").to_string())
                }
                None => RAILS_TEST_BASES
                    .iter()
                    .find(|(base, _)| *base == name)
                    .map(|(_, parent)| parent.to_string())
                    .filter(|p| !p.is_empty()),
            };
            seen.push(name);
        }
    }
    out.extend(shared.iter().cloned().map(|mut lc| {
        lc.methods.retain(|m| !shadowed.contains(&m.name));
        lc
    }));
    out
}

fn ingest_test_helper_modules<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
) -> IngestResult<Vec<LibraryClass>> {
    let helper_files = test_helper_dir_files(vfs, dir)?;
    if helper_files.is_empty() {
        return Ok(Vec::new());
    }

    let wanted = test_case_wide_includes(vfs, dir)?;
    if wanted.is_empty() {
        return Ok(Vec::new());
    }

    let mut out: Vec<LibraryClass> = Vec::new();
    for entry in helper_files {
        let Some(source) = read_or_ledger(vfs, &entry)? else { continue };
        let Some(classes) =
            unwrap_or_record(ingest_library_classes(&source, &entry.display().to_string()))?
        else {
            continue;
        };
        for lc in classes {
            if wanted.iter().any(|w| w == &lc.name.0) {
                out.push(lc);
            }
        }
    }
    // Include order, so a name defined twice resolves the way Ruby's
    // `include A, B` would.
    out.sort_by_key(|lc| {
        wanted
            .iter()
            .position(|w| w == &lc.name.0)
            .unwrap_or(usize::MAX)
    });
    Ok(out)
}

/// Each `test/test_helpers/` or `test/support/` file that is not spliced into
/// every test case (plus top-level helper modules defined in `test/test_helper.rb`),
/// as (its top-level module/class, every class the file defines).
fn ingest_included_test_helper_files<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    shared: &[LibraryClass],
    test_files: &[PathBuf],
) -> IngestResult<Vec<(crate::ident::ClassId, Vec<LibraryClass>)>> {
    let mut candidates: Vec<(PathBuf, bool)> = test_helper_dir_files(vfs, dir)?
        .into_iter()
        .map(|f| (f, false))
        .collect();
    candidates.extend(test_files.iter().map(|f| (f.clone(), true)));
    let mut out = Vec::new();
    for (entry, in_test_folder) in candidates {
        let Some(source) = read_or_ledger(vfs, &entry)? else { continue };
        // A test folder's file is a helper only when it holds no test
        // class; the test-file pass below reads the others, and reports
        // what it finds there, so this look records nothing: neither
        // its diagnostics nor its survey gaps.
        let mark = super::prism::mark();
        let holds_tests = in_test_folder
            && !super::survey::without_recording(|| ingest_test_files(&source, &entry.display().to_string()))
                .is_ok_and(|tms| tms.is_empty());
        super::prism::rewind(mark);
        if holds_tests {
            continue;
        }
        let Some(classes) =
            unwrap_or_record(ingest_library_classes(&source, &entry.display().to_string()))?
        else {
            continue;
        };
        let Some(top) = classes.iter().find(|c| {
            !c.name.0.as_str().contains("::") && (c.is_module || !in_test_folder)
        }) else {
            continue;
        };
        if shared.iter().any(|lc| lc.name == top.name) {
            continue;
        }
        let top = top.name.clone();
        let mut classes = classes;
        for lc in &mut classes {
            for m in &mut lc.methods {
                restore_source_keywords(&mut m.params);
            }
        }
        out.push((top, classes));
    }
    // Top-level helper modules defined directly in `test/test_helper.rb`
    // (e.g. `module WithoutStuckSessionRule`) that individual tests `include`.
    let helper_rb = dir.join("test/test_helper.rb");
    if vfs.exists(&helper_rb) {
        if let Some(source) = read_or_ledger(vfs, &helper_rb)? {
            if let Some(classes) = unwrap_or_record(ingest_library_classes(
                &source,
                &helper_rb.display().to_string(),
            ))? {
                for mut lc in classes {
                    let name = lc.name.0.as_str().trim_start_matches("::");
                    if !lc.is_module
                        || name.contains("::")
                        || RAILS_TEST_BASES.iter().any(|(b, _)| *b == name)
                        || shared.iter().any(|s| s.name == lc.name)
                        || out.iter().any(|(m, _)| *m == lc.name)
                    {
                        continue;
                    }
                    for m in &mut lc.methods {
                        restore_source_keywords(&mut m.params);
                    }
                    let top = lc.name.clone();
                    out.push((top, vec![lc]));
                }
            }
        }
    }
    Ok(out)
}

/// Undo the library-class flattening of keyword parameters: this code
/// runs only as the test-side Ruby it was written as, called with the
/// keywords its own source passes (`Server.new(**options)`,
/// `server.hung_up?(within: 1)`), so the parameters stay keywords.
fn restore_source_keywords(params: &mut [crate::dialect::Param]) {
    for p in params {
        if p.from_keyword {
            p.from_keyword = false;
            p.keyword = true;
        } else if p.from_kwrest {
            p.from_kwrest = false;
            p.keyword = true;
            p.rest = true;
            p.default = None;
        }
    }
}

/// Carry test-support modules that `tm` either `include`s or references by
/// constant name (e.g. `QueryCountDiff.message(...)`, `HtmlNormalizer.call(...)`).
/// Included modules also expose their `test_*` methods and, when they call
/// assertion helpers, get their instance methods spliced onto `tm` so assertions
/// lower cleanly.
fn carry_included_test_helpers(tm: &mut TestModule, helpers: &[(crate::ident::ClassId, Vec<LibraryClass>)]) {
    let mut ignored = crate::det::HashSet::default();
    let mut referenced_consts = crate::det::HashSet::default();
    collect_test_module_consts(tm, &mut ignored, &mut referenced_consts);

    loop {
        let mut grew = false;
        for (module, classes) in helpers {
            let is_included = tm.includes.contains(module);
            let is_referenced = referenced_consts.contains(&module.0);
            if !is_included && !is_referenced {
                continue;
            }
            let already_carried = tm.inner_classes.iter().any(|c| c.name == *module);
            for lc in classes {
                if !tm.inner_classes.iter().any(|c| c.name == lc.name) {
                    for m in &lc.methods {
                        collect_referenced_names(&m.body, &mut ignored, &mut referenced_consts);
                    }
                    for (_, v) in &lc.constants {
                        collect_referenced_names(v, &mut ignored, &mut referenced_consts);
                    }
                    tm.inner_classes.push(lc.clone());
                    grew = true;
                }
            }
            if is_included && !already_carried {
                if let Some(top) = classes.iter().find(|c| &c.name == module) {
                    // Minitest runs every `test_*` method a test class responds
                    // to, the included module's too (shared tests: `include
                    // SharedTests` with `def test_creates`). Carried but not
                    // listed, it would never run, and the file would pass
                    // without the test.
                    for m in &top.methods {
                        let Some(stem) = m.name.as_str().strip_prefix("test_") else { continue };
                        if m.receiver != MethodReceiver::Instance || !m.params.is_empty() {
                            continue;
                        }
                        let name = stem.replace('_', " ");
                        if !tm.tests.iter().any(|t| t.name == name) {
                            tm.tests.push(crate::dialect::Test { name, body: m.body.clone() });
                        }
                    }
                    let mut called = crate::det::HashSet::default();
                    let mut consts = crate::det::HashSet::default();
                    for m in &top.methods {
                        collect_referenced_names(&m.body, &mut called, &mut consts);
                    }
                    let asserts = called.iter().any(|name| {
                        let name = name.as_str();
                        name.starts_with("assert") || name.starts_with("refute") || name == "flunk"
                    });
                    if asserts {
                        splice_test_helpers(tm, std::slice::from_ref(top));
                    }
                }
            }
        }
        if !grew {
            break;
        }
    }
}

/// Modules a file mixes into the test cases through a top-level
/// `ActiveSupport.on_load(:action_dispatch_integration_test |
/// :active_support_test_case) do include M end`. Every test module is a
/// spliced test case here, so both hooks reach the same place.
fn on_load_test_includes(source: &[u8], file: &str) -> Vec<Symbol> {
    let result = super::prism::parse(source, file);
    let root = result.node();
    let stmts = root
        .as_program_node()
        .map(|p| p.statements().body().iter().collect::<Vec<_>>())
        .unwrap_or_default();
    let src = String::from_utf8_lossy(source).into_owned();
    let text = |loc: ruby_prism::Location<'_>| src[loc.start_offset()..loc.end_offset()].to_string();
    let mut out = Vec::new();
    for stmt in stmts {
        let Some(call) = stmt.as_call_node() else { continue };
        if super::util::constant_id_str(&call.name()) != "on_load" {
            continue;
        }
        if call.receiver().map(|r| text(r.location())).as_deref() != Some("ActiveSupport") {
            continue;
        }
        let hook = call
            .arguments()
            .and_then(|a| a.arguments().iter().next())
            .and_then(|a| a.as_symbol_node().map(|s| String::from_utf8_lossy(s.unescaped()).into_owned()));
        if !matches!(hook.as_deref(), Some("action_dispatch_integration_test" | "active_support_test_case")) {
            continue;
        }
        let Some(block) = call.block().and_then(|b| b.as_block_node()) else { continue };
        let Some(body) = block.body().and_then(|b| b.as_statements_node()) else { continue };
        for inner in body.body().iter() {
            let Some(inc) = inner.as_call_node() else { continue };
            if inc.receiver().is_some() || super::util::constant_id_str(&inc.name()) != "include" {
                continue;
            }
            for arg in inc.arguments().into_iter().flat_map(|a| a.arguments().iter()) {
                if arg.as_constant_read_node().is_some() || arg.as_constant_path_node().is_some() {
                    out.push(Symbol::from(text(arg.location()).trim_start_matches("::")));
                }
            }
        }
    }
    out
}

/// Run the app-wide `ActiveSupport::TestCase` setup ahead of a test
/// module's own — the order Rails' setup callbacks fire in (a
/// superclass's before a subclass's). The module's `setup` is inlined
/// at the head of every test by the lowerer, so prepending here puts
/// the app's statements first in each.
fn splice_test_case_setup(tm: &mut TestModule, case_setup: &crate::expr::Expr) {
    use crate::expr::{Expr, ExprNode};
    let mut exprs = match &*case_setup.node {
        ExprNode::Seq { exprs } => exprs.clone(),
        _ => vec![case_setup.clone()],
    };
    if let Some(own) = tm.setup.take() {
        match *own.node {
            ExprNode::Seq { exprs: own_exprs } => exprs.extend(own_exprs),
            _ => exprs.push(own),
        }
    }
    tm.setup = Some(Expr::new(crate::span::Span::synthetic(), ExprNode::Seq { exprs }));
}

/// Copy shared helper methods onto a test class, the test's own
/// definitions winning on a name collision (Ruby resolves the class
/// body ahead of an included module).
///
/// CONSTANTS COME TOO, and they have to: a helper module's method body
/// reads its own constants by BARE name (Ruby resolves them lexically,
/// inside the module), and once the method is spliced onto the test
/// class that bare name has nowhere to land. campfire's
/// `DnsTestHelper#stub_web_push_dns_resolution` is one line —
/// `stub_dns_resolution(WEB_PUSH_PUBLIC_TEST_IP)` — and without the
/// constant it is a NameError in the SETUP of three test files, 28
/// tests, none of which ever runs a line of its own.
///
/// The test bodies spell the same constant the other way,
/// `DnsTestHelper::WEB_PUSH_PUBLIC_TEST_IP`, because an `include` does
/// NOT bring a module's constants into the including class's lexical
/// scope — so both spellings are real Ruby and both have to resolve.
/// The qualified one is rewritten to the bare one here rather than by
/// keeping the module around, so there is exactly one definition of the
/// value in the emitted file.
pub(super) fn splice_test_helpers(tm: &mut TestModule, helpers: &[LibraryClass]) {
    // Candidate pool: every shared instance method the class does not
    // already define itself (its own definition wins, as Ruby's class
    // body beats an included module).
    let mut pool: Vec<(&LibraryClass, &crate::dialect::MethodDef)> = Vec::new();
    for lc in helpers {
        for (i, m) in lc.methods.iter().enumerate() {
            if m.receiver != MethodReceiver::Instance {
                continue;
            }
            // Not an earlier definition a later one in the same module body replaces, as Ruby's last `def` does.
            if lc.methods[i + 1..].iter().any(|later| later.receiver == MethodReceiver::Instance && later.name == m.name) {
                continue;
            }
            if tm.helpers.iter().any(|h| h.name == m.name) {
                continue;
            }
            if tm.tests.iter().any(|t| t.name == m.name.as_str()) {
                continue;
            }
            // Not every module's definition of a name: the one that answers first (`helpers` is in lookup order)
            // is the method, so a call reached through another helper cannot take a later module's.
            if pool.iter().any(|(_, p)| p.name == m.name) {
                continue;
            }
            pool.push((lc, m));
        }
    }

    // Every name the class's OWN code mentions, as reachability roots.
    let mut wanted: crate::det::HashSet<Symbol> = crate::det::HashSet::default();
    let mut consts: crate::det::HashSet<Symbol> = crate::det::HashSet::default();
    for t in &tm.tests {
        collect_referenced_names(&t.body, &mut wanted, &mut consts);
    }
    if let Some(setup) = &tm.setup {
        collect_referenced_names(setup, &mut wanted, &mut consts);
    }
    // A method's body and its parameters' defaults: a default runs when a
    // call leaves its argument out (`def wrapper(value = default_value)`).
    let collect_method = |m: &crate::dialect::MethodDef, wanted: &mut crate::det::HashSet<Symbol>, consts: &mut crate::det::HashSet<Symbol>| {
        collect_referenced_names(&m.body, wanted, consts);
        for default in m.params.iter().filter_map(|p| p.default.as_ref()) {
            collect_referenced_names(default, wanted, consts);
        }
    };
    for h in &tm.helpers {
        collect_method(h, &mut wanted, &mut consts);
    }
    for ic in &tm.inner_classes {
        for m in &ic.methods {
            collect_method(m, &mut wanted, &mut consts);
        }
    }

    // Fixpoint — a helper that IS reached pulls in the helpers it calls.
    // A bare constant two helper modules each define is each module's own: copied under one name, both methods
    // would read one value, so each module's copy gets a name of its own.
    let shared: crate::det::HashSet<Symbol> = helpers
        .iter()
        .flat_map(|lc| lc.constants.iter().map(|(n, _)| n.clone()))
        .filter(|n| helpers.iter().filter(|lc| lc.constants.iter().any(|(c, _)| c == n)).count() > 1)
        .collect();
    // Not `<MODULE>_<NAME>` unchecked: a constant of that name may already exist, and the copy would shadow it.
    let mut in_use: crate::det::HashSet<Symbol> = helpers
        .iter()
        .flat_map(|lc| lc.constants.iter().map(|(n, _)| n.clone()))
        .chain(tm.constants.iter().map(|(n, _)| n.clone()))
        .collect();
    let renames: Vec<Vec<(Symbol, Symbol)>> = helpers
        .iter()
        .map(|lc| {
            lc.constants
                .iter()
                .filter(|(n, _)| shared.contains(n))
                .map(|(n, value)| {
                    let mut to = format!("{}_{}", lc.name.0.as_str().replace("::", "_").to_uppercase(), n.as_str());
                    // An earlier round's copy of this same constant (its value written at this span) keeps its name.
                    while in_use.contains(&Symbol::from(to.as_str())) {
                        let sym = Symbol::from(to.as_str());
                        if tm.constants.iter().any(|(c, v)| *c == sym && v.span == value.span) {
                            break;
                        }
                        to.push('_');
                    }
                    let to = Symbol::from(to.as_str());
                    in_use.insert(to.clone());
                    (n.clone(), to)
                })
                .collect()
        })
        .collect();
    fn rename_consts(e: &mut crate::expr::Expr, renames: &[(Symbol, Symbol)]) {
        if let crate::expr::ExprNode::Const { path } = &mut *e.node
            && let [only] = path.as_mut_slice()
            && let Some((_, to)) = renames.iter().find(|(from, _)| from == only)
        {
            *only = to.clone();
            // Not resolved where its span was written: the module there has no constant of the new name.
            e.span = crate::span::Span::synthetic();
        }
        e.node.for_each_child_mut(&mut |c| rename_consts(c, renames));
    }
    let mut taken: Vec<crate::dialect::MethodDef> = Vec::new();
    loop {
        let mut grew = false;
        for (lc, m) in &pool {
            if taken.iter().any(|t| t.name == m.name) || !wanted.contains(&m.name) {
                continue;
            }
            collect_method(m, &mut wanted, &mut consts);
            let mut m = (*m).clone();
            m.enclosing_class = Some(tm.name.0.clone());
            let own = &renames[helpers.iter().position(|h| std::ptr::eq(h, *lc)).unwrap_or(0)];
            if !own.is_empty() {
                rename_consts(&mut m.body, own);
                for p in &mut m.params {
                    if let Some(d) = p.default.as_mut() {
                        rename_consts(d, own);
                    }
                }
            }
            taken.push(m);
            grew = true;
        }
        if !grew {
            break;
        }
    }
    tm.helpers.extend(taken);

    // `Helper::NAME` reads that helper's constant, under the name the class has it by.
    let qualified: Vec<(Symbol, Symbol, Symbol)> = helpers
        .iter()
        .zip(&renames)
        .flat_map(|(lc, own)| {
            lc.constants
                .iter()
                .map(|(n, _)| {
                    let to = own.iter().find(|(from, _)| from == n).map_or_else(|| n.clone(), |(_, to)| to.clone());
                    (lc.name.0.clone(), n.clone(), to)
                })
                .collect::<Vec<_>>()
        })
        .collect();
    if !qualified.is_empty() {
        for t in &mut tm.tests {
            unqualify_helper_constants(&mut t.body, &qualified);
        }
        if let Some(setup) = tm.setup.as_mut() {
            unqualify_helper_constants(setup, &qualified);
        }
        for h in &mut tm.helpers {
            unqualify_helper_constants(&mut h.body, &qualified);
            for p in &mut h.params {
                if let Some(d) = p.default.as_mut() {
                    unqualify_helper_constants(d, &qualified);
                }
            }
        }
    }

    // Every constant the class can be given, under its name in the class: a shared one by its module's own name.
    let mut offered: Vec<(Symbol, crate::expr::Expr)> = Vec::new();
    for (lc, own) in helpers.iter().zip(&renames) {
        for (name, value) in &lc.constants {
            let to = own.iter().find(|(from, _)| from == name).map_or_else(|| name.clone(), |(_, to)| to.clone());
            if offered.iter().any(|(n, _)| *n == to) || tm.constants.iter().any(|(n, _)| *n == to) {
                continue;
            }
            let mut value = value.clone();
            if !own.is_empty() {
                rename_consts(&mut value, own);
            }
            if !qualified.is_empty() {
                unqualify_helper_constants(&mut value, &qualified);
            }
            offered.push((to, value));
        }
    }
    let mut needed: crate::det::HashSet<Symbol> = crate::det::HashSet::default();
    let mut ignored: crate::det::HashSet<Symbol> = crate::det::HashSet::default();
    for t in &tm.tests {
        collect_referenced_names(&t.body, &mut ignored, &mut needed);
    }
    if let Some(setup) = &tm.setup {
        collect_referenced_names(setup, &mut ignored, &mut needed);
    }
    for h in &tm.helpers {
        collect_referenced_names(&h.body, &mut ignored, &mut needed);
        for p in &h.params {
            if let Some(d) = &p.default {
                collect_referenced_names(d, &mut ignored, &mut needed);
            }
        }
    }
    for ic in &tm.inner_classes {
        for m in &ic.methods {
            collect_referenced_names(&m.body, &mut ignored, &mut needed);
        }
    }
    for (_, value) in &tm.constants {
        collect_referenced_names(value, &mut ignored, &mut needed);
    }
    // Constants follow the methods that survived. A constant's own value can name another, so this settles too.
    let mut chosen: Vec<usize> = Vec::new();
    loop {
        let mut grew = false;
        for (i, (name, value)) in offered.iter().enumerate() {
            if chosen.contains(&i) || !needed.contains(name) {
                continue;
            }
            collect_referenced_names(value, &mut ignored, &mut needed);
            chosen.push(i);
            grew = true;
        }
        if !grew {
            break;
        }
    }
    // Not in discovery order: a value that reads another chosen constant goes after it, or the file stops loading.
    let mut placed: Vec<usize> = Vec::new();
    while placed.len() < chosen.len() {
        let before = placed.len();
        for &i in &chosen {
            if placed.contains(&i) {
                continue;
            }
            let mut reads = crate::det::HashSet::default();
            collect_referenced_names(&offered[i].1, &mut ignored, &mut reads);
            let ready = chosen.iter().all(|&j| j == i || placed.contains(&j) || !reads.contains(&offered[j].0));
            if ready {
                placed.push(i);
            }
        }
        if placed.len() == before {
            placed.extend(chosen.iter().filter(|i| !placed.contains(i)).copied().collect::<Vec<_>>());
        }
    }
    for i in placed {
        tm.constants.push(offered[i].clone());
    }
}

/// Every method-ish and constant name an expression mentions.
///
/// Over-approximates on purpose. A bare zero-arg call can reach the IR
/// as `Var` rather than `Send` depending on how the source spelled it,
/// so both are collected; the cost of a false positive is one helper
/// that stays, and the cost of a false negative is a NameError at
/// runtime. Constants take the LAST path segment, which catches both
/// `WEB_PUSH_PUBLIC_TEST_IP` and `DnsTestHelper::WEB_PUSH_PUBLIC_TEST_IP`
/// — the two spellings the splice has to keep working (see
/// `splice_test_helpers`).
fn collect_referenced_names(
    expr: &crate::expr::Expr,
    methods: &mut crate::det::HashSet<Symbol>,
    consts: &mut crate::det::HashSet<Symbol>,
) {
    use crate::expr::ExprNode as EN;
    match &*expr.node {
        EN::Send { method, .. } => {
            methods.insert(method.clone());
        }
        EN::Var { name, .. } => {
            methods.insert(name.clone());
        }
        EN::Const { path } => {
            if let Some(last) = path.last() {
                consts.insert(last.clone());
            }
        }
        _ => {}
    }
    expr.node
        .for_each_child(&mut |c| collect_referenced_names(c, methods, consts));
}

/// `DnsTestHelper::WEB_PUSH_PUBLIC_TEST_IP` -> `WEB_PUSH_PUBLIC_TEST_IP`
/// for every (module, constant) pair `splice_test_helpers` lifts onto
/// the test class, under the name the class has it by. Two segments
/// only — a deeper path is some other module's constant that happens to
/// share a first segment.
fn unqualify_helper_constants(
    e: &mut crate::expr::Expr,
    qualified: &[(Symbol, Symbol, Symbol)],
) {
    if let crate::expr::ExprNode::Const { path } = &mut *e.node {
        let segs: Vec<&str> = path
            .iter()
            .flat_map(|s| s.as_str().split("::"))
            .filter(|s| !s.is_empty())
            .collect();
        if segs.len() >= 2 {
            let last = segs[segs.len() - 1];
            let owner = &segs[..segs.len() - 1];
            if let Some((_, c, to)) = qualified.iter().find(|(m, c, _)| {
                c.as_str() == last
                    && m.as_str()
                        .trim_start_matches("::")
                        .split("::")
                        .eq(owner.iter().copied())
            }) {
                if to != c {
                    e.span = crate::span::Span::synthetic();
                }
                *path = vec![to.clone()];
            }
        }
    }
    e.node
        .for_each_child_mut(&mut |c| unqualify_helper_constants(c, qualified));
}

/// The block-taking methods an app adds to the routes DSL by prepending
/// (or including) a module into `ActionDispatch::Routing::Mapper`:
///
/// ```ruby
/// ActionDispatch::Routing::Mapper.prepend(Podding::RoutingAnnotations)
/// # ... then in routes.rb:
/// routing_method :main_pod do ... end
/// ```
///
/// Read off the initializers and `lib/` the way Rails loads them: a
/// top-level `Mapper.prepend(Const)`, with `Const` looked up among the
/// ingested modules. The methods that take a block are the DSL scopes;
/// the module's other methods are not.
fn mapper_extension_block_methods<V: Vfs + ?Sized>(
    app: &App,
    vfs: &V,
    dir: &Path,
    engine_dirs: &[PathBuf],
) -> crate::det::HashSet<String> {
    const TARGET: &str = "Routing::Mapper";
    let mut modules: Vec<String> = Vec::new();
    // The app's own, then each in-repo engine's: an engine's `lib` can
    // carry the Mapper extension its own route file draws with.
    let scanned = [dir].into_iter().chain(engine_dirs.iter().map(PathBuf::as_path)).flat_map(|root| {
        ["config/initializers", "lib"].into_iter().map(move |sub| root.join(sub))
    });
    for d in scanned {
        if !vfs.is_dir(&d) {
            continue;
        }
        for entry in read_rb_files(vfs, &d).unwrap_or_default() {
            let Ok(bytes) = vfs.read(&entry) else { continue };
            // Cheap reject before parsing every initializer and lib file.
            if !bytes.windows(TARGET.len()).any(|w| w == TARGET.as_bytes()) {
                continue;
            }
            let file = entry.display().to_string();
            let result = super::prism::parse(&bytes, &file);
            let src = String::from_utf8_lossy(&bytes).into_owned();
            let root = result.node();
            let Some(program) = root.as_program_node() else { continue };
            for stmt in initializer_statements(&program) {
                let Some(call) = stmt.as_call_node() else { continue };
                if !matches!(super::util::constant_id_str(&call.name()), "prepend" | "include") {
                    continue;
                }
                let Some(recv) = call.receiver() else { continue };
                if constant_text(&recv, &src)
                    .map(|t| t.trim_start_matches("::") == format!("ActionDispatch::{TARGET}"))
                    != Some(true)
                {
                    continue;
                }
                let Some(args) = call.arguments() else { continue };
                for arg in args.arguments().iter() {
                    if let Some(name) = constant_text(&arg, &src) {
                        modules.push(name.trim_start_matches("::").to_string());
                    }
                }
            }
        }
    }
    // The DSL's own scoping macros, which the routes ingest handles
    // natively; a same-named override in the extension wraps them and
    // still means the native thing.
    const NATIVE: [&str; 9] = [
        "resources", "resource", "collection", "member", "namespace", "scope", "constraints",
        "concern", "concerns",
    ];
    let mut out = crate::det::HashSet::default();
    for name in modules {
        // Top-level `Mapper.prepend(Const)` resolves `Const` by its
        // written name; a suffix match would also pull in unrelated
        // `Other::Const` modules that share only the final segment.
        for lc in &app.library_classes {
            let full = lc.name.0.as_str();
            if full != name {
                continue;
            }
            for m in &lc.methods {
                if m.receiver == MethodReceiver::Instance
                    && m.block_param.is_some()
                    && !NATIVE.contains(&m.name.as_str())
                {
                    out.insert(m.name.as_str().to_string());
                }
            }
        }
    }
    out
}

// Not left on the declaring base: an abstract base's `enum :state` reads through the subclass's own column reader, which has to know the mapping.
fn inherit_enums(models: &mut [crate::dialect::Model]) {
    let declared: crate::det::HashMap<crate::ident::ClassId, (Option<crate::ident::ClassId>, indexmap::IndexMap<crate::ident::Symbol, Vec<(String, crate::expr::Literal)>>)> =
        models.iter().map(|m| (m.name.clone(), (m.parent.clone(), m.enums.clone()))).collect();
    let defaults: crate::det::HashMap<crate::ident::ClassId, indexmap::IndexMap<crate::ident::Symbol, crate::expr::Literal>> =
        models.iter().map(|m| (m.name.clone(), m.enum_defaults.clone())).collect();
    let validated: crate::det::HashMap<crate::ident::ClassId, Vec<crate::ident::Symbol>> =
        models.iter().map(|m| (m.name.clone(), m.enum_validated.clone())).collect();
    for m in models.iter_mut() {
        // A column the class declares itself keeps its own `validate:`, over an ancestor's.
        let own: Vec<crate::ident::Symbol> = m.enums.keys().cloned().collect();
        let mut current = m.parent.clone();
        for _ in 0..32 {
            let Some(p) = current else { break };
            let Some((grand, enums)) = declared.get(&p) else { break };
            for (col, mapping) in enums {
                m.enums.entry(col.clone()).or_insert_with(|| mapping.clone());
            }
            if let Some(d) = defaults.get(&p) {
                for (col, v) in d {
                    m.enum_defaults.entry(col.clone()).or_insert_with(|| v.clone());
                }
            }
            for col in validated.get(&p).into_iter().flatten() {
                if !own.contains(col) && !m.enum_validated.contains(col) {
                    m.enum_validated.push(col.clone());
                }
            }
            current = grand.clone();
        }
    }
}

/// `config.i18n.default_locale = :xx` in `config/application.rb`, else `en`.
/// The locale a trimmed config line's `config.i18n.default_locale = :xx` names.
pub(super) fn default_locale_line(line: &str) -> Option<String> {
    let rest = line.strip_prefix("config.i18n.default_locale").map(str::trim)?;
    locale_literal(rest.strip_prefix('=')?.trim())
}

fn default_locale<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> String {
    let path = dir.join("config/application.rb");
    let source = vfs.read_to_string(&path).unwrap_or_default();
    source
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .find_map(default_locale_line)
        .unwrap_or_else(|| "en".to_string())
}

/// What a trimmed config line's `config.i18n.available_locales = …` sets:
/// a literal list, or why it cannot be read.
pub(super) fn available_locales_line(line: &str) -> Option<Result<Vec<String>, String>> {
    let value = line.strip_prefix("config.i18n.available_locales")?.trim().strip_prefix('=')?;
    let value = value.split('#').next().unwrap_or("").trim();
    Some(locale_list(value).ok_or_else(|| format!("`available_locales = {value}` is computed at boot")))
}

/// What a trimmed config line's `config.i18n.fallbacks = …` sets: the
/// default locales the Fallbacks backend appends (`true` is the default
/// locale, `[]` none), `None` when it leaves the backend out, or why it
/// cannot be read. A Hash of per-locale chains is not modeled.
pub(super) fn fallbacks_line(line: &str, default: &str) -> Option<Result<Option<Vec<String>>, String>> {
    let value = line.strip_prefix("config.i18n.fallbacks")?.trim().strip_prefix('=')?;
    let value = value.split('#').next().unwrap_or("").trim();
    Some(match value {
        "true" => Ok(Some(vec![default.to_string()])),
        "false" | "nil" => Ok(None),
        // Not the app's default for `I18n.default_locale`: a config file runs before the i18n railtie applies it, so the gem's `:en` is what it reads.
        _ => locale_list(&value.replace("I18n.default_locale", ":en"))
            .map(Some)
            .ok_or_else(|| format!("`fallbacks = {value}` is not a list of locales")),
    })
}

/// A warning about what the app's i18n reads from its gems.
fn warn_i18n(detail: String) {
    let mut d = crate::diagnostic::Diagnostic::unsupported(crate::span::Span::synthetic(), None, "I18n", detail);
    d.severity = crate::diagnostic::Severity::Warning;
    super::prism::push(d);
}

/// Each locale's own plural rule: rails-i18n adds its pluralization
/// module unless `config.rails_i18n.enabled_modules` leaves it out, and
/// `config/locales/plurals.rb` is a file I18n's Pluralization backend
/// reads, which wins where both name a locale.
fn plural_rules<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    lock: Option<&crate::gems::Lockfile>,
    catalog: &crate::i18n::Catalog,
) -> std::collections::BTreeMap<String, String> {
    let mut locales = catalog.locales();
    for other in &catalog.others {
        if !locales.contains(&other.locale) {
            locales.push(other.locale.clone());
        }
    }
    let application = vfs.read_to_string(&dir.join("config/application.rb")).unwrap_or_default();
    let mut out: std::collections::BTreeMap<String, String> = crate::i18n::rails_i18n::plural_rules(lock, &application, &locales).into_iter().collect();
    if let Ok(source) = vfs.read_to_string(&dir.join("config/locales/plurals.rb")) {
        for (locale, rule) in crate::i18n::plural::cldr_rules(&source) {
            if locales.contains(&locale) {
                out.insert(locale, rule.unwrap_or_default());
            }
        }
    }
    out
}

/// `%i[en pl]`, `%w[en pl]`, `[:en, :pl]` or `["en", "pl"]`.
fn locale_list(value: &str) -> Option<Vec<String>> {
    if let Some(rest) = value.strip_prefix("%i").or_else(|| value.strip_prefix("%w")) {
        let inner = rest.strip_prefix(['[', '(']).and_then(|r| r.strip_suffix([']', ')']))?;
        return Some(inner.split_whitespace().map(str::to_string).collect());
    }
    let inner = value.strip_prefix('[')?.strip_suffix(']')?.trim();
    if inner.is_empty() {
        return Some(Vec::new());
    }
    inner.split(',').map(|item| locale_literal(item.trim())).collect()
}

/// `config.i18n.available_locales` and `config.i18n.fallbacks` from
/// `config/application.rb`, and the fallbacks each
/// `config/environments/<env>.rb` sets for itself. With no
/// `available_locales`, the default locale and those the app's own
/// locale files name; the same when it is computed at boot, with why it
/// cannot be read as the third value.
fn locale_settings<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    default: &str,
    files: &[(String, String)],
) -> (Vec<String>, crate::i18n::FallbackPolicy, Option<String>) {
    let lines = |path: &Path| -> Vec<String> {
        let source = vfs.read_to_string(path).unwrap_or_default();
        source.lines().map(str::trim).filter(|l| !l.starts_with('#')).map(str::to_string).collect()
    };
    let mut policy = crate::i18n::FallbackPolicy::default();
    let app_lines = lines(&dir.join("config/application.rb"));
    let mut available_unknown = None;
    let mut available = match app_lines.iter().find_map(|l| available_locales_line(l)) {
        Some(Ok(list)) => list,
        Some(Err(why)) => {
            available_unknown = Some(why);
            crate::i18n::Catalog::file_locales(files)
        }
        None => crate::i18n::Catalog::file_locales(files),
    };
    if !available.iter().any(|l| l == default) {
        available.insert(0, default.to_string());
    }
    match app_lines.iter().find_map(|l| fallbacks_line(l, default)) {
        Some(Ok(setting)) => policy.app = setting,
        Some(Err(why)) => policy.unknown = Some(why),
        None => {}
    }
    let envs_dir = dir.join("config/environments");
    let mut envs = if vfs.is_dir(&envs_dir) { vfs.read_dir(&envs_dir).unwrap_or_default() } else { Vec::new() };
    envs.sort();
    for path in envs {
        let Some(env) = path.file_stem().and_then(|s| s.to_str()).filter(|_| path.extension().is_some_and(|e| e == "rb")) else { continue };
        match lines(&path).iter().find_map(|l| fallbacks_line(l, default)) {
            Some(Ok(setting)) => policy.envs.push((env.to_string(), setting)),
            Some(Err(why)) => policy.unknown = Some(why),
            None => {}
        }
    }
    (available, policy, available_unknown)
}

/// What a trimmed config line's `config.i18n.raise_on_missing_translations = v` sets.
pub(super) fn raise_on_missing_line(l: &str) -> Option<Result<bool, String>> {
    let value = l.strip_prefix("config.i18n.raise_on_missing_translations")?.trim().strip_prefix('=')?;
    let value = value.split('#').next().unwrap_or("").trim();
    Some(match value {
        "true" => Ok(true),
        "false" | "nil" => Ok(false),
        ":strict" => Err("`raise_on_missing_translations = :strict` also raises from ActiveModel, which is not modeled".to_string()),
        _ => Err(format!("`raise_on_missing_translations = {value}` is computed at boot")),
    })
}

/// `config.i18n.raise_on_missing_translations` from `config/application.rb`
/// and each `config/environments/<env>.rb`.
fn missing_policy<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> crate::i18n::MissingPolicy {
    let setting = |path: &Path| -> Option<Result<bool, String>> {
        let source = vfs.read_to_string(path).ok()?;
        source.lines().map(str::trim).filter(|l| !l.starts_with('#')).find_map(raise_on_missing_line)
    };
    let mut policy = crate::i18n::MissingPolicy::default();
    match setting(&dir.join("config/application.rb")) {
        Some(Ok(raises)) => policy.raises = raises,
        Some(Err(why)) => policy.unknown = Some(why),
        None => {}
    }
    let envs_dir = dir.join("config/environments");
    let mut envs = if vfs.is_dir(&envs_dir) { vfs.read_dir(&envs_dir).unwrap_or_default() } else { Vec::new() };
    envs.sort();
    for path in envs {
        let Some(env) = path.file_stem().and_then(|s| s.to_str()).filter(|_| path.extension().is_some_and(|e| e == "rb")) else { continue };
        match setting(&path) {
            Some(Ok(raises)) if raises != policy.raises => policy.flipped.push(env.to_string()),
            Some(Err(why)) => policy.unknown = Some(why),
            _ => {}
        }
    }
    policy
}

/// The config file that sets `field_error_proc`, wherever Rails reads it from.
fn field_error_proc_file<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> Option<String> {
    let mut files = vec![dir.join("config/application.rb")];
    for sub in ["config/environments", "config/initializers"] {
        let d = dir.join(sub);
        let mut found = if vfs.is_dir(&d) { vfs.read_dir(&d).unwrap_or_default() } else { Vec::new() };
        found.sort();
        files.extend(found.into_iter().filter(|p| p.extension().is_some_and(|e| e == "rb")));
    }
    files.into_iter().find(|path| {
        vfs.read_to_string(path)
            .is_ok_and(|source| source.lines().any(assigns_field_error_proc))
    })
    .map(|p| p.strip_prefix(dir).unwrap_or(&p).to_string_lossy().into_owned())
}

/// `….field_error_proc = …`, and not a line that only mentions the name.
fn assigns_field_error_proc(line: &str) -> bool {
    let code = line.split('#').next().unwrap_or("");
    code.match_indices(".field_error_proc").any(|(at, name)| {
        let rest = code[at + name.len()..].trim_start();
        rest.starts_with('=') && !rest.starts_with("==")
    })
}

/// `:fr`, `:"pt-BR"`, `"fr"` or `'fr'` at the start of `value`, ignoring what follows it.
fn locale_literal(value: &str) -> Option<String> {
    let bare = value.strip_prefix(':');
    let value = bare.unwrap_or(value);
    let name = match value.chars().next() {
        Some(quote @ ('"' | '\'')) => value[1..].split(quote).next()?,
        _ if bare.is_some() => value.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).next()?,
        _ => return None,
    };
    (!name.is_empty()).then(|| name.to_string())
}

/// `config.assume_ssl = true` on an uncommented line of an environment
/// file. A trailing `#` comment after the value is Ruby, so it is cut
/// before the comparison; a line that is itself a comment is not.
pub(crate) fn sets_assume_ssl(text: &str) -> bool {
    text.lines().any(|line| {
        let t = line.trim();
        t.strip_prefix("config.assume_ssl")
            .map(|rest| rest.trim_start())
            .and_then(|rest| rest.strip_prefix('='))
            .is_some_and(|rest| rest.split('#').next().unwrap_or("").trim() == "true")
    })
}

/// The `version:` of schema.rb's `ActiveRecord::Schema[8.1].define(version:
/// 2026_10_02_110112)`, digits only.
fn schema_rb_version(source: &[u8]) -> Option<u128> {
    let text = String::from_utf8_lossy(source);
    // `define(version: ...)`, or `define version: ...` written by hand
    // Not a commented line's `.define`: a hand-edited note above the real one would answer its version.
    let mut offset = 0;
    let mut at = None;
    let mut block_comment = false;
    for line in text.split_inclusive('\n') {
        if line.starts_with("=begin") {
            block_comment = true;
        } else if line.starts_with("=end") {
            block_comment = false;
        } else if !block_comment
            && !line.trim_start().starts_with('#')
            && let Some(i) = line.find(".define")
        {
            at = Some(offset + i);
            break;
        }
        offset += line.len();
    }
    let rest = &text[at?..];
    let v = rest.find("version:")?;
    let digits: String = rest[v + "version:".len()..]
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '_')
        .filter(|c| *c != '_')
        .collect();
    digits.parse().ok()
}

/// The versions a structure.sql dump records: the quoted values of its
/// `INSERT INTO "schema_migrations"` statements only, so a default, another
/// table's insert or a commented-out insert that happens to read like a
/// version does not count.
fn structure_sql_versions(text: &str) -> std::collections::HashSet<String> {
    let mut versions = std::collections::HashSet::new();
    for statement in sql_statements(text) {
        let Some(rest) = strip_prefix_ignore_case(statement.trim_start(), "INSERT INTO") else { continue };
        let table = rest.split(|c: char| c.is_whitespace() || c == '(').find(|t| !t.is_empty()).unwrap_or("");
        if table.rsplit('.').next().map(|t| t.trim_matches('"')) != Some("schema_migrations") {
            continue;
        }
        let Some(at) = rest.to_ascii_uppercase().find("VALUES") else { continue };
        for literal in sql_string_literals(&rest[at..]) {
            if !literal.is_empty() && literal.chars().all(|c| c.is_ascii_digit()) {
                versions.insert(literal);
            }
        }
    }
    versions
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &text[prefix.len()..])
}

/// A SQL script split at the semicolons that end its statements, with `--`
/// and (nested) `/* */` comments dropped; a semicolon or comment marker
/// inside a quoted literal or identifier stays part of it.
fn sql_statements(text: &str) -> Vec<String> {
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' => {
                current.push(c);
                while let Some(d) = chars.next() {
                    current.push(d);
                    if d == c {
                        // a doubled quote is an escaped one
                        if chars.peek() == Some(&c) {
                            current.push(chars.next().unwrap());
                        } else {
                            break;
                        }
                    }
                }
            }
            '-' if chars.peek() == Some(&'-') => {
                for d in chars.by_ref() {
                    if d == '\n' {
                        break;
                    }
                }
                current.push('\n');
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut depth = 1;
                while depth > 0 {
                    match chars.next() {
                        Some('/') if chars.peek() == Some(&'*') => {
                            chars.next();
                            depth += 1;
                        }
                        Some('*') if chars.peek() == Some(&'/') => {
                            chars.next();
                            depth -= 1;
                        }
                        Some(_) => {}
                        None => break,
                    }
                }
                current.push(' ');
            }
            ';' => statements.push(std::mem::take(&mut current)),
            _ => current.push(c),
        }
    }
    statements.push(current);
    statements
}

/// The contents of the single-quoted literals in a comment-free SQL fragment.
fn sql_string_literals(fragment: &str) -> Vec<String> {
    let mut literals = Vec::new();
    let mut chars = fragment.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\'' {
            continue;
        }
        let mut literal = String::new();
        while let Some(d) = chars.next() {
            if d == '\'' {
                if chars.peek() == Some(&'\'') {
                    literal.push(chars.next().unwrap());
                } else {
                    break;
                }
            } else {
                literal.push(d);
            }
        }
        literals.push(literal);
    }
    literals
}

#[cfg(test)]
mod structure_sql_version_tests {
    use super::{schema_rb_version, structure_sql_versions, yjit_steps, YjitStep};

    /// A loop's predicate runs before the loop decides to skip its body, and a `begin … end while` body runs once.
    #[test]
    fn a_yjit_assignment_in_a_loop_predicate_is_settled() {
        let settled = |src: &str| match yjit_steps(src.as_bytes()).as_slice() {
            [YjitStep::Set(on)] => *on,
            _ => panic!("one assignment in {src:?}"),
        };
        assert_eq!(settled("until (config.yjit = true)\nend\n"), Some(true));
        assert_eq!(settled("begin\n  config.yjit = true\nend while false\n"), Some(true));
        assert_eq!(settled("while ready?\n  config.yjit = true\nend\n"), None);
        let steps = |src: &str| -> Vec<Option<bool>> {
            yjit_steps(src.as_bytes()).iter().map(|s| match s { YjitStep::Set(on) => *on, _ => panic!("{src:?}") }).collect()
        };
        assert_eq!(steps("begin\n  config.yjit = true\nend while (config.yjit = false)\n"), [Some(true), None]);
        assert_eq!(steps("begin\n  break\nend until (config.yjit = true)\n"), [None]);
    }

    #[test]
    fn only_the_schema_migrations_insert_counts() {
        let dump = "CREATE TABLE posts (code varchar DEFAULT '20261102000000');\n\
            -- '20261103000000'\n\
            INSERT INTO \"schema_migrations\" (version) VALUES\n('20261101000000'),\n('20261104000000');\n\
            INSERT INTO public.schema_migrations (version) VALUES ('20261105000000');\n";
        let mut versions: Vec<String> = structure_sql_versions(dump).into_iter().collect();
        versions.sort();
        assert_eq!(versions, ["20261101000000", "20261104000000", "20261105000000"]);
    }

    #[test]
    fn a_commented_out_insert_does_not_count() {
        let dump = "-- INSERT INTO schema_migrations (version) VALUES ('20261102000000');\n\
            /* INSERT INTO schema_migrations (version) VALUES ('20261103000000'); /* nested */ */\n\
            INSERT INTO schema_migrations (version) VALUES ('20261101000000'); -- ('20261104000000')\n\
            INSERT INTO notes (body) VALUES ('; INSERT INTO schema_migrations (version) VALUES (''20261105000000'')');\n";
        let versions: Vec<String> = structure_sql_versions(dump).into_iter().collect();
        assert_eq!(versions, ["20261101000000"]);
    }

    #[test]
    fn define_reads_with_or_without_parentheses() {
        assert_eq!(schema_rb_version(b"ActiveRecord::Schema[8.1].define(version: 2026_11_02_000000) do\nend\n"), Some(20261102000000));
        assert_eq!(schema_rb_version(b"ActiveRecord::Schema[8.1].define version: 2026_11_02_000000 do\nend\n"), Some(20261102000000));
        assert_eq!(
            schema_rb_version(b"# ActiveRecord::Schema[8.1].define(version: 2026_11_03_000000)\nActiveRecord::Schema[8.1].define(version: 2026_11_02_000000) do\nend\n"),
            Some(20261102000000)
        );
        assert_eq!(
            schema_rb_version(b"# a note\n=begin\nActiveRecord::Schema[8.1].define(version: 2026_11_03_000000)\n=end\nActiveRecord::Schema[8.1].define(version: 2026_11_02_000000) do\nend\n"),
            Some(20261102000000)
        );
    }
}

#[cfg(test)]
mod locale_tests {
    use super::locale_literal;

    #[test]
    fn a_default_locale_literal_drops_a_trailing_comment_but_not_a_quoted_hash() {
        assert_eq!(locale_literal(":fr # French").as_deref(), Some("fr"));
        assert_eq!(locale_literal(":\"pt-BR\"").as_deref(), Some("pt-BR"));
        assert_eq!(locale_literal("\"fr#CA\" # comment").as_deref(), Some("fr#CA"));
        assert_eq!(locale_literal("'ja'").as_deref(), Some("ja"));
        assert_eq!(locale_literal("ENV[\"LOCALE\"]"), None);
    }
}

#[cfg(test)]
mod importmap_json_tests {
    use super::importmap_json_method;
    use crate::app::ImportmapPin;

    #[test]
    fn importmap_json_is_the_pretty_script_body() {
        let pins = vec![
            ImportmapPin { name: "application".into(), path: "/assets/application.js".into() },
            ImportmapPin {
                name: "@hotwired/turbo-rails".into(),
                path: "/assets/turbo.js".into(),
            },
        ];
        let method = importmap_json_method(&pins).expect("pins");
        let json = "{\n  \"imports\": {\n    \"application\": \"/assets/application.js\",\n    \"@hotwired/turbo-rails\": \"/assets/turbo.js\"\n  }\n}";
        assert!(
            method.contains(&format!("{json:?}")),
            "CSP hashes this string; it has to be the importmap script body:\n{method}"
        );
    }
}

#[cfg(test)]
mod filter_parameters_tests {
    use super::{extract_filter_parameters, FilterParametersLine};

    #[test]
    fn a_read_of_the_list_is_not_a_write() {
        let src = b"filter = ActiveSupport::ParameterFilter.new(Rails.application.config.filter_parameters)\n";
        assert_eq!(extract_filter_parameters(src), Vec::<FilterParametersLine>::new());
        let src = b"Rails.application.config.filter_parameters << :token\nRails.application.config.filter_parameters.push(:otp)\n";
        assert_eq!(
            extract_filter_parameters(src),
            vec![FilterParametersLine::Computed { replace: false }, FilterParametersLine::Computed { replace: false }]
        );
    }
}

#[cfg(test)]
mod csp_mapping_tests {
    use super::content_security_policy_method;

    #[test]
    fn every_rails_source_symbol_is_mapped() {
        let method = content_security_policy_method(
            "Rails.application.configure do\n  config.content_security_policy do |policy|\n    policy.img_src :self, :data, :blob\n    policy.connect_src :self, :wss\n    policy.script_src :self, :strict_dynamic\n  end\nend\n",
        )
        .expect("a policy");
        assert!(method.contains(r#"policy.set_directive("img-src", ["'self'", "data:", "blob:"])"#), "{method}");
        assert!(method.contains(r#"policy.set_directive("connect-src", ["'self'", "wss:"])"#), "{method}");
        assert!(method.contains(r#"policy.set_directive("script-src", ["'self'", "'strict-dynamic'"])"#), "{method}");
    }
}

#[cfg(test)]
mod path_gem_vfs_tests {
    use super::PathGemVfs;
    use crate::vfs::MapVfs;
    use std::path::{Path, PathBuf};

    /// The binary search over the sorted directories answers what the scan
    /// it replaced did: `path.starts_with(dir)` for some `dir`, whatever
    /// order the directories were given in.
    #[test]
    fn within_dirs_agrees_with_a_prefix_scan() {
        let vfs = MapVfs::new(Default::default());
        let dirs: Vec<PathBuf> =
            ["/app/vendor/zeta", "/app/engines/a", "/app/vendor/alpha", "/app/engines/a/inner", "/app/vendor/alpha"]
                .iter()
                .map(PathBuf::from)
                .collect();
        let linked = PathGemVfs::new(&vfs, Path::new("/app"), &dirs);
        for path in [
            "/app",
            "/app/vendor",
            "/app/vendor/alpha",
            "/app/vendor/alpha/lib/x.rb",
            "/app/vendor/alphabet/lib/x.rb",
            "/app/vendor/zeta",
            "/app/vendor/zeta/lib",
            "/app/engines/a",
            "/app/engines/a/inner/lib/y.rb",
            "/app/engines/b/lib/y.rb",
            "/app/engines",
            "/other/vendor/alpha",
            "relative/vendor/alpha",
        ] {
            let path = Path::new(path);
            assert_eq!(
                linked.within_dirs(path),
                dirs.iter().any(|dir| path.starts_with(dir)),
                "{}",
                path.display()
            );
        }
    }
}



/// Rails' `Mime::EXTENSION_LOOKUP[ext]` (devise's `navigational_formats`), the registered type for an extension
/// or nil: what `Mime::Type.lookup_by_extension(ext)` answers in the runtime, which has no such table, in every body
/// the tree emits (a `direct` route helper's too). Only that read: any other use of the table stays the unknown
/// constant it is.
fn mime_extension_lookups(app: &mut App) {
    use crate::expr::{Expr, ExprNode};
    use crate::ident::Symbol;
    fn rewrite(e: &mut Expr) {
        if let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &mut *e.node
            && method.as_str() == "[]"
            && args.len() == 1
            && matches!(&*recv.node, ExprNode::Const { path } if path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).eq(["Mime", "EXTENSION_LOOKUP"]))
        {
            let span = recv.span;
            let mut constant = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Mime"), Symbol::from("Type")] });
            // Not resolved where it stands: the source names `Mime::EXTENSION_LOOKUP` there, not this.
            constant.decisions |= crate::expr::GENERATED_CONST_REF;
            *recv = constant;
            *method = Symbol::from("lookup_by_extension");
        }
        e.node.for_each_child_mut(&mut rewrite);
    }
    crate::lower::for_each_emit_body(app, &mut rewrite);
}



/// One RSpec helper file (`spec/<name>.rb`), once, with what it loads where it loads it: another
/// helper, and the support files its glob names. A file the configuration needs and cannot read
/// leaves every example out (`SpecConfig::refuse_all`), since what it registers is unknown.
fn load_spec_helper<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    name: &'static str,
    config: &mut super::spec::SpecConfig,
    loaded: &mut crate::det::HashSet<&'static str>,
    support_loaded: &mut crate::det::HashSet<PathBuf>,
) -> IngestResult<()> {
    if !loaded.insert(name) {
        return Ok(());
    }
    let path = dir.join(format!("spec/{name}.rb"));
    if path_has_symlink_component(vfs, dir, &path) || !vfs.exists(&path) {
        return Ok(());
    }
    let file = path.display().to_string();
    let Some(source) = read_or_ledger(vfs, &path)? else {
        return config.refuse_all(&file, "a helper file that could not be read");
    };
    config.read_helper(&source, &file, &mut |config, load| match load {
        super::spec::Load::Helper(other) => {
            let other = super::spec::helper_file_name(&other).unwrap_or("spec_helper");
            load_spec_helper(vfs, dir, other, config, loaded, support_loaded)
        }
        super::spec::Load::Support(glob) => {
            let support = dir.join("spec/support");
            if path_has_symlink_component(vfs, dir, &support) || !vfs.is_dir(&support) {
                return Ok(());
            }
            let mut files = read_test_rb_files(vfs, dir, &support)?;
            if glob == super::spec::SupportGlob::TopLevel {
                files.retain(|f| f.parent() == Some(support.as_path()));
            }
            files.sort();
            // Each glob reads what it matches that no earlier load read, as Ruby's `require` does.
            files.retain(|f| support_loaded.insert(f.clone()));
            for f in files {
                match read_or_ledger(vfs, &f)? {
                    Some(source) => config.read_support(&source, &f.display().to_string())?,
                    None => config.refuse_all(&f.display().to_string(), "a support file that could not be read")?,
                }
            }
            Ok(())
        }
    })
}

/// What a trimmed, non-comment config line sets
/// `config.active_support.escape_js_separators_in_json` to, or `None`
/// when the line says nothing about it. One definition for the lift and
/// the initializer ledger.
pub(super) fn escape_js_separators_line(line: &str) -> Option<bool> {
    let rest = line
        .strip_prefix("Rails.application.config.active_support.escape_js_separators_in_json")
        .or_else(|| line.strip_prefix("config.active_support.escape_js_separators_in_json"))?;
    // The value is `true` or `false`, so a `#` can only start a comment.
    let rest = rest.split('#').next().unwrap_or("");
    let value = rest.trim().strip_prefix('=')?.trim();
    match value {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// `ActiveSupport::JSON::Encoding.escape_js_separators_in_json`: whether
/// `to_json` writes U+2028 and U+2029 as ` ` / ` `. On, as
/// ActiveSupport ships it, unless `config.load_defaults` is 8.1 or later;
/// an explicit `config.active_support.escape_js_separators_in_json = …`
/// (application or an initializer) wins over that.
fn read_escape_js_separators<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> bool {
    let code_lines = |bytes: &[u8]| -> Vec<String> {
        String::from_utf8_lossy(bytes).lines().map(|l| l.trim().to_string()).filter(|l| !l.starts_with('#')).collect()
    };
    let mut files: Vec<Vec<String>> = Vec::new();
    let mut escape = true;
    if let Ok(source) = vfs.read(&dir.join("config/application.rb")) {
        let lines = code_lines(&source);
        for line in &lines {
            if let Some(v) = load_defaults_version(line) {
                escape = v < 8.1;
            }
        }
        files.push(lines);
    }
    let init_dir = dir.join("config/initializers");
    if vfs.is_dir(&init_dir) {
        for path in read_rb_files(vfs, &init_dir).unwrap_or_default() {
            if let Ok(source) = vfs.read(&path) {
                files.push(code_lines(&source));
            }
        }
    }
    for line in files.iter().flatten() {
        if let Some(v) = escape_js_separators_line(line) {
            escape = v;
        }
    }
    escape
}

#[cfg(all(test, unix))]
mod route_glob_tests {
    use super::resolve_route_glob;
    use crate::vfs::FsVfs;

    /// Plain Ruby's `Dir[]` on this tree answers `[a.rb, sub/b.rb]` for `**`, `[linked/c.rb]` when the link is named,
    /// and `[a.rb]` for the absolute pattern.
    #[test]
    fn a_route_glob_skips_a_linked_directory_under_double_star_and_keeps_an_absolute_pattern() {
        let tmp = std::env::temp_dir().join(format!("rh-route-glob-{}", std::process::id()));
        let app = tmp.join("app");
        std::fs::create_dir_all(app.join("config/extra/sub")).unwrap();
        std::fs::create_dir_all(tmp.join("other")).unwrap();
        for file in ["config/extra/a.rb", "config/extra/sub/b.rb"] {
            std::fs::write(app.join(file), "").unwrap();
        }
        std::fs::write(tmp.join("other/c.rb"), "").unwrap();
        std::os::unix::fs::symlink(tmp.join("other"), app.join("config/extra/linked")).unwrap();
        let rel = |pattern: &str| -> Vec<String> {
            resolve_route_glob(&FsVfs, &app, pattern)
                .unwrap()
                .iter()
                .map(|p| p.strip_prefix(&app).unwrap().to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(rel("config/extra/**/*.rb"), ["config/extra/a.rb", "config/extra/sub/b.rb"]);
        assert_eq!(rel("config/extra/linked/*.rb"), ["config/extra/linked/c.rb"]);
        assert_eq!(rel(&format!("{}/config/extra/*.rb", app.display())), ["config/extra/a.rb"]);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

#[cfg(test)]
mod show_exceptions_tests {
    use super::show_exceptions_method;

    fn read(body: &str) -> Option<String> {
        show_exceptions_method(format!("Rails.application.configure do\n{body}end\n").as_bytes(), "config/environments/test.rb")
    }

    #[test]
    fn the_reader_runs_the_assignments_in_order_from_rails_default() {
        let method = read("  config.action_dispatch.show_exceptions = :none\n  config.action_dispatch.show_exceptions = :rescuable\n").unwrap();
        let start = method.find("__value = :all").unwrap();
        let none = method.find("__value = (:none)").unwrap();
        let rescuable = method.find("__value = (:rescuable)").unwrap();
        assert!(start < none && none < rescuable, "{method}");
        assert_eq!(read("  config.cache_classes = false\n"), None);
    }

    #[test]
    fn a_case_arm_keeps_its_condition() {
        let method = read("  config.action_dispatch.show_exceptions = :none\n  case ENV[\"RESCUE\"]\n  when \"1\"\n    config.action_dispatch.show_exceptions = :rescuable\n  end\n").unwrap();
        assert!(method.contains("case ENV[\"RESCUE\"]\nwhen \"1\"\n__value = (:rescuable)"), "{method}");
    }

    #[test]
    fn a_conditional_assignment_keeps_its_condition() {
        let method = read("  config.action_dispatch.show_exceptions = :none\n  if ENV[\"RESCUE\"]\n    config.action_dispatch.show_exceptions = :rescuable\n  end\n").unwrap();
        assert!(method.contains("ENV[\"RESCUE\"]"), "{method}");
        let method = read("  mode = :rescuable\n  config.action_dispatch.show_exceptions = mode\n").unwrap();
        assert!(method.contains("mode = :rescuable"), "{method}");
    }
}
