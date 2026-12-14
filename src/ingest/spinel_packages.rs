//! C-extension gems the selected Spinel compiler ships as Ruby packages ([`crate::gems::SPINEL_PACKAGES`]). When
//! requested (`--spinel-package`) and the build's compiler ships the package at the locked version ([`verify`]), the
//! Spinel tree omits the carried gem after shaking and audit; every emitted `require` stays. Without it, nothing changes.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use ruby_prism::Visit;
use crate::App;

/// Where Spinel looks, for the compiler the build runs (`SPINEL`, or the first `spinel` on `PATH` the user may execute).
/// As Spinel's `resolve_lib_dir`, the base holds `lib/` beside the executable or one level up; Spinel also looks above it.
fn distribution_roots() -> Result<Vec<PathBuf>, String> {
    let command = std::env::var_os("SPINEL").unwrap_or_else(|| format!("spinel{}", std::env::consts::EXE_SUFFIX).into());
    let path = Path::new(&command);
    let executable = if !command.is_empty() && path.parent().is_some_and(|p| p.as_os_str().is_empty()) {
        std::env::var_os("PATH").and_then(|d| std::env::split_paths(&d).map(|dir| dir.join(path)).find(|p| runnable(p)))
            .ok_or_else(|| format!("no executable `{}` found on PATH", path.display()))?
    } else if runnable(path) { path.to_path_buf() } else {
        return Err(format!("Spinel compiler `{}` is not an executable file", path.display()));
    };
    let resolved = executable.canonicalize().map_err(|e| format!("could not resolve Spinel compiler `{}`: {e}", executable.display()))?;
    let dir = resolved.parent().map(Path::to_owned).ok_or_else(|| format!("Spinel compiler `{}` has no parent directory", executable.display()))?;
    let base = if dir.join("lib/libspinel_rt.a").is_file() || !dir.join("../lib/libspinel_rt.a").is_file() { dir } else { dir.join("..") };
    Ok(vec![base.clone(), base.join("..")])
}

/// A regular file the current user may execute, as a shell's `PATH` search requires.
fn runnable(path: &Path) -> bool {
    // SAFETY: a live NUL-terminated path. The effective user's execute permission, ACLs included.
    #[cfg(unix)]
    let allowed = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()))
        .is_ok_and(|c| unsafe { libc::faccessat(libc::AT_FDCWD, c.as_ptr(), libc::X_OK, libc::AT_EACCESS) } == 0);
    #[cfg(not(unix))]
    let allowed = true;
    allowed && path.is_file()
}

/// The file Spinel's `sp_lib_lookup` loads for `feature`: under `lib/`, else in package `packages/<first segment>/`.
/// The feature is joined as written, so `fiddle/./import` finds what Spinel finds.
fn resolve(roots: &[PathBuf], feature: &str) -> Option<PathBuf> {
    let name = feature.strip_suffix(".rb").unwrap_or(feature);
    let first = name.split('/').next()?;
    let dirs = roots.iter().map(|root| root.join("lib")).chain(roots.iter().map(|root| root.join("packages").join(first)));
    dirs.map(|dir| dir.join(format!("{name}.rb"))).find(|file| file.is_file())
}

/// The version the package's entry file declares: one string literal `VERSION` in its top-level `module <Namespace>`.
fn declared_version(source: &[u8], namespace: &str) -> Option<String> {
    let parsed = super::prism::parse_silent(source);
    let program = parsed.node().as_program_node()?;
    let mut versions = Vec::new();
    for node in program.statements().body().iter() {
        let Some(module) = node.as_module_node() else { continue };
        if super::sorbet_sig::constant_path_name(&module.constant_path()) != namespace { continue }
        let Some(body) = module.body().and_then(|b| b.as_statements_node()) else { continue };
        versions.extend(body.body().iter().filter_map(|n| n.as_constant_write_node())
            .filter(|write| write.name().as_slice() == b"VERSION").map(|write| super::util::string_value(&write.value())));
    }
    if let [Some(version)] = versions.as_slice() { Some(version.clone()) } else { None }
}

/// The package's own Ruby: `<gem>.rb` and the files under `<gem>/`, not its tests nor a file reached through a symlink.
fn features(dir: &Path, gem: &str) -> Result<Vec<PathBuf>, String> {
    let (mut found, mut dirs) = (vec![dir.join(format!("{gem}.rb"))], vec![dir.join(gem)]);
    while let Some(at) = dirs.pop() {
        let entries = match std::fs::read_dir(&at) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("could not list package directory `{}`: {e}", at.display())),
        };
        for entry in entries {
            let entry = entry.map_err(|e| format!("could not list package directory `{}`: {e}", at.display()))?;
            let (path, kind) = (entry.path(), entry.file_type().map_err(|e| format!("could not inspect `{}`: {e}", entry.path().display()))?);
            if kind.is_dir() { dirs.push(path) } else if kind.is_file() && path.extension().is_some_and(|e| e == "rb") { found.push(path) }
        }
    }
    Ok(found)
}

/// A package file's literal requires (feature, whether relative), and whether it has one of a computed name.
#[derive(Default)]
struct Requires { found: Vec<(String, bool)>, computed: bool }

impl<'pr> Visit<'pr> for Requires {
    fn visit_call_node(&mut self, call: &ruby_prism::CallNode<'pr>) {
        let name = call.name().as_slice();
        if matches!(name, b"require" | b"require_relative") && call.receiver().is_none_or(|r| super::sorbet_sig::constant_path_name(&r) == "Kernel") {
            match call.arguments().map(|a| a.arguments().iter().collect::<Vec<_>>()).unwrap_or_default().as_slice() {
                [arg] if let Some(feature) = arg.as_string_node() => self.found.push((String::from_utf8_lossy(feature.unescaped()).into_owned(), name == b"require_relative")),
                _ => self.computed = true,
            }
        }
        ruby_prism::visit_call_node(self, call);
    }
}

/// Check that the compiler ships the gem's package at `expected_version`: its root resolves into `packages/<gem>/`
/// (not a `lib/` shadow), its object is built, every file reads and its dependencies resolve, and its version matches.
fn ships(roots: &[PathBuf], gem: &str, object: &str, expected_version: Option<&str>) -> Result<(), String> {
    let entry = resolve(roots, gem).ok_or_else(|| format!("Spinel compiler does not ship package `{gem}` (packages/{gem}/{gem}.rb not found)"))?;
    let (dir, packages) = entry.parent().and_then(|d| Some((d, d.parent()?)))
        .filter(|(d, p)| d.file_name().is_some_and(|n| n == gem) && p.file_name().is_some_and(|n| n == "packages"))
        .ok_or_else(|| format!("Spinel resolves `{gem}` to `{}` (shadowed outside packages/{gem}/)", entry.display()))?;
    if !packages.join(object).is_file() { return Err(format!("Spinel compiler is missing package object `packages/{object}`")) }
    let entry_real = entry.canonicalize().map_err(|e| format!("could not resolve package entry `{}`: {e}", entry.display()))?;
    let (mut queue, mut seen, mut root) = (features(dir, gem)?, BTreeSet::new(), None);
    while let Some(path) = queue.pop() {
        let real = path.canonicalize().map_err(|e| format!("could not resolve package file `{}`: {e}", path.display()))?;
        if !seen.insert(real.clone()) { continue }
        if seen.len() > 64 { return Err(format!("package `{gem}` exceeds 64 files")) }
        let source = std::fs::read(&path).map_err(|e| format!("could not read package file `{}`: {e}", path.display()))?;
        let mut named = Requires::default();
        named.visit(&super::prism::parse_silent(&source).node());
        if named.computed { return Err(format!("package file `{}` contains a computed require", path.display())) }
        for (feature, relative) in named.found {
            let next = if relative {
                path.parent().map(|p| p.join(format!("{}.rb", feature.strip_suffix(".rb").unwrap_or(&feature)))).filter(|f| f.is_file())
            } else { resolve(roots, &feature) };
            queue.push(next.ok_or_else(|| format!("package file `{}` requires `{feature}`, which does not resolve in the Spinel compiler", path.display()))?);
        }
        if real == entry_real { root = Some(source) }
    }
    let ns = crate::gems::namespace_of(gem);
    let shipped = root.as_deref().and_then(|s| declared_version(s, &ns))
        .ok_or_else(|| format!("package `{gem}` does not declare a single string literal `{ns}::VERSION`"))?;
    if let Some(locked) = expected_version && shipped != locked { return Err(format!("Spinel ships `{gem}` {shipped}, but Gemfile.lock locks {locked}")) }
    Ok(())
}

/// Look up a gem requested through `--spinel-package` in [`crate::gems::SPINEL_PACKAGES`].
pub fn lookup(name: &str) -> Result<(&'static str, &'static str), String> {
    crate::gems::SPINEL_PACKAGES.iter().copied().find(|(gem, _)| *gem == name).ok_or_else(|| {
        let valid = crate::gems::SPINEL_PACKAGES.iter().map(|(gem, _)| *gem).collect::<Vec<_>>().join(", ");
        format!("unknown --spinel-package '{name}'. Valid: {valid}")
    })
}

/// Validate each requested `--spinel-package` against the build's Spinel compiler and `Gemfile.lock`.
pub fn verify(app: &App, requested: &[String]) -> Result<(), String> {
    if requested.is_empty() { return Ok(()) }
    let mut rows = Vec::new();
    for name in requested { let row = lookup(name)?; if !rows.contains(&row) { rows.push(row) } }
    let roots = distribution_roots().map_err(|why| format!("--spinel-package: {why}"))?;
    for (gem, object) in rows {
        ships(&roots, gem, object, app.gem_lock.as_ref().and_then(|l| l.version_of(gem))).map_err(|why| format!("--spinel-package {gem}: {why}"))?;
    }
    Ok(())
}

/// Keep a compiler-provided feature as written. Without a local Spinel we
/// cannot rule out any of Ruby's libraries. Native and core names have no
/// file to find (sp_lib_is_native and sp_require_tolerated).
pub(crate) fn provides_feature() -> impl Fn(&str) -> bool {
    let roots = distribution_roots().ok();
    move |feature| {
        matches!(feature,
            "io/console" | "monitor" | "time" | "socket" | "ostruct" | "thread" | "enumerator" |
            "fiber" | "ffi" | "rational" | "complex" | "io/wait" | "rbconfig" | "rubygems" | "spinel/time_parsers")
            || feature.starts_with("builtins/")
            || match &roots {
                Some(roots) => {
                    let root = feature.split('/').next().unwrap();
                    resolve(roots, feature).is_some() || roots.iter().any(|dir| dir.join("packages").join(root).is_dir())
                }
                None => super::absence_guards::ships_with_ruby(feature),
            }
    }
}
