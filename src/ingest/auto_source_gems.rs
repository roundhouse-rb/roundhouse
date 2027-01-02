//! Which installed gems the app's code needs compiled from source.
//!
//! A gem the compiler neither models nor ports leaves its constants
//! undefined in the Spinel tree. When the gem is installed and is plain
//! Ruby, its own source can be compiled with the app instead, as
//! `source_gems` does for a gem a project lists by hand. This finds them
//! without the listing: a constant the app names that only an unknown
//! gem of the lockfile owns, and, once such a gem is in, the gems it
//! declares that its code names (typeid's `UUID7`). Ruby's standard
//! library stays out even where it ships as a gem (svg-graph's `REXML`):
//! the Spinel side supplies it.
//!
//! Only the Spinel tree carries the compiled gem: the ruby family keeps
//! loading the real gem through its Gemfile (see
//! `project::without_auto_source_gems`).

use std::collections::BTreeSet;
use crate::det::HashSet;
use std::path::Path;

use crate::app::App;
use crate::expr::{Expr, ExprNode};
use crate::gems::GemFate;
use crate::vfs::Vfs;

pub(super) fn candidates<V: Vfs + ?Sized>(app: &App, vfs: &V, dir: &Path) -> Vec<String> {
    candidates_with_extensions(app, vfs, dir).gems
}

#[derive(Default)]
pub(super) struct Candidates {
    pub gems: Vec<String>,
    pub extensions: Vec<String>,
    /// Those of `gems` nothing names: here for a gem they depend on alone.
    pub extenders: Vec<String>,
}

/// [`candidates`], and the gems the same search finds with a C extension that Spinel's C extension layer can build
/// as they are installed (`c_extension_package`).
pub(super) fn candidates_with_extensions<V: Vfs + ?Sized>(app: &App, vfs: &V, dir: &Path) -> Candidates {
    let Some(lock) = app.gem_lock.as_ref() else { return Default::default() };
    let roots = crate::i18n::gems::gem_roots(vfs, dir);
    let own: HashSet<&str> = app
        .models
        .iter()
        .map(|m| m.name.0.as_str())
        .chain(app.library_classes.iter().map(|c| c.name.0.as_str()))
        .chain(app.controllers.iter().map(|c| c.name.0.as_str()))
        .collect();
    let ported = crate::gems::ported_runtime_constants();
    // Not a gem the Spinel tree already carries (a spin package or a facade): the same boundary `project::report_spinel_unknown_gem_constants` reports.
    let carried = crate::gems::native_extension_gem_namespaces(app);
    let ownership = crate::gems::LockGemIndex::new(lock);
    // Not only the listed source gems: one whose files the tree carries for another reason (solid_queue's models) is compiled too.
    let mounted = mounted_gems(app, lock);
    let sourced: Vec<&str> = lock.source.iter().map(String::as_str).chain(mounted.iter().map(String::as_str)).collect();
    let mut out: BTreeSet<String> = BTreeSet::new();
    let mut extensions: BTreeSet<String> = BTreeSet::new();
    // Whether a gem's `lib/` declares a constant, per gem and path: asked only for a name the app declares too.
    let mut declared: crate::det::HashMap<(String, String), bool> = Default::default();
    // Direct dependencies of the root Gemfile and of every reachable in-repo PATH engine.
    let direct_list: Vec<&str> = lock.direct_and_in_repo_dependencies();
    let direct_deps: HashSet<&str> = direct_list.iter().copied().collect();
    let mut consider = |path: &str, from_gem: bool, required: bool| {
        if !required && ported.contains(path) {
            return;
        }
        // A name the app declares is the app's, unless the declaration reopens a class of a gem the app
        // depends on (#2093): Ruby loads the gem first, so the class holds the gem's methods and the app's.
        let reopened = !required && own.contains(path);
        let owners = if required { vec![path] } else { ownership.owners(path) };
        let [gem] = owners.as_slice() else { return };
        if lock.is_in_repo(gem)
            || lock.is_source(gem)
            // Not a Rails engine the lockfile alone marks: compiled from source, it no longer loads Rails.
            || app.extensions.rails_dependent.iter().any(|row| row.gem == *gem && !row.inferred)
            || carried.contains(&crate::gems::namespace_of(gem))
        {
            return;
        }
        // Not every standard-library gem the app names: Spinel serves most of those itself, so only a source gem's own needs reach one.
        // Not an unlisted transitive gem: the fate table classifies direct app and in-repo engine dependencies, so an external gem's transitive dep reads as unknown whatever it is (rack).
        let direct = direct_deps.contains(gem);
        // A dependency a sourced gem declares (typeid's uuid7) comes with it, whatever the table says of it.
        let needed_by_source = from_gem && sourced.iter().any(|s| lock.spec_deps.get(*s).is_some_and(|deps| deps.iter().any(|d| d == gem)));
        match crate::gems::fate_of(gem) {
            GemFate::Unknown if direct || needed_by_source => {}
            // Not left to its façade: raising façades like rotp's `ROTP` or marcel's `Marcel`
            // fail on Spinel while the installed gem is plain Ruby — admit both direct and
            // sourced-gem transitive dependencies.
            GemFate::Modeled if (direct || needed_by_source) && crate::gems::stub_facade_namespaces().contains(&crate::gems::namespace_of(gem)) => {}
            // Not Ruby's standard library, gem-packaged or not: the Spinel side supplies that (a package or a port), not the app's tree.
            _ => return,
        }
        let Some(version) = lock.version_of(gem) else { return };
        let Some(installed) = crate::i18n::gems::installed_gem_locked(vfs, &roots, lock, gem, version) else { return };
        // Not compiled from source: its Ruby calls into C, so the tree carries the gem as it is installed, or not at all.
        if vfs.is_dir(&installed.join("ext")) {
            let free = lock.spec_deps.get(*gem).is_none_or(|deps| deps.is_empty());
            if free && !required && !lock.is_from_git(gem) && c_extension_package(vfs, &installed) {
                extensions.insert(gem.to_string());
            }
            return;
        }
        let lib = installed.join("lib");
        if reopened && !*declared.entry((gem.to_string(), path.to_string())).or_insert_with(|| declares(vfs, &lib, path)) {
            return;
        }
        let has_entry = match lock.gemfile_requires.get(*gem).filter(|f| !f.is_empty()) {
            Some(features) => features.iter().all(|f| vfs.exists(&lib.join(if f.ends_with(".rb") { f.clone() } else { format!("{f}.rb") }))),
            None => [gem.to_string(), gem.replace('-', "/")].iter().any(|f| vfs.exists(&lib.join(format!("{f}.rb")))),
        };
        if has_entry {
            out.insert(gem.to_string());
        }
    };
    let source_files: Vec<bool> = app
        .sources
        .iter()
        .map(|s| sourced.iter().any(|g| lock.version_of(g).is_some_and(|v| super::source_gems::file_of(&s.path, g, v))))
        .collect();
    let in_source_file =
        |file: crate::span::FileId| (file.0 as usize).checked_sub(1).and_then(|i| source_files.get(i)).copied().unwrap_or(false);
    let in_source_gem = |e: &Expr| in_source_file(e.span.file);
    for (parent, span) in app
        .models
        .iter()
        .map(|m| (m.parent.as_ref(), m.parent_span))
        .chain(app.library_classes.iter().map(|c| (c.parent.as_ref(), c.parent_span)))
    {
        if let Some(parent) = parent {
            let from_gem = in_source_file(span.file);
            consider(parent.0.as_str(), from_gem, false);
        }
    }
    // Not only bodies and superclasses: a module the class mixes in names its gem too (fugit's `include Raabro`).
    for lc in &app.library_classes {
        for (i, module) in lc.includes().enumerate() {
            let from_gem = lc.include_spans().nth(i).is_some_and(|span| in_source_file(span.file));
            consider(module.0.as_str(), from_gem, false);
        }
    }
    fn visit(e: &Expr, f: &mut dyn FnMut(&Expr, &str)) {
        if let ExprNode::Const { path } = &*e.node {
            let joined = path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::");
            f(e, &joined);
            return;
        }
        e.node.for_each_child(&mut |c| visit(c, f));
    }
    // Each name once: a large app names the same constants thousands of times, and the lockfile lookup is per name.
    let mut named: BTreeSet<(String, bool)> = BTreeSet::new();
    crate::lower::for_each_emit_body_ref(app, &mut |e| {
        visit(e, &mut |c, path| {
            named.insert((path.to_string(), in_source_gem(c)));
        })
    });
    // An initializer setting of a gem no recognizer reads: the gem's own code would run it (`Rack::Attack.throttle`).
    for path in &app.boot_gem_constants {
        named.insert((path.clone(), false));
    }
    // The app's own `config.middleware.use Warden::Manager`: the gem's class runs on the emitted stack.
    for path in super::railtie_middleware::application_use_paths(vfs, dir) {
        named.insert((path, false));
    }
    for (path, from_gem) in &named {
        consider(path, *from_gem, false);
    }
    // Not only by namespace: a gem can define constants of another's (responders' `ActionController::Responder`), and a sourced gem's `require` of a dependency's feature loads it as Ruby does.
    let mut libs: std::collections::BTreeMap<&str, Option<std::path::PathBuf>> = std::collections::BTreeMap::new();
    let mut required: BTreeSet<&str> = BTreeSet::new();
    for program in &app.file_programs {
        let Some(owner) = lock.source.iter().find(|g| lock.version_of(g).is_some_and(|v| super::source_gems::file_of(&program.source, g, v))) else {
            continue;
        };
        let Some(deps) = lock.spec_deps.get(owner.as_str()) else { continue };
        let mut features = Vec::new();
        required_features(&program.items, &mut features);
        if features.is_empty() {
            continue;
        }
        for dep in deps {
            if required.contains(dep.as_str()) {
                continue;
            }
            let lib = libs
                .entry(dep.as_str())
                .or_insert_with(|| lock.version_of(dep).and_then(|v| crate::i18n::gems::installed_gem_locked(vfs, &roots, lock, dep, v)).map(|dir| dir.join("lib")));
            if lib.as_ref().is_some_and(|lib| features.iter().any(|f| vfs.exists(&lib.join(format!("{f}.rb"))))) {
                required.insert(dep.as_str());
            }
        }
    }
    for dep in required {
        consider(dep, true, true);
    }
    // Not only gems the app names: Bundler requires every direct dependency (including an in-repo engine's), and one that depends on a gem compiled from source can extend it as it loads (devise_invitable's `Devise.add_module :invitable`).
    // Nor one the app names nowhere, whose Railtie gives the app's requests its methods (rack-user_agent's `request.os`).
    let mut mixing: crate::det::HashMap<String, bool> = Default::default();
    let mut mixes_in = |gem: &str| {
        *mixing.entry(gem.to_string()).or_insert_with(|| {
            let Some(installed) = lock.version_of(gem).and_then(|v| crate::i18n::gems::installed_gem_locked(vfs, &roots, lock, gem, v)) else { return false };
            [gem.to_string(), gem.replace('-', "/")]
                .iter()
                .filter_map(|entry| vfs.read_to_string(&installed.join("lib").join(format!("{entry}/railtie.rb"))).ok())
                .any(|text| mixes_into_requests(&text))
        })
    };
    let mut extenders: Vec<String> = Vec::new();
    let mut extender_seen: HashSet<String> = HashSet::default();
    let mut collect_extenders = |out: &mut BTreeSet<String>,
                             extenders: &mut Vec<String>,
                             extender_seen: &mut HashSet<String>,
                             added: &mut Vec<String>| {
        loop {
            let mut grew = false;
            for &gem in &direct_list {
                // Not only this pass's: a gem an earlier pass brought in (`app.auto_source_gems`) is compiled too.
                let is_sourced = |d: &str| {
                    out.contains(d)
                        || lock.source.iter().any(|s| s == d)
                        || app.auto_source_gems.iter().any(|g| g == d)
                };
                let depends_on_sourced = lock.spec_deps.get(gem).is_some_and(|deps| deps.iter().any(|d| is_sourced(d)));
                if !depends_on_sourced && !mixes_in(gem) || is_sourced(gem) || !matches!(crate::gems::fate_of(gem), GemFate::Unknown) {
                    continue;
                }
                // Not a development tool or test helper: a deployed app's `Bundler.require` leaves it out, so it extends nothing (#2637).
                if lock.is_outside_production(gem) {
                    continue;
                }
                // Not a Rails plugin the lockfile alone marks: compiled from source, it no longer loads Rails (devise-two-factor).
                if lock.is_in_repo(gem)
                    || lock.is_source(gem)
                    || app.extensions.rails_dependent.iter().any(|row| row.gem == gem && !row.inferred)
                {
                    continue;
                }
                let Some(version) = lock.version_of(gem) else { continue };
                let Some(installed) = crate::i18n::gems::installed_gem_locked(vfs, &roots, lock, gem, version) else { continue };
                if vfs.is_dir(&installed.join("ext")) {
                    continue;
                }
                let lib = installed.join("lib");
                let has_entry = match lock.gemfile_requires.get(gem).filter(|f| !f.is_empty()) {
                    Some(features) => features.iter().all(|f| vfs.exists(&lib.join(if f.ends_with(".rb") { f.clone() } else { format!("{f}.rb") }))),
                    None => [gem.to_string(), gem.replace('-', "/")].iter().any(|f| vfs.exists(&lib.join(format!("{f}.rb")))),
                };
                if has_entry && extender_seen.insert(gem.to_string()) {
                    extenders.push(gem.to_string());
                    if out.insert(gem.to_string()) {
                        added.push(gem.to_string());
                    }
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
    };

    let mut wave: Vec<String> = out.iter().cloned().collect();
    collect_extenders(&mut out, &mut extenders, &mut extender_seen, &mut wave);

    // Transitive closure over newly discovered gems: without this, each hop of
    // gem -> dep (e.g. gem_a -> gem_b -> gem_c) forces another full re-ingest of
    // the entire host app in `ingest_app_with_vfs`. Scan only the resolved source
    // files of each newly admitted gem (settled with `spinel_only = true`) to
    // admit its referenced/required dependencies before returning.
    if !wave.is_empty() {
        let mut scanned: HashSet<String> = HashSet::default();
        let mut app_features: Option<super::source_gems::AppFeatures> = None;
        let mut dep_libs: std::collections::BTreeMap<String, Option<std::path::PathBuf>> = std::collections::BTreeMap::new();
        while !wave.is_empty() {
            let batch: Vec<String> = wave
                .drain(..)
                .filter(|g| scanned.insert(g.clone()) && lock.spec_deps.get(g.as_str()).is_some_and(|d| !d.is_empty()))
                .collect();
            if batch.is_empty() {
                break;
            }
            let mut next_wave: Vec<String> = Vec::new();
            for owner in &batch {
                let Some(deps) = lock.spec_deps.get(owner.as_str()) else { continue };
                let features_ref = app_features.get_or_insert_with(|| super::source_gems::scan_app_features(vfs, dir));
                let Ok(mut resolved) = super::source_gems::resolve_with(vfs, dir, lock, &roots, features_ref, std::slice::from_ref(owner)) else {
                    continue;
                };
                let mut gem_consts: BTreeSet<String> = BTreeSet::new();
                let mut gem_requires: BTreeSet<String> = BTreeSet::new();
                for sg in &mut resolved {
                    sg.spinel_only = true;
                    for text in sg.texts(vfs) {
                        scan_gem_refs(&text, &mut gem_consts, &mut gem_requires);
                    }
                }
                // Not the gem's entry alone for a dependency walked next: what this one requires of it loads too.
                features_ref.require(gem_requires.iter().cloned());
                let mut try_admit_dep = |path: &str, is_required: bool| {
                    if !is_required && ported.contains(path) {
                        return;
                    }
                    let reopened = !is_required && own.contains(path);
                    let owners = if is_required { vec![path] } else { ownership.owners(path) };
                    let [gem] = owners.as_slice() else { return };
                    if out.contains(*gem)
                        || lock.is_in_repo(gem)
                        || lock.is_source(gem)
                        || app.extensions.rails_dependent.iter().any(|row| row.gem == *gem && !row.inferred)
                        || carried.contains(&crate::gems::namespace_of(gem))
                    {
                        return;
                    }
                    let direct = direct_deps.contains(gem);
                    let needed_by_owner = deps.iter().any(|d| d == gem);
                    match crate::gems::fate_of(gem) {
                        GemFate::Unknown if direct || needed_by_owner => {}
                        GemFate::Modeled if (direct || needed_by_owner) && crate::gems::stub_facade_namespaces().contains(&crate::gems::namespace_of(gem)) => {}
                        _ => return,
                    }
                    let Some(version) = lock.version_of(gem) else { return };
                    let Some(installed) = crate::i18n::gems::installed_gem_locked(vfs, &roots, lock, gem, version) else { return };
                    if vfs.is_dir(&installed.join("ext")) {
                        let free = lock.spec_deps.get(*gem).is_none_or(|d| d.is_empty());
                        if free && !is_required && !lock.is_from_git(gem) && c_extension_package(vfs, &installed) {
                            extensions.insert(gem.to_string());
                        }
                        return;
                    }
                    let lib = installed.join("lib");
                    if reopened && !*declared.entry((gem.to_string(), path.to_string())).or_insert_with(|| declares(vfs, &lib, path)) {
                        return;
                    }
                    let has_entry = match lock.gemfile_requires.get(*gem).filter(|f| !f.is_empty()) {
                        Some(features) => features.iter().all(|f| vfs.exists(&lib.join(if f.ends_with(".rb") { f.clone() } else { format!("{f}.rb") }))),
                        None => [gem.to_string(), gem.replace('-', "/")].iter().any(|f| vfs.exists(&lib.join(format!("{f}.rb")))),
                    };
                    if has_entry && out.insert(gem.to_string()) {
                        next_wave.push(gem.to_string());
                    }
                };
                for path in &gem_consts {
                    try_admit_dep(path, false);
                }
                if !gem_requires.is_empty() {
                    for dep in deps {
                        let lib = dep_libs.entry(dep.clone()).or_insert_with(|| {
                            lock.version_of(dep)
                                .and_then(|v| crate::i18n::gems::installed_gem_locked(vfs, &roots, lock, dep, v))
                                .map(|d| d.join("lib"))
                        });
                        if lib.as_ref().is_some_and(|lib| gem_requires.iter().any(|f| vfs.exists(&lib.join(format!("{f}.rb"))))) {
                            try_admit_dep(dep, true);
                        }
                    }
                }
            }
            collect_extenders(&mut out, &mut extenders, &mut extender_seen, &mut next_wave);
            wave = next_wave;
        }
    }

    Candidates { gems: out.into_iter().collect(), extensions: extensions.into_iter().collect(), extenders }
}

/// Whether a Railtie includes a module into `ActionDispatch::Request` once Rails has loaded it, in the form
/// `on_load_reopen` carries.
fn mixes_into_requests(railtie: &str) -> bool {
    use ruby_prism::Visit;

    #[derive(Default)]
    struct Includes {
        in_request: bool,
        found: bool,
    }
    impl<'pr> Visit<'pr> for Includes {
        fn visit_call_node(&mut self, call: &ruby_prism::CallNode<'pr>) {
            let receiver = call.receiver().and_then(|r| super::util::constant_path_of(&r));
            let on_request = receiver.is_some_and(|path| path.iter().filter(|p| !p.is_empty()).map(String::as_str).eq(["ActionDispatch", "Request"]));
            let name = super::util::constant_id_str(&call.name());
            if name == "include" && (on_request || self.in_request && call.receiver().is_none()) {
                self.found = true;
            }
            let outer = std::mem::replace(&mut self.in_request, on_request && matches!(name, "class_eval" | "class_exec"));
            ruby_prism::visit_call_node(self, call);
            self.in_request = outer;
        }
    }

    if !railtie.contains("ActionDispatch::Request") {
        return false;
    }
    let result = ruby_prism::parse(railtie.as_bytes());
    let mut includes = Includes::default();
    includes.visit(&result.node());
    includes.found
}

/// Extract referenced constant paths and load-time literal `require` features
/// from a gem's Ruby source file via Prism, without running full app ingest.
fn scan_gem_refs(text: &str, constants: &mut BTreeSet<String>, requires: &mut BTreeSet<String>) {
    use ruby_prism::Visit;

    fn const_path_string(node: &ruby_prism::ConstantPathNode<'_>) -> Option<String> {
        let mut parts = Vec::new();
        let mut cur = node.parent();
        parts.push(std::str::from_utf8(node.name()?.as_slice()).ok()?.to_string());
        while let Some(parent) = cur {
            if let Some(cp) = parent.as_constant_path_node() {
                parts.push(std::str::from_utf8(cp.name()?.as_slice()).ok()?.to_string());
                cur = cp.parent();
            } else if let Some(cr) = parent.as_constant_read_node() {
                parts.push(std::str::from_utf8(cr.name().as_slice()).ok()?.to_string());
                cur = None;
            } else {
                return None;
            }
        }
        parts.reverse();
        Some(parts.join("::"))
    }

    struct GemRefs<'a> {
        constants: &'a mut BTreeSet<String>,
        requires: &'a mut BTreeSet<String>,
        def_depth: usize,
    }

    impl<'pr> Visit<'pr> for GemRefs<'_> {
        fn visit_defined_node(&mut self, _node: &ruby_prism::DefinedNode<'pr>) {}

        fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
            if let Some(sup) = node.superclass() {
                self.visit(&sup);
            }
            if let Some(body) = node.body() {
                self.visit(&body);
            }
        }

        fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
            if let Some(body) = node.body() {
                self.visit(&body);
            }
        }

        fn visit_constant_write_node(&mut self, node: &ruby_prism::ConstantWriteNode<'pr>) {
            self.visit(&node.value());
        }

        fn visit_constant_path_write_node(&mut self, node: &ruby_prism::ConstantPathWriteNode<'pr>) {
            if let Some(parent) = node.target().parent() {
                self.visit(&parent);
            }
            self.visit(&node.value());
        }

        fn visit_constant_read_node(&mut self, node: &ruby_prism::ConstantReadNode<'pr>) {
            if let Ok(name) = std::str::from_utf8(node.name().as_slice()) {
                self.constants.insert(name.to_string());
            }
        }

        fn visit_constant_path_node(&mut self, node: &ruby_prism::ConstantPathNode<'pr>) {
            if let Some(path) = const_path_string(node) {
                self.constants.insert(path);
            } else if let Some(parent) = node.parent() {
                self.visit(&parent);
            }
        }

        fn visit_def_node(&mut self, node: &ruby_prism::DefNode<'pr>) {
            self.def_depth += 1;
            ruby_prism::visit_def_node(self, node);
            self.def_depth -= 1;
        }

        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            if self.def_depth == 0 && node.name().as_slice() == b"require" {
                let recv_ok = match node.receiver() {
                    None => true,
                    Some(r) => r
                        .as_constant_read_node()
                        .is_some_and(|c| c.name().as_slice() == b"Kernel")
                        || r.as_constant_path_node()
                            .is_some_and(|cp| const_path_string(&cp).as_deref() == Some("Kernel")),
                };
                if recv_ok
                    && let Some(args) = node.arguments()
                    && args.arguments().len() == 1
                    && let Some(arg) = args.arguments().iter().next()
                    && let Some(str_node) = arg.as_string_node()
                    && let Ok(feature) = std::str::from_utf8(str_node.unescaped())
                {
                    let trimmed = feature.trim_end_matches(".rb");
                    if !trimmed.is_empty() {
                        self.requires.insert(trimmed.to_string());
                    }
                }
            }
            ruby_prism::visit_call_node(self, node);
        }
    }

    let parsed = ruby_prism::parse(text.as_bytes());
    let mut visitor = GemRefs { constants, requires, def_depth: 0 };
    visitor.visit(&parsed.node());
}

/// Whether an installed gem is one Spinel's C extension layer builds from its `ext/` (an `extconf.rb` over C sources)
/// with its Ruby under `lib/`. Not a C++, Rust or assembly one: the layer compiles C against its own `ruby.h`. Only the
/// directories an `extconf.rb` builds are asked: a JRuby half beside the C (ed25519's `ext/ed25519_jruby`) has none,
/// and spin builds only what one names.
fn c_extension_package<V: Vfs + ?Sized>(vfs: &V, installed: &Path) -> bool {
    let mut builds = Vec::new();
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    let mut dirs = vec![installed.join("ext")];
    let mut walked = 0;
    while let Some(dir) = dirs.pop() {
        walked += 1;
        if walked > 256 {
            return false;
        }
        let Ok(entries) = vfs.read_dir(&dir) else { continue };
        for entry in entries {
            if vfs.is_symlink(&entry) {
                continue;
            }
            if vfs.is_dir(&entry) {
                dirs.push(entry);
            } else {
                if entry.file_name().is_some_and(|n| n == "extconf.rb") {
                    builds.push(dir.clone());
                }
                files.push(entry);
            }
        }
    }
    let foreign = |file: &Path| {
        let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("");
        file.file_name().is_some_and(|n| n == "Cargo.toml") || matches!(ext, "cc" | "cpp" | "cxx" | "C" | "rs" | "S" | "s" | "asm" | "m")
    };
    !builds.is_empty()
        && !files.iter().any(|file| foreign(file) && builds.iter().any(|build| file.starts_with(build)))
        && vfs.is_dir(&installed.join("lib"))
}

/// Whether a `.rb` file under `lib` (a gem's) declares `path` as a class or
/// module: `class Box` inside `module Shelf`, or `class Shelf::Box`. Read by
/// the last segment, on lines that open a declaration; the gem was chosen
/// by its namespace already.
fn declares<V: Vfs + ?Sized>(vfs: &V, lib: &Path, path: &str) -> bool {
    let last = path.rsplit("::").next().unwrap_or(path);
    let opens = |line: &str| {
        let line = line.trim_start();
        let Some(rest) = line.strip_prefix("class ").or_else(|| line.strip_prefix("module ")) else { return false };
        let name = rest.split(|c: char| c.is_whitespace() || c == '<' || c == ';').next().unwrap_or("");
        let name = name.trim_start_matches("::");
        name == last || name.ends_with(&format!("::{last}"))
    };
    // Each real directory once: a symlink back into `lib/` would
    // otherwise be walked again at every level, up to the OS's limit.
    let real = |dir: &Path| vfs.canonical(dir).unwrap_or_else(|| dir.to_path_buf());
    let mut seen: HashSet<std::path::PathBuf> = HashSet::default();
    seen.insert(real(lib));
    let mut dirs = vec![lib.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = vfs.read_dir(&dir) else { continue };
        for entry in entries {
            if vfs.is_dir(&entry) {
                if seen.insert(real(&entry)) {
                    dirs.push(entry);
                }
            } else if entry.extension().is_some_and(|e| e == "rb")
                && vfs.read_to_string(&entry).is_ok_and(|text| text.lines().any(opens))
            {
                return true;
            }
        }
    }
    false
}

fn required_features(items: &[crate::app::ProgramItem], out: &mut Vec<String>) {
    for item in items {
        match item {
            crate::app::ProgramItem::Require { feature, relative: false, .. } => out.push(feature.trim_end_matches(".rb").to_string()),
            crate::app::ProgramItem::Branch { then_items, else_items, .. } => {
                required_features(then_items, out);
                required_features(else_items, out);
            }
            _ => {}
        }
    }
}

/// The lockfile gems some source of the tree is a file of, read from the mount directory each sits under.
fn mounted_gems(app: &App, lock: &crate::gems::Lockfile) -> BTreeSet<String> {
    let mut dirs: BTreeSet<&str> = BTreeSet::new();
    for source in &app.sources {
        if let Some((_, rest)) = source.path.split_once(&format!("{}/", super::source_gems::MOUNT))
            && let Some((dir, _)) = rest.split_once('/')
        {
            dirs.insert(dir);
        }
    }
    // Matched whole against each locked `name-version`, as `source_gems::resolve` names the mount: a platform version
    // (`1.0.0-x86_64-linux`) has hyphens of its own.
    lock.specs
        .iter()
        .filter(|(gem, version)| dirs.contains(format!("{gem}-{version}").as_str()))
        .map(|(gem, _)| gem.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::io;
    use std::path::PathBuf;

    /// A gem `lib/` whose `loop` entry is a symlink back to `lib/` itself,
    /// and whose `ext` entry is a symlink to a directory outside it
    /// holding `ext/box.rb`. `read_dir` gives up after `LIMIT` calls, as
    /// the OS does at its symlink depth, so a walk that follows the loop
    /// ends instead of hanging.
    struct Linked {
        read_dirs: Cell<usize>,
    }

    const LIMIT: usize = 64;

    impl Linked {
        /// Where `path` really is: every `loop` component resolves to `lib`.
        fn real(path: &Path) -> PathBuf {
            let mut real = PathBuf::new();
            for part in path.components() {
                if part.as_os_str() == "loop" { real = PathBuf::from("/gem/lib"); } else { real.push(part); }
            }
            if let Ok(rest) = real.strip_prefix("/gem/lib/ext") {
                let mut outside = PathBuf::from("/elsewhere/ext");
                outside.extend(rest.components());
                return outside;
            }
            real
        }
    }

    impl Vfs for Linked {
        fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
            self.read_to_string(path).map(String::into_bytes)
        }
        fn read_to_string(&self, path: &Path) -> io::Result<String> {
            match Self::real(path).to_str() {
                Some("/gem/lib/shelf.rb") => Ok("module Shelf\nend\n".into()),
                Some("/elsewhere/ext/box.rb") => Ok("module Shelf\n  class Box\n  end\nend\n".into()),
                _ => Err(io::ErrorKind::NotFound.into()),
            }
        }
        fn read_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
            self.read_dirs.set(self.read_dirs.get() + 1);
            if self.read_dirs.get() > LIMIT {
                return Err(io::Error::other("too many levels of symbolic links"));
            }
            match Self::real(path).to_str() {
                Some("/gem/lib") => Ok(vec![path.join("shelf.rb"), path.join("loop"), path.join("ext")]),
                Some("/elsewhere/ext") => Ok(vec![path.join("box.rb")]),
                _ => Err(io::ErrorKind::NotFound.into()),
            }
        }
        fn exists(&self, path: &Path) -> bool {
            self.is_dir(path) || self.read_to_string(path).is_ok()
        }
        fn is_dir(&self, path: &Path) -> bool {
            matches!(Self::real(path).to_str(), Some("/gem/lib" | "/elsewhere/ext"))
        }
        fn is_symlink(&self, path: &Path) -> bool {
            path.file_name().is_some_and(|name| name == "loop" || name == "ext")
        }
        fn canonical(&self, path: &Path) -> Option<PathBuf> {
            Some(Self::real(path))
        }
    }

    /// A symlink back into `lib/` is walked once: `lib/` and the linked
    /// `ext/` are read, and the loop adds nothing.
    #[test]
    fn declares_reads_each_real_directory_once() {
        let vfs = Linked { read_dirs: Cell::new(0) };
        assert!(!declares(&vfs, Path::new("/gem/lib"), "Shelf::Crate"));
        assert_eq!(vfs.read_dirs.get(), 2);
    }

    /// A symlinked subdirectory outside `lib/` is still searched.
    #[test]
    fn declares_finds_a_class_under_a_symlinked_directory() {
        let vfs = Linked { read_dirs: Cell::new(0) };
        assert!(declares(&vfs, Path::new("/gem/lib"), "Shelf::Box"));
    }

    /// solid_queue's models, compiled for the queue's records, count as a sourced gem: its own needs (fugit) come
    /// with it. A file of a gem the lockfile locks at another version, or of no gem, does not.
    #[test]
    fn a_gem_whose_files_the_tree_carries_is_sourced() {
        let lock = crate::gems::Lockfile::parse("GEM\n  remote: https://rubygems.org/\n  specs:\n    fugit (1.11.1)\n    nokogiri (1.19.2-arm64-darwin)\n    solid_queue (1.2.1)\n      fugit (~> 1.11)\n\nDEPENDENCIES\n  solid_queue\n");
        let file = |path: &str| crate::span::SourceFile { path: path.to_string(), text: String::new() };
        let app = App {
            sources: vec![
                file("/app/.roundhouse/source_gems/solid_queue-1.2.1/app/models/solid_queue/job.rb"),
                file("/app/.roundhouse/source_gems/fugit-1.9.0/lib/fugit.rb"),
                file("/app/.roundhouse/source_gems/nokogiri-1.19.2-arm64-darwin/lib/nokogiri.rb"),
                file("/app/app/models/post.rb"),
            ],
            ..App::default()
        };
        assert_eq!(mounted_gems(&app, &lock).into_iter().collect::<Vec<_>>(), ["nokogiri", "solid_queue"]);
    }

    /// A raising-façade `GemFate::Modeled` gem (such as `marcel`) depended on
    /// transitively by a sourced gem must be admitted for auto-sourcing even
    /// when the app does not declare it directly in its Gemfile.
    #[test]
    fn transitive_raising_facade_dependency_of_sourced_gem_is_admitted() {
        struct TransitiveMarcelVfs;
        impl Vfs for TransitiveMarcelVfs {
            fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
                self.read_to_string(path).map(String::into_bytes)
            }
            fn read_to_string(&self, path: &Path) -> io::Result<String> {
                match path.to_str() {
                    Some("/app/.bundle/config") => Ok("---\nBUNDLE_PATH: \"vendor/bundle\"\n".into()),
                    Some("/app/vendor/bundle/ruby/4.0.0/gems/marcel-1.0.4/lib/marcel.rb") => {
                        Ok("module Marcel\n  class MimeType\n    def self.for(*); 'text/plain'; end\n  end\nend\n".into())
                    }
                    _ => Err(io::ErrorKind::NotFound.into()),
                }
            }
            fn read_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
                match path.to_str() {
                    Some("/app/vendor/bundle/ruby") => Ok(vec![PathBuf::from("/app/vendor/bundle/ruby/4.0.0")]),
                    Some("/app/vendor/bundle/ruby/4.0.0/gems") => {
                        Ok(vec![PathBuf::from("/app/vendor/bundle/ruby/4.0.0/gems/marcel-1.0.4")])
                    }
                    Some("/app/vendor/bundle/ruby/4.0.0/gems/marcel-1.0.4/lib") => {
                        Ok(vec![PathBuf::from("/app/vendor/bundle/ruby/4.0.0/gems/marcel-1.0.4/lib/marcel.rb")])
                    }
                    _ => Err(io::ErrorKind::NotFound.into()),
                }
            }
            fn exists(&self, path: &Path) -> bool {
                self.is_dir(path) || self.read_to_string(path).is_ok()
            }
            fn is_dir(&self, path: &Path) -> bool {
                matches!(
                    path.to_str(),
                    Some(
                        "/app"
                            | "/app/.bundle"
                            | "/app/vendor"
                            | "/app/vendor/bundle"
                            | "/app/vendor/bundle/ruby"
                            | "/app/vendor/bundle/ruby/4.0.0"
                            | "/app/vendor/bundle/ruby/4.0.0/gems"
                            | "/app/vendor/bundle/ruby/4.0.0/gems/marcel-1.0.4"
                            | "/app/vendor/bundle/ruby/4.0.0/gems/marcel-1.0.4/lib"
                    )
                )
            }
            fn is_symlink(&self, _path: &Path) -> bool {
                false
            }
            fn canonical(&self, path: &Path) -> Option<PathBuf> {
                Some(path.to_path_buf())
            }
        }

        let mut lock = crate::gems::Lockfile::parse(
            "GEM\n  remote: https://rubygems.org/\n  specs:\n    marcel (1.0.4)\n    wrapper_gem (1.0.0)\n      marcel (~> 1.0)\n\nDEPENDENCIES\n  wrapper_gem\n",
        );
        lock.source.push("wrapper_gem".to_string());
        let app = App {
            gem_lock: Some(lock),
            sources: vec![crate::span::SourceFile {
                path: "/app/.roundhouse/source_gems/wrapper_gem-1.0.0/lib/wrapper_gem.rb".to_string(),
                text: String::new(),
            }],
            file_programs: vec![crate::app::FileProgram {
                source: "/app/.roundhouse/source_gems/wrapper_gem-1.0.0/lib/wrapper_gem.rb".to_string(),
                items: vec![crate::app::ProgramItem::Require {
                    feature: "marcel".to_string(),
                    relative: false,
                    span: crate::span::Span::synthetic(),
                }],
            }],
            ..App::default()
        };
        assert_eq!(candidates(&app, &TransitiveMarcelVfs, Path::new("/app")), vec!["marcel"]);
    }

    /// Multi-hop transitive gem dependencies (app -> alpha -> beta -> gamma) and
    /// chained extenders are all discovered in a single `candidates` call without
    /// requiring extra full-app re-ingests per hop.
    #[test]
    fn transitive_gem_chain_and_extenders_resolve_in_one_pass() {
        struct ChainVfs;
        impl Vfs for ChainVfs {
            fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
                self.read_to_string(path).map(String::into_bytes)
            }
            fn read_to_string(&self, path: &Path) -> io::Result<String> {
                match path.to_str() {
                    Some("/app/.bundle/config") => Ok("---\nBUNDLE_PATH: \"vendor/bundle\"\n".into()),
                    Some("/app/vendor/bundle/ruby/4.0.0/gems/alpha-1.0.0/lib/alpha.rb") => {
                        Ok("require 'beta'\nmodule Alpha\n  def self.go; Beta::Tool.run; end\nend\n".into())
                    }
                    Some("/app/vendor/bundle/ruby/4.0.0/gems/beta-1.0.0/lib/beta.rb") => {
                        Ok("module Beta\n  class Tool\n    def self.run; Gamma.value; end\n  end\nend\n".into())
                    }
                    Some("/app/vendor/bundle/ruby/4.0.0/gems/gamma-1.0.0/lib/gamma.rb") => {
                        Ok("module Gamma\n  def self.value; 42; end\nend\n".into())
                    }
                    Some("/app/vendor/bundle/ruby/4.0.0/gems/alpha_ext-1.0.0/lib/alpha_ext.rb") => {
                        Ok("module AlphaExt; end\n".into())
                    }
                    Some("/app/vendor/bundle/ruby/4.0.0/gems/alpha_ext2-1.0.0/lib/alpha_ext2.rb") => {
                        Ok("module AlphaExt2; end\n".into())
                    }
                    _ => Err(io::ErrorKind::NotFound.into()),
                }
            }
            fn read_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
                match path.to_str() {
                    Some("/app/vendor/bundle/ruby") => Ok(vec![PathBuf::from("/app/vendor/bundle/ruby/4.0.0")]),
                    Some("/app/vendor/bundle/ruby/4.0.0/gems") => Ok(vec![
                        PathBuf::from("/app/vendor/bundle/ruby/4.0.0/gems/alpha-1.0.0"),
                        PathBuf::from("/app/vendor/bundle/ruby/4.0.0/gems/beta-1.0.0"),
                        PathBuf::from("/app/vendor/bundle/ruby/4.0.0/gems/gamma-1.0.0"),
                        PathBuf::from("/app/vendor/bundle/ruby/4.0.0/gems/alpha_ext-1.0.0"),
                        PathBuf::from("/app/vendor/bundle/ruby/4.0.0/gems/alpha_ext2-1.0.0"),
                    ]),
                    Some("/app/vendor/bundle/ruby/4.0.0/gems/alpha-1.0.0/lib") => {
                        Ok(vec![PathBuf::from("/app/vendor/bundle/ruby/4.0.0/gems/alpha-1.0.0/lib/alpha.rb")])
                    }
                    Some("/app/vendor/bundle/ruby/4.0.0/gems/beta-1.0.0/lib") => {
                        Ok(vec![PathBuf::from("/app/vendor/bundle/ruby/4.0.0/gems/beta-1.0.0/lib/beta.rb")])
                    }
                    Some("/app/vendor/bundle/ruby/4.0.0/gems/gamma-1.0.0/lib") => {
                        Ok(vec![PathBuf::from("/app/vendor/bundle/ruby/4.0.0/gems/gamma-1.0.0/lib/gamma.rb")])
                    }
                    Some("/app/vendor/bundle/ruby/4.0.0/gems/alpha_ext-1.0.0/lib") => {
                        Ok(vec![PathBuf::from("/app/vendor/bundle/ruby/4.0.0/gems/alpha_ext-1.0.0/lib/alpha_ext.rb")])
                    }
                    Some("/app/vendor/bundle/ruby/4.0.0/gems/alpha_ext2-1.0.0/lib") => {
                        Ok(vec![PathBuf::from("/app/vendor/bundle/ruby/4.0.0/gems/alpha_ext2-1.0.0/lib/alpha_ext2.rb")])
                    }
                    _ => Err(io::ErrorKind::NotFound.into()),
                }
            }
            fn exists(&self, path: &Path) -> bool {
                self.is_dir(path) || self.read_to_string(path).is_ok()
            }
            fn is_dir(&self, path: &Path) -> bool {
                matches!(
                    path.to_str(),
                    Some(
                        "/app"
                            | "/app/.bundle"
                            | "/app/vendor"
                            | "/app/vendor/bundle"
                            | "/app/vendor/bundle/ruby"
                            | "/app/vendor/bundle/ruby/4.0.0"
                            | "/app/vendor/bundle/ruby/4.0.0/gems"
                            | "/app/vendor/bundle/ruby/4.0.0/gems/alpha-1.0.0"
                            | "/app/vendor/bundle/ruby/4.0.0/gems/alpha-1.0.0/lib"
                            | "/app/vendor/bundle/ruby/4.0.0/gems/beta-1.0.0"
                            | "/app/vendor/bundle/ruby/4.0.0/gems/beta-1.0.0/lib"
                            | "/app/vendor/bundle/ruby/4.0.0/gems/gamma-1.0.0"
                            | "/app/vendor/bundle/ruby/4.0.0/gems/gamma-1.0.0/lib"
                            | "/app/vendor/bundle/ruby/4.0.0/gems/alpha_ext-1.0.0"
                            | "/app/vendor/bundle/ruby/4.0.0/gems/alpha_ext-1.0.0/lib"
                            | "/app/vendor/bundle/ruby/4.0.0/gems/alpha_ext2-1.0.0"
                            | "/app/vendor/bundle/ruby/4.0.0/gems/alpha_ext2-1.0.0/lib"
                    )
                )
            }
            fn is_symlink(&self, _path: &Path) -> bool {
                false
            }
            fn canonical(&self, path: &Path) -> Option<PathBuf> {
                Some(path.to_path_buf())
            }
        }

        let lock = crate::gems::Lockfile::parse(
            "GEM\n  remote: https://rubygems.org/\n  specs:\n    alpha (1.0.0)\n      beta (~> 1.0)\n    alpha_ext (1.0.0)\n      alpha (~> 1.0)\n    alpha_ext2 (1.0.0)\n      alpha_ext (~> 1.0)\n    beta (1.0.0)\n      gamma (~> 1.0)\n    gamma (1.0.0)\n\nDEPENDENCIES\n  alpha\n  alpha_ext\n  alpha_ext2\n",
        );
        let app = App {
            gem_lock: Some(lock),
            boot_gem_constants: vec!["Alpha".to_string()],
            ..App::default()
        };
        let found = candidates_with_extensions(&app, &ChainVfs, Path::new("/app"));
        assert_eq!(found.gems, vec!["alpha", "alpha_ext", "alpha_ext2", "beta", "gamma"]);
        assert_eq!(found.extenders, vec!["alpha_ext", "alpha_ext2"]);
    }

    #[test]
    fn a_railtie_that_mixes_into_requests_is_told_from_one_that_does_not() {
        let railtie = |body: &str| format!("class Railtie < ::Rails::Railtie\n  initializer \"gem\" do |app|\n    ActiveSupport.on_load(:action_controller) do\n      {body}\n    end\n  end\nend\n");
        assert!(mixes_into_requests(&railtie("ActionDispatch::Request.class_eval do\n        include Gem::Checker\n      end")));
        assert!(mixes_into_requests(&railtie("::ActionDispatch::Request.include Gem::Checker")));
        assert!(!mixes_into_requests(&railtie("include Gem::Helper")));
        assert!(!mixes_into_requests(&railtie("ActionDispatch::Request.new({})\n      include Gem::Helper")));
    }
}
