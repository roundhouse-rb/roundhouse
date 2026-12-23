//! The locale files the app's gems put on `I18n.load_path`, as Rails
//! assembles it: Rails' own English, then each `Rails::Engine`'s
//! `config/locales/**/*.yml`, then the app's. A gem that is not an
//! engine adds its files from its own code, which no rule can read;
//! [`NON_ENGINE_LOCALES`] names those paths per gem.
//!
//! A gem is read where Bundler installed it: the app's `BUNDLE_PATH`
//! (`.bundle/config`), then `GEM_HOME` and `GEM_PATH`, or, with none of
//! them set, the Ruby's own `Gem.path`, at the version
//! `Gemfile.lock` resolved. A gem found nowhere contributes nothing, so
//! a key only it defines stays a missing translation.

use std::path::{Path, PathBuf};

use crate::gems::Lockfile;
use crate::vfs::Vfs;

/// Gems that are not engines but add locale files themselves, with the
/// files' paths under the gem's root (`config/locales/*.yml` style
/// globs: one `*` within a directory, or `**` for any depth).
pub const NON_ENGINE_LOCALES: &[(&str, &[&str])] = &[("rails-i18n", &["rails/locale/*.yml"])];

/// `(path, source)` for every gem locale file, in load order: in-repo
/// `PATH` gems, then installed gems, each in lockfile order; and each
/// gem of [`NON_ENGINE_LOCALES`] the lockfile names but no gem root has.
pub fn gem_locale_files<V: Vfs + ?Sized>(vfs: &V, app_dir: &Path, lock: &Lockfile, in_repo: &[PathBuf]) -> (Vec<(String, String)>, Vec<String>) {
    let roots = gem_roots(vfs, app_dir);
    let mut dirs: Vec<(String, PathBuf)> = in_repo.iter().map(|d| (d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), d.clone())).collect();
    let mut missing = Vec::new();
    for (name, version) in &lock.specs {
        if lock.is_in_repo(name) {
            continue;
        }
        match installed_gem_locked(vfs, &roots, lock, name, version) {
            Some(dir) => dirs.push((name.clone(), dir)),
            None if NON_ENGINE_LOCALES.iter().any(|(gem, _)| gem == name) => missing.push(format!("{name} {version}")),
            None => {}
        }
    }
    let mut files = Vec::new();
    for (name, dir) in dirs {
        let paths: Vec<PathBuf> = match NON_ENGINE_LOCALES.iter().find(|(gem, _)| *gem == name) {
            Some((_, globs)) => globs.iter().flat_map(|glob| expand(vfs, &dir, glob)).collect(),
            None => {
                let own = expand(vfs, &dir, "config/locales/**/*.yml");
                let added = entry_load_path_files(vfs, &dir, &name, lock);
                // Not asked of every gem: it reads the gem's whole lib/, and few have a locale it would decide.
                if (own.is_empty() && added.is_empty()) || !is_engine(vfs, &dir) {
                    files.extend(added);
                    continue;
                }
                own
            }
        };
        for path in paths {
            if let Ok(source) = vfs.read_to_string(&path) {
                files.push((path.display().to_string(), source));
            }
        }
    }
    (files, missing)
}

/// Not engines only: a plain gem's entry file adds its own locales to `I18n.load_path` as it loads (faker).
fn entry_load_path_files<V: Vfs + ?Sized>(vfs: &V, dir: &Path, name: &str, lock: &Lockfile) -> Vec<(String, String)> {
    let list_dir = |d: &Path| -> Vec<(String, bool)> {
        vfs.read_dir(d)
            .map(|entries| entries.into_iter().filter_map(|e| Some((e.file_name()?.to_str()?.to_string(), vfs.is_dir(&e)))).collect())
            .unwrap_or_default()
    };
    // Not the gem's name for `require: false`: Bundler.require does not load that entry, so its locales stay off the path.
    let features: Vec<String> = lock.gemfile_requires.get(name).cloned().unwrap_or_else(|| vec![name.to_string()]);
    let mut out = Vec::new();
    for feature in features {
        let entry = dir.join("lib").join(if feature.ends_with(".rb") { feature } else { format!("{feature}.rb") });
        let Ok(text) = vfs.read_to_string(&entry) else { continue };
        if !text.contains("load_path") {
            continue;
        }
        for path in crate::ingest::i18n_load_path_files(&text, &entry.display().to_string(), &list_dir) {
            if let Ok(source) = vfs.read_to_string(Path::new(&path)) {
                out.push((path, source));
            }
        }
    }
    out
}

/// Where Bundler installs gems for this app, most specific first.
pub(crate) fn gem_roots<V: Vfs + ?Sized>(vfs: &V, app_dir: &Path) -> Vec<PathBuf> {
    gem_roots_with(vfs, app_dir, &|var| std::env::var(var).ok(), &ruby_gem_path)
}

/// [`gem_roots`] with the environment and the Ruby's own gem path asked of `env` and `ruby`.
fn gem_roots_with<V: Vfs + ?Sized>(
    vfs: &V,
    app_dir: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    ruby: &dyn Fn(&Path) -> Vec<PathBuf>,
) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let configured = vfs
        .read_to_string(&app_dir.join(".bundle/config"))
        .ok()
        .and_then(|text| text.lines().find_map(|l| l.trim().strip_prefix("BUNDLE_PATH:").map(|v| v.trim().trim_matches('"').to_string())))
        .or_else(|| env("BUNDLE_PATH"));
    let bundle_path = configured.is_some();
    if let Some(path) = configured {
        let base = app_dir.join(path);
        // Bundler nests installs under `ruby/<abi version>/`.
        if let Ok(abis) = vfs.read_dir(&base.join("ruby")) {
            roots.extend(abis.into_iter().filter(|p| vfs.is_dir(p)));
        }
    }
    let mut gem_env = false;
    for var in ["GEM_HOME", "GEM_PATH"] {
        if let Some(value) = env(var) {
            gem_env |= !value.is_empty();
            roots.extend(value.split(':').filter(|p| !p.is_empty()).map(PathBuf::from));
        }
    }
    // Neither configured: `bundle install` then installs into the Ruby's own gem directory, as it does under rbenv,
    // asdf or mise, which set neither variable. That Ruby's `Gem.path` names it.
    if !bundle_path && !gem_env {
        roots = ruby(app_dir);
    }
    roots
}

/// The `Gem.path` of the Ruby the app's directory selects (a version manager reads the app's `.ruby-version` there),
/// asked once per directory; empty when no Ruby answers.
fn ruby_gem_path(app_dir: &Path) -> Vec<PathBuf> {
    // The browser build has no host Ruby to ask, and no filesystem for the probe's capture files
    // (`std::env::temp_dir()` panics on wasm), so it reads no installed gems, as before.
    if cfg!(target_arch = "wasm32") {
        return Vec::new();
    }
    use std::sync::{Mutex, OnceLock};
    static ASKED: OnceLock<Mutex<crate::det::HashMap<PathBuf, Vec<PathBuf>>>> = OnceLock::new();
    let asked = ASKED.get_or_init(Default::default);
    if let Some(roots) = asked.lock().unwrap().get(app_dir) {
        return roots.clone();
    }
    let mut probe = std::process::Command::new("ruby");
    probe.args(["-e", "print Gem.path.join(\"\\n\")"]);
    // Not a directory that is not on disk (an in-memory app): the caller's own Ruby then.
    if app_dir.is_dir() {
        probe.current_dir(app_dir);
    }
    let roots: Vec<PathBuf> = crate::observed_shapes::output_within(probe, 30)
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.is_empty()).map(PathBuf::from).collect())
        .unwrap_or_default();
    asked.lock().unwrap().insert(app_dir.to_path_buf(), roots.clone());
    roots
}

/// `<root>/gems/<name>-<version>`, or a platform build of it (`-x86_64-linux`).
pub(crate) fn installed_gem<V: Vfs + ?Sized>(vfs: &V, roots: &[PathBuf], name: &str, version: &str) -> Option<PathBuf> {
    let exact = format!("{name}-{version}");
    roots.iter().find_map(|root| {
        let gems = root.join("gems");
        let direct = gems.join(&exact);
        if vfs.is_dir(&direct) {
            return Some(direct);
        }
        let mut builds: Vec<PathBuf> = vfs
            .read_dir(&gems)
            .ok()?
            .into_iter()
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&format!("{exact}-"))) && vfs.is_dir(p))
            .collect();
        builds.sort();
        builds.into_iter().next()
    })
}

/// [`installed_gem`], or for a gem `lock` takes from Git, Bundler's checkout of it (`<root>/bundler/gems/<repo>-<rev>`),
/// at the checkout's top or where its `<name>.gemspec` sits a level or two down (a repository of several gems).
pub(crate) fn installed_gem_locked<V: Vfs + ?Sized>(
    vfs: &V,
    roots: &[PathBuf],
    lock: &crate::gems::Lockfile,
    name: &str,
    version: &str,
) -> Option<PathBuf> {
    let Some(git) = lock.git_source_of(name) else { return installed_gem(vfs, roots, name, version) };
    let gemspec = format!("{name}.gemspec");
    roots.iter().find_map(|root| {
        let checkout = root.join("bundler/gems").join(git.checkout_dir());
        if !vfs.is_dir(&checkout) {
            return None;
        }
        if vfs.exists(&checkout.join(&gemspec)) {
            return Some(checkout);
        }
        let mut level = vec![checkout];
        for _ in 0..2 {
            let mut next = Vec::new();
            for dir in level {
                for entry in vfs.read_dir(&dir).ok()?.into_iter().filter(|p| vfs.is_dir(p)) {
                    if vfs.exists(&entry.join(&gemspec)) {
                        return Some(entry);
                    }
                    next.push(entry);
                }
            }
            level = next;
        }
        None
    })
}

/// A gem that defines a `Rails::Engine` subclass under `lib/`.
fn is_engine<V: Vfs + ?Sized>(vfs: &V, gem: &Path) -> bool {
    expand(vfs, gem, "lib/**/*.rb").iter().any(|path| {
        vfs.read_to_string(path).is_ok_and(|text| {
            text.lines().any(|l| {
                let l = l.trim_start();
                l.starts_with("class ") && (l.contains("< Rails::Engine") || l.contains("< ::Rails::Engine"))
            })
        })
    })
}

/// The files under `base` matching `glob`, sorted as `Dir[]` returns
/// them: `dir/*.ext` or `dir/**/*.ext`.
fn expand<V: Vfs + ?Sized>(vfs: &V, base: &Path, glob: &str) -> Vec<PathBuf> {
    let (dir, recursive, ext) = match glob.split_once("/**/*.") {
        Some((dir, ext)) => (dir, true, ext),
        None => match glob.rsplit_once("/*.") {
            Some((dir, ext)) => (dir, false, ext),
            None => return Vec::new(),
        },
    };
    let mut out = Vec::new();
    let mut stack = vec![base.join(dir)];
    while let Some(current) = stack.pop() {
        let Ok(entries) = vfs.read_dir(&current) else { continue };
        for entry in entries {
            if vfs.is_dir(&entry) {
                if recursive {
                    stack.push(entry);
                }
            } else if entry.extension().and_then(|e| e.to_str()) == Some(ext) {
                out.push(entry);
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    #[test]
    fn an_installed_engine_contributes_its_locales_and_a_plain_gem_does_not() {
        let root = std::env::temp_dir().join(format!("rh_gem_locales_{}", std::process::id()));
        let app = root.join("app");
        write(&app, ".bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n");
        let gems = "vendor/bundle/ruby/3.4.0/gems";
        write(&app, &format!("{gems}/admin-1.0/lib/admin/engine.rb"), "module Admin\n  class Engine < ::Rails::Engine\n  end\nend\n");
        write(&app, &format!("{gems}/admin-1.0/config/locales/en.yml"), "en:\n  admin:\n    edit: Edit\n");
        write(&app, &format!("{gems}/admin-1.0/config/locales/nested/fr.yml"), "fr:\n  admin:\n    edit: Modifier\n");
        write(&app, &format!("{gems}/plain-2.0/lib/plain.rb"), "module Plain\nend\n");
        write(&app, &format!("{gems}/plain-2.0/config/locales/en.yml"), "en:\n  plain: x\n");
        let lock = Lockfile::parse("GEM\n  remote: https://rubygems.org/\n  specs:\n    admin (1.0)\n    plain (2.0)\n    absent (3.0)\n\nDEPENDENCIES\n  admin\n  plain\n  absent\n");
        let (files, missing) = gem_locale_files(&crate::vfs::FsVfs::new(), &app, &lock, &[]);
        assert!(missing.is_empty(), "{missing:?}");
        let names: Vec<String> = files.iter().map(|(p, _)| p.rsplit("/gems/").next().unwrap().to_string()).collect();
        assert_eq!(names, vec!["admin-1.0/config/locales/en.yml", "admin-1.0/config/locales/nested/fr.yml"]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_git_gem_is_found_in_bundlers_checkout() {
        let root = std::env::temp_dir().join(format!("rh_git_gem_{}", std::process::id()));
        let app = root.join("app");
        write(&app, ".bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n");
        let checkouts = "vendor/bundle/ruby/3.4.0/bundler/gems";
        write(&app, &format!("{checkouts}/icons-rails-272e5fb8418e/icons-rails.gemspec"), "");
        write(&app, &format!("{checkouts}/kit-0123456789ab/kit-core/kit-core.gemspec"), "");
        let lock = Lockfile::parse(
            "GIT\n  remote: https://github.com/acme/icons-rails.git\n  revision: 272e5fb8418ea458da3995d6abe0ba0ceee9c9f0\n  specs:\n    icons-rails (0.2.0)\n\nGIT\n  remote: https://github.com/acme/kit.git\n  revision: 0123456789abcdef0123456789abcdef01234567\n  specs:\n    kit-core (1.0)\n\nGEM\n  remote: https://rubygems.org/\n  specs:\n\nDEPENDENCIES\n  icons-rails!\n  kit-core!\n",
        );
        let vfs = crate::vfs::FsVfs::new();
        let roots = gem_roots(&vfs, &app);
        let found = |name: &str, version: &str| {
            installed_gem_locked(&vfs, &roots, &lock, name, version).map(|p| p.strip_prefix(app.join(checkouts)).unwrap().to_path_buf())
        };
        assert_eq!(found("icons-rails", "0.2.0"), Some(PathBuf::from("icons-rails-272e5fb8418e")));
        assert_eq!(found("kit-core", "1.0"), Some(PathBuf::from("kit-0123456789ab/kit-core")));
        assert_eq!(installed_gem_locked(&vfs, &roots, &lock, "absent", "1.0"), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// No `BUNDLE_PATH`, `GEM_HOME` or `GEM_PATH`: the gems `bundle install` put in the Ruby's own gem directory.
    #[test]
    fn with_nothing_configured_the_rubys_own_gem_path_is_read() {
        let root = std::env::temp_dir().join(format!("rh_ruby_gem_path_{}", std::process::id()));
        let app = root.join("app");
        let default = root.join("ruby/gems/3.4.0");
        write(&root, "ruby/gems/3.4.0/gems/widget-1.0/lib/widget.rb", "module Widget; end\n");
        write(&app, "Gemfile.lock", "");
        let vfs = crate::vfs::FsVfs::new();
        let ruby = |_: &Path| vec![default.clone()];
        let none = |_: &str| None;
        let roots = gem_roots_with(&vfs, &app, &none, &ruby);
        assert_eq!(installed_gem(&vfs, &roots, "widget", "1.0"), Some(default.join("gems/widget-1.0")));

        // A gem environment or a configured bundle path is Bundler's answer instead, and the Ruby is not asked.
        let elsewhere = root.join("elsewhere").display().to_string();
        let gem_home = |var: &str| (var == "GEM_HOME").then(|| elsewhere.clone());
        let unasked = |_: &Path| -> Vec<PathBuf> { panic!("the Ruby is asked though GEM_HOME is set") };
        assert_eq!(gem_roots_with(&vfs, &app, &gem_home, &unasked), vec![root.join("elsewhere")]);
        write(&app, ".bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n");
        assert!(gem_roots_with(&vfs, &app, &none, &unasked).is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The Ruby asked is the one on the path, from the app's directory, and it names its gem directories.
    #[test]
    fn the_rubys_gem_path_is_what_it_prints() {
        let mut reference = std::process::Command::new("ruby");
        reference.args(["-e", "print Gem.path.join(\"\\n\")"]).current_dir(std::env::temp_dir());
        let Ok(out) = crate::observed_shapes::output_within(reference, 30) else { return };
        let expected: Vec<PathBuf> = String::from_utf8_lossy(&out.stdout).lines().map(PathBuf::from).collect();
        assert_eq!(ruby_gem_path(&std::env::temp_dir()), expected);
    }
}
