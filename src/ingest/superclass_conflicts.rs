//! Not every `lib/` file nothing requires: only a class two files give different superclasses, which stops at `superclass mismatch` (#1464).

use std::path::{Component, Path, PathBuf};

use ruby_prism::Visit;

use crate::App;
use crate::det::HashSet;
use crate::dialect::LibraryClass;
use crate::expr::{ExprNode, LValue};
use crate::ident::ClassId;
use crate::span::SourceFile;
use crate::vfs::Vfs;

use super::IngestError;
use super::util::{constant_id_str, string_value};

pub(super) struct Conflict {
    pub path: String,
    pub start: usize,
    pub end: usize,
    pub error: IngestError,
}

pub(super) fn settle<V: Vfs + ?Sized>(
    vfs: &V,
    dir: &Path,
    path_gems: &[PathBuf],
    app: &mut App,
    sources: &[SourceFile],
) -> Vec<Conflict> {
    let names = disputed(app, sources, dir, path_gems);
    if names.is_empty() {
        return Vec::new();
    }
    let loads = Loads::of(vfs, dir);
    let mut out = Vec::new();
    for name in names {
        let paths: Vec<String> = declarations(app, &name).filter_map(|lc| path_of(lc, sources)).map(str::to_string).collect();
        let unloaded: HashSet<&String> = paths.iter().filter(|path| loads.never_loads(Path::new(path.as_str()))).collect();
        // Not when none of them loads: which one the app means is not known then.
        if unloaded.len() < paths.iter().collect::<HashSet<_>>().len() {
            for path in unloaded {
                leave_out(app, sources, path);
            }
        }
        // Not the error alone: it says its file is left out, as every file ingest refuses is.
        while let Some(found) = conflict(app, &name, sources, dir) {
            leave_out(app, sources, &found.path);
            out.push(found);
        }
    }
    out
}

fn leave_out(app: &mut App, sources: &[SourceFile], file: &str) {
    app.library_classes.retain(|lc| path_of(lc, sources) != Some(file));
    app.library_class_files.retain(|(path, _)| path != file);
}

fn declarations<'a>(app: &'a App, name: &'a ClassId) -> impl Iterator<Item = &'a LibraryClass> {
    app.library_classes.iter().filter(move |lc| lc.name == *name && !lc.is_module && lc.parent.is_some() && !lc.parent_span.is_synthetic())
}

fn path_of<'a>(lc: &LibraryClass, sources: &'a [SourceFile]) -> Option<&'a str> {
    let file = lc.source_span()?.file.0 as usize;
    Some(sources.get(file.checked_sub(1)?)?.path.as_str())
}

fn superclass(lc: &LibraryClass) -> &str {
    lc.parent.as_ref().map_or("", |parent| parent.0.as_str().trim_start_matches("::"))
}

fn disputed(app: &App, sources: &[SourceFile], dir: &Path, path_gems: &[PathBuf]) -> Vec<ClassId> {
    let own = |lc: &LibraryClass| {
        path_of(lc, sources).is_some_and(|path| {
            let path = Path::new(path);
            path.starts_with(dir) && !path_gems.iter().any(|gem| path.starts_with(gem))
        })
    };
    let mut first: crate::det::HashMap<&ClassId, &LibraryClass> = Default::default();
    let mut out: Vec<ClassId> = Vec::new();
    for lc in app.library_classes.iter().filter(|lc| !lc.is_module && lc.parent.is_some() && !lc.parent_span.is_synthetic()) {
        let earlier = *first.entry(&lc.name).or_insert(lc);
        if superclass(earlier) != superclass(lc)
            && earlier.parent_span.file != lc.parent_span.file
            && !out.contains(&lc.name)
            && own(earlier)
            && own(lc)
            // Not two spellings: `Base = Imaging::Processor` makes `< Base` the same superclass.
            && ![earlier, lc].iter().any(|lc| assigned(app, superclass(lc)))
        {
            out.push(lc.name.clone());
        }
    }
    out
}

fn assigned(app: &App, name: &str) -> bool {
    let last = name.rsplit("::").next().unwrap_or(name);
    app.library_classes.iter().any(|lc| lc.constants.iter().any(|(constant, _)| constant.as_str() == last))
        || app.models.iter().flat_map(|model| &model.body).any(|item| {
            matches!(item, crate::dialect::ModelBodyItem::Unknown { expr, .. }
                if matches!(&*expr.node, ExprNode::Assign { target: LValue::Const { path }, .. }
                    if path.last().is_some_and(|segment| segment.as_str() == last)))
        })
}

fn conflict(app: &App, name: &ClassId, sources: &[SourceFile], dir: &Path) -> Option<Conflict> {
    let first = declarations(app, name).next()?;
    let other = declarations(app, name)
        .find(|lc| superclass(lc) != superclass(first) && lc.parent_span.file != first.parent_span.file)?;
    let at = |lc: &LibraryClass| {
        let source = &sources[lc.parent_span.file.0 as usize - 1];
        let (line, _) = source.line_col(lc.parent_span.start);
        let path = Path::new(&source.path);
        format!("`{}` in {}:{line}", superclass(lc), path.strip_prefix(dir).unwrap_or(path).display())
    };
    let path = path_of(other, sources)?.to_string();
    let error = IngestError::Unsupported {
        file: path.clone(),
        message: format!(
            "`{}` is declared with two superclasses, {} and {}: Ruby raises `superclass mismatch` where both files load, and nothing here says that only one does",
            name.0.as_str(),
            at(first),
            at(other),
        ),
    };
    Some(Conflict { path, start: other.parent_span.start as usize, end: other.parent_span.end as usize, error })
}

struct Loads {
    lib: PathBuf,
    // Not empty but `None` where something loads files this pass cannot name.
    required: Option<HashSet<PathBuf>>,
}

impl Loads {
    fn never_loads(&self, file: &Path) -> bool {
        file.starts_with(&self.lib) && self.required.as_ref().is_some_and(|required| !required.contains(file))
    }

    fn of<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> Self {
        const OTHER_PROGRAMS: &[&str] = &[
            "bin", "db", "features", "lib", "log", "node_modules", "public", "script", "spec", "storage", "test", "tmp", "vendor",
        ];
        let lib = dir.join("lib");
        let mut pending: Vec<PathBuf> = Vec::new();
        for entry in vfs.read_dir(dir).unwrap_or_default() {
            let other = entry.file_name().and_then(|name| name.to_str()).is_none_or(|name| OTHER_PROGRAMS.contains(&name) || name.starts_with('.'));
            if !other && vfs.is_dir(&entry) {
                pending.extend(super::app::read_rb_files(vfs, &entry).unwrap_or_default());
            }
        }
        let rackup = dir.join("config.ru");
        if vfs.exists(&rackup) {
            pending.push(rackup);
        }
        let mut seen: HashSet<PathBuf> = pending.iter().cloned().collect();
        let mut required = Some(HashSet::default());
        while let Some(file) = pending.pop() {
            let Ok(source) = vfs.read(&file) else { continue };
            let mut scan = Scan {
                dir,
                lib: &lib,
                base: file.parent().unwrap_or(dir),
                targets: Vec::new(),
                unknown: autoloads_lib(&source),
            };
            scan.visit(&super::prism::parse_silent(&source).node());
            if scan.unknown {
                required = None;
                break;
            }
            for target in scan.targets {
                if let Some(required) = &mut required {
                    required.insert(target.clone());
                }
                if seen.insert(target.clone()) {
                    pending.push(target);
                }
            }
        }
        Self { lib, required }
    }
}

fn autoloads_lib(source: &[u8]) -> bool {
    String::from_utf8_lossy(source).lines().filter(|line| !line.trim_start().starts_with('#')).any(|line| {
        if line.contains("autoload_lib") {
            return true;
        }
        if !["autoload_paths", "eager_load_paths", "autoload_once_paths"].iter().any(|setting| line.contains(setting)) {
            return false;
        }
        let roots = super::app::extract_autoload_path_roots(line.as_bytes());
        // Not its first segment as written: `config/../lib` is `lib`.
        roots.is_empty() || roots.iter().any(|root| normalized(Path::new(""), root).is_none_or(|root| root.starts_with("lib") || root.as_os_str().is_empty()))
    })
}

struct Scan<'a> {
    dir: &'a Path,
    lib: &'a Path,
    base: &'a Path,
    targets: Vec<PathBuf>,
    unknown: bool,
}

impl Scan<'_> {
    fn call(&mut self, node: &ruby_prism::CallNode<'_>) {
        let name = constant_id_str(&node.name());
        if matches!(name, "push_dir" | "eager_load_dir" | "autoload_relative") {
            self.unknown = true;
            return;
        }
        let kernel = node.receiver().is_none_or(|r| {
            r.as_self_node().is_some()
                || r.as_constant_read_node().is_some_and(|c| constant_id_str(&c.name()) == "Kernel")
                || r.as_constant_path_node().is_some_and(|c| c.parent().is_none() && c.name().is_some_and(|name| constant_id_str(&name) == "Kernel"))
        });
        if !matches!(name, "require" | "require_relative" | "require_dependency" | "load" | "autoload") {
            return;
        }
        let args: Vec<_> = node.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        // `config.load(…)` and `YAML.load(…)` are other methods; `Imaging.autoload(:Thumbnail, "…")` is Ruby's.
        if !kernel && name != "autoload" {
            return;
        }
        let path = match name {
            "autoload" => args.get(1),
            _ => args.first(),
        };
        if path.is_none() && name != "autoload" {
            return;
        }
        let rooted = super::app::literal_rails_root_require(node);
        let Some(request) = path.and_then(string_value).or(rooted.clone()) else {
            self.unknown = true;
            return;
        };
        let bases: &[&Path] = match name {
            _ if rooted.is_some() => &[self.dir],
            "require_relative" => &[self.base],
            // Not `lib/` alone: `load "lib/x.rb"` starts at the directory the app is run in.
            _ => &[self.lib, self.dir],
        };
        for base in bases {
            let Some(target) = normalized(base, &request) else {
                self.unknown = true;
                return;
            };
            // `load` runs the file it names, `lib/boot.rake` as it stands.
            if name == "load" || target.extension().is_some_and(|e| e == "rb") {
                self.targets.push(target);
            } else {
                // Not `set_extension`, which reads `v1.2` as a stem and an extension.
                self.targets.push(PathBuf::from(format!("{}.rb", target.display())));
            }
        }
    }
}

impl<'pr> Visit<'pr> for Scan<'_> {
    fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
        self.call(node);
        ruby_prism::visit_call_node(self, node);
    }

    // `$LOAD_PATH.unshift …`: a `require` then finds files this scan does not look for.
    fn visit_global_variable_read_node(&mut self, node: &ruby_prism::GlobalVariableReadNode<'pr>) {
        if matches!(node.name().as_slice(), b"$LOAD_PATH" | b"$:" | b"$-I") {
            self.unknown = true;
        }
    }

    // Not calls alone: `Dir[…].each(&method(:require))` loads files too.
    fn visit_symbol_node(&mut self, node: &ruby_prism::SymbolNode<'pr>) {
        if matches!(node.unescaped(), b"require" | b"require_relative" | b"require_dependency" | b"load") {
            self.unknown = true;
        }
    }
}

fn normalized(base: &Path, request: &str) -> Option<PathBuf> {
    let mut out = base.to_path_buf();
    for component in Path::new(request).components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => out.push(part),
            Component::ParentDir => {
                out.pop();
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(out)
}
