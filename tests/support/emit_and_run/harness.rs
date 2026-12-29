//! The harness `tests/support/emit_and_run.rs` presents.

#![allow(dead_code)]

#[path = "../scratch.rs"]
mod scratch;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use roundhouse::analyze::diagnose;
use roundhouse::diagnostic::{Diagnostic, Severity};
use roundhouse::ingest::ingest_app;
use roundhouse::project::BuildTarget;

/// Entries of the fixture that are neither read by ingest nor shipped
/// by emit: Rails' runtime scratch, and the TruffleRuby lanes' bundles
/// (440 MB between them) that the benchmark scripts leave behind.
const SKIP: &[&str] = &["tmp", "log", "storage", "node_modules", ".git"];

/// The line every `run_ruby` and `run_spinel*` script prints after its own
/// last line. A script signals a failed check by raising, so exit status 0
/// alone also passes a script that stopped before its checks: an early
/// `exit` or `return`, a `rescue` that swallows the raise, a branch never
/// taken. A run counts as a success only if this line was printed; `Run`
/// takes it out of `stdout`, so callers read what the script printed.
const COMPLETED: &str = "roundhouse emit-and-run: script completed";

/// `script` followed by the line that says it ran to its end. Its own
/// line: a script whose output does not end in a newline keeps that output
/// whole once the marker is taken out (`Run::new`).
fn to_completion(script: &str) -> String {
    format!("{script}\nputs \"\\n{COMPLETED}\"\n")
}

/// Start from `fixtures/real-blog`.
pub fn real_blog() -> Overlay {
    Overlay { base: roundhouse::fixtures::real_blog().to_path_buf(), scratch_base: false, edits: Vec::new(), observe_boot: false, rbs: true, apart: false }
}

/// Start from `fixtures/tiny-blog-uuid`: `posts.id` a uuid and
/// `comments.post_id` a uuid foreign key.
pub fn tiny_blog_uuid() -> Overlay {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/tiny-blog-uuid");
    Overlay { base, scratch_base: false, edits: Vec::new(), observe_boot: false, rbs: true, apart: false }
}

/// Start from an empty tree and `write` the app file by file, for a
/// shape the blog cannot be edited into, such as an app with no views.
pub fn empty_app() -> Overlay {
    let base = scratch_dir();
    Overlay { base, scratch_base: true, edits: Vec::new(), observe_boot: false, rbs: true, apart: false }
}

pub struct Overlay {
    base: PathBuf,
    /// `base` is this overlay's own scratch tree, removed once copied.
    scratch_base: bool,
    edits: Vec<Edit>,
    /// Ingest with what the gems do to the app's classes as the app itself boots (`check`'s observation).
    observe_boot: bool,
    /// Compile with the emitted RBS sidecars, as the shipped Makefile does.
    rbs: bool,
    /// Never in a build other tests share (`built_apart`).
    apart: bool,
}

enum Edit {
    Write { path: String, content: Vec<u8> },
    Replace { path: String, find: String, replace: String },
    Remove { path: String },
}

impl Overlay {
    /// Ingest the app as `roundhouse check` does once its own boot is observed: the bundle the boot runs under is
    /// `ROUNDHOUSE_BOOT_BUNDLE_PATH`'s, and the observation must answer, or the test fails.
    pub fn with_observed_boot(mut self) -> Self {
        self.observe_boot = true;
        self
    }

    /// Compile without the emitted RBS sidecars the shipped Makefile passes: a known gap, named by `why`, to fix.
    #[allow(dead_code)]
    pub fn without_rbs(mut self, why: &str) -> Self {
        assert!(!why.is_empty(), "without_rbs needs the reason the sidecars do not hold yet");
        self.rbs = false;
        self
    }

    /// Compile this app alone, not in one build with other tests' apps: `why` names what does not hold beside them.
    #[allow(dead_code)]
    pub fn built_apart(mut self, why: &str) -> Self {
        // Not left to the shared build to find out: it compiles the whole group, fails, and compiles the rest of it again.
        assert!(!why.is_empty(), "built_apart needs what breaks beside other apps");
        self.apart = true;
        self
    }

    fn rbs_flags(&self) -> &'static [&'static str] {
        if self.rbs { &["--rbs", "."] } else { &[] }
    }

    /// Add a file, or replace one outright.
    pub fn write(mut self, path: &str, content: &str) -> Self {
        self.edits.push(Edit::Write { path: path.into(), content: content.as_bytes().to_vec() });
        self
    }

    /// `write` for content that is not UTF-8, such as an image under
    /// `public/`: ingest carries it as a binary asset, not source.
    pub fn write_bytes(mut self, path: &str, content: &[u8]) -> Self {
        self.edits.push(Edit::Write { path: path.into(), content: content.to_vec() });
        self
    }

    /// Delete an existing file, such as `db/schema.rb` for an app that
    /// keeps its schema in `db/structure.sql` instead. Panics when it is
    /// absent.
    pub fn remove(mut self, path: &str) -> Self {
        self.edits.push(Edit::Remove { path: path.into() });
        self
    }

    /// Replace the one occurrence of `find` in an existing file. Panics
    /// when `find` is absent or ambiguous, so a fixture that changes
    /// under a test fails at the edit instead of silently testing the
    /// unedited app.
    pub fn edit(mut self, path: &str, find: &str, replace: &str) -> Self {
        self.edits.push(Edit::Replace {
            path: path.into(),
            find: find.into(),
            replace: replace.into(),
        });
        self
    }

    /// Emit, then run one of the emitted test files
    /// (`ruby -Itest -I. <path>` in the emitted tree).
    pub fn run_test(self, test_path: &str) -> Run {
        self.run_test_with(&[], test_path)
    }

    /// `run_test` with every string literal frozen
    /// (`ruby --enable-frozen-string-literal`), as spinel compiles the
    /// tree. A construct whose emitted Ruby mutates a literal passes on
    /// plain CRuby and raises FrozenError in the spinel binary; this
    /// makes the CRuby run fail the same way.
    pub fn run_test_frozen(self, test_path: &str) -> Run {
        self.run_test_with(&["--enable-frozen-string-literal"], test_path)
    }

    /// `run_test` with more environment for the process, such as the
    /// `DATABASE_URL` of an app whose database is PostgreSQL.
    pub fn run_test_env(self, test_path: &str, env: &[(&str, &str)]) -> Run {
        self.run_test_with_env(&["--enable-frozen-string-literal"], test_path, env)
    }

    fn run_test_with(self, flags: &[&str], test_path: &str) -> Run {
        self.run_test_with_env(flags, test_path, &[])
    }

    fn run_test_with_env(self, flags: &[&str], test_path: &str, env: &[(&str, &str)]) -> Run {
        let (emitted, errors) = self.emit_tree(BuildTarget::Ruby);
        let output = ruby()
            .args(flags)
            .args(["-Itest", "-I."])
            .arg(test_path)
            .current_dir(&emitted)
            .envs(env.iter().copied())
            .output()
            .expect("spawn ruby");
        let command: Vec<&str> =
            std::iter::once("ruby").chain(flags.iter().copied()).chain(["-Itest", "-I.", test_path]).collect();
        Run::new(command.join(" "), emitted, errors, output)
    }

    /// Emit, then load several of the emitted test files into one Ruby
    /// process, in order, as `bin/rails test` loads a suite.
    pub fn run_tests(self, test_paths: &[&str]) -> Run {
        let (emitted, errors) = self.emit_tree(BuildTarget::Ruby);
        let load = "ARGV.each { |path| require File.expand_path(path) }";
        let output = ruby()
            .args(["-Itest", "-I.", "-e", load])
            .args(test_paths)
            .current_dir(&emitted)
            .output()
            .expect("spawn ruby");
        Run::new(format!("ruby -Itest -I. -e '{load}' {}", test_paths.join(" ")), emitted, errors, output)
    }

    /// Emit the Spinel tree, then run one of its test files with
    /// `spin test <path>`. Spinel writes `test/<dir>/x_test.rb` as
    /// `test/x_test.rb`, so `test_path` is the emitted path.
    pub fn run_spin_test(self, test_path: &str) -> Run {
        if self.apart && bundle::collecting() {
            panic!("spinel bundle collect: not bundled");
        }
        if let Some(dir) = bundle::collect_dir() {
            bundle::record(&dir, &self, test_path, &[bundle::SPIN_TEST]);
            panic!("spinel bundle collect: recorded, not run");
        }
        let shared = if self.apart { None } else { bundle::spin_test_shared(&self, test_path) };
        let (emitted, errors) = self.emit_tree(BuildTarget::Spinel);
        let flat = Path::new("test").join(Path::new(test_path).file_name().expect("a test file path"));
        let emits_its_test = emitted.join(test_path).is_file() || emitted.join(&flat).is_file();
        // Not the group's answer for a case with errors of its own, nor for one whose own tree lacks its test: the merged app can clear the one and another case can write the other.
        if let Some(run) = shared.filter(|_| errors.is_empty() && emits_its_test) {
            remove_scratch(&emitted);
            return run;
        }
        // `spin test` answers success for a path it finds no file at, so a test the emit dropped would pass unrun.
        let path = if emitted.join(test_path).is_file() {
            test_path.to_string()
        } else {
            assert!(
                emitted.join(&flat).is_file(),
                "`{test_path}` is not in the emitted Spinel tree (nor `{}`), so `spin test` would run nothing: {}",
                flat.display(),
                emitted.display()
            );
            flat.display().to_string()
        };
        let output = Command::new("spin").args(["test", &path]).current_dir(&emitted).output().expect("spawn spin");
        Run::new(format!("spin test {path}"), emitted, errors, output)
    }

    /// Emit, then run `script` against the booted app: `main.rb` is
    /// required and the default adapter configured on an in-memory
    /// database before the script's first line.
    pub fn run_ruby(self, script: &str) -> Run {
        self.run_ruby_env(script, &[])
    }

    /// [`Overlay::run_ruby`] in the development environment, for a script about what that environment's settings do
    /// (a script otherwise runs as a test does, under `RAILS_ENV=test`).
    pub fn run_ruby_development(self, script: &str) -> Run {
        self.run_ruby_env(script, &[("RAILS_ENV", "development")])
    }

    /// [`Overlay::run_ruby`] with more environment for the process, such
    /// as `RUBYLIB` naming a gem the emitted tree loads natively.
    pub fn run_ruby_env(self, script: &str, env: &[(&str, &str)]) -> Run {
        let (emitted, errors) = self.emit_tree(BuildTarget::Ruby);
        // `ruby -e` reads its script in the locale's encoding, so under
        // `LANG=C` any non-ASCII literal is a syntax error. The magic
        // comment must be the first line to count.
        let setup = "# encoding: utf-8\nrequire File.expand_path(\"main\", Dir.pwd)\nMain.configure_default_adapter!\n";
        let script = to_completion(script);
        // Not with an environment of the test's own: `RUBYLIB` and its like are read as Ruby starts.
        // Nor a script that drains its jobs itself: the app's own drain thread races it for them, and wins more often in a served one.
        if env.is_empty()
            && !script.contains("register_drain")
            && let Some(socket) = std::env::var_os("ROUNDHOUSE_RUBY_SERVER")
            && let Some(output) = served_ruby(Path::new(&socket), &emitted, setup, &script)
        {
            return Run::new("ruby -e <script>".into(), emitted, errors, output).expecting_completion();
        }
        let output = ruby()
            .arg("-e")
            .arg(format!("{setup}{script}"))
            .current_dir(&emitted)
            .env("BLOG_DB", ":memory:")
            // Not development: a script stands for a test run, which Rails runs in the test environment (its mails
            // collected by `config.action_mailer.delivery_method = :test`, not sent).
            .env("RAILS_ENV", "test")
            // A variable a test's guard reads, unset unless the test sets it.
            .env_remove("SHELF_SLUG")
            .envs(env.iter().copied())
            .output()
            .expect("spawn ruby");
        Run::new("ruby -e <script>".into(), emitted, errors, output).expecting_completion()
    }

    /// Compile the unchanged Spinel output and run its native binary.
    /// The consumer boots libraries, not the HTTP server or a database.
    pub fn run_spinel(self, script: &str) -> Run {
        self.run_spinel_with_flags(script, &[], &[])
    }

    /// `run_spinel` with a database: before the script's first line,
    /// configure an in-memory SQLite database and load the schema with the
    /// harness-standard boot (`Db.configure` / `Db.exec` / assign adapter),
    /// matching emitted `test/test_helper.rb` and the BOOT pastes in sibling
    /// Spinel suites. Plain `run_spinel` boots libraries only, so any query
    /// there reads an unconfigured adapter. (CRuby `run_ruby` instead calls
    /// `Main.configure_default_adapter!`, which uses the SqliteAdapter
    /// spelling; Spinel contract consumers do not load `main.rb`.)
    pub fn run_spinel_with_db(self, script: &str) -> Run {
        let script = format!(
            "Db.configure(\":memory:\")\nSchema.statements.each {{ |sql| Db.exec(sql) }}\nActiveRecord.adapter = SqliteAdapter\n{script}"
        );
        self.run_spinel_with_flags(&script, &[], &[])
    }

    /// [`Overlay::run_spinel_with_db`] with more environment for the native consumer, as [`Overlay::run_spinel_env`].
    #[allow(dead_code)]
    pub fn run_spinel_with_db_env(self, script: &str, env: &[(&str, &str)]) -> Run {
        let script = format!(
            "Db.configure(\":memory:\")\nSchema.statements.each {{ |sql| Db.exec(sql) }}\nActiveRecord.adapter = SqliteAdapter\n{script}"
        );
        self.run_spinel_env(&script, env)
    }

    /// `run_spinel`, which enforces the emitted sidecars itself unless the overlay opts out with `without_rbs`.
    pub fn run_spinel_with_rbs(self, script: &str) -> Run {
        assert!(self.rbs, "run_spinel_with_rbs on an overlay built `without_rbs`");
        self.run_spinel(script)
    }

    /// [`Overlay::run_spinel`] with more environment for the native consumer (`RAILS_ENV`, a port it reads).
    #[allow(dead_code)]
    pub fn run_spinel_env(self, script: &str, env: &[(&str, &str)]) -> Run {
        self.run_spinel_with_flags(script, &[], env)
    }

    // `env` is not in the bundle's key: only the run reads it, so two runs that differ in it alone share one binary.
    fn run_spinel_with_flags(self, script: &str, extra: &[&str], env: &[(&str, &str)]) -> Run {
        let flags: Vec<&str> = self.rbs_flags().iter().chain(extra).copied().collect();
        let flags = flags.as_slice();
        // Before the bundle's key: a recorded case and its lookup hash the same script.
        let script = &to_completion(script);
        if self.apart && bundle::collecting() {
            panic!("spinel bundle collect: not bundled");
        }
        // Not bundled when the boot is observed: the shared build ingests without the observation.
        if let Some(dir) = bundle::collect_dir().filter(|_| !self.observe_boot) {
            bundle::record(&dir, &self, script, flags);
            panic!("spinel bundle collect: recorded, not run");
        }
        // Not the bundled run's failure as the test's: another case's edits ride in that build, so it is judged again alone.
        let shared = if self.observe_boot || self.apart { None } else { bundle::run_shared(&self, script, flags, env).filter(|run| run.success) };
        // Nor the bundle's errors as the case's: the group is checked merged, where another case's
        // added method can answer a call this one leaves unresolved. A case with errors of its own
        // runs alone, so its `Run` carries them and the program is its own.
        let (emitted, errors) = self.emit_tree(BuildTarget::Spinel);
        if let Some(run) = shared.filter(|_| errors.is_empty()) {
            remove_scratch(&emitted);
            return run;
        }
        std::fs::write(emitted.join("contract.rb"), format!("require_relative \"boot\"\n{script}"))
            .expect("write native consumer");
        compile_and_run_contract_env(emitted, errors, flags, env).expecting_completion()
    }

    /// `run_spinel` through the `roundhouse` binary, which boots the app's CRuby tree to observe what a gem does to
    /// a class it holds in a variable (`observed_shapes`); the library build the other runs take does not. Its
    /// errors are the binary's: a first build without `--allow-unsupported` lists them, as that flag prints them
    /// as warnings, and the second writes the tree (the observation is cached by then).
    #[allow(dead_code)]
    pub fn run_spinel_observed(self, script: &str) -> Run {
        let flags = self.rbs_flags();
        let (scratch, source) = self.materialize();
        let build = |allow: bool, out: &Path| {
            let mut command = Command::new(env!("CARGO_BIN_EXE_roundhouse"));
            command.args(["--target", "spinel"]);
            if allow {
                command.arg("--allow-unsupported");
            }
            command.arg(&source).arg("-o").arg(out).output().expect("spawn roundhouse")
        };
        let checked = build(false, &scratch.join("checked"));
        let errors = String::from_utf8_lossy(&checked.stderr)
            .lines()
            .filter_map(|l| l.split_once(": error[").map(|(at, rest)| format!("{at}: {}", rest.split_once("]: ").map_or(rest, |(_, msg)| msg))))
            .collect();
        let emitted = scratch.join("emitted");
        let built = build(true, &emitted);
        assert!(built.status.success(), "roundhouse --target spinel failed:\n{}", String::from_utf8_lossy(&built.stderr));
        std::fs::write(emitted.join("contract.rb"), format!("require_relative \"boot\"\n{}", to_completion(script)))
            .expect("write native consumer");
        compile_and_run_contract(emitted, errors, flags).expecting_completion()
    }

    /// `run_spinel` for a probe that does not need the app: compile only the
    /// files this overlay `write`s (as emitted, found by their
    /// `#<SPINEL_SOURCE>` markers) and the runtime entries named here, each
    /// relative to the emitted root without `.rb`. Spinel follows their own
    /// `require_relative`s. The whole blog's `boot` is about 89k lines of C;
    /// a probe and its closure is a few thousand, so the native build takes
    /// seconds instead of minutes.
    ///
    /// The probe no longer sees the app's other code, which can widen its
    /// types under whole-program inference. `ROUNDHOUSE_SPINEL_SLIM=0` runs
    /// the same test inside `boot` instead; scheduled Full validation sets
    /// it. A missing runtime entry fails the build or the run (spinel refuses
    /// an undefined method; an undefined constant raises), never passes.
    pub fn run_spinel_slim(self, runtime: &[&str], script: &str) -> Run {
        if std::env::var("ROUNDHOUSE_SPINEL_SLIM").is_ok_and(|v| v == "0") {
            return self.run_spinel(script);
        }
        // Not bundled: a slim probe compiles only the runtime it names, so it is already small.
        if bundle::collecting() {
            panic!("spinel bundle collect: not bundled");
        }
        let written: Vec<String> = self
            .edits
            .iter()
            .map(|edit| match edit {
                Edit::Write { path, .. } if self.base.join(path).exists() => panic!(
                    "run_spinel_slim compiles new probe files only; {path} already exists in the app, so use run_spinel"
                ),
                Edit::Write { path, .. } => path.clone(),
                Edit::Replace { path, .. } | Edit::Remove { path } => panic!(
                    "run_spinel_slim compiles written probe files only; {path} edits the app, so use run_spinel"
                ),
            })
            .collect();
        assert!(!written.is_empty(), "run_spinel_slim needs a written probe file");
        let flags = self.rbs_flags();
        let (emitted, errors) = self.emit_tree(BuildTarget::Spinel);
        let mut requires = Vec::new();
        for entry in runtime {
            assert!(
                emitted.join(format!("{entry}.rb")).is_file(),
                "run_spinel_slim: {entry}.rb is not in the emitted tree"
            );
            requires.push(entry.to_string());
        }
        let (probes, matched) = emitted_from(&emitted, &written);
        let missing: Vec<&String> = written.iter().filter(|w| !matched.contains(*w)).collect();
        assert!(missing.is_empty(), "run_spinel_slim: no emitted file comes from {missing:?}");
        requires.extend(probes);
        let mut contract: String =
            requires.iter().map(|r| format!("require_relative {r:?}\n")).collect();
        contract.push_str(&to_completion(script));
        std::fs::write(emitted.join("contract.rb"), contract).expect("write native consumer");
        compile_and_run_contract(emitted, errors, flags).expecting_completion()
    }
}

/// Emitted `.rb` files (relative, without the extension, sorted) whose
/// `#<SPINEL_SOURCE>` markers name one of the overlay's written sources,
/// and the written sources some file named. One source can become several
/// files: the emitter writes one class each, and a test source lands under
/// `test/`, so the whole tree is searched.
fn emitted_from(emitted: &Path, written: &[String]) -> (Vec<String>, HashSet<String>) {
    fn walk(root: &Path, dir: &Path, written: &[String], out: &mut Vec<String>, matched: &mut HashSet<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, written, out, matched);
            } else if path.extension().is_some_and(|ext| ext == "rb") {
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                let mut from_probe = false;
                for marker in text.lines().filter_map(|l| l.trim_start().strip_prefix("#<SPINEL_SOURCE>")) {
                    let source = marker.rsplit_once(':').map_or(marker, |(file, _line)| file);
                    for w in written.iter().filter(|w| source == *w || source.ends_with(&format!("/{w}"))) {
                        matched.insert(w.clone());
                        from_probe = true;
                    }
                }
                if from_probe {
                    let rel = path.strip_prefix(root).unwrap().with_extension("");
                    out.push(rel.to_string_lossy().into_owned());
                }
            }
        }
    }
    let (mut out, mut matched) = (Vec::new(), HashSet::new());
    walk(emitted, emitted, written, &mut out, &mut matched);
    out.sort();
    (out, matched)
}

/// Compile `contract.rb` in the emitted tree with spinel and run the binary.
fn compile_and_run_contract(emitted: PathBuf, errors: Vec<String>, flags: &[&str]) -> Run {
    compile_and_run_contract_env(emitted, errors, flags, &[])
}

fn compile_and_run_contract_env(emitted: PathBuf, errors: Vec<String>, flags: &[&str], env: &[(&str, &str)]) -> Run {
    let compiler = std::env::var("SPINEL").unwrap_or_else(|_| "spinel".into());
    let command = std::iter::once(compiler.as_str()).chain(flags.iter().copied())
        .chain(["contract.rb", "-o", "contract"]).collect::<Vec<_>>().join(" ");
    let compiled = objects::compile(&emitted, &compiler, flags).expect("spawn spinel");
    std::fs::write(emitted.join("compile.stdout"), &compiled.stdout).expect("write compile stdout");
    std::fs::write(emitted.join("compile.stderr"), &compiled.stderr).expect("write compile stderr");
    if !compiled.status.success() {
        return Run::new(command, emitted, errors, compiled);
    }
    // As `run_ruby`'s script, the consumer runs as a test does.
    // Not one spawn: a binary taken from the store was just copied, as `bundle::run_shared`'s is, and another test thread's fork can still hold it open for writing.
    let output = (0..100)
        .find_map(|_| match Command::new(emitted.join("contract")).current_dir(&emitted).env("RAILS_ENV", "test").envs(env.iter().copied()).output() {
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(std::time::Duration::from_millis(20));
                None
            }
            result => Some(result),
        })
        .expect("native consumer stayed busy")
        .expect("run native consumer");
    Run::new(format!("{command} && ./contract"), emitted, errors, output)
}

/// Not beside `compiler` as given: a checkout's `spinel` is a link into `bin/`, where the extractor is.
#[allow(dead_code)]
pub fn rbs_extractor(compiler: &str) -> PathBuf {
    std::fs::canonicalize(compiler).unwrap_or_else(|_| compiler.into()).with_file_name("spinel_rbs_extract")
}

impl Overlay {
    /// Copy the fixture, apply the edits, analyze, and write the Ruby
    /// target. Returns the emitted tree, removed with its scratch when
    /// dropped (see `Run`'s `Drop`), and `check`'s error diagnostics.
    pub fn emit(self, target: BuildTarget) -> (Emitted, Vec<String>) {
        let (dir, errors) = self.emit_tree(target);
        (Emitted(dir), errors)
    }

    /// The Spinel tree with its server built (`spin build blog`), for a
    /// test driven over HTTP (`tests/support/native_http.rs`); one that
    /// combines with other tests' overlays is built once for all of them
    /// (`bundle::build_all`), and this answers a copy of that tree.
    pub fn native_http_tree(self) -> Emitted {
        if let Some(dir) = bundle::collect_dir() {
            bundle::record(&dir, &self, "", &[bundle::HTTP]);
            panic!("spinel bundle collect: recorded, not run");
        }
        let shared = bundle::http_shared(&self).map(Emitted);
        // The case's own errors, not the merged group's, which another case's added method can clear.
        let (tree, errors) = self.emit(BuildTarget::Spinel);
        assert!(errors.is_empty(), "analysis/emission errors:\n{}", errors.join("\n"));
        if let Some(shared) = shared {
            return shared;
        }
        bundle::spin_build(&tree).unwrap_or_else(|log| panic!("`spin build blog` failed in {}\n{log}", tree.display()));
        tree
    }

    pub fn emit_target_neutral(self, target: BuildTarget) -> (Emitted, Vec<String>) {
        let (dir, _app, errors) = self.emit_app_tree_with_lowering(target, false);
        let errors = errors.into_iter().map(|d| format!("{:?}: {}", d.span, d.message)).collect();
        (Emitted(dir), errors)
    }

    /// Emit and retain structured errors plus the source catalogue that
    /// resolves each diagnostic's `FileId`. Tests that make provenance
    /// claims should inspect that mapping rather than grep `Debug` spans.
    pub fn emit_with_app(
        self,
        target: BuildTarget,
    ) -> (Emitted, roundhouse::App, Vec<Diagnostic>) {
        let (dir, app, errors) = self.emit_app_tree(target);
        (Emitted(dir), app, errors)
    }

    fn emit_tree(self, target: BuildTarget) -> (PathBuf, Vec<String>) {
        let (emitted, _app, errors) = self.emit_app_tree(target);
        let errors = errors.into_iter().map(|d| format!("{:?}: {}", d.span, d.message)).collect();
        (emitted, errors)
    }

    // Not a name of this process where binaries are kept between runs: a build through spin names its sources by where
    // they stand (`__FILE__`, raise frames), so only a tree in the same place can take the binary an earlier run kept.
    fn scratch(&self) -> PathBuf {
        use sha2::{Digest, Sha256};
        if std::env::var_os("RH_SPINEL_OBJECTS").is_none() {
            return scratch_dir();
        }
        let mut h = Sha256::new();
        let mut field = |bytes: &[u8]| {
            h.update((bytes.len() as u64).to_le_bytes());
            h.update(bytes);
        };
        // Not an empty app's own scratch base: it is another directory each time, and holds nothing.
        field(if self.scratch_base { &b"<empty>"[..] } else { self.base.as_os_str().as_encoded_bytes() });
        field(&[self.observe_boot as u8, self.rbs as u8]);
        for edit in &self.edits {
            match edit {
                Edit::Write { path, content } => [b"w" as &[u8], path.as_bytes(), content.as_slice()].iter().for_each(|part| field(part)),
                Edit::Replace { path, find, replace } => {
                    [b"r" as &[u8], path.as_bytes(), find.as_bytes(), replace.as_bytes()].iter().for_each(|part| field(part))
                }
                Edit::Remove { path } => [b"d" as &[u8], path.as_bytes()].iter().for_each(|part| field(part)),
            }
        }
        let name: String = h.finalize().iter().take(12).map(|b| format!("{b:02x}")).collect();
        scratch::dir_named("roundhouse-emit-and-run", &name)
    }

    /// What the overlaid app itself answers under Rails (`rails_app.rb`), a JSON line for each `(path, query)`; `None`
    /// where the gems are missing, for the caller to say so.
    pub fn requests_under_rails(self, gems: &[(&str, &str)], setup: &str, requests: &[(&str, &str)]) -> Option<Vec<serde_json::Value>> {
        use std::io::Write;
        let (scratch, source) = self.materialize();
        let gems: serde_json::Map<String, serde_json::Value> = gems.iter().map(|(name, version)| (name.to_string(), (*version).into())).collect();
        let input = serde_json::json!({ "gems": gems, "setup": setup, "requests": requests }).to_string();
        let mut child = ruby()
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/rails_app.rb"))
            .arg(&source)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("run Rails");
        child.stdin.take().unwrap().write_all(input.as_bytes()).expect("the requests");
        let out = child.wait_with_output().expect("wait for Rails");
        let _ = std::fs::remove_dir_all(&scratch);
        if out.status.code() == Some(77) {
            return None;
        }
        let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "the app does not run under Rails:\n{stderr}");
        let answers: Vec<serde_json::Value> = stdout.lines().map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}"))).collect();
        assert_eq!(answers.len(), requests.len(), "{stdout}{stderr}");
        Some(answers)
    }

    /// Copy the fixture and apply the edits: the scratch dir and the app in it.
    fn materialize(self) -> (PathBuf, PathBuf) {
        let scratch = self.scratch();
        let source = scratch.join("app");
        copy_tree(&self.base, &source);
        if self.scratch_base {
            let _ = std::fs::remove_dir_all(&self.base);
        }
        for edit in &self.edits {
            match edit {
                Edit::Write { path, content } => {
                    let full = source.join(path);
                    std::fs::create_dir_all(full.parent().unwrap()).expect("mkdir");
                    std::fs::write(full, content).expect("write overlay file");
                }
                Edit::Replace { path, find, replace } => {
                    let full = source.join(path);
                    let text = std::fs::read_to_string(&full)
                        .unwrap_or_else(|e| panic!("overlay edit: cannot read {path}: {e}"));
                    let (find, replace) = &locked_debug(path, &text, find, replace);
                    let hits = text.matches(find.as_str()).count();
                    assert_eq!(
                        hits, 1,
                        "overlay edit: expected exactly one {find:?} in {path}, found {hits}"
                    );
                    std::fs::write(full, text.replacen(find.as_str(), replace, 1))
                        .expect("write overlay edit");
                }
                Edit::Remove { path } => {
                    std::fs::remove_file(source.join(path))
                        .unwrap_or_else(|e| panic!("overlay remove: cannot remove {path}: {e}"));
                }
            }
        }
        // Not another overlay's patches: a test thread may run an observed overlay before this one.
        roundhouse::observed_shapes::uninstall();
        if self.observe_boot {
            let (app, _) = roundhouse::ingest::prism::scope(|| ingest_app(&source));
            let app = app.expect("ingest the overlaid fixture before observing its boot");
            let gems = roundhouse::observed_shapes::needed(&app);
            assert!(!gems.is_empty(), "no gem the app reaches changes a class held in a variable");
            let dir = source.canonicalize().expect("canonical app dir");
            let key = roundhouse::observed_shapes::key(&dir);
            let (patches, refused) = roundhouse::observed_shapes::observe_app(&dir, &gems, &key);
            assert!(refused.is_empty(), "the observed boot did not answer: {refused:?}");
            roundhouse::observed_shapes::install(patches.expect("the observed boot's patches apply"));
        }

        (scratch, source)
    }

    /// The errors `roundhouse check` reports for the overlaid app: analysis
    /// alone, with no lowering, so a call the lowering would answer still
    /// reads as written.
    pub fn check_errors(self) -> Vec<String> {
        let (scratch, source) = self.materialize();
        let (app, ingest_diags) = roundhouse::ingest::prism::scope(|| ingest_app(&source));
        let mut app = app.expect("ingest the overlaid fixture");
        roundhouse::analyze::Analyzer::new(&app).analyze(&mut app);
        let errors = ingest_diags
            .into_iter()
            .chain(diagnose(&app))
            .filter(|d| d.severity == Severity::Error)
            .map(|d| format!("{:?}: {}", d.span, d.message))
            .collect();
        let _ = std::fs::remove_dir_all(&scratch);
        errors
    }

    /// The warnings ingesting the overlaid app reports.
    pub fn ingest_warnings(self) -> Vec<String> {
        let (scratch, source) = self.materialize();
        let (_app, diags) = roundhouse::ingest::prism::scope(|| ingest_app(&source).expect("ingest the overlaid fixture"));
        let _ = std::fs::remove_dir_all(&scratch);
        diags.into_iter().filter(|d| d.severity == Severity::Warning).map(|d| d.message).collect()
    }

    /// The warnings emitting the overlaid app for `target` reports — the
    /// `target_files` diagnostics an error-only `emit` drops.
    pub fn emit_warnings(self, target: BuildTarget) -> Vec<Diagnostic> {
        let (scratch, source) = self.materialize();
        let (app, _) = roundhouse::ingest::prism::scope(|| ingest_app(&source));
        let mut app = app.expect("ingest the overlaid fixture");
        roundhouse::session::analyze_and_lower_for(&mut app, target);
        let (_files, diags) = roundhouse::emit::diagnostics::scope(|| roundhouse::project::target_files(&app, &source, target));
        let _ = std::fs::remove_dir_all(&scratch);
        diags.into_iter().filter(|d| d.severity == Severity::Warning).collect()
    }

    /// Every diagnostic ingest reports for the overlaid tree, warnings included.
    #[allow(dead_code)]
    pub fn ingest_diagnostics(self) -> Vec<Diagnostic> {
        let (scratch, source) = self.materialize();
        let (app, diags) = roundhouse::ingest::prism::scope(|| ingest_app(&source));
        // A failed ingest also reports no warnings: an absence check on them
        // must not pass for that.
        app.expect("ingest the overlaid fixture");
        let _ = std::fs::remove_dir_all(&scratch);
        diags
    }

    /// Not `emit`, which panics where the target refuses the whole tree.
    #[allow(dead_code)]
    pub fn lowering_errors(self, targets: &[BuildTarget]) -> Vec<Vec<String>> {
        let (scratch, source) = self.materialize();
        let (app, _) = roundhouse::ingest::prism::scope(|| ingest_app(&source));
        let app = app.expect("ingest the overlaid fixture");
        let _ = std::fs::remove_dir_all(&scratch);
        targets
            .iter()
            .map(|&target| {
                let diags = roundhouse::session::analyze_and_lower_for(&mut app.clone(), target);
                diags.into_iter().filter(|d| d.severity == Severity::Error).map(|d| d.message).collect()
            })
            .collect()
    }

    /// The warnings the target-aware lowering reports for `target`
    /// (`session::analyze_and_lower_for`): a construct the target's lowering
    /// doesn't reach, kept a reported gap there.
    pub fn lowering_warnings(self, target: BuildTarget) -> Vec<Diagnostic> {
        let (scratch, source) = self.materialize();
        let (app, _) = roundhouse::ingest::prism::scope(|| ingest_app(&source));
        let mut app = app.expect("ingest the overlaid fixture");
        let diags = roundhouse::session::analyze_and_lower_for(&mut app, target);
        let _ = std::fs::remove_dir_all(&scratch);
        diags.into_iter().filter(|d| d.severity == Severity::Warning).collect()
    }

    /// The analyze warnings the CLI lists for `target` (`--allow-unsupported`):
    /// what `diagnose` reports on the app the target-aware lowering left,
    /// the lowering's own warnings included.
    pub fn analyze_warnings(self, target: BuildTarget) -> Vec<Diagnostic> {
        let (scratch, source) = self.materialize();
        let (app, _) = roundhouse::ingest::prism::scope(|| ingest_app(&source));
        let mut app = app.expect("ingest the overlaid fixture");
        let lower_diags = roundhouse::session::analyze_and_lower_for(&mut app, target);
        let found: Vec<_> = diagnose(&app).into_iter().chain(lower_diags).collect();
        let _ = std::fs::remove_dir_all(&scratch);
        found.into_iter().filter(|d| d.severity == Severity::Warning).collect()
    }

    fn emit_app_tree(self, target: BuildTarget) -> (PathBuf, roundhouse::App, Vec<Diagnostic>) {
        self.emit_app_tree_with_lowering(target, true)
    }

    fn emit_app_tree_with_lowering(self, target: BuildTarget, target_aware: bool) -> (PathBuf, roundhouse::App, Vec<Diagnostic>) {
        let (scratch, source) = self.materialize();
        // As the CLI does: an error ingest reports gates the emit too.
        let (app, ingest_diags) = roundhouse::ingest::prism::scope(|| ingest_app(&source));
        let mut app = app.expect("ingest the overlaid fixture");
        let lower_diags = if target_aware {
            roundhouse::session::analyze_and_lower_for(&mut app, target)
        } else {
            roundhouse::session::analyze_and_lower(&mut app)
        };
        let mut found: Vec<_> = ingest_diags.into_iter().chain(diagnose(&app)).chain(lower_diags).collect();
        roundhouse::analyze::dedup_keyword_refusals(&mut found);
        // As the CLI does: a gem's code the app does not reach is no error of the emitted program.
        roundhouse::source_gem_shake::demote_unreached_gem_errors(&app, &mut found);
        // As the CLI does: what the target's runtime answers is no error of its tree.
        roundhouse::session::drop_runtime_answered(target, &mut found);
        let mut errors: Vec<_> = found.into_iter().filter(|d| d.severity == Severity::Error).collect();

        let emitted = scratch.join("emitted");
        // As the CLI does: a send on an app model the written Ruby defines nothing for is an error.
        let ((files, emit_diags), rendered) = roundhouse::emit::ruby::record_rendered(|| {
            roundhouse::emit::diagnostics::scope(|| roundhouse::project::target_files(&app, &source, target))
        });
        let mut emit_diags = emit_diags;
        if let Ok(files) = &files
            && roundhouse::emit::audit::gates(target)
        {
            let models = app.models.iter().map(|m| m.name.0.as_str()).collect();
            emit_diags.extend(roundhouse::emit::audit::errors(&rendered, files, &models, &app.sources));
        }
        roundhouse::source_gem_shake::demote_unreached_gem_errors(&app, &mut emit_diags);
        errors.extend(emit_diags.into_iter().filter(|d| d.severity == Severity::Error));
        let files = match files {
            Ok(files) => files,
            // A refusal of the whole target (`gems::extension_gem_refusals`)
            // is also reported as error diagnostics, whose messages the
            // refusal joins with newlines: the tree is empty, a run in it
            // fails, and the caller's assertions read `errors`. A refusal
            // no run of diagnostics carries still panics.
            Err(message) if refusal_is_carried_by(&message, &errors) => {
                std::fs::create_dir_all(&emitted).expect("mkdir emitted");
                return (emitted, app, errors);
            }
            Err(message) => panic!("target files: {message:?}"),
        };
        roundhouse::project::write_to_dir(&files, &emitted).expect("write ruby target tree");
        // The verbatim copy of binary assets the CLI writes after the tree.
        roundhouse::project::write_binary_assets(&app.binary_assets, &files, &emitted)
            .expect("write binary assets");
        (emitted, app, errors)
    }
}

/// What one emit-and-run produced.
/// Whether `message` is the messages of a run of consecutive `errors`
/// joined with newlines, as `project::target_files` reports a refusal. A
/// message may hold newlines of its own (a YAML block scalar's reason), so
/// the refusal is not split into lines.
fn refusal_is_carried_by(message: &str, errors: &[Diagnostic]) -> bool {
    let messages: Vec<&str> = errors.iter().map(|d| d.message.as_str()).collect();
    (0..messages.len()).any(|start| (start + 1..=messages.len()).any(|end| messages[start..end].join("\n") == message))
}

#[must_use = "a run is not judged by itself: end it with `.assert_passes()`, or assert on `passed()` or its output"]
pub struct Run {
    command: String,
    pub emitted: PathBuf,
    /// Analysis, lowering and emission error diagnostics for the overlaid app.
    pub errors: Vec<String>,
    /// Exit status 0, and for a script run, its completion line printed.
    /// Private so that no test passes on this half alone: read
    /// [`Run::passed`] (or [`Run::assert_passes`]) for the claim, and
    /// [`Run::program_succeeded`] only beside an assertion on `errors`.
    success: bool,
    /// Whether the exit status was 0, whatever the script reached.
    exited_zero: bool,
    pub stdout: String,
    pub stderr: String,
    /// The last process's exit status, for a failure that printed nothing (a signal).
    pub status: String,
}

fn command_of_status(status: &std::process::ExitStatus) -> &'static str {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if status.signal().is_some() {
            return "killed by a signal";
        }
    }
    if status.success() { "exited 0" } else { "exited non-zero" }
}

impl Run {
    fn new(command: String, emitted: PathBuf, errors: Vec<String>, output: std::process::Output) -> Self {
        Run {
            command,
            emitted,
            errors,
            success: output.status.success(),
            exited_zero: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            status: format!("{} ({})", output.status, command_of_status(&output.status)),
        }
    }

    /// For a script given `to_completion`: take its completion line out of
    /// `stdout` (the last one, as later output can follow it from an
    /// `at_exit`), and count the run a success only if it was there.
    fn expecting_completion(mut self) -> Self {
        let marker = format!("\n{COMPLETED}\n");
        match self.stdout.rfind(&marker) {
            Some(at) => {
                self.stdout.replace_range(at..at + marker.len(), "");
            }
            None => self.success = false,
        }
        self
    }

    /// The whole claim as a value: analysis and emit report no errors AND
    /// the emitted program ran clean. For a test that words its own
    /// failure; [`Run::assert_passes`] says which half failed.
    pub fn passed(&self) -> bool {
        self.errors.is_empty() && self.success
    }

    /// The program's half alone: it exited 0 and, for a script, reached
    /// its last line. A test reading this asserts on `errors` itself (a
    /// refusal it expects, or errors it reports apart); otherwise a false
    /// error in the construct under test goes unseen.
    pub fn program_succeeded(&self) -> bool {
        self.success
    }

    /// A program that runs although `check` reports what it drops: each error names `dropped`, and the
    /// program ran clean. For a test of what runs beside a construct the output does not carry.
    #[allow(dead_code)]
    pub fn assert_runs_reporting(&self, dropped: &str) {
        assert!(!self.errors.is_empty() && self.errors.iter().all(|e| e.contains(dropped)), "expected only `{dropped}`:\n{}", self.errors.join("\n"));
        assert!(self.success, "the emitted program failed: `{}` in {}\n=== stdout ===\n{}\n=== stderr ===\n{}", self.command, self.emitted.display(), self.stdout, self.stderr);
    }

    /// The whole claim: analysis and emit report no errors AND the emitted
    /// program ran clean. Either half alone is not support.
    pub fn assert_passes(&self) {
        assert!(
            self.errors.is_empty(),
            "analysis or emit reports errors, so the construct is not supported yet:\n{}",
            self.errors.join("\n")
        );
        assert!(
            self.success || !self.exited_zero,
            "the emitted program exited 0 without reaching the end of its script (an early `exit` or \
             `return`, or a swallowed raise), so its checks did not all run: `{}` in {} \
             (ROUNDHOUSE_KEEP_EMITTED=1 keeps the tree)\n\
             \n=== stdout ===\n{}\n=== stderr ===\n{}",
            self.command,
            self.emitted.display(),
            self.stdout,
            self.stderr,
        );
        assert!(
            self.success,
            "analysis and emit are clean but the emitted program failed: `{}` in {} \
             (ROUNDHOUSE_KEEP_EMITTED=1 keeps the tree)\n\
             \n=== stdout ===\n{}\n=== stderr ===\n{}",
            self.command,
            self.emitted.display(),
            self.stdout,
            self.stderr,
        );
    }
}

/// A run takes its scratch tree with it, passed or failed, unless
/// `ROUNDHOUSE_KEEP_EMITTED=1` keeps every one (a failure names its tree).
/// Left behind, a full suite fills `/tmp`'s inodes.
impl Drop for Run {
    fn drop(&mut self) {
        remove_scratch(&self.emitted);
    }
}

/// An emitted tree, read as its path; removed like a `Run`'s.
pub struct Emitted(PathBuf);

impl std::ops::Deref for Emitted {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

// So `Command::current_dir(&emitted)` and the other `AsRef<Path>` APIs
// take it as they took the PathBuf it replaced.
impl AsRef<Path> for Emitted {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Emitted {
    fn drop(&mut self) {
        remove_scratch(&self.0);
    }
}

fn remove_scratch(emitted: &Path) {
    if std::env::var_os("ROUNDHOUSE_KEEP_EMITTED").is_none() {
        if let Some(scratch) = emitted.parent() {
            let _ = std::fs::remove_dir_all(scratch);
        }
    }
}

/// `ruby`, with the prerequisite checked once and named on failure.
/// The environment variable a test that runs its modes as child processes sets for them, naming that run: the
/// children of one run share [`native_seen`]'s marks.
pub const NATIVE_RUN: &str = "ROUNDHOUSE_NATIVE_RUN";

/// Run a native build of `dir` once per identical program within one run: whether an identical tree already passed
/// in this run (a mode whose emit is the default's, `ROUNDHOUSE_PARAM_BINDS=1` on Spinel), and the mark to write
/// once `dir` passes. Outside a run, or where no mark can be kept, every tree is built.
#[allow(dead_code)]
pub fn native_seen(dir: &Path) -> (bool, Option<PathBuf>) {
    use std::hash::{Hash, Hasher};
    fn walk(root: &Path, at: &Path, h: &mut std::collections::hash_map::DefaultHasher) {
        let mut entries: Vec<_> = std::fs::read_dir(at).map(|d| d.filter_map(|e| e.ok()).collect()).unwrap_or_default();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let path = e.path();
            if path.is_dir() {
                walk(root, &path, h);
            } else if let Ok(bytes) = std::fs::read(&path) {
                path.strip_prefix(root).unwrap_or(&path).hash(h);
                bytes.hash(h);
            }
        }
    }
    // Not kept across runs: the compiler, SQLite and the rest of the toolchain can change between them, and none of it is in the key.
    let Some(run) = std::env::var_os(NATIVE_RUN) else {
        return (false, None);
    };
    let marks = std::env::temp_dir().join("roundhouse-native-passed").join(run);
    if std::fs::create_dir_all(&marks).is_err() {
        return (false, None);
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    walk(dir, dir, &mut h);
    let mark = marks.join(format!("{:016x}", h.finish()));
    (mark.exists(), Some(mark))
}

pub fn ruby() -> Command {
    static CHECKED: std::sync::Once = std::sync::Once::new();
    CHECKED.call_once(|| {
        // Not once per process alone: nextest gives each of thousands of tests its own.
        let checked = std::env::var_os("NEXTEST_RUN_ID").map(|run| {
            let mut name = std::ffi::OsString::from("roundhouse-ruby-has-sqlite3-");
            name.push(run);
            std::env::temp_dir().join(name)
        });
        if checked.as_ref().is_some_and(|mark| mark.exists()) {
            return;
        }
        let ok = Command::new("ruby")
            .args(["-rsqlite3", "-e", "1"])
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(
            ok,
            "emit-and-run needs `ruby` with the sqlite3 gem on PATH:\n\n    gem install sqlite3\n"
        );
        if let Some(mark) = checked {
            let _ = std::fs::write(mark, "");
        }
    });
    Command::new("ruby")
}

/// What `script` printed and answered in a child of the Ruby at `socket` (`ruby_server.rb`), which starts with the app's
/// libraries loaded. None where it did not begin the script and asks for a Ruby of its own.
pub fn served_ruby(socket: &Path, emitted: &Path, setup: &str, script: &str) -> Option<std::process::Output> {
    #[cfg(unix)]
    {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::process::ExitStatusExt;
        // Not in the emitted tree, whose files a script may list.
        let scratch = scratch_dir();
        let logs = scratch.join("logs");
        std::fs::create_dir_all(&logs).expect("mkdir");
        let (out, err) = (logs.join("out"), logs.join("err"));
        let mut env: std::collections::BTreeMap<String, String> = std::env::vars().filter(|(name, _)| name != "SHELF_SLUG").collect();
        env.insert("BLOG_DB".into(), ":memory:".into());
        env.insert("RAILS_ENV".into(), "test".into());
        let request = serde_json::json!({ "cwd": emitted, "env": env, "setup": setup, "script": script, "out": out, "err": err });
        let mut stream = std::os::unix::net::UnixStream::connect(socket).expect("connect to the Ruby server");
        writeln!(stream, "{request}").expect("send the script");
        let mut answer = String::new();
        BufReader::new(stream).read_line(&mut answer).expect("read the answer");
        let answer = answer.trim();
        assert!(!answer.is_empty(), "the Ruby server went away");
        let output = (answer != "fresh").then(|| std::process::Output {
            status: std::process::ExitStatus::from_raw(answer.parse().expect("a wait status")),
            stdout: std::fs::read(&out).expect("stdout"),
            stderr: std::fs::read(&err).expect("stderr"),
        });
        // Not `remove_scratch`, which removes the parent of what it is given.
        let _ = std::fs::remove_dir_all(&scratch);
        output
    }
    #[cfg(not(unix))]
    {
        let _ = (socket, emitted, setup, script);
        None
    }
}

/// A fresh directory per run: tests in one binary run in parallel.
fn scratch_dir() -> PathBuf {
    scratch::dir("roundhouse-emit-and-run")
}

fn copy_tree(src: &Path, dst: &Path) {
    if src.is_dir() {
        std::fs::create_dir_all(dst).expect("mkdir");
        for entry in std::fs::read_dir(src).expect("readdir") {
            let entry = entry.expect("entry");
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if SKIP.contains(&name.as_ref()) || name.starts_with(".bundle") {
                continue;
            }
            copy_tree(&entry.path(), &dst.join(entry.file_name()));
        }
    } else {
        std::fs::copy(src, dst).expect("copy file");
    }
}

// Not a compile per run: on a pinned Spinel, an emitted tree that did not change compiles to the binary it did before.
pub mod objects {
    use sha2::{Digest, Sha256};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    const OUTPUTS: [&str; 3] = ["contract", "compile.stdout", "compile.stderr"];

    pub fn compile(emitted: &Path, compiler: &str, flags: &[&str]) -> std::io::Result<Output> {
        let test = std::thread::current();
        compile_for(&[test.name().unwrap_or_default()], emitted, compiler, flags)
    }

    pub fn compile_for(tests: &[&str], emitted: &Path, compiler: &str, flags: &[&str]) -> std::io::Result<Output> {
        let store = std::env::var_os("RH_SPINEL_OBJECTS").filter(|dir| !dir.is_empty()).map(PathBuf::from);
        let toolchain = std::env::var("RH_SPINEL_OBJECTS_KEY").unwrap_or_default();
        // Not a store without the toolchain's name: the tree alone would answer for any compiler.
        assert!(store.is_none() || !toolchain.trim().is_empty(), "RH_SPINEL_OBJECTS needs RH_SPINEL_OBJECTS_KEY, what the build depends on outside the tree");
        let (output, reused) = compile_or_reuse(store.as_deref(), &toolchain, emitted, compiler, flags)?;
        if reused {
            note_reused(tests);
        }
        Ok(output)
    }

    // Not left to the seconds alone: a reused build's are near zero, and the lane plans the next compile from them (`merge_timings`).
    fn note_reused(tests: &[&str]) {
        use std::io::Write;
        let Some(mut path) = std::env::var_os("CI_SPINEL_TIMINGS_OUT").filter(|out| !out.is_empty()) else { return };
        path.push(".reused");
        let lines: String = tests.iter().map(|test| format!("{test}\n")).collect();
        let _ = Path::new(&path).parent().map_or(Ok(()), std::fs::create_dir_all);
        // Not a line at a time: tests in other processes append to the file too.
        let _ = std::fs::OpenOptions::new().create(true).append(true).open(&path).and_then(|mut f| f.write_all(lines.as_bytes()));
    }

    pub fn compile_in(store: Option<&Path>, toolchain: &str, emitted: &Path, compiler: &str, flags: &[&str]) -> std::io::Result<Output> {
        compile_or_reuse(store, toolchain, emitted, compiler, flags).map(|(output, _)| output)
    }

    fn compile_or_reuse(store: Option<&Path>, toolchain: &str, emitted: &Path, compiler: &str, flags: &[&str]) -> std::io::Result<(Output, bool)> {
        let run = || Command::new(compiler).args(flags).args(["contract.rb", "-o", "contract"]).current_dir(emitted).output();
        let Some(store) = store else { return run().map(|output| (output, false)) };
        let (key, listing) = key_and_listing(toolchain, emitted, compiler, flags)?;
        let entry = store.join(&key);
        mark(store, "used", &key);
        if let Some(output) = restore(&entry, emitted) {
            eprintln!("spinel objects: reused {key}");
            return Ok((output, true));
        }
        let output = run()?;
        // Not a failed compile: a compiler the runner killed for memory exits as a refusal does, and would be kept as one.
        if output.status.success() && save(store, &entry, emitted, &output, &listing).is_ok() {
            mark(store, "new", &key);
        }
        Ok((output, false))
    }

    pub fn key(toolchain: &str, emitted: &Path, compiler: &str, flags: &[&str]) -> std::io::Result<String> {
        key_and_listing(toolchain, emitted, compiler, flags).map(|(key, _)| key)
    }

    fn hex(digest: &[u8]) -> String {
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn field(h: &mut Sha256, bytes: &[u8]) {
        // Not the bytes alone: without its length a field's end could move into the next one.
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    }

    fn file(h: &mut Sha256, listing: &mut String, name: &str, path: &Path) -> std::io::Result<()> {
        let bytes = std::fs::read(path)?;
        field(h, name.as_bytes());
        field(h, &bytes);
        listing.push_str(&format!("{}  {name}\n", hex(&Sha256::digest(&bytes))));
        Ok(())
    }

    fn walk(root: &Path, at: &Path, keep: &dyn Fn(&Path) -> bool, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
        let mut entries = std::fs::read_dir(at)?.collect::<Result<Vec<_>, _>>()?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            if at == root && OUTPUTS.iter().any(|name| entry.file_name() == *name) {
                continue;
            }
            if path.is_dir() {
                walk(root, &path, keep, out)?;
            } else if keep(&path) {
                out.push(path);
            }
        }
        Ok(())
    }

    fn load_graph(emitted: &Path, compiler: &str, flags: &[&str]) -> Option<(String, Vec<(String, PathBuf)>)> {
        let output = Command::new(compiler).args(flags).args(["--dump-load-graph", "contract.rb"]).current_dir(emitted).output().ok()?;
        if !output.status.success() {
            return None;
        }
        let root = std::fs::canonicalize(emitted).ok()?;
        let mut files = Vec::new();
        let mut graph = String::new();
        for line in String::from_utf8(output.stdout).ok()?.lines() {
            let mut words = line.splitn(3, ' ');
            if let (Some("file"), Some(index), Some(path)) = (words.next(), words.next(), words.next()) {
                let path = PathBuf::from(path);
                // Not the path as printed: the tree's own place differs with every run, and a compiler file's does not.
                let name = match std::fs::canonicalize(&path).ok().and_then(|p| p.strip_prefix(&root).ok().map(Path::to_path_buf)) {
                    Some(inside) => inside.to_string_lossy().into_owned(),
                    None => path.to_string_lossy().into_owned(),
                };
                graph.push_str(&format!("file {index} {name}\n"));
                files.push((name, path));
            } else {
                graph.push_str(line);
                graph.push('\n');
            }
        }
        // Not an empty graph as an answer: a compiler that prints none would name every tree alike.
        (!files.is_empty()).then_some((graph, files))
    }

    // Not the key alone: when a tree that should not have changed compiles again, the listing kept beside each binary says which file did.
    fn key_and_listing(toolchain: &str, emitted: &Path, compiler: &str, flags: &[&str]) -> std::io::Result<(String, String)> {
        let mut h = Sha256::new();
        let mut listing = format!("toolchain  {toolchain}\nflags  {}\n", flags.join(" "));
        field(&mut h, toolchain.as_bytes());
        field(&mut h, &(flags.len() as u64).to_le_bytes());
        for flag in flags {
            field(&mut h, flag.as_bytes());
        }
        // Not the files alone: the compiler reads its switches (SPINEL_CLS_FLOW, SPINEL_STRICT_REQUIRE, ...) and cc its flags from the environment.
        // Not the slots' own: where the wrapper keeps its locks and how many it has change no binary.
        let mut switches: Vec<(String, String)> = std::env::vars()
            .filter(|(name, _)| {
                (name.starts_with("SPINEL_") || name.starts_with("SP_") || ["CC", "CFLAGS", "CPPFLAGS", "LDFLAGS"].contains(&name.as_str()))
                    && !["SPINEL_SLOTS", "SPINEL_SLOTS_DIR", "SPINEL_SLOTS_REAL"].contains(&name.as_str())
            })
            .collect();
        switches.sort();
        for (name, value) in &switches {
            field(&mut h, name.as_bytes());
            field(&mut h, value.as_bytes());
            // Not the value: the listing is uploaded and kept, and a switch could one day hold what should not be.
            listing.push_str(&format!("{}  env {name}\n", hex(&Sha256::digest(value.as_bytes()))));
        }
        // Not every file of the tree: test/test_helper.rb is in each one and in no contract, and a change to it compiled all of them again.
        match load_graph(emitted, compiler, flags) {
            Some((graph, files)) => {
                listing.push_str("inputs  the load graph\n");
                field(&mut h, b"graph");
                // Not the files alone: a require that names no file yet reads another program once the file is there.
                field(&mut h, graph.as_bytes());
                for (name, path) in &files {
                    file(&mut h, &mut listing, name, path)?;
                }
                // Not the loaded files' sidecars alone: --rbs reads the directory, and which signatures it takes is the compiler's to say.
                // Not the caller's flags alone: the slots wrapper adds its own (SPINEL_SLOTS_FLAGS) to every compile.
                let wrapped = std::env::var("SPINEL_SLOTS_FLAGS").unwrap_or_default();
                if flags.contains(&"--rbs") || wrapped.split_whitespace().any(|flag| flag == "--rbs") {
                    let mut signatures = Vec::new();
                    walk(emitted, emitted, &|path| path.extension().is_some_and(|e| e == "rbs"), &mut signatures)?;
                    for path in signatures {
                        file(&mut h, &mut listing, &path.strip_prefix(emitted).unwrap_or(&path).to_string_lossy(), &path)?;
                    }
                }
            }
            None => {
                listing.push_str("inputs  the whole tree\n");
                field(&mut h, b"tree");
                let mut all = Vec::new();
                walk(emitted, emitted, &|_| true, &mut all)?;
                for path in all {
                    file(&mut h, &mut listing, &path.strip_prefix(emitted).unwrap_or(&path).to_string_lossy(), &path)?;
                }
            }
        }
        Ok((hex(&h.finalize()), listing))
    }

    // Not on a host without Unix modes and exit statuses: there every compile runs, as without a store.
    #[cfg(not(unix))]
    fn restore(_entry: &Path, _emitted: &Path) -> Option<Output> {
        None
    }

    #[cfg(unix)]
    fn restore(entry: &Path, emitted: &Path) -> Option<Output> {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::process::ExitStatusExt;
        let stdout = std::fs::read(entry.join("compile.stdout")).ok()?;
        let stderr = std::fs::read(entry.join("compile.stderr")).ok()?;
        let binary = emitted.join("contract");
        std::fs::copy(entry.join("contract"), &binary).ok()?;
        // Not the kept file's mode: the shards' binaries reach the store through an artifact, whose upload drops the executable bit.
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).ok()?;
        Some(Output { status: std::process::ExitStatus::from_raw(0), stdout, stderr })
    }

    fn save(store: &Path, entry: &Path, emitted: &Path, output: &Output, listing: &str) -> std::io::Result<()> {
        // Not written in place: another test compiling the same tree would read a binary half copied.
        let partial = store.join(format!(".partial-{}-{}", std::process::id(), entry.file_name().unwrap_or_default().to_string_lossy()));
        std::fs::create_dir_all(&partial)?;
        let written = std::fs::copy(emitted.join("contract"), partial.join("contract"))
            .and_then(|_| std::fs::write(partial.join("compile.stdout"), &output.stdout))
            .and_then(|_| std::fs::write(partial.join("compile.stderr"), &output.stderr))
            .and_then(|_| std::fs::write(partial.join("listing.txt"), listing))
            .and_then(|_| std::fs::rename(&partial, entry));
        if written.is_err() {
            let _ = std::fs::remove_dir_all(&partial);
        }
        // Not an error when the entry is there: the other test's binary is this tree's too.
        if entry.join("contract").is_file() { Ok(()) } else { written }
    }

    fn mark(store: &Path, what: &str, key: &str) {
        let dir = store.join(format!(".{what}"));
        let _ = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(dir.join(key), ""));
    }
}

// Not a compile per contract: the shared runtime's analysis was most of the spinel-toolchain lane.
pub mod bundle {
    use super::{copy_tree, remove_scratch, scratch_dir, BuildTarget, Edit, Overlay, Run};
    use std::collections::BTreeMap;
    use std::hash::{Hash, Hasher};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    // Not 16: a larger group has more cases that change what another runs, and each one taken out compiles alone; a CI run's CPU time did not fall.
    const GROUP: usize = 8;

    /// The flag a case recorded by `Overlay::native_http_tree` carries: a
    /// server built with `spin build`, not a contract compiled by spinel.
    pub const HTTP: &str = "<native-http>";

    pub fn spin_build(tree: &Path) -> Result<(), String> {
        let output = Command::new("spin").args(["build", "blog"]).current_dir(tree).output().map_err(|e| format!("spawn spin: {e}"))?;
        if output.status.success() && tree.join("build/bin/blog").is_file() {
            return Ok(());
        }
        Err(format!(
            "=== stdout ===\n{}\n=== stderr ===\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
            output.status
        ))
    }

    // Not the group's tree itself: each test writes its database and its log into the tree, and tests run in parallel.
    pub const SPIN_TEST: &str = "<spin-test>";

    // Not run again here: a group that passed holds its output, and one that failed never reached the manifest.
    pub fn spin_test_shared(overlay: &Overlay, test_path: &str) -> Option<Run> {
        let dir = PathBuf::from(std::env::var_os("RH_SPINEL_BUNDLE")?);
        let (group, _) = shared_case(&dir, &key(overlay, test_path, &[SPIN_TEST])?)?;
        let stdout = std::fs::read(dir.join(&group).join("spin-test.out")).ok()?;
        let emitted = scratch_dir().join("emitted");
        std::fs::create_dir_all(&emitted).ok()?;
        let output = std::process::Output { status: success_status(), stdout, stderr: Vec::new() };
        Some(Run::new(format!("spinel bundle {group} && spin test (shared)"), emitted, Vec::new(), output))
    }

    fn success_status() -> std::process::ExitStatus {
        Command::new("true").status().expect("spawn true")
    }

    // Not the path as written: Spinel may write `test/<dir>/x_test.rb` as `test/x_test.rb`.
    fn emitted_test_path(tree: &Path, test_path: &str) -> Option<PathBuf> {
        let flat = Path::new("test").join(Path::new(test_path).file_name()?);
        [PathBuf::from(test_path), flat].into_iter().find(|p| tree.join(p).is_file())
    }

    // Not one `spin test` per case: it compiles each file as a program of its own, so the group's are required from one.
    fn build_spin_test(cases: &[&Case]) -> Built {
        let emitted = match emit(cases) {
            Built::Tree(tree) => tree,
            other => return other,
        };
        let finish = |tree: &Path, ok: bool| {
            if !ok {
                remove_scratch(tree);
            }
            ok
        };
        let (mut requires, mut expected) = (String::new(), Vec::new());
        for case in cases {
            let Some(path) = emitted_test_path(&emitted, &case.script) else {
                finish(&emitted, false);
                return Built::Failed;
            };
            let rel = path.strip_prefix("test").unwrap_or(&path).with_extension("");
            requires.push_str(&format!("require_relative \"{}\"\n", rel.display()));
            let snapshot = emitted.join(format!("{}.expected", path.display()));
            match std::fs::read(&snapshot) {
                Ok(bytes) => expected.extend(bytes),
                Err(_) => {
                    finish(&emitted, false);
                    return Built::Failed;
                }
            }
        }
        let bundle = "test/rh_bundle_test.rb";
        if std::fs::write(emitted.join(bundle), requires).is_err()
            || std::fs::write(emitted.join(format!("{bundle}.expected")), expected).is_err()
        {
            finish(&emitted, false);
            return Built::Failed;
        }
        let Ok(output) = Command::new("spin").args(["test", bundle]).current_dir(&emitted).output() else {
            finish(&emitted, false);
            return Built::Failed;
        };
        let _ = std::fs::write(emitted.join("spin-test.out"), &output.stdout);
        let _ = std::fs::write(emitted.join("spin-test.err"), &output.stderr);
        if !finish(&emitted, output.status.success()) {
            return Built::Refused(format!("{}\n{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr), output.status));
        }
        Built::Tree(emitted)
    }

    pub fn http_shared(overlay: &Overlay) -> Option<PathBuf> {
        let dir = PathBuf::from(std::env::var_os("RH_SPINEL_BUNDLE")?);
        let (group, _) = shared_case(&dir, &key(overlay, "", &[HTTP])?)?;
        let emitted = scratch_dir().join("emitted");
        copy_tree(&dir.join(&group), &emitted);
        Some(emitted)
    }

    /// Every case's edits in one list when they compose on the base: a
    /// file written alike by each case that writes it, and replacements
    /// that each still find their text exactly once, in order, with the
    /// others applied (routes added after one `draw do` line). None when
    /// two cases disagree about a file.
    fn merged_edits(cases: &[&Case]) -> Option<Vec<Edit>> {
        let empty = cases[0].base.as_os_str() == EMPTY;
        let mut files: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut written: BTreeMap<&str, (usize, Vec<u8>)> = BTreeMap::new();
        let mut removed: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
        let mut seen: std::collections::BTreeSet<(&str, &str, &str)> = std::collections::BTreeSet::new();
        let mut added: BTreeMap<(String, String), String> = BTreeMap::new();
        let mut writers: BTreeMap<&str, std::collections::BTreeSet<usize>> = BTreeMap::new();
        let mut out = Vec::new();
        for (nth, case) in cases.iter().enumerate() {
            for edit in &case.edits {
                match edit {
                    Edit::Write { path, content } => {
                        if removed.contains(path.as_str()) || files.contains_key(path.as_str()) {
                            return None;
                        }
                        writers.entry(path.as_str()).or_default().insert(nth);
                        match written.get_mut(path.as_str()) {
                            Some((_, before)) if *before == *content => continue,
                            Some((at, before)) => {
                                let merged = merged_listing(path, before, content)?;
                                out[*at] = Edit::Write { path: path.clone(), content: merged.clone() };
                                *before = merged;
                            }
                            None => {
                                written.insert(path.as_str(), (out.len(), content.clone()));
                                out.push(clone_edit(edit));
                            }
                        }
                    }
                    Edit::Replace { path, find, replace } => {
                        if empty || written.contains_key(path.as_str()) || removed.contains(path.as_str()) {
                            return None;
                        }
                        // Once: two cases may make the same edit to one of the app's files.
                        if seen.contains(&(path.as_str(), find.as_str(), replace.as_str())) {
                            continue;
                        }
                        seen.insert((path.as_str(), find.as_str(), replace.as_str()));
                        // Not two bodies for one method: the later def replaces the earlier, and a case whose own body fails would pass on the other's.
                        for (name, body) in added_methods(find, replace) {
                            match added.get(&(path.clone(), name.clone())) {
                                Some(before) if *before != body => return None,
                                Some(_) => {}
                                None => {
                                    added.insert((path.clone(), name), body);
                                }
                            }
                        }
                        let text = files
                            .entry(path.clone())
                            .or_insert_with(|| std::fs::read_to_string(case.base.join(path)).ok())
                            .as_mut()?;
                        if text.matches(find.as_str()).count() != 1 {
                            return None;
                        }
                        *text = text.replacen(find.as_str(), replace, 1);
                        out.push(clone_edit(edit));
                    }
                    Edit::Remove { path } => {
                        if written.contains_key(path.as_str()) || files.contains_key(path.as_str()) {
                            return None;
                        }
                        if removed.insert(path.as_str()) {
                            out.push(clone_edit(edit));
                        }
                    }
                }
            }
        }
        // Not beside a case that leaves the app's own file as it is: one case's `ApplicationController < ActionController::API`
        // became every case's, and a request the app refuses without a token went through in the shared server.
        for (path, (_, content)) in &written {
            if writers[path].len() == cases.len() || empty {
                continue;
            }
            if std::fs::read(cases[0].base.join(path)).is_ok_and(|base| base != *content) {
                return None;
            }
        }
        Some(out)
    }

    // Not refused as two writes of one file: each empty-app case writes its whole schema and routes, which sit side by side.
    pub fn merged_listing(path: &str, before: &[u8], content: &[u8]) -> Option<Vec<u8>> {
        if path != "db/schema.rb" && path != ROUTES {
            return None;
        }
        let (head, mut merged) = listing(std::str::from_utf8(before).ok()?)?;
        let (other_head, added) = listing(std::str::from_utf8(content).ok()?)?;
        let head = common_head(head, other_head)?;
        for statement in added {
            let name = listing_name(&statement);
            match merged.iter().find(|s| listing_name(s) == name) {
                Some(s) if *s == statement => {}
                Some(_) => return None,
                None => merged.push(statement),
            }
        }
        let mut text = format!("{head}\n");
        for statement in &merged {
            text.push_str(statement);
        }
        text.push_str("end\n");
        Some(text.into_bytes())
    }

    /// The first line two listings can share. Not one for two versions: a schema's version is part of what it declares.
    /// A schema that names none declares nothing by it, and `Schema[8.1]` is the release its bare form means.
    fn common_head<'a>(one: &'a str, other: &'a str) -> Option<&'a str> {
        fn version(head: &str) -> Option<&str> {
            let rest = head.strip_prefix("ActiveRecord::Schema")?;
            rest.strip_prefix("[8.1]").unwrap_or(rest).strip_prefix(".define")?.strip_suffix(" do")
        }
        match (one == other, version(one), version(other)) {
            (true, ..) => Some(one),
            (_, Some(""), Some(_)) => Some(other),
            (_, Some(_), Some("")) => Some(one),
            (_, Some(a), Some(b)) if a == b => Some(one),
            _ => None,
        }
    }

    fn listing(text: &str) -> Option<(&str, Vec<String>)> {
        let (head, rest) = text.split_once('\n')?;
        if !head.ends_with(" do") || head.starts_with(' ') {
            return None;
        }
        let rest = rest.trim_end_matches('\n');
        let body = if rest == "end" { "" } else { rest.strip_suffix("\nend")? };
        let mut statements: Vec<String> = Vec::new();
        for line in body.lines() {
            let top = line.starts_with("  ") && !line.starts_with("   ") && line.trim() != "end";
            match statements.last_mut() {
                Some(last) if !top => {
                    last.push_str(line);
                    last.push('\n');
                }
                _ => statements.push(format!("{line}\n")),
            }
        }
        Some((head, statements))
    }

    fn listing_name(statement: &str) -> String {
        let first = statement.trim_start();
        let mut words = first.splitn(3, |c: char| c.is_whitespace() || c == '(');
        let verb = words.next().unwrap_or("");
        match verb {
            "create_table" | "get" | "post" | "put" | "patch" | "delete" | "match" | "resources" | "resource" | "namespace" | "scope" => {
                // Not the spelling: `:widgets`, `"widgets"` and `'widgets'` name one table.
                let name = words.next().unwrap_or("").trim_end_matches(',').trim_start_matches(':');
                format!("{verb} {}", name.trim_matches(|c| c == '"' || c == '\''))
            }
            "root" => "root".to_string(),
            _ => first.to_string(),
        }
    }

    fn build_http(cases: &[&Case]) -> Built {
        let emitted = match emit(cases) {
            Built::Tree(tree) => tree,
            other => return other,
        };
        if let Err(why) = spin_build(&emitted) {
            remove_scratch(&emitted);
            return Built::Refused(why);
        }
        Built::Tree(emitted)
    }

    pub fn collect_dir() -> Option<PathBuf> {
        std::env::var_os("RH_SPINEL_BUNDLE_COLLECT").map(PathBuf::from)
    }

    pub fn collecting() -> bool {
        collect_dir().is_some()
    }

    // Not the scratch path itself: an `empty_app` base is a fresh empty dir each time.
    fn base_tag(overlay: &Overlay) -> Option<String> {
        if !overlay.scratch_base {
            return Some(overlay.base.display().to_string());
        }
        let empty = std::fs::read_dir(&overlay.base).ok()?.next().is_none();
        empty.then(|| EMPTY.to_string())
    }

    const EMPTY: &str = "<empty>";

    fn key(overlay: &Overlay, script: &str, flags: &[&str]) -> Option<String> {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        base_tag(overlay)?.hash(&mut h);
        for edit in &overlay.edits {
            match edit {
                Edit::Write { path, content } => {
                    std::str::from_utf8(content).ok()?;
                    ("w", path, content).hash(&mut h);
                }
                Edit::Replace { path, find, replace } => ("r", path, find, replace).hash(&mut h),
                Edit::Remove { path } => ("d", path).hash(&mut h),
            }
        }
        flags.hash(&mut h);
        script.hash(&mut h);
        Some(format!("{:016x}", h.finish()))
    }

    pub fn record(dir: &Path, overlay: &Overlay, script: &str, flags: &[&str]) {
        let Some(key) = key(overlay, script, flags) else { return };
        let edits: Vec<serde_json::Value> = overlay
            .edits
            .iter()
            .map(|e| match e {
                Edit::Write { path, content } => serde_json::json!({"write": path, "content": String::from_utf8_lossy(content)}),
                Edit::Replace { path, find, replace } => serde_json::json!({"replace": path, "find": find, "with": replace}),
                Edit::Remove { path } => serde_json::json!({"remove": path}),
            })
            .collect();
        let test = std::thread::current().name().map(String::from);
        // The test's name, so the bundle's compile seconds can be charged to it (#1781).
        let case = serde_json::json!({
            "key": key,
            "test": test,
            "base": base_tag(overlay),
            "flags": flags,
            "script": script,
            "edits": edits,
        });
        std::fs::create_dir_all(dir).expect("bundle collect dir");
        // Not the key alone: two tests of one app and script overwrote each other, and the one lost compiled the app again alone.
        let mut h = std::collections::hash_map::DefaultHasher::new();
        test.hash(&mut h);
        std::fs::write(dir.join(format!("{key}-{:016x}.json", h.finish())), case.to_string()).expect("write bundle case");
    }

    // Not read once per process: the suite starts while the bundle still builds, so a case's file appears later.
    pub fn shared_case(dir: &Path, key: &str) -> Option<(String, usize)> {
        let pending: Vec<String> = serde_json::from_str(&std::fs::read_to_string(dir.join("pending.json")).ok()?).ok()?;
        if !pending.iter().any(|k| k == key) {
            return None;
        }
        let done = dir.join("done").join(format!("{key}.json"));
        loop {
            // Not left on `finished` alone: the build may finish between this read and that check.
            let finished = dir.join("finished").exists();
            if let Ok(text) = std::fs::read_to_string(&done) {
                return serde_json::from_str::<Option<(String, usize)>>(&text).ok()?;
            }
            if finished {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }

    // Not the group's tree itself: a contract may write into its tree, and tests run in parallel.
    pub fn run_shared(overlay: &Overlay, script: &str, flags: &[&str], env: &[(&str, &str)]) -> Option<Run> {
        let dir = PathBuf::from(std::env::var_os("RH_SPINEL_BUNDLE")?);
        let (group, case) = shared_case(&dir, &key(overlay, script, flags)?)?;
        let emitted = scratch_dir().join("emitted");
        copy_tree(&dir.join(&group), &emitted);
        // Not one spawn: another test thread's fork can still hold the copied binary open for writing, and Linux refuses to run it then.
        let output = (0..100)
            .find_map(|_| match Command::new(emitted.join("contract")).arg(case.to_string()).current_dir(&emitted).env("RAILS_ENV", "test").envs(env.iter().copied()).output() {
                Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    None
                }
                result => Some(result),
            })
            .expect("bundled native consumer stayed busy")
            .expect("run bundled native consumer");
        // The recorded script already ends in the completion line (`run_spinel_with_flags`).
        Some(Run::new(format!("spinel bundle {group} && ./contract {case}"), emitted, Vec::new(), output).expecting_completion())
    }

    struct Case {
        key: String,
        /// Every test that compiles this app with this script.
        tests: Vec<String>,
        base: PathBuf,
        flags: Vec<String>,
        script: String,
        edits: Vec<Edit>,
    }

    fn read_case(path: &Path) -> Option<Case> {
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
        let edits = v["edits"]
            .as_array()?
            .iter()
            .map(|e| {
                if let Some(p) = e["write"].as_str() {
                    Some(Edit::Write { path: p.into(), content: e["content"].as_str()?.as_bytes().to_vec() })
                } else if let Some(p) = e["replace"].as_str() {
                    Some(Edit::Replace { path: p.into(), find: e["find"].as_str()?.into(), replace: e["with"].as_str()?.into() })
                } else {
                    Some(Edit::Remove { path: e["remove"].as_str()?.into() })
                }
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Case {
            key: v["key"].as_str()?.into(),
            tests: v["test"].as_str().map(String::from).into_iter().collect(),
            base: PathBuf::from(v["base"].as_str()?),
            flags: v["flags"].as_array()?.iter().filter_map(|f| f.as_str().map(String::from)).collect(),
            script: v["script"].as_str()?.into(),
            edits: folded(edits),
        })
    }

    // Not left as an edit of the case's own file: `merged_edits` composes edits of the app's files only, so each such case compiled alone.
    fn folded(edits: Vec<Edit>) -> Vec<Edit> {
        let mut out: Vec<Edit> = Vec::new();
        for edit in edits {
            let (Edit::Write { path, .. } | Edit::Replace { path, .. } | Edit::Remove { path }) = &edit;
            // Not the last write alone: a removal or an edit of the app's own file may stand between.
            let own = out
                .iter_mut()
                .rev()
                .find(|e| matches!(e, Edit::Write { path: p, .. } | Edit::Replace { path: p, .. } | Edit::Remove { path: p } if p == path))
                .and_then(|e| if let Edit::Write { content, .. } = e { Some(content) } else { None });
            match (&edit, own) {
                (Edit::Write { content, .. }, Some(own)) => *own = content.clone(),
                (Edit::Replace { find, replace, .. }, Some(own)) => match std::str::from_utf8(own) {
                    Ok(text) if text.matches(find.as_str()).count() == 1 => *own = text.replacen(find.as_str(), replace, 1).into_bytes(),
                    _ => out.push(edit),
                },
                _ => out.push(edit),
            }
        }
        out
    }

    enum Built {
        Tree(PathBuf),
        EmitErrors,
        /// Emitted, then refused by the compiler or by its own tests, with what they printed.
        Refused(String),
        Failed,
    }

    fn case_overlay(cases: &[&Case]) -> Option<Overlay> {
        // Not merged blindly: two cases writing one path differently would leave only the last (`merged_edits`).
        let edits = merged_edits(cases)?;
        let empty = cases[0].base.as_os_str() == EMPTY;
        Some(Overlay { base: if empty { scratch_dir() } else { cases[0].base.clone() }, scratch_base: empty, edits, observe_boot: false, rbs: true, apart: false })
    }

    /// The lines of a refusal that say what was refused.
    pub fn refusal_lines(output: &str) -> Vec<&str> {
        // Not the whole output: its warnings run to hundreds of lines, and a `spin test` lists every test that passed.
        output
            .lines()
            // Not "error" alone: Spinel refuses a program as `spinel: app/models/a.rb:7: unsupported call`, and the case that wrote the file went unnamed.
            .filter(|l| !l.contains("warning:") && (l.contains("error") || (l.starts_with("FAIL ") && l.contains('#')) || (l.starts_with("spinel: ") && l.contains(".rb:"))))
            .collect()
    }

    /// The end of what a refused build printed, its warnings aside, on one line.
    pub fn last_lines(output: &str) -> String {
        let lines: Vec<&str> = output.lines().map(str::trim).filter(|l| !l.is_empty() && !l.contains("warning:")).collect();
        // Not the joined text cut at its end: that is where the status stands.
        lines[lines.len().saturating_sub(3)..].iter().map(|l| l.chars().take(160).collect::<String>()).collect::<Vec<_>>().join(" | ")
    }

    /// Whether a refusal names a file the case writes or the test it runs.
    pub fn refusal_names(lines: &[&str], paths: &[&str], script: &str) -> bool {
        let test = Path::new(script).file_stem().filter(|_| script.ends_with("_test.rb")).map(|stem| {
            let class: String = stem.to_string_lossy().split('_').filter(|w| w.is_ascii() && !w.is_empty()).map(|w| w[..1].to_uppercase() + &w[1..]).collect();
            format!("FAIL {class}#")
        });
        lines.iter().any(|l| paths.iter().any(|p| l.contains(p)) || test.as_ref().is_some_and(|t| l.starts_with(t.as_str())))
    }

    /// The program of a build that `scripts` share, each run by its number.
    pub fn contract(scripts: &[&str]) -> String {
        std::iter::once("require_relative \"boot\"\n".to_string()).chain(pieces(scripts).into_iter().map(|(text, _)| text)).collect()
    }

    /// What follows the `require` in `contract`, each piece with the scripts it is of.
    fn pieces(scripts: &[&str]) -> Vec<(String, Vec<usize>)> {
        let mut defs: Vec<(String, Vec<usize>)> = Vec::new();
        let mut entries = Vec::new();
        for (i, script) in scripts.iter().enumerate() {
            let (own, rest) = top_level_defs(script).unwrap_or_else(|| (Vec::new(), script.to_string()));
            for (_, text) in own {
                match defs.iter_mut().find(|(shared, _)| *shared == text) {
                    Some((_, of)) => of.push(i),
                    None => defs.push((text, vec![i])),
                }
            }
            entries.push((case_entry(i, &rest), vec![i]));
        }
        defs.extend(entries);
        defs
    }

    /// The defs `script` writes at its top level, by name, and the script without them. None where it has none, or where
    /// one read before the script runs would answer otherwise.
    // Not left under the case's `if ARGV[0]`: Spinel refuses any `respond_to?` of a name only the run knows beside a def it takes as conditional.
    pub fn top_level_defs(script: &str) -> Option<(Vec<(String, String)>, String)> {
        let parsed = ruby_prism::parse(script.as_bytes());
        let program = parsed.node().as_program_node().filter(|_| parsed.errors().count() == 0)?;
        let (mut defs, mut rest, mut at): (Vec<(String, String)>, String, usize) = (Vec::new(), String::new(), 0);
        for statement in program.statements().body().iter() {
            let bare = statement.as_call_node().filter(|call| call.receiver().is_none());
            if bare.is_some_and(|call| matches!(call.name().as_slice(), b"public" | b"private" | b"protected")) {
                return None;
            }
            let Some(def) = statement.as_def_node().filter(|def| def.receiver().is_none()) else { continue };
            let (start, end) = (def.location().start() as usize, def.location().end() as usize);
            let name = String::from_utf8_lossy(def.name().as_slice()).into_owned();
            let line = script[..start].rfind('\n').map_or(0, |n| n + 1);
            let next = script[end..].find('\n').map_or(script.len(), |n| end + n + 1);
            let alone = script[line..start].trim().is_empty() && script[end..next].trim().is_empty();
            // Not one the script names before it: `defined?(helper)` above the def answers nil.
            if !alone || !name.starts_with(|c: char| c.is_alphabetic() || c == '_') || names(&script[..start], &name) {
                return None;
            }
            defs.push((name, format!("{}\n", &script[line..end])));
            rest.push_str(&script[at..line]);
            at = next;
        }
        rest.push_str(&script[at..]);
        // Not where a def ends before its text does: `def text = <<~T` has its heredoc below it.
        let whole = |ruby: &str| ruby_prism::parse(ruby.as_bytes()).errors().count() == 0;
        (!defs.is_empty() && whole(&rest) && defs.iter().all(|(_, text)| whole(text))).then_some((defs, rest))
    }

    fn names(text: &str, name: &str) -> bool {
        text.split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '?' | '!'))).any(|word| word.trim_end_matches(['?', '!']) == name.trim_end_matches(['?', '!']))
    }

    /// Whether `contract` can hold all of `scripts`: a def one of them writes at its top level is there for the others too.
    pub fn defs_agree(scripts: &[&str]) -> bool {
        let own: Vec<Vec<(String, String)>> = scripts.iter().map(|script| top_level_defs(script).map_or_else(Vec::new, |(defs, _)| defs)).collect();
        // Not only where both write it: a script that asks for the name, or whose def of it stays in place, would find this one.
        own.iter().enumerate().all(|(i, defs)| {
            defs.iter().all(|def| scripts.iter().enumerate().all(|(j, script)| i == j || own[j].contains(def) || !names(script, &def.0)))
        })
    }

    /// Which of `scripts` a refusal of their `contract` points into, as `contract.rb:36:` does.
    pub fn scripts_refused(lines: &[&str], scripts: &[&str]) -> Vec<usize> {
        let at: Vec<usize> = lines
            .iter()
            .filter_map(|l| {
                let (before, rest) = l.split_once("contract.rb:")?;
                // Not `app/models/contract.rb`, a file of the app's.
                (before.is_empty() || before.ends_with([' ', '/']) && !before.contains("app/")).then_some(())?;
                rest.split(':').next()?.parse().ok()
            })
            .collect();
        let mut end = 1;
        let mut named = std::collections::BTreeSet::new();
        for (text, of) in pieces(scripts) {
            let start = end + 1;
            end += text.lines().count();
            if at.iter().any(|line| (start..=end).contains(line)) {
                named.extend(of);
            }
        }
        named.into_iter().collect()
    }

    fn cases_refused<'a>(cases: &[&'a Case], output: &str) -> Vec<&'a Case> {
        let lines = refusal_lines(output);
        let mut shown = lines.clone();
        shown.dedup();
        for line in shown.iter().take(4) {
            eprintln!("spinel bundle refused: {}", line.chars().take(300).collect::<String>());
        }
        let scripts: Vec<&str> = cases.iter().map(|case| case.script.as_str()).collect();
        let pointed = scripts_refused(&lines, &scripts);
        let named: Vec<&Case> = cases
            .iter()
            .enumerate()
            .filter(|(i, case)| {
                let paths: Vec<&str> = case.edits.iter().filter_map(|e| if let Edit::Write { path, .. } = e { Some(path.as_str()) } else { None }).collect();
                pointed.contains(i) || refusal_names(&lines, &paths, &case.script)
            })
            .map(|(_, case)| *case)
            .collect();
        // Not a file most of them write: it tells no case from the rest.
        if named.len() * 2 > cases.len() { Vec::new() } else { named }
    }

    /// The cases' one app emitted, not yet compiled.
    fn emit(cases: &[&Case]) -> Built {
        let Some(overlay) = case_overlay(cases) else { return Built::Failed };
        let Ok((emitted, errors)) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| overlay.emit_tree(BuildTarget::Spinel))) else {
            return Built::EmitErrors;
        };
        if !errors.is_empty() {
            remove_scratch(&emitted);
            return Built::EmitErrors;
        }
        Built::Tree(emitted)
    }

    fn build(cases: &[&Case]) -> Built {
        let emitted = match emit(cases) {
            Built::Tree(tree) => tree,
            other => return other,
        };
        let contract = contract(&cases.iter().map(|case| case.script.as_str()).collect::<Vec<_>>());
        let compiled = std::fs::write(emitted.join("contract.rb"), contract).ok().and_then(|()| {
            let compiler = std::env::var("SPINEL").unwrap_or_else(|_| "spinel".into());
            let flags: Vec<&str> = cases[0].flags.iter().map(String::as_str).collect();
            let tests: Vec<&str> = cases.iter().flat_map(|case| &case.tests).map(String::as_str).collect();
            super::objects::compile_for(&tests, &emitted, &compiler, &flags).ok()
        });
        let Some(compiled) = compiled else {
            remove_scratch(&emitted);
            return Built::Failed;
        };
        let _ = std::fs::write(emitted.join("compile.stdout"), &compiled.stdout);
        let _ = std::fs::write(emitted.join("compile.stderr"), &compiled.stderr);
        if !compiled.status.success() {
            remove_scratch(&emitted);
            return Built::Refused(format!("{}\n{}", String::from_utf8_lossy(&compiled.stderr), compiled.status));
        }
        Built::Tree(emitted)
    }

    pub fn case_entry(i: usize, script: &str) -> String {
        if !runs_in_a_method(script) {
            return format!("if ARGV[0] == \"{i}\"\n{script}\nend\n");
        }
        // Not side by side at the top level: the scripts shared their locals there, and two classes in one name made a `.new` Spinel refuses.
        format!("def __rh_case_{i}\n{script}\nend\nif ARGV[0] == \"{i}\"\n  __rh_case_{i}\nend\n")
    }

    // Not every script: a return, yield or binding reads where it runs, and one a method body cannot hold does not parse there.
    pub fn runs_in_a_method(script: &str) -> bool {
        let reads_its_place = ["return", "yield", "__method__", "binding", "local_variables", "block_given?", "__LINE__"]
            .iter()
            .any(|w| script.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '?')).any(|t| t == *w));
        // Not left to the parse: a def in a method body is valid Ruby, but a nested def is one no target compiles.
        let defines_methods = script.lines().any(|l| {
            let word = l.split(|c: char| !(c.is_alphanumeric() || c == '_')).next().unwrap_or("");
            !l.starts_with([' ', '\t']) && matches!(word, "def" | "BEGIN" | "END" | "__END__")
        });
        !reads_its_place && !defines_methods && parses_in_a_method(script)
    }

    // Not read from the text: a class body or a constant write can sit anywhere in a line (`x = 1; class A; end`, `p(X = 1)`).
    fn parses_in_a_method(script: &str) -> bool {
        let path = std::env::temp_dir().join(format!("rh-case-{}-{:?}.rb", std::process::id(), std::thread::current().id()).replace(['(', ')'], ""));
        if std::fs::write(&path, format!("def __rh_case\n{script}\nend\n")).is_err() {
            return false;
        }
        let ok = Command::new("ruby").arg("-c").arg(&path).output().is_ok_and(|o| o.status.success());
        let _ = std::fs::remove_file(&path);
        ok
    }

    fn cases_with_own_errors<'a>(cases: &[&'a Case]) -> Vec<&'a Case> {
        cases
            .iter()
            .filter(|case| {
                let Some(overlay) = case_overlay(&[case]) else { return false };
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| overlay.emit_tree(BuildTarget::Spinel))) {
                    Ok((emitted, errors)) => {
                        remove_scratch(&emitted);
                        !errors.is_empty()
                    }
                    Err(_) => true,
                }
            })
            .copied()
            .collect()
    }

    /// The cases to take out for the rest to emit without errors.
    fn cases_apart<'a>(cases: &[&'a Case]) -> Vec<&'a Case> {
        // Not halves: one case that clashes with another over a constant cost the rest a second build, and an emit takes seconds where a build takes minutes.
        let emits = |cases: &[&Case]| match emit(cases) {
            Built::Tree(tree) => {
                remove_scratch(&tree);
                true
            }
            _ => false,
        };
        let (mut rest, mut apart) = (cases.to_vec(), Vec::new());
        while rest.len() > 1 && !emits(&rest) {
            let (mut good, mut bad) = (1, rest.len());
            while bad - good > 1 {
                let mid = (good + bad) / 2;
                if emits(&rest[..mid]) { good = mid } else { bad = mid }
            }
            apart.push(rest.remove(bad - 1));
        }
        apart
    }

    pub fn added_methods(find: &str, replace: &str) -> Vec<(String, String)> {
        let added = match (replace.strip_prefix(find), replace.strip_suffix(find)) {
            (Some(after), _) => after,
            (_, Some(before)) => before,
            _ => return Vec::new(),
        };
        let indent = |l: &str| l.len() - l.trim_start().len();
        let Some(outer) = added.lines().filter(|l| !l.trim().is_empty()).map(indent).min() else { return Vec::new() };
        let mut out: Vec<(String, String)> = Vec::new();
        for line in added.lines() {
            let t = line.trim_start();
            if !line.trim().is_empty() && indent(line) == outer && t.starts_with("def ") {
                let name: String = t[4..].chars().take_while(|c| !matches!(c, '(' | ' ' | ';' | '\n')).collect();
                out.push((name, String::new()));
            }
            if let Some((_, body)) = out.last_mut() {
                body.push_str(line);
                body.push('\n');
            }
        }
        out
    }

    const ROUTES: &str = "config/routes.rb";

    fn clone_edit(e: &Edit) -> Edit {
        match e {
            Edit::Write { path, content } => Edit::Write { path: path.clone(), content: content.clone() },
            Edit::Replace { path, find, replace } => Edit::Replace { path: path.clone(), find: find.clone(), replace: replace.clone() },
            Edit::Remove { path } => Edit::Remove { path: path.clone() },
        }
    }

    type Seconds = std::sync::Mutex<BTreeMap<String, f64>>;

    // Each case's share of the compiles it took part in, failed ones included: a bundled test runs
    // in well under a second, so without this its recorded seconds hide what its shard paid (#1781).
    fn charge(cases: &[&Case], elapsed: f64, seconds: &Seconds, out: &Path) {
        let mut s = seconds.lock().unwrap();
        let tests: Vec<&String> = cases.iter().flat_map(|case| &case.tests).collect();
        for test in &tests {
            *s.entry(test.to_string()).or_default() += elapsed / tests.len() as f64;
        }
        // Not only once all are built: a suite ends, and is charged its share, while other groups still build.
        write_atomic(&out.join("seconds.json"), serde_json::to_string(&*s).unwrap().as_bytes());
    }

    // Not a plain write: a test waiting on the file could read it half written.
    fn write_atomic(path: &Path, bytes: &[u8]) {
        let tmp = path.with_extension(format!("tmp{:?}", std::thread::current().id()).replace(['(', ')'], ""));
        std::fs::write(&tmp, bytes).expect("write bundle file");
        std::fs::rename(&tmp, path).expect("publish bundle file");
    }

    fn settle(out: &Path, cases: &[&Case], built: Option<&str>) {
        for (i, case) in cases.iter().enumerate() {
            let fate = built.map(|group| (group.to_string(), i));
            write_atomic(&out.join("done").join(format!("{}.json", case.key)), serde_json::to_string(&fate).unwrap().as_bytes());
        }
    }

    fn build_split(
        cases: Vec<&Case>,
        out: &Path,
        name: &str,
        manifest: &std::sync::Mutex<BTreeMap<String, (String, usize)>>,
        seconds: &Seconds,
    ) {
        if !shares(&cases) {
            settle(out, &cases, None);
            return;
        }
        let start = std::time::Instant::now();
        let built = if cases[0].flags.iter().any(|f| f == HTTP) {
            build_http(&cases)
        } else if cases[0].flags.iter().any(|f| f == SPIN_TEST) {
            build_spin_test(&cases)
        } else {
            build(&cases)
        };
        charge(&cases, start.elapsed().as_secs_f64(), seconds, out);
        // Not taken apart: one app alone has nothing beside it, and would be built again without end.
        if cases.len() == 1 && !matches!(built, Built::Tree(_)) {
            settle(out, &cases, None);
            return;
        }
        if let Built::EmitErrors = built {
            // Not halved: a case with errors of its own fails every half it is in, and each failed half took the cases beside it alone.
            let isolating = std::time::Instant::now();
            let own = cases_with_own_errors(&cases);
            let apart = if own.is_empty() { cases_apart(&cases) } else { Vec::new() };
            charge(&cases, isolating.elapsed().as_secs_f64(), seconds, out);
            if !apart.is_empty() {
                return build_apart(&cases, apart, out, name, manifest, seconds);
            }
            if !own.is_empty() {
                settle(out, &own, None);
                let rest: Vec<&Case> = cases.iter().filter(|c| !own.iter().any(|o| o.key == c.key)).copied().collect();
                eprintln!("spinel bundle {name}: {} of {} cases have errors of their own; built without them: {}", own.len(), cases.len(), test_names(&own));
                if !rest.is_empty() {
                    build_split(rest, out, &format!("{name}e"), manifest, seconds);
                }
                return;
            }
        }
        if let Built::Refused(output) = &built {
            let apart = cases_refused(&cases, output);
            if !apart.is_empty() {
                return build_apart(&cases, apart, out, name, manifest, seconds);
            }
        }
        // Not only the lines `cases_refused` shows: a compiler that was killed prints no error, and this said nothing of why.
        let why = match &built {
            Built::Refused(output) => last_lines(output),
            _ => "no build to show for it".to_string(),
        };
        if let Built::Tree(tree) = built {
            let dest = out.join(name);
            let _ = std::fs::remove_dir_all(&dest);
            copy_tree(&tree, &dest);
            remove_scratch(&tree);
            let mut m = manifest.lock().unwrap();
            for (i, case) in cases.iter().enumerate() {
                m.insert(case.key.clone(), (name.to_string(), i));
            }
            settle(out, &cases, Some(name));
            eprintln!("spinel bundle {name}: {} cases", cases.len());
            return;
        }
        eprintln!("spinel bundle {name}: {} cases do not combine; halving ({why})", cases.len());
        let mid = cases.len() / 2;
        let (a, b) = cases.split_at(mid);
        build_split(a.to_vec(), out, &format!("{name}a"), manifest, seconds);
        build_split(b.to_vec(), out, &format!("{name}b"), manifest, seconds);
    }

    // Not the count alone: a case that breaks its group does so in every run, until its test says `built_apart`.
    fn test_names(cases: &[&Case]) -> String {
        cases.iter().flat_map(|case| &case.tests).map(String::as_str).collect::<Vec<_>>().join(", ")
    }

    // Not halves: halving a group down to the one case refused built most of the others again.
    fn build_apart(cases: &[&Case], apart: Vec<&Case>, out: &Path, name: &str, manifest: &std::sync::Mutex<BTreeMap<String, (String, usize)>>, seconds: &Seconds) {
        let rest: Vec<&Case> = cases.iter().filter(|c| !apart.iter().any(|a| a.key == c.key)).copied().collect();
        eprintln!("spinel bundle {name}: {} of {} cases do not build beside the rest; built apart: {}", apart.len(), cases.len(), test_names(&apart));
        build_split(rest, out, &format!("{name}e"), manifest, seconds);
        build_split(apart, out, &format!("{name}x"), manifest, seconds);
    }

    fn read_cases(collected: &Path) -> Vec<Case> {
        let mut cases: Vec<Case> = std::fs::read_dir(collected)
            .map(|d| d.filter_map(|e| read_case(&e.ok()?.path())).collect())
            .unwrap_or_default();
        cases.sort_by(|a, b| (&a.key, &a.tests).cmp(&(&b.key, &b.tests)));
        cases.dedup_by(|next, case| {
            let same = next.key == case.key;
            if same {
                case.tests.append(&mut next.tests);
            }
            same
        });
        cases
    }

    // Not the cases alone: one app that two tests run is worth a shared build of its own.
    fn shares(chunk: &[&Case]) -> bool {
        chunk.len() > 1 || chunk.iter().any(|case| case.tests.len() > 1)
    }

    /// The cases that may share one build, at most `GROUP` each.
    fn chunks<'a>(cases: impl IntoIterator<Item = &'a Case>) -> Vec<Vec<&'a Case>> {
        // Not apart on their edits to the app's files: a test that fails beside a shared build runs again alone
        // (`scripts/ci-plan.py run-tests`), and `merged_edits` refuses what does not compose.
        let mut groups: BTreeMap<(PathBuf, Vec<String>), Vec<&Case>> = BTreeMap::new();
        for case in cases {
            groups.entry((case.base.clone(), case.flags.clone())).or_default().push(case);
        }
        // Not the group cut in order: a whole-file write two cases make differently (an empty app's
        // routes and schema) does not compose, so each chunk takes only cases that merge with it.
        let mut out = Vec::new();
        for group in groups.into_values() {
            let mut left = group;
            while !left.is_empty() {
                let mut chunk = vec![left.remove(0)];
                let mut rest = Vec::new();
                for case in left {
                    chunk.push(case);
                    if chunk.len() > GROUP || merged_edits(&chunk).is_none() || !defs_agree(&chunk.iter().map(|c| c.script.as_str()).collect::<Vec<_>>()) {
                        rest.push(chunk.pop().unwrap());
                    }
                }
                out.push(chunk);
                left = rest;
            }
        }
        out
    }

    /// The tests each shared build would take, for the lane to keep each such set on one shard
    /// (`scripts/ci-plan.py toolchain-shard --units`): one JSON array of test-name arrays.
    pub fn plan(collected: &Path, out: &Path) {
        let cases = read_cases(collected);
        let units: Vec<Vec<String>> = chunks(&cases)
            .into_iter()
            .filter(|chunk| shares(chunk))
            .map(|chunk| chunk.iter().flat_map(|c| c.tests.clone()).collect())
            .collect();
        std::fs::write(out, serde_json::to_string(&units).unwrap()).expect("write bundle plan");
        let groups: Vec<Vec<&str>> =
            chunks(&cases).into_iter().filter(|chunk| shares(chunk)).map(|chunk| chunk.iter().map(|c| c.key.as_str()).collect()).collect();
        std::fs::write(groups_path(out), serde_json::to_string(&groups).unwrap()).expect("write bundle groups");
    }

    pub fn groups_path(plan: &Path) -> PathBuf {
        plan.with_file_name("bundle-groups.json")
    }

    // Not `chunks` over a shard's own cases: which cases share a shard moves with their recorded seconds, and the same
    // code then built other groups, other trees, and nothing an earlier run compiled (`objects`).
    fn planned_chunks<'a>(cases: &'a [Case], groups: &[Vec<String>]) -> Vec<Vec<&'a Case>> {
        let by_key: BTreeMap<&str, &Case> = cases.iter().map(|c| (c.key.as_str(), c)).collect();
        let mut out = Vec::new();
        let mut taken = std::collections::HashSet::new();
        for group in groups {
            // Not a group with a case of another shard's: its tree would be neither the plan's nor this shard's own.
            let Some(chunk) = group.iter().map(|key| by_key.get(key.as_str()).copied()).collect::<Option<Vec<_>>>() else { continue };
            if !defs_agree(&chunk.iter().map(|c| c.script.as_str()).collect::<Vec<_>>()) {
                continue;
            }
            taken.extend(chunk.iter().map(|c| c.key.as_str()));
            out.push(chunk);
        }
        out.extend(chunks(cases.iter().filter(|c| !taken.contains(c.key.as_str()))));
        out
    }

    pub fn planned_keys(collected: &Path, groups: &[Vec<String>]) -> Vec<Vec<String>> {
        planned_chunks(&read_cases(collected), groups).into_iter().map(|chunk| chunk.iter().map(|c| c.key.clone()).collect()).collect()
    }

    pub fn build_all(collected: &Path, out: &Path) {
        let cases = read_cases(collected);
        std::fs::create_dir_all(out).expect("bundle out dir");
        let manifest = std::sync::Mutex::new(BTreeMap::new());
        let seconds = std::sync::Mutex::new(BTreeMap::new());
        let groups: Vec<Vec<String>> = std::env::var_os("RH_SPINEL_BUNDLE_GROUPS")
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        let chunks = planned_chunks(&cases, &groups);
        std::fs::create_dir_all(out.join("done")).expect("bundle done dir");
        let pending: Vec<&str> = chunks.iter().filter(|c| shares(c)).flatten().map(|c| c.key.as_str()).collect();
        write_atomic(&out.join("pending.json"), serde_json::to_string(&pending).unwrap().as_bytes());
        let workers = std::thread::available_parallelism().map_or(2, |n| n.get());
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let Some(chunk) = chunks.get(i) else { break };
                    build_split(chunk.clone(), out, &format!("g{i}"), &manifest, &seconds);
                });
            }
        });
        let manifest = manifest.into_inner().unwrap();
        eprintln!("spinel bundle: {} of {} cases bundled", manifest.len(), cases.len());
        std::fs::write(out.join("manifest.json"), serde_json::to_string(&manifest).unwrap()).expect("write manifest");
        // Read by ci-plan.py run-tests, which adds each test's share to the seconds it records.
        let seconds = seconds.into_inner().unwrap();
        write_atomic(&out.join("seconds.json"), serde_json::to_string(&seconds).unwrap().as_bytes());
        std::fs::write(out.join("finished"), "").expect("mark bundle finished");
    }
}

/// Not the fixture's own `debug` line: the generated lock takes the newest `debug`, so an edit anchored on
/// `    debug (1.11.1)` (the version the anchors were written against) reads it as whatever version the lock holds.
pub fn locked_debug(path: &str, text: &str, find: &str, replace: &str) -> (String, String) {
    const WRITTEN: &str = "    debug (1.11.1)\n";
    let held = text.lines().find(|l| l.starts_with("    debug (") && l.ends_with(')')).map(|l| format!("{l}\n"));
    match held {
        Some(held) if path.ends_with("Gemfile.lock") && find.contains(WRITTEN) => {
            (find.replace(WRITTEN, &held), replace.replace(WRITTEN, &held))
        }
        _ => (find.to_string(), replace.to_string()),
    }
}
