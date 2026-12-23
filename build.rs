//! Stamps the build with the commit it came from, so `roundhouse
//! --version` (and the MCP `serverInfo`) name the exact tree behind a
//! number someone pastes into an issue — the same `ROUNDHOUSE_COMMIT`
//! the wasm build already carries for the /ide/ summary line.
//!
//! Precedence: an explicit `ROUNDHOUSE_COMMIT` in the environment (CI
//! sets `github.sha`), else `git rev-parse --short HEAD` on the source
//! tree, else nothing — a tarball build simply has no commit.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    // CARGO_MANIFEST_DIR is Cargo-injected for build scripts; Cargo does not
    // honor rerun-if-env-changed for it (cargo#8693). Switching checkouts that
    // share a target dir is covered by reading the env at execution time below.
    embed_runtime_files();
    println!("cargo:rerun-if-env-changed=ROUNDHOUSE_TEST_BUNDLE_ROOT");
    println!("cargo:rustc-check-cfg=cfg(roundhouse_test_bundle)");
    // Scope this setting to the checkout: tests also build small child crates
    // with this build script, which must not inherit the test bundle.
    if std::env::var_os("ROUNDHOUSE_TEST_BUNDLE_ROOT").is_some_and(|root| {
        Path::new(&root).canonicalize().expect("test bundle checkout root")
            == manifest_root().canonicalize().expect("manifest root")
    }) {
        println!("cargo:rustc-cfg=roundhouse_test_bundle");
        integration_test_modules();
    }
    println!("cargo:rerun-if-env-changed=ROUNDHOUSE_COMMIT");
    let commit = std::env::var("ROUNDHOUSE_COMMIT")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(git_head);
    if let Some(commit) = commit {
        println!("cargo:rustc-env=ROUNDHOUSE_COMMIT={commit}");
    }
}

/// Short HEAD of the checkout containing this manifest, with rerun
/// triggers on HEAD and its loose or packed branch ref. Git resolves
/// these paths because linked worktrees share refs but have their own HEAD.
fn git_head() -> Option<String> {
    let root = manifest_root();
    let head = git_path(&root, "HEAD")?;
    println!("cargo:rerun-if-changed={}", head.display());
    if let Ok(contents) = std::fs::read_to_string(&head) {
        if let Some(rf) = contents.trim().strip_prefix("ref: ") {
            let loose = git_path(&root, rf)?;
            if loose.exists() {
                println!("cargo:rerun-if-changed={}", loose.display());
            } else {
                // A nonexistent watch makes Cargo rebuild on every run.
                // Watch the nearest existing parent to detect creation of
                // a loose ref (including a new nested branch directory).
                if let Some(parent) = loose.ancestors().skip(1).find(|p| p.exists()) {
                    println!("cargo:rerun-if-changed={}", parent.display());
                }
                if let Some(packed) = git_path(&root, "packed-refs").filter(|p| p.exists()) {
                    println!("cargo:rerun-if-changed={}", packed.display());
                }
            }
        }
    }
    let out = Command::new("git")
        .args(["rev-parse", "--short=8", "HEAD"])
        .current_dir(&root)
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!sha.is_empty()).then_some(sha)
}

/// A compiled build script may be reused by checkouts sharing a Cargo
/// target directory. Cargo supplies the current manifest at execution;
/// `env!` would retain the checkout that first compiled this script.
fn manifest_root() -> PathBuf {
    PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"))
}

fn git_path(root: &Path, name: &str) -> Option<PathBuf> {
    let out = Command::new("git")
        .args(["rev-parse", "--git-path", name])
        .current_dir(root)
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let path = String::from_utf8_lossy(&out.stdout);
    let path = path.trim();
    (!path.is_empty()).then(|| root.join(path))
}

/// The `runtime/ruby/`, `runtime/spinel/` and `runtime/gems/` trees the ruby and spinel
/// targets compose their output from, as a generated table of
/// `include_str!`s (`$OUT_DIR/runtime_files.rs`, read by
/// `src/runtime_files.rs`). The emit used to read these from disk
/// relative to the working directory, which meant the shipped binary
/// could emit Go from anywhere but ruby/spinel only from inside the
/// repo. `include_str!` keeps the table cheap to compile, and cargo
/// re-runs this script when anything under either directory changes.
///
/// Same admission rule as the disk walkers this replaces: dotfiles
/// skipped, non-UTF-8 files skipped. Directory filtering (`SKIP_DIRS`)
/// stays with the walkers, which apply it per query.
fn embed_runtime_files() {
    let root = manifest_root();
    let mut entries: Vec<(String, PathBuf)> = Vec::new();
    for top in ["runtime/ruby", "runtime/spinel", "runtime/gems"] {
        let dir = root.join(top);
        // Not the missing tree itself (cargo reruns a script whose watched path does not exist on every build), but its parent, so the tree appearing later regenerates the table.
        if !dir.exists() {
            if let Some(parent) = dir.parent().filter(|p| p.exists()) {
                println!("cargo:rerun-if-changed={}", parent.display());
            }
            continue;
        }
        println!("cargo:rerun-if-changed={}", dir.display());
        collect(&dir, top, &mut entries);
    }
    entries.sort();
    let dest = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    std::fs::write(dest.join("runtime_files.rs"), runtime_table(entries.iter()))
        .expect("write runtime_files.rs");
    // The browser analyzer also needs framework and Spinel shim
    // declarations. Exclude emit scaffolds and tests from its table.
    let ruby: Vec<_> = entries.iter().filter(|(path, _)| {
        (path.starts_with("runtime/ruby/") || path.starts_with("runtime/spinel/"))
            && path.ends_with(".rb")
            && !path
                .split('/')
                .any(|part| part == "test" || part == "scaffold")
    }).collect();
    std::fs::write(dest.join("runtime_const_sources.rs"), runtime_table(ruby.iter().copied()))
        .expect("write runtime_const_sources.rs");
    let mut declarations = String::from("&[\n");
    for (rel, abs) in ruby {
        let text = std::fs::read_to_string(abs).expect("read a runtime file");
        writeln!(declarations, "    ({rel:?}, {:?}),", without_method_bodies(&text)).expect("format a runtime file");
    }
    declarations.push_str("]\n");
    std::fs::write(dest.join("runtime_declarations.rs"), declarations).expect("write runtime_declarations.rs");
}

/// `text` without its comment lines, every multi-line `def` emptied. Goes by layout, an `end` at the
/// indent of its `def`: `method_bodies_declare_no_constant` holds that to the
/// parsed original for each runtime file.
fn without_method_bodies(text: &str) -> String {
    let mut out = String::with_capacity(text.len() / 4);
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let code = line.trim_start();
        if code.starts_with('#') {
            continue;
        }
        if let Some(signature) = code.strip_prefix("def ").filter(|signature| !is_whole_def(signature)) {
            let end = format!("{}end", &line[..line.len() - code.len()]);
            let mut rest = lines.clone();
            let closes = |l: &&str| l.strip_prefix(&end).map_or(false, |r| !r.starts_with(|c: char| c.is_alphanumeric() || c == '_'));
            if let Some(end) = rest.find(closes) {
                // Not with its parameters, which may go on over lines that are dropped here.
                let name = &signature[..signature.find(['(', ' ', ';']).unwrap_or(signature.len())];
                writeln!(out, "def {name}\n{end}").expect("format a method");
                lines = rest;
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Whether the line of `def <signature>` holds all of it: `def a; 1; end # b`, `def a = 1`.
fn is_whole_def(signature: &str) -> bool {
    let code = signature.trim_end();
    let ended = |code: &str| code.ends_with(" end") || code.ends_with(";end");
    if ended(code) || code.match_indices(" #").any(|(at, _)| ended(code[..at].trim_end())) {
        return true;
    }
    let head = code.find(['(', ' ']).unwrap_or(code.len());
    let mut rest = &code[head..];
    if rest.starts_with('(') {
        let mut depth = 0;
        let close = rest.find(|c| {
            depth += i32::from(c == '(') - i32::from(c == ')');
            depth == 0
        });
        rest = close.map_or("", |at| &rest[at + 1..]);
    }
    rest.trim_start().starts_with("= ")
}

fn runtime_table<'a>(entries: impl Iterator<Item = &'a (String, PathBuf)>) -> String {
    let mut out = String::from("&[\n");
    for (rel, abs) in entries {
        out.push_str(&format!(
            "    ({rel:?}, include_str!({:?})),\n",
            abs.display().to_string()
        ));
    }
    out.push_str("]\n");
    out
}

/// Compile the same integration sources together for full-suite execution.
/// Directory discovery includes new suites without a second registration list.
fn integration_test_modules() {
    let tests = manifest_root().join("tests");
    println!("cargo:rerun-if-changed={}", tests.display());
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(&tests).expect("read integration test directory") {
        let path = entry.expect("read integration test entry").path();
        if path.is_file()
            && path.extension().is_some_and(|ext| ext == "rs")
            && path.file_name().is_some_and(|name| name != "all_tests.rs")
        {
            paths.push(path);
        }
    }
    paths.sort();
    let mut modules = String::new();
    for path in paths {
        let stem = path.file_stem().and_then(|stem| stem.to_str()).expect("UTF-8 test name");
        writeln!(
            modules,
            "#[path = {:?}]\nmod r#{stem};",
            path.to_str().expect("UTF-8 test path"),
        ).expect("format integration test module");
    }
    let dest = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"))
        .join("integration_tests.rs");
    if std::fs::read_to_string(&dest).ok().as_deref() != Some(modules.as_str()) {
        std::fs::write(dest, modules).expect("write integration test modules");
    }
}

fn collect(dir: &Path, rel: &str, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let nested = format!("{rel}/{name}");
        if path.is_dir() {
            collect(&path, &nested, out);
        } else if std::fs::read_to_string(&path).is_ok() {
            out.push((nested, path));
        }
    }
}
