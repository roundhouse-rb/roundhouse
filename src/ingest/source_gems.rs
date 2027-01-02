use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use crate::gems::Lockfile;
use crate::vfs::Vfs;

pub(crate) const MOUNT: &str = ".roundhouse/source_gems";

/// Is `path` a file of `gem` at `version`, compiled from source? The
/// file is recorded at its installed path or under the app's mount.
pub(crate) fn file_of(path: &str, gem: &str, version: &str) -> bool {
    let dir = format!("{gem}-{version}");
    path.contains(&format!("/gems/{dir}/")) || path.contains(&format!("{MOUNT}/{dir}/"))
}

pub(super) struct SourceGem {
    name: String,
    pub mount: PathBuf,
    installed: PathBuf,
    files: BTreeSet<PathBuf>,
    /// Of `files`, those no load-time code reaches: by an `autoload` it does not read or a `require` in a method it does not call.
    lazy: BTreeSet<PathBuf>,
    /// Not their files as loaded at boot: Zeitwerk leaves a constant autoloaded from a `.rb` path to the gem, not what the file requires.
    reserved: BTreeSet<String>,
    /// Compiled into the Spinel tree alone (`auto_source_gems`): the ruby family loads the real gem, so its
    /// load-time probes answer as Spinel does.
    pub spinel_only: bool,
}

impl SourceGem {
    /// The text of each file the gem compiles, its load-time branches settled as the mount reads them.
    pub(super) fn texts<V: Vfs + ?Sized>(&self, vfs: &V) -> Vec<String> {
        self.files
            .iter()
            .filter_map(|rel| vfs.read_to_string(&self.installed.join(rel)).ok())
            .map(|text| super::ruby_conditions::settled_for(&text, self.spinel_only).unwrap_or(text))
            .collect()
    }

    /// Does the gem define what `path`, one of its files under the mount,
    /// declares before the app's autoloaders are set up? Not for a file Ruby
    /// reads later ([`Self::lazy`]): Zeitwerk sets its own autoload over what
    /// one of those declares, so an app file at that constant's path still loads.
    pub(super) fn loaded_at_boot(&self, path: &Path) -> bool {
        path.strip_prefix(&self.mount).is_ok_and(|rel| self.files.contains(rel) && !self.lazy.contains(rel))
    }

    pub(super) fn reserved(&self) -> impl Iterator<Item = &String> {
        self.reserved.iter()
    }

    /// The installed gem's `lib/` and `app/`, read in place.
    pub(super) fn source_dirs(&self) -> Vec<PathBuf> {
        vec![self.installed.join("lib"), self.installed.join("app")]
    }
}

#[derive(Default)]
pub(super) struct AppFeatures {
    required: BTreeSet<String>,
    autoloaded: BTreeSet<String>,
}

impl AppFeatures {
    pub(super) fn require(&mut self, features: impl IntoIterator<Item = String>) {
        self.required.extend(features);
    }
}

pub(super) fn scan_app_features<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> AppFeatures {
    app_required_features(vfs, dir)
}

pub(super) fn resolve<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    lock: Option<&Lockfile>,
    names: &[String],
    spinel_only: bool,
) -> Result<Vec<SourceGem>, String> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let Some(lock) = lock else {
        return Err(format!("source_gems names {} but the app has no Gemfile.lock", names.join(", ")));
    };
    let roots = crate::i18n::gems::gem_roots(vfs, dir);
    let app_features = app_required_features(vfs, dir);
    resolve_with(vfs, dir, lock, &roots, &app_features, names, spinel_only)
}

pub(super) fn resolve_with<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    lock: &Lockfile,
    roots: &[PathBuf],
    app_features: &AppFeatures,
    names: &[String],
    spinel_only: bool,
) -> Result<Vec<SourceGem>, String> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let mut gems = Vec::new();
    for name in names {
        let Some(version) = lock.version_of(name) else {
            return Err(format!("source_gems names {name:?}, which Gemfile.lock does not resolve"));
        };
        if lock.is_in_repo(name) {
            return Err(format!("source_gems names {name:?}, which Gemfile.lock already takes from the app's tree"));
        }
        let Some(installed) = crate::i18n::gems::installed_gem_locked(vfs, roots, lock, name, version) else {
            return Err(format!(
                "source_gems names {name:?} {version}, which no gem root holds (BUNDLE_PATH, GEM_HOME, GEM_PATH): run bundle install"
            ));
        };
        // Not lexical first: a `..` after a linked app dir resolves through the link, as the OS reads it
        let installed = vfs.canonical(&installed).unwrap_or_else(|| normalize(&installed));
        let native_features = native_features(vfs, roots, lock, name);
        let native = |feature: &str| native_features.contains(feature);
        let mut reached = required_files(vfs, &installed, name, lock.gemfile_requires.get(name), &native, spinel_only)?;
        // Not only what the gem requires: the app's own `require "devise/orm/active_record"` loads that file of the gem too.
        let lib = installed.join("lib");
        let held = |features: &BTreeSet<String>| -> Vec<String> {
            features.iter().filter(|f| in_lib(f) && vfs.exists(&lib.join(format!("{f}.rb")))).cloned().collect()
        };
        let mut extra = held(&app_features.required);
        // Nor only what a literal require names: the observed boot loads a file whose path the gem builds (aasm's `require_persistence`).
        if let Some(patches) = crate::observed_shapes::installed() {
            // Not only `name-version`: the observer names the directory the gem is installed in (`nokogiri-1.16-x86_64-linux`).
            let dir = installed.file_name().map(|d| d.to_string_lossy().into_owned()).unwrap_or_else(|| format!("{name}-{version}"));
            extra.extend(patches.loaded_features(&dir).iter().filter(|f| vfs.exists(&lib.join(format!("{f}.rb")))).cloned());
        }
        // Not at boot for the app's own `autoload :Box, "shelf/box"`, which comes after its autoloaders are set up.
        for (features, boot) in [(extra, true), (held(&app_features.autoloaded), false)] {
            if features.is_empty() {
                continue;
            }
            let more = required_files(vfs, &installed, name, Some(&features), &native, spinel_only)?;
            // A file either walk reaches at boot is loaded at boot.
            if boot {
                reached.at_boot.extend(more.at_boot);
                reached.reserved.extend(more.reserved);
            }
            reached.files.extend(more.files);
        }
        let Reached { files, at_boot, reserved, engine } = reached;
        let lazy = files.iter().filter(|f| !at_boot.contains(*f) && !engine.contains(*f)).cloned().collect();
        gems.push(SourceGem { name: name.clone(), mount: dir.join(MOUNT).join(format!("{name}-{version}")), installed, files, lazy, reserved, spinel_only });
    }
    Ok(gems)
}

/// Is `feature` a path that stays below the `lib/` it is joined to?
// Not an absolute one: `Path::join` drops the `lib/` before it, and a file of the host read as the gem's own.
fn in_lib(feature: &str) -> bool {
    Path::new(feature).components().all(|part| matches!(part, std::path::Component::Normal(_)))
}

/// Adds to each of `gems` the files another of them requires, and what those reach.
// Not what a gem's own entry reaches alone: google-apis-core's is an empty module, its files left to the gems that use it.
pub(super) fn reach_across<V: Vfs + ?Sized>(vfs: &V, dir: &Path, lock: Option<&Lockfile>, gems: &mut [SourceGem]) {
    let Some(lock) = lock.filter(|_| gems.len() > 1) else { return };
    let file_of = |feature: &str| Path::new("lib").join(format!("{feature}.rb"));
    // Not a framework gem's mounted models: nothing of its `lib/` is carried.
    let carries_lib: Vec<bool> = gems.iter().map(|gem| gem.files.iter().any(|rel| rel.starts_with("lib"))).collect();
    let mut owners: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut walked = BTreeSet::new();
    // Not asked twice: a file a native `require` keeps out never joins `files`.
    let mut asked = BTreeSet::new();
    let mut native: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
    loop {
        let mut wanted: BTreeMap<(usize, bool), Vec<String>> = BTreeMap::new();
        let mut named: Vec<(usize, String)> = Vec::new();
        for (at, gem) in gems.iter().enumerate() {
            for rel in &gem.files {
                let boot = !gem.lazy.contains(rel);
                if !walked.insert((at, rel.clone(), boot)) {
                    continue;
                }
                let Ok(text) = vfs.read_to_string(&gem.installed.join(rel)) else { continue };
                if !text.contains("require") && !text.contains("autoload") {
                    continue;
                }
                let text = super::ruby_conditions::settled_for(&text, gem.spinel_only).unwrap_or(text);
                for load in loads(&text).loads.into_iter().filter(|load| !load.relative) {
                    let feature = load.feature.trim_end_matches(".rb").to_string();
                    if !in_lib(&feature) {
                        continue;
                    }
                    let held = owners.entry(feature.clone()).or_insert_with(|| {
                        (0..gems.len()).filter(|i| carries_lib[*i] && vfs.exists(&gems[*i].installed.join(file_of(&feature)))).collect()
                    });
                    // Its own file first, which its walk has followed.
                    if held.contains(&at) {
                        continue;
                    }
                    let Some(&owner) = held.first() else { continue };
                    // Not only within one gem: Zeitwerk defers to any `.rb` path's autoload, whether or not the file is read.
                    if boot && load.feature.ends_with(".rb") && let Some(constant) = &load.constant {
                        named.push((owner, constant.clone()));
                    }
                    let boot = boot && load.constant.is_none() && load.method.is_none();
                    let rel = file_of(&feature);
                    let reached = gems[owner].files.contains(&rel) && !(boot && gems[owner].lazy.contains(&rel));
                    if !reached && asked.insert((owner, boot, feature.clone())) {
                        wanted.entry((owner, boot)).or_default().push(feature);
                    }
                }
            }
        }
        for (owner, constant) in named {
            gems[owner].reserved.insert(constant);
        }
        if wanted.is_empty() {
            return;
        }
        for ((owner, boot), features) in wanted {
            let gem = &mut gems[owner];
            let native = native.entry(owner).or_insert_with(|| native_features(vfs, &crate::i18n::gems::gem_roots(vfs, dir), lock, &gem.name));
            let Ok(more) = required_files(vfs, &gem.installed, &gem.name, Some(&features), &|feature| native.contains(feature), gem.spinel_only) else { continue };
            for rel in more.files {
                if boot && more.at_boot.contains(&rel) {
                    gem.lazy.remove(&rel);
                } else if !gem.files.contains(&rel) {
                    gem.lazy.insert(rel.clone());
                }
                gem.files.insert(rel);
            }
            if boot {
                gem.reserved.extend(more.reserved);
            }
        }
    }
}

/// A framework gem's record models, mounted from its installed source when
/// the compiler stands in for the rest of it: every `.rb` under the gem's
/// `app/models` and the `app/jobs` they name, and nothing it requires. None when the lockfile does not
/// resolve the gem or no gem root holds that version.
pub(super) fn framework_models<V: Vfs + ?Sized>(vfs: &V, dir: &Path, lock: Option<&Lockfile>, name: &str) -> Option<SourceGem> {
    let lock = lock?;
    let version = lock.version_of(name)?;
    let roots = crate::i18n::gems::gem_roots(vfs, dir);
    let installed = crate::i18n::gems::installed_gem(vfs, &roots, name, version)?;
    let installed = vfs.canonical(&installed).unwrap_or_else(|| normalize(&installed));
    let mut files = BTreeSet::new();
    let mut dirs = vec![installed.join("app/models"), installed.join("app/jobs")];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = vfs.read_dir(&dir) else { continue };
        for entry in entries {
            if vfs.is_symlink(&entry) {
                continue;
            }
            if vfs.is_dir(&entry) {
                dirs.push(entry);
            } else if entry.extension().is_some_and(|e| e == "rb") {
                files.insert(entry.strip_prefix(&installed).ok()?.to_path_buf());
            }
        }
    }
    (!files.is_empty()).then(|| SourceGem {
        name: name.to_string(),
        mount: dir.join(MOUNT).join(format!("{name}-{version}")),
        installed,
        files,
        lazy: BTreeSet::new(),
        reserved: BTreeSet::new(),
        spinel_only: false,
    })
}

/// The features locked gems build as C extensions the Spinel tree cannot build, and whose namespace
/// no runtime port stands in for (idn-ruby's `idn`): Ruby on that tree raises LoadError where one is
/// required. A feature is a gem's when its `ext/**/extconf.rb` makes it (`create_makefile('idn')`).
/// Not a standard-library gem the Gemfile pins (`gem "openssl"`): the Spinel side supplies it as it
/// does when the gem is left implicit, so pinning it must not drop the files that require it.
fn native_features<V: Vfs + ?Sized>(vfs: &V, roots: &[PathBuf], lock: &Lockfile, from: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for (gem, version) in &lock.specs {
        if gem == from
            || matches!(crate::gems::fate_of(gem), crate::gems::GemFate::Stdlib)
            || crate::gems::namespace_candidates(gem).iter().any(|ns| crate::gems::ported_runtime_constants().contains(ns))
        {
            continue;
        }
        let Some(dir) = crate::i18n::gems::installed_gem(vfs, roots, gem, version) else { continue };
        let mut dirs = vec![dir.join("ext")];
        while let Some(at) = dirs.pop() {
            let Ok(entries) = vfs.read_dir(&at) else { continue };
            for entry in entries {
                if vfs.is_dir(&entry) {
                    dirs.push(entry);
                } else if entry.file_name().is_some_and(|n| n == "extconf.rb")
                    && let Ok(text) = vfs.read_to_string(&entry)
                {
                    for line in text.lines() {
                        if let Some(rest) = line.trim_start().strip_prefix("create_makefile")
                            && let Some(feature) = rest.split(['"', '\'']).nth(1)
                        {
                            out.insert(feature.to_string());
                        }
                    }
                }
            }
        }
    }
    out
}

/// A file that requires such a feature where it always runs as the file loads: at the top level or in a
/// module or class body, under no condition and outside any `begin … rescue`. Loading it raises first.
fn requires_native(text: &str, native: &dyn Fn(&str) -> bool) -> bool {
    fn walk(node: &ruby_prism::Node<'_>, native: &dyn Fn(&str) -> bool) -> bool {
        if let Some(p) = node.as_program_node() {
            return walk(&p.statements().as_node(), native);
        }
        if let Some(st) = node.as_statements_node() {
            return st.body().iter().any(|child| walk(&child, native));
        }
        if let Some(m) = node.as_module_node() {
            return m.body().is_some_and(|b| walk(&b, native));
        }
        if let Some(c) = node.as_class_node() {
            return c.body().is_some_and(|b| walk(&b, native));
        }
        if let Some(b) = node.as_begin_node() {
            return b.rescue_clause().is_none() && b.statements().is_some_and(|st| walk(&st.as_node(), native));
        }
        let Some(call) = node.as_call_node() else { return false };
        if call.receiver().is_some() || call.name().as_slice() != b"require" {
            return false;
        }
        let args: Vec<_> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        matches!(args.as_slice(), [arg] if arg.as_string_node().is_some_and(|s| native(&String::from_utf8_lossy(s.unescaped()))))
    }
    let parsed = super::prism::parse_silent(text.as_bytes());
    walk(&parsed.node(), native)
}



/// The features the app's own Ruby requires by name (`require "devise/orm/active_record"` in an
/// initializer) or autoloads a constant from, in `config/`, `app/` and `lib/`.
fn app_required_features<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> AppFeatures {
    let mut out = AppFeatures::default();
    let mut dirs: Vec<PathBuf> = ["config", "app", "lib"].iter().map(|d| dir.join(d)).collect();
    while let Some(at) = dirs.pop() {
        let Ok(entries) = vfs.read_dir(&at) else { continue };
        for entry in entries {
            // Not through a link: one back to an ancestor never empties the walk.
            if vfs.is_symlink(&entry) {
                continue;
            }
            if vfs.is_dir(&entry) {
                dirs.push(entry);
            } else if entry.extension().is_some_and(|e| e == "rb")
                && let Ok(text) = vfs.read_to_string(&entry)
                && (text.contains("require") || text.contains("autoload"))
            {
                for load in loads(&text).loads.into_iter().filter(|load| !load.relative) {
                    let into = if load.constant.is_some() { &mut out.autoloaded } else { &mut out.required };
                    into.insert(load.feature.trim_end_matches(".rb").to_string());
                }
            }
        }
    }
    out
}

struct Reached {
    files: BTreeSet<PathBuf>,
    at_boot: BTreeSet<PathBuf>,
    reserved: BTreeSet<String>,
    /// Not lazy though nothing requires them: Rails puts an engine's `app/` and routes on the host's paths.
    engine: BTreeSet<PathBuf>,
}

#[derive(Default)]
struct LoadTime {
    in_methods: BTreeMap<String, (Vec<PathBuf>, LoadTimeUses)>,
    called: BTreeSet<String>,
    reads: Vec<Vec<String>>,
    autoloads: BTreeMap<String, PathBuf>,
}

impl LoadTime {
    /// Not lazy for want of a call by name: Ruby runs these itself.
    fn runs_unnamed(method: &str) -> bool {
        matches!(method, "included" | "extended" | "prepended" | "inherited" | "method_added" | "singleton_method_added")
    }

    fn is_called(&self, method: &str) -> bool {
        Self::runs_unnamed(method) || self.called.contains(if method == "initialize" { "new" } else { method })
    }

    fn called_loads(&mut self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        loop {
            let run: Vec<String> = self.in_methods.keys().filter(|m| self.is_called(m)).cloned().collect();
            if run.is_empty() {
                return out;
            }
            for method in run {
                let Some((files, uses)) = self.in_methods.remove(&method) else { continue };
                out.extend(files);
                self.called.extend(uses.calls);
                self.reads.extend(uses.reads);
            }
        }
    }

    /// Not any name a read may mean, only the innermost the gem has: `Box` in `Shelf::Crate` may be its own.
    fn read_autoloads<V: Vfs + ?Sized>(&self, vfs: &V, gem: &Path, at_boot: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
        let mut defined = None;
        self.reads
            .iter()
            .filter(|names| names.iter().any(|name| self.autoloads.contains_key(name)))
            .filter_map(|names| {
                let defined = defined.get_or_insert_with(|| {
                    super::gem_shadowed_files::defined_constants(vfs, &at_boot.iter().map(|rel| gem.join(rel)).collect::<Vec<_>>())
                });
                names.iter().find(|name| self.autoloads.contains_key(*name) || defined.contains(*name)).and_then(|name| self.autoloads.get(name)).cloned()
            })
            .collect()
    }
}

fn required_files<V: Vfs + ?Sized>(
    vfs: &V,
    gem: &Path,
    name: &str,
    gemfile_requires: Option<&Vec<String>>,
    native: &dyn Fn(&str) -> bool,
    spinel_only: bool,
) -> Result<Reached, String> {
    let lib = gem.join("lib");
    // Not the gem's name when the app's Gemfile says what Bundler requires (svg-graph has no `svg-graph.rb`).
    let entries: Vec<PathBuf> = match gemfile_requires.filter(|features| !features.is_empty()) {
        Some(features) => {
            let mut entries = Vec::new();
            for feature in features {
                let path = lib.join(if feature.ends_with(".rb") { feature.clone() } else { format!("{feature}.rb") });
                if !vfs.exists(&path) {
                    return Err(format!("source gem {name:?}: the Gemfile requires {feature:?}, which its lib/ does not hold"));
                }
                entries.push(path);
            }
            entries
        }
        None => [name.to_string(), name.replace('-', "/")]
            .into_iter()
            .map(|feature| lib.join(format!("{feature}.rb")))
            .find(|path| vfs.exists(path))
            .into_iter()
            .collect(),
    };
    if entries.is_empty() {
        return Err(format!("source gem {name:?} has no lib/{name}.rb to require"));
    }
    let mut seen = BTreeSet::new();
    // What the gem loads while it boots.
    let mut at_boot = BTreeSet::new();
    let mut load_time = LoadTime::default();
    let mut reserved = BTreeSet::new();
    let mut carries_none = BTreeSet::new();
    let mut pending: Vec<(PathBuf, bool)> = entries.into_iter().map(|entry| (entry, true)).collect();
    loop {
        let Some((file, boot)) = pending.pop() else {
            pending.extend(load_time.called_loads().into_iter().map(|path| (path, true)));
            if pending.is_empty() {
                let read = load_time.read_autoloads(vfs, gem, &at_boot);
                pending.extend(read.into_iter().filter(|path| path.strip_prefix(gem).is_ok_and(|rel| !at_boot.contains(rel) && !carries_none.contains(rel))).map(|path| (path, true)));
            }
            if pending.is_empty() {
                break;
            }
            continue;
        };
        let rel = file.strip_prefix(gem).unwrap().to_path_buf();
        let first = seen.insert(rel.clone());
        // Walked again when a file first reached through an autoload is reached at boot: what it loads is loaded at boot too.
        if !first && !(boot && !at_boot.contains(&rel)) {
            continue;
        }
        if boot {
            at_boot.insert(rel.clone());
        }
        let text = vfs.read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        // Not as written: a branch never taken, the other engine's (httpclient's `if defined? JRUBY_VERSION`) or one Spinel
        // skips, requires a file no tree runs.
        let text = super::ruby_conditions::settled_for(&text, spinel_only).unwrap_or(text);
        // Not carried: on the Spinel tree its require raises LoadError, and a `rescue LoadError` takes the other file (addressable's IDNA picks pure.rb).
        if requires_native(&text, native) {
            seen.remove(&rel);
            at_boot.remove(&rel);
            carries_none.insert(rel);
            continue;
        }
        // Not only what is required: a Zeitwerk loader autoloads every file under its root dirs by its constant name.
        if let Some((roots, ignored)) = zeitwerk_dirs(&text, file.parent().unwrap(), &lib) {
            let mut dirs = roots;
            while let Some(dir) = dirs.pop() {
                let Ok(entries) = vfs.read_dir(&dir) else { continue };
                for entry in entries {
                    if vfs.is_symlink(&entry) || ignored.iter().any(|i| entry.starts_with(i)) {
                        continue;
                    }
                    if vfs.is_dir(&entry) {
                        dirs.push(entry);
                    } else if entry.extension().is_some_and(|e| e == "rb") {
                        // Zeitwerk's autoloads name `.rb` paths, which an app file at that constant's path defers to.
                        pending.push((entry, boot));
                    }
                }
            }
        }
        // Not only literal features: a method that autoloads a path it builds (devise's `add_module`, `"devise/models/#{module_name}"`) may load any file of that directory, the first time its constant is read.
        for prefix in built_autoload_dirs(&text) {
            let Ok(entries) = vfs.read_dir(&lib.join(&prefix)) else { continue };
            for entry in entries {
                if entry.extension().is_some_and(|e| e == "rb") && !vfs.is_dir(&entry) {
                    pending.push((normalize(&entry), false));
                }
            }
        }
        // A feature handed to another library's loader (devise_invitable's `Devise.add_module :invitable, model:
        // "devise_invitable/models"`, which Devise autoloads under `Devise::Models`): that file of this gem,
        // loaded the first time its constant is read.
        for feature in handed_features(&text) {
            let path = normalize(&lib.join(if feature.ends_with(".rb") { feature } else { format!("{feature}.rb") }));
            if path.starts_with(&lib) && vfs.exists(&path) && !vfs.is_dir(&path) {
                pending.push((path, false));
            }
        }
        // ActiveSupport::Autoload's `autoload :Name` with no path (simple_form's `eager_autoload do autoload :FormBuilder
        // end`): the file its module's nesting and the name underscore to, which Rails' eager load reads at boot.
        for feature in active_support_autoloads(&text) {
            let path = normalize(&lib.join(format!("{feature}.rb")));
            if vfs.exists(&path) {
                pending.push((path, false));
            }
        }
        // Not only literal features: a top-level `Dir.glob(pattern).each { |f| require f }` requires every file it lists.
        for path in glob_required(vfs, &text, &file) {
            if path.starts_with(&lib) {
                pending.push((path, boot));
            }
        }
        let found = loads(&text);
        for Load { relative, feature, constant, method } in found.loads {
            let base = if relative { file.parent().unwrap().to_path_buf() } else { lib.clone() };
            let named_rb = feature.ends_with(".rb");
            let path = base.join(if named_rb { feature } else { format!("{feature}.rb") });
            let path = normalize(&path);
            if !path.starts_with(&lib) || !vfs.exists(&path) {
                continue;
            }
            if boot && let Some(constant) = &constant {
                load_time.autoloads.insert(constant.clone(), path.clone());
                if named_rb {
                    reserved.insert(constant.clone());
                }
            }
            if boot && let Some(method) = &method {
                load_time.in_methods.entry(method.clone()).or_default().0.push(path.clone());
            }
            pending.push((path, boot && constant.is_none() && method.is_none()));
        }
        if boot {
            for (method, uses) in found.uses {
                match method {
                    None => {
                        load_time.called.extend(uses.calls);
                        load_time.reads.extend(uses.reads);
                    }
                    Some(method) => {
                        let held = &mut load_time.in_methods.entry(method).or_default().1;
                        held.calls.extend(uses.calls);
                        held.reads.extend(uses.reads);
                    }
                }
            }
        }
    }
    let mut engine = BTreeSet::new();
    // An engine's app/ is no require target: Rails puts it on the host's load paths, so it is the gem's code too
    if super::app::declares_rails_engine(vfs, &lib) {
        // Its route set too, which the host's `mount` draws.
        // And its own import map, which an initializer of its draws (`engine_config::importmap_initializer`).
        for file in ["config/routes.rb", "config/importmap.rb"] {
            if vfs.exists(&gem.join(file)) && !vfs.is_symlink(&gem.join(file)) {
                engine.insert(PathBuf::from(file));
            }
        }
        let mut dirs = vec![gem.join("app")];
        while let Some(dir) = dirs.pop() {
            let Ok(entries) = vfs.read_dir(&dir) else { continue };
            for entry in entries {
                // A link could reach outside the gem, or back into it
                if vfs.is_symlink(&entry) {
                    continue;
                }
                if vfs.is_dir(&entry) {
                    dirs.push(entry);
                } else if let Ok(rel) = entry.strip_prefix(gem) {
                    engine.insert(rel.to_path_buf());
                }
            }
        }
    }
    seen.extend(engine.iter().cloned());
    Ok(Reached { files: seen, at_boot, reserved, engine })
}

/// The paths the Zeitwerk loaders of the gem at `lib` ignore: Ruby loads
/// nothing under them unless something requires it.
pub(super) fn zeitwerk_ignored<V: Vfs + ?Sized>(vfs: &V, lib: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for file in super::app::read_rb_files(vfs, lib).unwrap_or_default() {
        let Ok(text) = vfs.read_to_string(&file) else { continue };
        if let Some((_, ignored)) = zeitwerk_dirs(&text, file.parent().unwrap_or(lib), lib) {
            out.extend(ignored);
        }
    }
    out
}

// `None` for a root or an ignore this cannot read as a path, or a root outside lib/: mounting what it leaves out would ingest code the gem never loads.
pub(crate) fn zeitwerk_dirs(text: &str, dir: &Path, lib: &Path) -> Option<(Vec<PathBuf>, Vec<PathBuf>)> {
    let for_gem = text.contains("Zeitwerk::Loader.for_gem");
    if !(for_gem || text.contains("Zeitwerk::Loader.new")) || !text.contains(".setup") {
        return None;
    }
    struct Calls<'a> {
        dir: &'a Path,
        roots: Vec<Option<PathBuf>>,
        ignores: Vec<Option<PathBuf>>,
    }
    impl<'pr> ruby_prism::Visit<'pr> for Calls<'_> {
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            let name = node.name();
            let name = name.as_slice();
            if (name == b"push_dir" || name == b"ignore") && node.receiver().is_some() {
                let arg = node.arguments().and_then(|a| a.arguments().iter().next());
                // Not a glob as the path an `ignore` spells: Zeitwerk expands it, and a literal `*` would ignore nothing here. A root is no glob, nor the gem's own directory.
                let path = arg
                    .and_then(|a| path_of(&a, self.dir))
                    .filter(|p| {
                        name == b"push_dir"
                            || !p.strip_prefix(self.dir).unwrap_or(p).to_string_lossy().contains(['*', '?', '[', '{'])
                    })
                    .map(|p| normalize(&p));
                if name == b"push_dir" { self.roots.push(path) } else { self.ignores.push(path) }
            }
            ruby_prism::visit_call_node(self, node);
        }
    }
    let parsed = super::prism::parse_silent(text.as_bytes());
    let mut calls = Calls { dir, roots: Vec::new(), ignores: Vec::new() };
    ruby_prism::Visit::visit(&mut calls, &parsed.node());
    let mut roots: Vec<PathBuf> = calls.roots.into_iter().collect::<Option<_>>()?;
    if for_gem {
        roots.push(lib.to_path_buf());
    }
    if roots.is_empty() || roots.iter().any(|r| !r.starts_with(lib)) {
        return None;
    }
    let ignores = calls.ignores.into_iter().collect::<Option<_>>()?;
    Some((roots, ignores))
}

/// The paths a loader's `do_not_eager_load` names, or `None` for one this cannot read as a path.
pub(crate) fn zeitwerk_eager_exclusions(text: &str, dir: &Path) -> Option<Vec<PathBuf>> {
    struct Calls<'a> {
        dir: &'a Path,
        paths: Vec<Option<PathBuf>>,
    }
    impl<'pr> ruby_prism::Visit<'pr> for Calls<'_> {
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            if node.name().as_slice() == b"do_not_eager_load" && node.receiver().is_some() {
                match node.arguments() {
                    Some(args) => self.paths.extend(args.arguments().iter().map(|a| path_of(&a, self.dir).map(|p| normalize(&p)))),
                    None => self.paths.push(None),
                }
            }
            ruby_prism::visit_call_node(self, node);
        }
    }
    let parsed = super::prism::parse_silent(text.as_bytes());
    let mut calls = Calls { dir, paths: Vec::new() };
    ruby_prism::Visit::visit(&mut calls, &parsed.node());
    calls.paths.into_iter().collect()
}

pub(super) fn path_of(node: &ruby_prism::Node<'_>, dir: &Path) -> Option<PathBuf> {
    let text = |n: &ruby_prism::Node<'_>| n.as_string_node().map(|s| String::from_utf8_lossy(s.unescaped()).into_owned());
    if let Some(call) = node.as_call_node() {
        let name = call.name();
        let args: Vec<ruby_prism::Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        let on_file = call.receiver().is_some_and(|r| r.as_constant_read_node().is_some_and(|c| c.name().as_slice() == b"File"));
        return match (name.as_slice(), call.receiver().is_some(), args.as_slice()) {
            (b"__dir__", false, []) => Some(dir.to_path_buf()),
            (b"expand_path", true, [rel, base]) if on_file => Some(path_of(base, dir)?.join(text(rel)?)),
            (b"join", true, [base, rest @ ..]) if on_file && !rest.is_empty() => {
                let mut path = path_of(base, dir)?;
                for part in rest {
                    path = path.join(text(part)?);
                }
                Some(path)
            }
            _ => None,
        };
    }
    let interpolated = node.as_interpolated_string_node()?;
    let parts: Vec<ruby_prism::Node<'_>> = interpolated.parts().iter().collect();
    let [head, tail] = parts.as_slice() else { return None };
    let embedded = head.as_embedded_statements_node()?.statements()?.body().iter().collect::<Vec<_>>();
    let [base] = embedded.as_slice() else { return None };
    let rest = text(tail)?;
    let rest = rest.strip_prefix('/')?;
    if rest.contains('*') {
        return None;
    }
    Some(path_of(base, dir)?.join(rest))
}

fn glob_required<V: Vfs + ?Sized>(vfs: &V, text: &str, file: &Path) -> Vec<PathBuf> {
    let list_dir = |dir: &Path| -> Vec<(String, bool)> {
        vfs.read_dir(dir)
            .map(|entries| entries.into_iter().filter_map(|e| Some((e.file_name()?.to_str()?.to_string(), vfs.is_dir(&e)))).collect())
            .unwrap_or_default()
    };
    let parsed = ruby_prism::parse(text.as_bytes());
    let path = file.display().to_string();
    let mut locals = super::glob_autoload::Locals::default();
    let mut out = Vec::new();
    for statement in super::util::flatten_statements(parsed.node().as_program_node().map(|p| p.statements().as_node()).unwrap_or(parsed.node())) {
        if locals.record(&statement, &path) {
            continue;
        }
        if let Some(files) = super::glob_autoload::glob_requires(&statement, &path, &locals, &list_dir) {
            out.extend(files.into_iter().map(PathBuf::from));
        }
    }
    out
}

struct Load {
    relative: bool,
    feature: String,
    constant: Option<String>,
    method: Option<String>,
}

#[derive(Default)]
struct LoadTimeUses {
    calls: BTreeSet<String>,
    reads: Vec<Vec<String>>,
}

#[derive(Default)]
struct Loads {
    loads: Vec<Load>,
    uses: BTreeMap<Option<String>, LoadTimeUses>,
}

fn loads(text: &str) -> Loads {
    /// `.4`: the blocks entered, each with its own locals and the outer ones it writes. `.5`: the file's helpers that
    /// register an autoload of their two arguments (`autoload_helpers`), whose literal calls count as `autoload`s.
    /// `.6`: the `def`s entered, by name. `.7`: the class and module bodies entered, each by its path as written.
    /// `.8`: the names the file lists in a constant. `.9`: each `|name|` a block entered takes from such a list.
    struct Finder(
        Loads, usize, Vec<Vec<u8>>, usize, Vec<(Vec<Vec<u8>>, Vec<Vec<u8>>)>, Vec<Vec<u8>>, Vec<String>, Vec<String>,
        BTreeMap<String, Vec<String>>, Vec<(Vec<u8>, Vec<String>)>,
    );
    /// `File.dirname(__FILE__)` or `__dir__`: the directory of the file being loaded.
    fn file_dir(node: &ruby_prism::Node<'_>) -> bool {
        if let Some(call) = node.as_call_node() {
            if call.name().as_slice() == b"__dir__" && call.receiver().is_none() && call.arguments().is_none() {
                return true;
            }
            let file = call.receiver().and_then(|r| r.as_constant_read_node()).is_some_and(|c| c.name().as_slice() == b"File");
            let args: Vec<_> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
            return file && call.name().as_slice() == b"dirname" && matches!(args.as_slice(), [a] if a.as_source_file_node().is_some());
        }
        false
    }
    /// `File.expand_path("json", __dir__)` or `File.join(__dir__, "json")` (message_bus's codecs): a path relative to
    /// the file, as `require_relative` takes it.
    fn dir_relative(node: &ruby_prism::Node<'_>) -> Option<String> {
        let call = node.as_call_node()?;
        if !call.receiver().and_then(|r| r.as_constant_read_node()).is_some_and(|c| c.name().as_slice() == b"File") {
            return None;
        }
        let args: Vec<_> = call.arguments()?.arguments().iter().collect();
        let literal = |n: &ruby_prism::Node<'_>| n.as_string_node().map(|s| String::from_utf8_lossy(s.unescaped()).into_owned());
        let rest = match (call.name().as_slice(), args.as_slice()) {
            (b"expand_path", [rest, dir]) if file_dir(dir) => literal(rest)?,
            (b"join", [dir, rest]) if file_dir(dir) => literal(rest)?,
            _ => return None,
        };
        (!rest.starts_with('/') && !rest.is_empty()).then_some(rest)
    }
    impl Finder {
        fn uses(&mut self) -> &mut LoadTimeUses {
            self.0.uses.entry(self.6.last().cloned()).or_default()
        }

        fn load(&mut self, relative: bool, feature: String, constant: Option<&ruby_prism::Node<'_>>) {
            let constant = constant.and_then(|c| c.as_symbol_node()).map(|name| {
                let name = String::from_utf8_lossy(name.unescaped()).into_owned();
                self.7.iter().map(String::as_str).chain([name.as_str()]).collect::<Vec<_>>().join("::")
            });
            let method = self.6.last().cloned();
            self.0.loads.push(Load { relative, feature, constant, method });
        }

        fn read(&mut self, node: &ruby_prism::Node<'_>) {
            let Some(path) = super::util::constant_path_segments_strs(node) else { return };
            let path = path.join("::");
            let names = (0..=self.7.len()).rev().map(|depth| self.7[..depth].iter().map(String::as_str).chain([path.as_str()]).collect::<Vec<_>>().join("::")).collect();
            self.uses().reads.push(names);
        }

        /// `"#{direc}/method_source/version"` over `direc = File.dirname(__FILE__)` (method_source): a path relative to
        /// the file, as `require_relative` takes it.
        fn built_relative(&self, arg: &ruby_prism::Node<'_>) -> Option<String> {
            let parts: Vec<_> = arg.as_interpolated_string_node()?.parts().iter().collect();
            let [head, rest] = parts.as_slice() else { return None };
            let embedded = head.as_embedded_statements_node()?.statements()?;
            let body: Vec<_> = embedded.body().iter().collect();
            let [inner] = body.as_slice() else { return None };
            // Not a local inside a `def`: that is the method's own binding (a parameter, say), not the file's.
            let dir = file_dir(inner)
                || (self.1 == 0 && inner.as_local_variable_read_node().is_some_and(|l| self.2.iter().any(|n| n.as_slice() == l.name().as_slice())));
            let rest = String::from_utf8_lossy(rest.as_string_node()?.unescaped()).into_owned();
            (dir && rest.starts_with('/')).then(|| rest.trim_start_matches('/').to_string())
        }

        /// `FLAVORS.each do |flavor|`, over names the file itself lists: the block's parameter, and the names.
        fn each_name(&self, node: &ruby_prism::CallNode<'_>) -> Option<(Vec<u8>, Vec<String>)> {
            if node.name().as_slice() != b"each" || node.arguments().is_some() {
                return None;
            }
            let list = node.receiver()?;
            let names = listed_names(&list).or_else(|| {
                let path = super::util::constant_path_segments_strs(&list)?;
                self.8.get(&path.last()?.to_string()).cloned()
            })?;
            let params = node.block()?.as_block_node()?.parameters()?.as_block_parameters_node()?.parameters()?;
            let required: Vec<_> = params.requireds().iter().collect();
            let [param] = required.as_slice() else { return None };
            Some((param.as_required_parameter_node()?.name().as_slice().to_vec(), names))
        }

        /// `"htmlentities/mappings/#{flavor}"` over the names `flavor` is given in turn.
        fn built_features(&self, arg: &ruby_prism::Node<'_>) -> Vec<String> {
            let Some(text) = arg.as_interpolated_string_node() else { return Vec::new() };
            let mut read: Option<&(Vec<u8>, Vec<String>)> = None;
            let mut parts = Vec::new();
            for part in text.parts().iter() {
                if let Some(text) = part.as_string_node() {
                    parts.push(Some(String::from_utf8_lossy(text.unescaped()).into_owned()));
                    continue;
                }
                let body: Vec<_> = part.as_embedded_statements_node().and_then(|e| e.statements()).map(|s| s.body().iter().collect()).unwrap_or_default();
                let [inner] = body.as_slice() else { return Vec::new() };
                let Some(local) = inner.as_local_variable_read_node() else { return Vec::new() };
                let Some(from) = self.9.iter().rev().find(|(name, _)| name.as_slice() == local.name().as_slice()) else { return Vec::new() };
                if read.replace(from).is_some_and(|other| other.0 != from.0) {
                    return Vec::new();
                }
                parts.push(None);
            }
            let Some((_, names)) = read else { return Vec::new() };
            names.iter().map(|name| parts.iter().map(|p| p.as_deref().unwrap_or(name)).collect()).collect()
        }
    }
    impl<'pr> ruby_prism::Visit<'pr> for Finder {
        fn visit_def_node(&mut self, node: &ruby_prism::DefNode<'pr>) {
            self.1 += 1;
            self.6.push(String::from_utf8_lossy(node.name().as_slice()).into_owned());
            ruby_prism::visit_def_node(self, node);
            self.6.pop();
            self.1 -= 1;
        }

        fn visit_constant_read_node(&mut self, node: &ruby_prism::ConstantReadNode<'pr>) {
            self.read(&node.as_node());
        }

        fn visit_constant_path_node(&mut self, node: &ruby_prism::ConstantPathNode<'pr>) {
            self.read(&node.as_node());
            ruby_prism::visit_constant_path_node(self, node);
        }

        // Not walked: `defined?` loads nothing.
        fn visit_defined_node(&mut self, _: &ruby_prism::DefinedNode<'pr>) {}

        // A class or module body is a scope of its own, inside a block too: its locals are neither the file's nor the block's.
        fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
            if let Some(superclass) = node.superclass() {
                ruby_prism::Visit::visit(self, &superclass);
            }
            let (outer, blocks) = (std::mem::take(&mut self.2), std::mem::take(&mut self.4));
            self.7.push(super::util::class_name_path(node).unwrap_or_default().join("::"));
            if let Some(body) = node.body() {
                ruby_prism::Visit::visit(self, &body);
            }
            self.7.pop();
            (self.2, self.4) = (outer, blocks);
        }

        fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
            let (outer, blocks) = (std::mem::take(&mut self.2), std::mem::take(&mut self.4));
            self.7.push(super::util::module_name_path(node).unwrap_or_default().join("::"));
            if let Some(body) = node.body() {
                ruby_prism::Visit::visit(self, &body);
            }
            self.7.pop();
            (self.2, self.4) = (outer, blocks);
        }

        fn visit_if_node(&mut self, node: &ruby_prism::IfNode<'pr>) {
            self.3 += 1;
            ruby_prism::visit_if_node(self, node);
            self.3 -= 1;
        }

        fn visit_unless_node(&mut self, node: &ruby_prism::UnlessNode<'pr>) {
            self.3 += 1;
            ruby_prism::visit_unless_node(self, node);
            self.3 -= 1;
        }

        // A block's body runs in order, so its own writes hold for its requires. After it, its locals are gone, and an
        // outer local it writes may hold either value (the block may not have run).
        fn visit_block_node(&mut self, node: &ruby_prism::BlockNode<'pr>) {
            let outer = self.2.clone();
            let locals: Vec<Vec<u8>> = node.locals().iter().map(|l| l.as_slice().to_vec()).collect();
            // Inside, a name the block binds (`|dir|`) is its own, not the directory the outer one held.
            self.2.retain(|n| !locals.contains(n));
            self.4.push((locals, Vec::new()));
            ruby_prism::visit_block_node(self, node);
            let (locals, mut written) = self.4.pop().unwrap_or_default();
            // A write to a name this block declares stays this block's.
            written.retain(|n| !locals.contains(n));
            self.2 = outer.into_iter().filter(|n| !written.contains(n)).collect();
            if let Some((_, enclosing)) = self.4.last_mut() {
                enclosing.extend(written);
            }
        }

        fn visit_local_variable_write_node(&mut self, node: &ruby_prism::LocalVariableWriteNode<'pr>) {
            // The right side reads the value the local held before this write.
            ruby_prism::visit_local_variable_write_node(self, node);
            let name = node.name().as_slice().to_vec();
            if self.1 != 0 {
                return;
            }
            if let Some((_, written)) = self.4.last_mut() {
                written.push(name.clone());
            }
            // Not from a branch that may not run: only an unconditional write ends (or starts) what the local holds.
            if self.3 == 0 {
                self.2.retain(|n| *n != name);
                if file_dir(&node.value()) {
                    self.2.push(name);
                }
            }
        }

        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            let method = node.name();
            let relative = match method.as_slice() {
                b"require" => Some(false),
                b"require_relative" => Some(true),
                _ => None,
            };
            let args: Vec<_> = node.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
            self.uses().calls.insert(String::from_utf8_lossy(method.as_slice()).into_owned());
            if matches!(method.as_slice(), b"send" | b"__send__" | b"public_send")
                && let Some(sent) = args.first().and_then(|a| a.as_symbol_node())
            {
                self.uses().calls.insert(String::from_utf8_lossy(sent.unescaped()).into_owned());
            }
            let feature = match (relative, args.as_slice()) {
                (Some(_), [arg]) => arg.as_string_node(),
                (None, [name, arg])
                    if (method.as_slice() == b"autoload" || self.5.iter().any(|h| h.as_slice() == method.as_slice()))
                        && self.1 == 0
                        && name.as_symbol_node().is_some() =>
                {
                    arg.as_string_node()
                }
                _ => None,
            };
            if let (Some(feature), None) = (feature, node.receiver()) {
                let feature = String::from_utf8_lossy(feature.unescaped()).into_owned();
                self.load(relative == Some(true), feature, args.first().filter(|_| relative.is_none()));
            } else if relative == Some(false)
                && node.receiver().is_none()
                && let [arg] = args.as_slice()
                && let Some(path) = self.built_relative(arg).or_else(|| dir_relative(arg))
            {
                self.load(true, path, None);
            } else if relative.is_none()
                && method.as_slice() == b"autoload"
                && self.1 == 0
                && node.receiver().is_none()
                && let [name, arg] = args.as_slice()
                && name.as_symbol_node().is_some()
                && let Some(path) = dir_relative(arg)
            {
                self.load(true, path, Some(name));
            } else if let (Some(relative), None, [arg]) = (relative, node.receiver(), args.as_slice()) {
                for feature in self.built_features(arg) {
                    self.load(relative, feature, None);
                }
            }
            let each = self.each_name(node);
            let entered = each.is_some();
            self.9.extend(each);
            ruby_prism::visit_call_node(self, node);
            if entered {
                self.9.pop();
            }
        }
    }
    let parsed = super::prism::parse_silent(text.as_bytes());
    let mut finder = Finder(Loads::default(), 0, Vec::new(), 0, Vec::new(), autoload_helpers(&parsed.node()), Vec::new(), Vec::new(), listing_constants(&parsed.node()), Vec::new());
    ruby_prism::Visit::visit(&mut finder, &parsed.node());
    finder.0
}

/// `%w[html4 xhtml1]`, frozen or not: every element a literal String or Symbol.
fn listed_names(node: &ruby_prism::Node<'_>) -> Option<Vec<String>> {
    if let Some(call) = node.as_call_node() {
        return if call.name().as_slice() == b"freeze" { listed_names(&call.receiver()?) } else { None };
    }
    node.as_array_node()?.elements().iter().map(|e| {
        let text = e.as_string_node().map(|s| s.unescaped().to_vec()).or_else(|| e.as_symbol_node().map(|s| s.unescaped().to_vec()))?;
        String::from_utf8(text).ok()
    }).collect()
}

/// The constants a file writes once, as a list of names.
fn listing_constants(root: &ruby_prism::Node<'_>) -> BTreeMap<String, Vec<String>> {
    struct Written(BTreeMap<String, Option<Vec<String>>>);
    impl<'pr> ruby_prism::Visit<'pr> for Written {
        fn visit_constant_write_node(&mut self, node: &ruby_prism::ConstantWriteNode<'pr>) {
            let name = String::from_utf8_lossy(node.name().as_slice()).into_owned();
            let names = if self.0.contains_key(&name) { None } else { listed_names(&node.value()) };
            self.0.insert(name, names);
        }
    }
    let mut written = Written(BTreeMap::new());
    ruby_prism::Visit::visit(&mut written, root);
    written.0.into_iter().filter_map(|(name, names)| Some((name, names?))).collect()
}

/// The names of a file's `def self.x(name, path)` whose body registers an autoload of its two parameters as one of
/// its statements, as the mail gem's `register_autoload` does: a literal call of one is the gem's `autoload`.
pub(super) fn autoload_helpers(root: &ruby_prism::Node<'_>) -> Vec<Vec<u8>> {
    struct Defs(Vec<Vec<u8>>);
    impl<'pr> ruby_prism::Visit<'pr> for Defs {
        fn visit_def_node(&mut self, node: &ruby_prism::DefNode<'pr>) {
            let on_self = node.receiver().is_some_and(|r| r.as_self_node().is_some());
            let params = node.parameters();
            let names: Vec<Vec<u8>> = params
                .as_ref()
                .filter(|p| p.optionals().is_empty() && p.rest().is_none() && p.posts().is_empty() && p.keywords().is_empty() && p.keyword_rest().is_none() && p.block().is_none())
                .map(|p| p.requireds().iter().filter_map(|r| r.as_required_parameter_node().map(|n| n.name().as_slice().to_vec())).collect())
                .unwrap_or_default();
            let registers = |s: &ruby_prism::Node<'_>| {
                let Some(call) = s.as_call_node() else { return false };
                let args: Vec<_> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
                call.name().as_slice() == b"autoload"
                    && call.block().is_none()
                    && call.receiver().is_none_or(|r| r.as_self_node().is_some())
                    && matches!(args.as_slice(), [a, b]
                        if a.as_local_variable_read_node().is_some_and(|v| v.name().as_slice() == names[0].as_slice())
                            && b.as_local_variable_read_node().is_some_and(|v| v.name().as_slice() == names[1].as_slice()))
            };
            if on_self
                && names.len() == 2
                && node.body().and_then(|b| b.as_statements_node()).is_some_and(|b| b.body().iter().filter(|s| registers(s)).count() == 1)
                && !node.body().is_some_and(|b| changes_a_param(&b, &names))
            {
                self.0.push(node.name().as_slice().to_vec());
            }
            ruby_prism::visit_def_node(self, node);
        }
    }
    let mut defs = Defs(Vec::new());
    ruby_prism::Visit::visit(&mut defs, root);
    defs.0
}

/// Whether a helper's body may make a parameter differ from the caller's argument by the time it registers:
/// a write of the parameter (`path = "x/" + path`), or a call on it (`path << "x"`, `path.sub!(…)`). A table write
/// such as `@autoloads[name] = path` reads both and changes neither.
fn changes_a_param(body: &ruby_prism::Node<'_>, names: &[Vec<u8>]) -> bool {
    struct Changes<'a>(&'a [Vec<u8>], bool);
    impl Changes<'_> {
        fn param(&mut self, name: &[u8]) {
            self.1 |= self.0.iter().any(|n| n.as_slice() == name);
        }
    }
    impl<'pr> ruby_prism::Visit<'pr> for Changes<'_> {
        fn visit_local_variable_write_node(&mut self, node: &ruby_prism::LocalVariableWriteNode<'pr>) {
            self.param(node.name().as_slice());
            ruby_prism::visit_local_variable_write_node(self, node);
        }
        fn visit_local_variable_operator_write_node(&mut self, node: &ruby_prism::LocalVariableOperatorWriteNode<'pr>) {
            self.param(node.name().as_slice());
            ruby_prism::visit_local_variable_operator_write_node(self, node);
        }
        fn visit_local_variable_or_write_node(&mut self, node: &ruby_prism::LocalVariableOrWriteNode<'pr>) {
            self.param(node.name().as_slice());
            ruby_prism::visit_local_variable_or_write_node(self, node);
        }
        fn visit_local_variable_and_write_node(&mut self, node: &ruby_prism::LocalVariableAndWriteNode<'pr>) {
            self.param(node.name().as_slice());
            ruby_prism::visit_local_variable_and_write_node(self, node);
        }
        fn visit_local_variable_target_node(&mut self, node: &ruby_prism::LocalVariableTargetNode<'pr>) {
            self.param(node.name().as_slice());
        }
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            if let Some(v) = node.receiver().and_then(|r| r.as_local_variable_read_node()) {
                self.param(v.name().as_slice());
            }
            ruby_prism::visit_call_node(self, node);
        }
    }
    let mut changes = Changes(names, false);
    ruby_prism::Visit::visit(&mut changes, body);
    changes.1
}

/// The directories a method that calls `autoload` (or `send(:autoload, …)`) builds a path under:
/// the literal head of an interpolated string in it, up to its last `/` (`"devise/models/#{name}"`).
fn built_autoload_dirs(text: &str) -> Vec<String> {
    struct Calls(bool);
    impl<'pr> ruby_prism::Visit<'pr> for Calls {
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            let name = node.name();
            let first_sym = node.arguments().and_then(|a| a.arguments().iter().next()).and_then(|a| a.as_symbol_node().map(|s| s.unescaped().to_vec()));
            if name.as_slice() == b"autoload" || (matches!(name.as_slice(), b"send" | b"__send__" | b"public_send") && first_sym.as_deref() == Some(b"autoload")) {
                self.0 = true;
            }
            ruby_prism::visit_call_node(self, node);
        }
    }
    struct Heads(Vec<String>);
    impl<'pr> ruby_prism::Visit<'pr> for Heads {
        fn visit_interpolated_string_node(&mut self, node: &ruby_prism::InterpolatedStringNode<'pr>) {
            if let Some(head) = node.parts().iter().next().and_then(|p| p.as_string_node().map(|s| String::from_utf8_lossy(s.unescaped()).into_owned()))
                && let Some((dir, _)) = head.rsplit_once('/')
                && !dir.is_empty()
                && !dir.starts_with('/')
                && !dir.contains("..")
            {
                self.0.push(dir.to_string());
            }
            ruby_prism::visit_interpolated_string_node(self, node);
        }
    }
    struct Defs(Vec<String>);
    impl<'pr> ruby_prism::Visit<'pr> for Defs {
        fn visit_def_node(&mut self, node: &ruby_prism::DefNode<'pr>) {
            if let Some(body) = node.body() {
                let mut calls = Calls(false);
                ruby_prism::Visit::visit(&mut calls, &body);
                if calls.0 {
                    let mut heads = Heads(Vec::new());
                    ruby_prism::Visit::visit(&mut heads, &body);
                    self.0.extend(heads.0);
                }
            }
        }
    }
    let parsed = super::prism::parse_silent(text.as_bytes());
    let mut defs = Defs(Vec::new());
    ruby_prism::Visit::visit(&mut defs, &parsed.node());
    defs.0.sort();
    defs.0.dedup();
    defs.0
}

/// The String literals a call on a constant passes, positionally or as a keyword's value (`Devise.add_module :invitable,
/// model: "devise_invitable/models"`): features the receiver's library may load. Only relative, `..`-free paths.
fn handed_features(text: &str) -> Vec<String> {
    struct Calls(Vec<String>);
    impl<'pr> ruby_prism::Visit<'pr> for Calls {
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            let on_constant = node.receiver().is_some_and(|r| r.as_constant_read_node().is_some() || r.as_constant_path_node().is_some());
            let loads = matches!(node.name().as_slice(), b"require" | b"require_relative" | b"load" | b"autoload");
            if on_constant && !loads && let Some(args) = node.arguments() {
                let mut take = |n: &ruby_prism::Node<'_>| {
                    if let Some(s) = n.as_string_node() {
                        let text = String::from_utf8_lossy(s.unescaped()).into_owned();
                        if text.contains('/') && !text.starts_with('/') && !text.contains("..") && !text.contains(char::is_whitespace) {
                            self.0.push(text);
                        }
                    }
                };
                for arg in args.arguments().iter() {
                    if let Some(hash) = arg.as_keyword_hash_node() {
                        for element in hash.elements().iter() {
                            if let Some(pair) = element.as_assoc_node() {
                                take(&pair.value());
                            }
                        }
                    } else {
                        take(&arg);
                    }
                }
            }
            ruby_prism::visit_call_node(self, node);
        }
    }
    let parsed = super::prism::parse_silent(text.as_bytes());
    let mut calls = Calls(Vec::new());
    ruby_prism::Visit::visit(&mut calls, &parsed.node());
    calls.0.sort();
    calls.0.dedup();
    calls.0
}

/// `.` and `..` folded lexically; a `..` with nothing left to pop stays.
pub(super) fn normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir if matches!(out.components().next_back(), Some(Component::Normal(_))) => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

use super::prism_api::PrismLocation;

/// `begin require "feature" … rescue LoadError … end` at a file's top level, where the tree provides
/// the feature: the file as Ruby runs it, the `begin` side alone. The rest is blanked byte for byte, so
/// every span still points into the file as written.
fn loaded_begins(text: &str, provided: &dyn Fn(&str) -> bool) -> Option<String> {
    let result = ruby_prism::parse(text.as_bytes());
    let program = result.node();
    let program = program.as_program_node()?;
    let mut blanks: Vec<(usize, usize)> = Vec::new();
    for stmt in program.statements().body().iter() {
        let Some(begin) = stmt.as_begin_node() else { continue };
        let (Some(body), Some(rescue)) = (begin.statements(), begin.rescue_clause()) else { continue };
        if begin.else_clause().is_some() || begin.ensure_clause().is_some() || rescue.subsequent().is_some() {
            continue;
        }
        let exceptions: Vec<_> = rescue.exceptions().iter().collect();
        let [only] = exceptions.as_slice() else { continue };
        if super::util::constant_path_of(only).is_none_or(|p| p.join("::") != "LoadError") || rescue.reference().is_some() {
            continue;
        }
        // Not when a later statement loads a file too: its LoadError would take the fallback.
        if body.body().iter().skip(1).any(|stmt| loads_files(&stmt)) {
            continue;
        }
        let Some(first) = body.body().iter().next() else { continue };
        let Some(call) = first.as_call_node() else { continue };
        if call.receiver().is_some() || super::util::constant_id_str(&call.name()) != "require" {
            continue;
        }
        let args: Vec<_> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        let [arg] = args.as_slice() else { continue };
        let Some(feature) = arg.as_string_node().map(|s| String::from_utf8_lossy(s.unescaped()).into_owned()) else { continue };
        if !provided(&feature) {
            continue;
        }
        let start = begin.location().start_offset();
        blanks.push((start, start + "begin".len()));
        blanks.push((rescue.location().start_offset(), begin.location().end_offset()));
    }
    if blanks.is_empty() {
        return None;
    }
    let mut bytes = text.as_bytes().to_vec();
    for (from, to) in blanks {
        for b in &mut bytes[from..to] {
            if *b != b'\n' {
                *b = b' ';
            }
        }
    }
    String::from_utf8(bytes).ok()
}

fn loads_files(node: &ruby_prism::Node<'_>) -> bool {
    struct Find(bool);
    impl<'pr> ruby_prism::Visit<'pr> for Find {
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            if node.receiver().is_none() && matches!(super::util::constant_id_str(&node.name()).as_ref(), "require" | "require_relative" | "load" | "autoload") {
                self.0 = true;
            }
            ruby_prism::visit_call_node(self, node);
        }
    }
    let mut find = Find(false);
    ruby_prism::Visit::visit(&mut find, node);
    find.0
}

pub(super) struct MountVfs<'a, V: Vfs + ?Sized> {
    pub inner: &'a V,
    pub gems: &'a [SourceGem],
    /// The installed Rails frameworks' `lib/` dirs, by the feature root each answers (`active_support`).
    pub framework_libs: &'a [(String, PathBuf)],
}

/// Framework features every Rails the compiler takes (7.0 on) ships, for a tree whose gem roots hold no
/// installed framework to look in: `constant_accessor` is Active Support's since 5.1.
const EVERY_RAILS_FEATURES: &[&str] = &["active_support/deprecation/constant_accessor"];

/// The `lib/` of each Rails framework the lock resolves and a gem root holds: a framework feature
/// is provided when its file is there (`active_support/deprecation/constant_accessor.rb`).
pub(super) fn framework_libs<V: Vfs + ?Sized>(vfs: &V, dir: &Path, lock: Option<&Lockfile>) -> Vec<(String, PathBuf)> {
    const FRAMEWORKS: &[(&str, &[&str])] = &[
        ("activesupport", &["active_support"]),
        ("activemodel", &["active_model"]),
        ("activerecord", &["active_record", "arel"]),
        ("actionpack", &["action_controller", "action_dispatch", "abstract_controller", "action_pack"]),
        ("actionview", &["action_view"]),
        ("activejob", &["active_job"]),
        ("actionmailer", &["action_mailer"]),
        ("actioncable", &["action_cable"]),
        ("activestorage", &["active_storage"]),
        ("actiontext", &["action_text"]),
        ("actionmailbox", &["action_mailbox"]),
        ("railties", &["rails"]),
    ];
    let Some(lock) = lock else { return Vec::new() };
    let roots = crate::i18n::gems::gem_roots(vfs, dir);
    let mut out = Vec::new();
    for (gem, features) in FRAMEWORKS {
        let Some(version) = lock.version_of(gem) else { continue };
        let Some(installed) = crate::i18n::gems::installed_gem(vfs, &roots, gem, version) else { continue };
        for feature in *features {
            out.push((feature.to_string(), installed.join("lib")));
        }
    }
    out
}

impl<V: Vfs + ?Sized> MountVfs<'_, V> {
    fn mounted(&self, path: &Path) -> Option<(&SourceGem, PathBuf)> {
        self.gems.iter().find_map(|gem| path.strip_prefix(&gem.mount).ok().map(|rel| (gem, rel.to_path_buf())))
    }

    fn as_loaded(&self, text: String, spinel_only: bool) -> String {
        let text = super::ruby_conditions::settled_for(&text, spinel_only).unwrap_or(text);
        let text = super::filled_constants::written_whole(&text).unwrap_or(text);
        if !text.contains("LoadError") {
            return text;
        }
        // Not a gem's own file: what it requires in turn may be absent, and Ruby would take the fallback then.
        let provided = |feature: &str| {
            let feature = feature.trim_end_matches(".rb");
            let root = feature.split('/').next().unwrap_or(feature);
            let mut libs = self.framework_libs.iter().filter(|(r, _)| r == root).peekable();
            if libs.peek().is_none() {
                return EVERY_RAILS_FEATURES.contains(&feature);
            }
            libs.any(|(_, lib)| self.inner.exists(&lib.join(format!("{feature}.rb"))))
        };
        loaded_begins(&text, &provided).unwrap_or(text)
    }

    fn file(&self, path: &Path) -> io::Result<PathBuf> {
        match self.mounted(path) {
            Some((gem, rel)) if gem.files.contains(&rel) => Ok(gem.installed.join(rel)),
            Some(_) => Err(io::Error::new(io::ErrorKind::NotFound, "not required by the source gem")),
            None => Ok(path.to_path_buf()),
        }
    }
}

impl<V: Vfs + ?Sized> Vfs for MountVfs<'_, V> {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        let bytes = self.inner.read(&self.file(path)?)?;
        if self.mounted(path).is_none() || path.extension().is_none_or(|e| e != "rb") {
            return Ok(bytes);
        }
        match String::from_utf8(bytes) {
            Ok(text) => Ok(self.as_loaded(text, self.mounted(path).is_some_and(|(gem, _)| gem.spinel_only)).into_bytes()),
            Err(err) => Ok(err.into_bytes()),
        }
    }

    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        let text = self.inner.read_to_string(&self.file(path)?)?;
        let Some((gem, _)) = self.mounted(path) else { return Ok(text) };
        Ok(self.as_loaded(text, gem.spinel_only))
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        let Some((gem, rel)) = self.mounted(path) else { return self.inner.read_dir(path) };
        let children: BTreeSet<PathBuf> = gem
            .files
            .iter()
            .filter_map(|file| file.strip_prefix(&rel).ok()?.components().next().map(|c| path.join(c)))
            .collect();
        if children.is_empty() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "not required by the source gem"));
        }
        Ok(children.into_iter().collect())
    }

    fn exists(&self, path: &Path) -> bool {
        match self.mounted(path) {
            Some((gem, rel)) => gem.files.iter().any(|file| file.starts_with(&rel)),
            None => self.inner.exists(path),
        }
    }

    fn is_dir(&self, path: &Path) -> bool {
        match self.mounted(path) {
            Some((gem, rel)) => gem.files.iter().any(|file| file.starts_with(&rel) && *file != rel),
            None => self.inner.is_dir(path),
        }
    }

    fn is_symlink(&self, path: &Path) -> bool {
        match self.mounted(path) {
            // The mount is a name, not a directory on disk, so it has no link to report
            Some(_) => false,
            None => self.inner.is_symlink(path),
        }
    }

    fn canonical(&self, path: &Path) -> Option<PathBuf> {
        match self.mounted(path) {
            Some(_) => None,
            None => self.inner.canonical(path),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn requires(text: &str) -> Vec<(bool, String, bool)> {
        loads(text).loads.into_iter().map(|l| (l.relative, l.feature.clone(), l.constant.is_some() && !l.feature.ends_with(".rb"))).collect()
    }

    #[test]
    fn a_bundle_path_above_the_app_keeps_the_required_files() {
        let root = std::env::temp_dir().join(format!("rh-source-gems-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        write("app/.bundle/config", "---\nBUNDLE_PATH: \"../shared/bundle\"\n");
        let gem = "shared/bundle/ruby/3.4.0/gems/widgets-1.0";
        write(&format!("{gem}/lib/widgets.rb"), "require \"widgets/part\"\n");
        write(&format!("{gem}/lib/widgets/part.rb"), "module Widgets; end\n");
        write(&format!("{gem}/lib/widgets/rspec.rb"), "module Widgets; end\n");
        let lock = Lockfile::parse("GEM\n  remote: https://rubygems.org/\n  specs:\n    widgets (1.0)\n\nDEPENDENCIES\n  widgets\n");
        let gems = resolve(&crate::vfs::FsVfs::new(), &root.join("app"), Some(&lock), &["widgets".to_string()], false).unwrap();
        let files: Vec<_> = gems[0].files.iter().map(|p| p.display().to_string()).collect();
        assert_eq!(files, vec!["lib/widgets/part.rb", "lib/widgets.rb"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_require_over_the_names_a_file_lists_is_each_of_them() {
        let read = |text: &str| requires(text).into_iter().map(|(relative, feature, _)| format!("{}{feature}", if relative { "./" } else { "" })).collect::<Vec<_>>();
        let listed = "class H\n  NAMES = %w[a b].freeze\nend\n";
        assert_eq!(read(&format!("{listed}H::NAMES.each do |n|\n  require \"h/#{{n}}\"\nend\n")), ["h/a", "h/b"]);
        assert_eq!(read("[:a, :b].each { |n| require_relative \"h/#{n}_part\" }\n"), ["./h/a_part", "./h/b_part"]);
        for left in [
            format!("{listed}H::NAMES.each {{ |n| require \"h/#{{n.upcase}}\" }}\n"),
            format!("{listed}H::NAMES.each {{ |n| require \"h/#{{m}}\" }}\n"),
            format!("{listed}H::OTHERS.each {{ |n| require \"h/#{{n}}\" }}\n"),
            format!("{listed}class I\n  NAMES = [x]\nend\nH::NAMES.each {{ |n| require \"h/#{{n}}\" }}\n"),
        ] {
            assert!(read(&left).is_empty(), "{left}");
        }
    }

    #[test]
    fn a_require_built_on_the_files_directory_is_relative() {
        let found = requires("direc = File.dirname(__FILE__)\nrequire \"#{direc}/method_source/version\"\nrequire \"#{__dir__}/other\"\nrequire \"#{name}/no\"\n");
        assert_eq!(found, vec![(true, "method_source/version".to_string(), false), (true, "other".to_string(), false)]);
    }

    #[test]
    fn a_directory_local_is_the_files_only_where_it_holds() {
        let found = requires(
            "dir = __dir__
def load_plugin(dir)
  require \"#{dir}/plugin\"
end
require \"#{dir}/kept\"
dir = ENV[\"X\"]
require \"#{dir}/gone\"
",
        );
        assert_eq!(found, vec![(true, "kept".to_string(), false)]);
        let found = requires(
            "dir = __dir__\nmodule Other\n  dir = ENV[\"X\"]\nend\nif false\n  dir = ENV[\"X\"]\nend\nrequire \"#{dir}/a\"\ndir = require \"#{dir}/b\"\nrequire \"#{dir}/c\"\n",
        );
        assert_eq!(found, vec![(true, "a".to_string(), false), (true, "b".to_string(), false)]);
        let found = requires("dir = __dir__\n[1].each { |x; dir| dir = ENV[\"X\"] }\nrequire \"#{dir}/kept\"\n");
        assert_eq!(found, vec![(true, "kept".to_string(), false)]);
        let found = requires("[1].each do\n  inner = __dir__\n  require \"#{inner}/inside\"\nend\nrequire \"#{inner}/after\"\ndir = __dir__\n[1].each { dir = ENV[\"X\"] }\nrequire \"#{dir}/gone\"\n");
        assert_eq!(found, vec![(true, "inside".to_string(), false)]);
        let found = requires("[1].each do\n  dir = __dir__\n  [ENV[\"X\"]].each { |dir| require \"#{dir}/wrong\" }\n  require \"#{dir}/right\"\nend\n");
        assert_eq!(found, vec![(true, "right".to_string(), false)]);
        let found = requires("dir = __dir__\n[1].each do |; dir|\n  dir = __dir__\n  [1].each { dir = ENV[\"X\"] }\nend\nrequire \"#{dir}/kept\"\n");
        assert_eq!(found, vec![(true, "kept".to_string(), false)]);
        let found = requires("dir = __dir__\n[1].each do\n  module Other\n    dir = ENV[\"X\"]\n  end\nend\nrequire \"#{dir}/kept\"\n");
        assert_eq!(found, vec![(true, "kept".to_string(), false)]);
    }

    #[test]
    fn the_gemfile_require_names_the_entry_files() {
        let root = std::env::temp_dir().join(format!("rh-source-gems-require-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        write("app/.bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n");
        let gem = "app/vendor/bundle/ruby/3.4.0/gems/svg-graph-2.2.2";
        write(&format!("{gem}/lib/SVG/Graph/TimeSeries.rb"), "require_relative \"Plot\"\n");
        write(&format!("{gem}/lib/SVG/Graph/Plot.rb"), "module SVG; end\n");
        write(&format!("{gem}/lib/svggraph.rb"), "module SVG; end\n");
        let lock_with = |requires: &[&str]| {
            let mut lock = Lockfile::parse("GEM\n  remote: https://rubygems.org/\n  specs:\n    svg-graph (2.2.2)\n\nDEPENDENCIES\n  svg-graph\n");
            lock.gemfile_requires.insert("svg-graph".to_string(), requires.iter().map(|r| r.to_string()).collect());
            lock
        };
        let vfs = crate::vfs::FsVfs::new();
        let names = ["svg-graph".to_string()];
        let gems = resolve(&vfs, &root.join("app"), Some(&lock_with(&["SVG/Graph/TimeSeries", "svggraph.rb"])), &names, false).unwrap();
        let files: Vec<_> = gems[0].files.iter().map(|p| p.display().to_string()).collect();
        assert_eq!(files, vec!["lib/SVG/Graph/Plot.rb", "lib/SVG/Graph/TimeSeries.rb", "lib/svggraph.rb"]);
        let err = resolve(&vfs, &root.join("app"), Some(&lock_with(&["SVG/Graph/TimeSeries", "SVG/Missing"])), &names, false).err().unwrap();
        assert!(err.contains("\"SVG/Missing\""), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_autoloaded_file_is_compiled_with_the_gem() {
        let root = std::env::temp_dir().join(format!("rh-source-gems-autoload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        write("app/.bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n");
        let gem = "app/vendor/bundle/ruby/3.4.0/gems/widgets-1.0";
        write(
            &format!("{gem}/lib/widgets.rb"),
            "module Widgets\n  autoload :Base, \"widgets/base\"\n  def self.later\n    autoload :Later, \"widgets/later\"\n  end\nend\n",
        );
        write(&format!("{gem}/lib/widgets/later.rb"), "module Widgets; class Later; end; end\n");
        write(&format!("{gem}/lib/widgets/base.rb"), "module Widgets; class Base; end; end\n");
        let lock = Lockfile::parse("GEM\n  remote: https://rubygems.org/\n  specs:\n    widgets (1.0)\n\nDEPENDENCIES\n  widgets\n");
        let gems = resolve(&crate::vfs::FsVfs::new(), &root.join("app"), Some(&lock), &["widgets".to_string()], false).unwrap();
        let files: Vec<_> = gems[0].files.iter().map(|p| p.display().to_string()).collect();
        assert_eq!(files, vec!["lib/widgets/base.rb", "lib/widgets.rb"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_file_only_another_engine_requires_is_not_compiled() {
        let root = std::env::temp_dir().join(format!("rh-source-gems-other-engine-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        write("app/.bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n");
        let gem = "app/vendor/bundle/ruby/3.4.0/gems/widgets-1.0";
        write(
            &format!("{gem}/lib/widgets.rb"),
            "if defined? JRUBY_VERSION\n  require \"widgets/java\"\nelse\n  require \"widgets/plain\"\nend\nrequire \"widgets/old\" if RUBY_VERSION < \"2.0\"\nrequire \"widgets/unknown\" if Widgets::WIDE\n",
        );
        for file in ["java", "plain", "old", "unknown"] {
            write(&format!("{gem}/lib/widgets/{file}.rb"), "module Widgets; end\n");
        }
        let lock = Lockfile::parse("GEM\n  remote: https://rubygems.org/\n  specs:\n    widgets (1.0)\n\nDEPENDENCIES\n  widgets\n");
        let gems = resolve(&crate::vfs::FsVfs::new(), &root.join("app"), Some(&lock), &["widgets".to_string()], false).unwrap();
        let files: Vec<_> = gems[0].files.iter().map(|p| p.display().to_string()).collect();
        assert_eq!(files, vec!["lib/widgets/plain.rb", "lib/widgets/unknown.rb", "lib/widgets.rb"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// message_bus's `autoload :Json, File.expand_path("json", __dir__)` and a `require File.join(__dir__, …)`: a
    /// path the file's own directory spells is that file's sibling, as `require_relative` names it.
    #[test]
    fn a_path_built_from_the_file_s_directory_is_followed() {
        let root = std::env::temp_dir().join(format!("rh-source-gems-expand-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        write("app/.bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n");
        let gem = "app/vendor/bundle/ruby/3.4.0/gems/widgets-1.0";
        write(&format!("{gem}/lib/widgets.rb"), "require_relative \"widgets/codec/base\"\nrequire File.join(__dir__, \"widgets/helper\")\n");
        write(
            &format!("{gem}/lib/widgets/codec/base.rb"),
            "module Widgets\n  module Codec\n    autoload :Json, File.expand_path(\"json\", __dir__)\n    autoload :Oj, File.expand_path(\"oj\", File.dirname(__FILE__))\n  end\nend\n",
        );
        write(&format!("{gem}/lib/widgets/codec/json.rb"), "module Widgets; module Codec; class Json; end; end; end\n");
        write(&format!("{gem}/lib/widgets/codec/oj.rb"), "module Widgets; module Codec; class Oj; end; end; end\n");
        write(&format!("{gem}/lib/widgets/helper.rb"), "module Widgets; class Helper; end; end\n");
        let lock = Lockfile::parse("GEM\n  remote: https://rubygems.org/\n  specs:\n    widgets (1.0)\n\nDEPENDENCIES\n  widgets\n");
        let gems = resolve(&crate::vfs::FsVfs::new(), &root.join("app"), Some(&lock), &["widgets".to_string()], false).unwrap();
        let mut files: Vec<_> = gems[0].files.iter().map(|p| p.display().to_string()).collect();
        files.sort();
        assert_eq!(files, vec!["lib/widgets.rb", "lib/widgets/codec/base.rb", "lib/widgets/codec/json.rb", "lib/widgets/codec/oj.rb", "lib/widgets/helper.rb"]);
        // Each autoloaded, from a path with no `.rb`, which Zeitwerk reads as a feature name is.
        let lazy: Vec<_> = gems[0].lazy.iter().map(|p| p.display().to_string()).collect();
        assert_eq!(lazy, vec!["lib/widgets/codec/json.rb", "lib/widgets/codec/oj.rb"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_path_autoload_of_another_gems_file_reserves_its_constant() {
        let root = std::env::temp_dir().join(format!("rh-source-gems-autoload-across-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        write("app/.bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n");
        let gems = "app/vendor/bundle/ruby/3.4.0/gems";
        write(
            &format!("{gems}/shelves-1.0/lib/shelves.rb"),
            "module Shelf\n  autoload :Box, \"shelf/box.rb\"\n  autoload :Card, \"shelf/card\"\nend\n",
        );
        write(&format!("{gems}/boxes-1.0/lib/boxes.rb"), "module Boxes; end\n");
        write(&format!("{gems}/boxes-1.0/lib/shelf/box.rb"), "module Shelf; class Box; end; end\n");
        write(&format!("{gems}/boxes-1.0/lib/shelf/card.rb"), "module Shelf; class Card; end; end\n");
        let lock = Lockfile::parse("GEM\n  remote: https://rubygems.org/\n  specs:\n    boxes (1.0)\n    shelves (1.0)\n\nDEPENDENCIES\n  boxes\n  shelves\n");
        let dir = root.join("app");
        let vfs = crate::vfs::FsVfs::new();
        let mut gems = resolve(&vfs, &dir, Some(&lock), &["boxes".to_string(), "shelves".to_string()], false).unwrap();
        reach_across(&vfs, &dir, Some(&lock), &mut gems);
        let reserved: Vec<&String> = gems.iter().flat_map(|gem| gem.reserved()).collect();
        assert_eq!(reserved, ["Shelf::Box"]);
        assert!(!gems[0].loaded_at_boot(&gems[0].mount.join("lib/shelf/box.rb")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_file_only_a_feature_autoload_reaches_is_not_loaded_at_boot() {
        let root = std::env::temp_dir().join(format!("rh-source-gems-autoload-boot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        write("app/.bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n");
        let gem = "app/vendor/bundle/ruby/3.4.0/gems/widgets-1.0";
        write(
            &format!("{gem}/lib/widgets.rb"),
            concat!(
                "module Widgets\n",
                "  autoload :Lazy, \"widgets/lazy\"\n",
                "  autoload :Pathed, \"widgets/pathed.rb\"\n",
                "  autoload :Both, \"widgets/both\"\n",
                "end\n",
                "require \"widgets/core\"\n",
            ),
        );
        write(&format!("{gem}/lib/widgets/lazy.rb"), "require \"widgets/helper\"\nmodule Widgets; class Lazy; end; end\n");
        write(&format!("{gem}/lib/widgets/helper.rb"), "module Widgets; class Helper; end; end\n");
        write(&format!("{gem}/lib/widgets/pathed.rb"), "module Widgets; class Pathed; end; end\n");
        write(&format!("{gem}/lib/widgets/both.rb"), "module Widgets; class Both; end; end\n");
        write(&format!("{gem}/lib/widgets/core.rb"), "require \"widgets/both\"\n");
        let lock = Lockfile::parse("GEM\n  remote: https://rubygems.org/\n  specs:\n    widgets (1.0)\n\nDEPENDENCIES\n  widgets\n");
        let gems = resolve(&crate::vfs::FsVfs::new(), &root.join("app"), Some(&lock), &["widgets".to_string()], false).unwrap();
        let at_boot = |rel: &str| gems[0].loaded_at_boot(&gems[0].mount.join(rel));
        // Compiled with the gem, all of them.
        assert_eq!(gems[0].files.len(), 6);
        assert!(at_boot("lib/widgets.rb") && at_boot("lib/widgets/core.rb"));
        // A file a boot file requires as well as autoloads counts; of one autoloaded from a `.rb` path, its constant alone.
        assert!(at_boot("lib/widgets/both.rb") && !at_boot("lib/widgets/pathed.rb"));
        assert!(gems[0].reserved().eq(["Widgets::Pathed"]), "{:?}", gems[0].reserved);
        // A feature-name autoload's file doesn't, nor what only it requires.
        assert!(!at_boot("lib/widgets/lazy.rb") && !at_boot("lib/widgets/helper.rb"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_zeitwerk_gem_brings_every_lib_file_it_does_not_ignore() {
        let root = std::env::temp_dir().join(format!("rh-source-gems-zeitwerk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        write("app/.bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n");
        let gem = "app/vendor/bundle/ruby/3.4.0/gems/widgets-1.0";
        write(
            &format!("{gem}/lib/widgets.rb"),
            "require \"zeitwerk\"\nloader = Zeitwerk::Loader.for_gem\nloader.ignore(\"#{__dir__}/widgets/templates\")\nloader.setup\nmodule Widgets; end\n",
        );
        write(&format!("{gem}/lib/widgets/part.rb"), "module Widgets; class Part; end; end\n");
        write(&format!("{gem}/lib/widgets/part/kind.rb"), "module Widgets; class Part; class Kind; end; end; end\n");
        write(&format!("{gem}/lib/widgets/templates/model.rb"), "class <%= name %>; end\n");
        write(&format!("{gem}/lib/widgets/notes.txt"), "not ruby\n");
        let lock = Lockfile::parse("GEM\n  remote: https://rubygems.org/\n  specs:\n    widgets (1.0)\n\nDEPENDENCIES\n  widgets\n");
        let gems = resolve(&crate::vfs::FsVfs::new(), &root.join("app"), Some(&lock), &["widgets".to_string()], false).unwrap();
        let files: Vec<_> = gems[0].files.iter().map(|p| p.display().to_string()).collect();
        assert_eq!(files, vec!["lib/widgets/part/kind.rb", "lib/widgets/part.rb", "lib/widgets.rb"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_zeitwerk_loader_with_its_own_root_dir_brings_the_files_under_it() {
        // mission_control-jobs 1.1.0's lib/mission_control/jobs.rb.
        let root = std::env::temp_dir().join(format!("rh-source-gems-push-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        write("app/.bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n");
        let gem = "app/vendor/bundle/ruby/3.4.0/gems/mission_control-jobs-1.1.0";
        write(&format!("{gem}/lib/mission_control/jobs.rb"), concat!(
            "require \"zeitwerk\"\n",
            "loader = Zeitwerk::Loader.new\n",
            "loader.inflector = Zeitwerk::GemInflector.new(__FILE__)\n",
            "loader.push_dir(File.expand_path(\"..\", __dir__))\n",
            "loader.ignore(\"#{File.expand_path(\"..\", __dir__)}/resque\")\n",
            "loader.ignore(\"#{File.expand_path(\"..\", __dir__)}/mission_control/jobs/tasks.rb\")\n",
            "loader.setup\n",
            "module MissionControl; module Jobs; end; end\n",
        ));
        write(&format!("{gem}/lib/mission_control/jobs/applications.rb"), "class MissionControl::Jobs::Applications; end\n");
        write(&format!("{gem}/lib/mission_control/jobs/tasks.rb"), "task :x\n");
        write(&format!("{gem}/lib/active_job/querying.rb"), "module ActiveJob::Querying; end\n");
        write(&format!("{gem}/lib/resque/thread_safe_redis.rb"), "module Resque; end\n");
        let lock = Lockfile::parse("GEM\n  remote: https://rubygems.org/\n  specs:\n    mission_control-jobs (1.1.0)\n\nDEPENDENCIES\n  mission_control-jobs\n");
        let gems = resolve(&crate::vfs::FsVfs::new(), &root.join("app"), Some(&lock), &["mission_control-jobs".to_string()], false).unwrap();
        let mut files: Vec<_> = gems[0].files.iter().map(|p| p.display().to_string()).collect();
        files.sort();
        assert_eq!(files, vec!["lib/active_job/querying.rb", "lib/mission_control/jobs.rb", "lib/mission_control/jobs/applications.rb"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_zeitwerk_glob_ignore_reads_as_no_loader() {
        let lib = Path::new("/gem/lib");
        let text = "loader = Zeitwerk::Loader.new\nloader.push_dir(__dir__)\nloader.ignore(File.join(__dir__, \"widgets\", \"*_test.rb\"))\nloader.setup\n";
        assert!(zeitwerk_dirs(text, lib, lib).is_none());
    }

    #[test]
    fn a_gem_installed_under_a_bracketed_directory_keeps_its_loader() {
        let lib = Path::new("/gems[client]/lib");
        let text = "loader = Zeitwerk::Loader.new\nloader.push_dir(__dir__)\nloader.ignore(File.join(__dir__, \"widgets\", \"tasks.rb\"))\nloader.setup\n";
        let (roots, ignores) = zeitwerk_dirs(text, lib, lib).expect("a literal root and ignore");
        assert_eq!(roots, vec![lib.to_path_buf()]);
        assert_eq!(ignores, vec![lib.join("widgets/tasks.rb")]);
    }

    #[test]
    fn a_zeitwerk_root_it_cannot_read_brings_nothing_more() {
        let root = std::env::temp_dir().join(format!("rh-source-gems-push-dir-unread-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        write("app/.bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n");
        let gem = "app/vendor/bundle/ruby/3.4.0/gems/widgets-1.0";
        write(&format!("{gem}/lib/widgets.rb"), "loader = Zeitwerk::Loader.new\nloader.push_dir(ENV[\"WIDGETS_DIR\"])\nloader.setup\nmodule Widgets; end\n");
        write(&format!("{gem}/lib/widgets/part.rb"), "class Widgets::Part; end\n");
        let lock = Lockfile::parse("GEM\n  remote: https://rubygems.org/\n  specs:\n    widgets (1.0)\n\nDEPENDENCIES\n  widgets\n");
        let gems = resolve(&crate::vfs::FsVfs::new(), &root.join("app"), Some(&lock), &["widgets".to_string()], false).unwrap();
        let files: Vec<_> = gems[0].files.iter().map(|p| p.display().to_string()).collect();
        assert_eq!(files, vec!["lib/widgets.rb"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[cfg(unix)]
    fn a_bundle_path_through_a_linked_app_dir_resolves_as_the_os_does() {
        let root = std::env::temp_dir().join(format!("rh-source-gems-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        write("releases/1/.bundle/config", "---\nBUNDLE_PATH: \"../shared/bundle\"\n");
        std::os::unix::fs::symlink(root.join("releases/1"), root.join("current")).unwrap();
        let gem = "releases/shared/bundle/ruby/3.4.0/gems/widgets-1.0";
        write(&format!("{gem}/lib/widgets.rb"), "require \"widgets/part\"\n");
        write(&format!("{gem}/lib/widgets/part.rb"), "module Widgets; end\n");
        let lock = Lockfile::parse("GEM\n  remote: https://rubygems.org/\n  specs:\n    widgets (1.0)\n\nDEPENDENCIES\n  widgets\n");
        let gems = resolve(&crate::vfs::FsVfs::new(), &root.join("current"), Some(&lock), &["widgets".to_string()], false).unwrap();
        assert_eq!(gems[0].files.len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_engine_gem_brings_its_app_dir_and_a_library_does_not() {
        let root = std::env::temp_dir().join(format!("rh-source-gems-engine-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        write("app/.bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n");
        let gems = "app/vendor/bundle/ruby/3.4.0/gems";
        write(&format!("{gems}/auth-1.0/lib/auth.rb"), "require \"auth/rails\"\n");
        write(&format!("{gems}/auth-1.0/lib/auth/rails.rb"), "module Auth\n  class Engine < ::Rails::Engine\n  end\nend\n");
        write(&format!("{gems}/auth-1.0/app/controllers/auth/sessions_controller.rb"), "class Auth::SessionsController\nend\n");
        write(&format!("{gems}/auth-1.0/app/views/auth/sessions/new.html.erb"), "<p>sign in</p>\n");
        write(&format!("{gems}/plain-1.0/lib/plain.rb"), "module Plain\nend\n");
        write(&format!("{gems}/plain-1.0/app/models/plain/thing.rb"), "class Plain::Thing\nend\n");
        write("outside/secret.rb", "SECRET = 1\n");
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("outside"), root.join(format!("{gems}/auth-1.0/app/linked"))).unwrap();
        let lock = Lockfile::parse("GEM\n  remote: https://rubygems.org/\n  specs:\n    auth (1.0)\n    plain (1.0)\n\nDEPENDENCIES\n  auth\n  plain\n");
        let gems = resolve(&crate::vfs::FsVfs::new(), &root.join("app"), Some(&lock), &["auth".to_string(), "plain".to_string()], false).unwrap();
        let files = |i: usize| gems[i].files.iter().map(|p| p.display().to_string()).collect::<Vec<_>>();
        assert!(files(0).contains(&"app/controllers/auth/sessions_controller.rb".to_string()), "{:?}", files(0));
        assert!(files(0).contains(&"app/views/auth/sessions/new.html.erb".to_string()), "{:?}", files(0));
        assert!(!files(0).iter().any(|f| f.contains("linked") || f.contains("secret")), "{:?}", files(0));
        assert_eq!(files(1), vec!["lib/plain.rb"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_load_error_fallback_is_blanked_where_the_feature_is_provided() {
        let text = "begin\n  require \"active_support/x\"\n  A = 1\nrescue LoadError\n  A = 2\nend\n";
        let loaded = super::loaded_begins(text, &|f| f == "active_support/x").expect("rewritten");
        assert_eq!(loaded.len(), text.len());
        assert!(loaded.contains("A = 1") && !loaded.contains("A = 2") && !loaded.contains("rescue"), "{loaded}");
        assert_eq!(loaded.lines().count(), text.lines().count());
        assert!(super::loaded_begins(text, &|_| false).is_none());
        // Not a rescue of more than LoadError, nor one that keeps the error: the fallback can run for another reason.
        assert!(super::loaded_begins(&text.replace("rescue LoadError", "rescue LoadError, NameError"), &|_| true).is_none());
        assert!(super::loaded_begins(&text.replace("rescue LoadError", "rescue LoadError => e"), &|_| true).is_none());
        assert!(super::loaded_begins(&text.replace("  A = 1\n", "  require \"optional\"\n"), &|_| true).is_none());
    }
}

/// The features a file's `autoload :Name` calls name under `extend ActiveSupport::Autoload`: each module's nesting and
/// the name, underscored (`module SimpleForm; autoload :FormBuilder` is `simple_form/form_builder`).
fn active_support_autoloads(text: &str) -> Vec<String> {
    if !text.contains("ActiveSupport::Autoload") {
        return Vec::new();
    }
    struct V {
        nesting: Vec<String>,
        out: Vec<String>,
    }
    impl<'pr> ruby_prism::Visit<'pr> for V {
        fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
            let name = String::from_utf8_lossy(node.constant_path().location().as_slice()).into_owned();
            self.nesting.push(name);
            ruby_prism::visit_module_node(self, node);
            self.nesting.pop();
        }
        fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
            let name = String::from_utf8_lossy(node.constant_path().location().as_slice()).into_owned();
            self.nesting.push(name);
            ruby_prism::visit_class_node(self, node);
            self.nesting.pop();
        }
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            if node.receiver().is_none() && node.name().as_slice() == b"autoload" {
                let args: Vec<ruby_prism::Node<'pr>> = node.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
                if let [only] = args.as_slice()
                    && let Some(sym) = only.as_symbol_node()
                {
                    let name = String::from_utf8_lossy(sym.unescaped()).into_owned();
                    let mut path = self.nesting.clone();
                    path.push(name);
                    self.out.push(crate::naming::underscore(&path.join("::")));
                }
            }
            ruby_prism::visit_call_node(self, node);
        }
    }
    let result = ruby_prism::parse(text.as_bytes());
    let mut v = V { nesting: Vec::new(), out: Vec::new() };
    ruby_prism::Visit::visit(&mut v, &result.node());
    v.out
}
