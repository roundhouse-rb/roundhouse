//! Correctness gate for roundhouse#12. The default and both override modes run in separate
//! processes: changing ROUNDHOUSE_PARAM_BINDS in the parallel test runner is
//! racy. No fixture generation, server, network or Docker is needed.
//!
//! cargo test --test param_binds
//! SPINEL=/path/to/spinel cargo test --test param_binds -- --ignored

#[path = "support/emit_and_run.rs"]
mod emit_and_run;
#[path = "support/test_subprocess.rs"]
mod test_subprocess;
#[path = "support/param_binds_apps.rs"]
mod apps;

use roundhouse::project::BuildTarget;
use std::path::PathBuf;
use std::process::Command;

// These probes cover supported runtimes. Pin their default
// independently of the production capability table, then inspect actual emit.
fn expected_binds(target: BuildTarget) -> bool {
    match std::env::var("ROUNDHOUSE_PARAM_BINDS").as_deref() {
        Ok("0") => false,
        Ok("1") => true,
        _ => target == BuildTarget::Spinel,
    }
}

fn overlay() -> emit_and_run::Overlay {
    apps::parents(apps::base()).write("db/schema.rb", &apps::schema(&[apps::PARENT_TABLES]))
}

const STATEMENT_ERRORS: &str = "module ActiveRecord
  class ActiveRecordError < StandardError
  end
  class StatementInvalid < ActiveRecordError
  end
  class WrappedDatabaseException < StatementInvalid
  end
  class RecordNotUnique < WrappedDatabaseException
  end
  class InvalidForeignKey < WrappedDatabaseException
  end
  class NotNullViolation < StatementInvalid
  end
  class CheckViolation < StatementInvalid
  end
  class QueryAborted < StatementInvalid
  end
  class StatementTimeout < QueryAborted
  end
end
";

fn success(command: &mut Command) {
    let output = command
        .output()
        .unwrap_or_else(|e| panic!("{command:?}: {e}"));
    check_success(command, &output);
}

fn check_success(command: &Command, output: &std::process::Output) {
    assert!(
        output.status.success(),
        "{command:?}: {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    print!("{}", String::from_utf8_lossy(&output.stdout));
}

fn emitted(test: &str, target: BuildTarget) {
    if std::env::var_os("ROUNDHOUSE_BINDS_CHILD").is_none() {
        for mode in [None, Some("0"), Some("1")] {
            println!("{test}: ROUNDHOUSE_PARAM_BINDS={mode:?}");
            let mut child = Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", test, "--include-ignored", "--nocapture"])
                .env("ROUNDHOUSE_BINDS_CHILD", "1")
                .env_remove("ROUNDHOUSE_PARAM_BINDS");
            if let Some(mode) = mode {
                child.env("ROUNDHOUSE_PARAM_BINDS", mode);
            }
            success(&mut child);
        }
        return;
    }
    let (dir, errors) = overlay().emit(target);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let probe = std::fs::read_to_string(dir.join("app/models/parent.rb")).unwrap();
    // Prevent a green test that silently exercises only the inline fallback.
    let binds_on = expected_binds(target);
    for method in [
        "find_by_id(value)",
        "rows(value)",
        "count_id(value)",
        "pair(value, parent)",
        "nullable_pair(id, number, name, flag, parent)",
        "items",
    ] {
        assert_bound(&probe, method, "bind_int", binds_on);
    }
    assert_bound(&probe, "named(value)", "bind_text", binds_on);
    let nullable = probe.split("  def nullable_pair(").nth(1).unwrap();
    let nullable = nullable.split("\n  end").next().unwrap();
    for (column, escape) in [
        ("number", "escape_int_opt"),
        ("optional_name", "escape_string_opt"),
        ("flag", "escape_bool_opt"),
    ] {
        assert!(nullable.contains(&format!("{column} IS NULL")), "{nullable}");
        assert!(!nullable.contains(&format!("{column} IS ?")), "{nullable}");
        if !binds_on {
            assert!(nullable.contains(&format!("Db.{escape}(")), "{nullable}");
        }
    }
    if binds_on {
        assert_eq!(nullable.matches("Db.bind_").count(), 5, "{nullable}");
        assert!(nullable.contains("Db.bind_int("), "{nullable}");
        assert!(nullable.contains("Db.bind_int_opt("), "{nullable}");
        assert!(nullable.contains("Db.bind_text_opt("), "{nullable}");
        assert!(nullable.contains("Db.bind_bool_opt("), "{nullable}");
        let key = probe.split("  def nullable_key(").nth(1).unwrap().split("\n  end").next().unwrap();
        assert!(key.contains("WHERE id = ?"), "{key}");
        assert!(key.contains("Db.bind_int_opt(stmt, 1, @number)"), "{key}");
    }
    let item = std::fs::read_to_string(dir.join("app/models/item.rb")).unwrap();
    for method in [
        "self._adapter_find_by_id(id)",
        "self._adapter_exists_by_id?(id)",
        "_adapter_reload",
    ] {
        assert_bound(&item, method, "bind_int", binds_on);
    }
    for method in ["_adapter_insert", "_adapter_update", "_adapter_delete"] {
        let body = method_body(&item, method);
        assert!(
            !body.contains("Db.bind_"),
            "write must stay inline: {method}\n{body}"
        );
        assert!(
            body.contains("Db.exec("),
            "write must use exec: {method}\n{body}"
        );
        assert!(
            body.contains("Db.escape_"),
            "write must escape values: {method}\n{body}"
        );
    }
    let preload =
        std::fs::read_to_string(dir.join("app/controllers/parents_controller.rb")).unwrap();
    assert!(
        preload.contains("Db.escape_int_list("),
        "preload IN must stay inline:\n{preload}"
    );
    assert!(
        !preload.contains("Db.bind_"),
        "preload must not bind:\n{preload}"
    );
    assert_eq!(
        probe.contains("WHERE id = ? AND parent_id = ?"),
        binds_on,
        "{probe}"
    );
    // JRuby's real JDBC execution is covered by its container contract and
    // compare lane. This host-independent probe pins its compiler policy.
    // Not built here on Spinel: `native_gates_spinel` builds it with the other probes, once per mode.
    if target == BuildTarget::Ruby {
        run_script(&dir, &apps::program(&[apps::emit_gate()]), false);
    }
    std::fs::remove_dir_all(dir.parent().unwrap()).expect("remove successful overlay");
}

#[test]
fn emitted_reads_jruby_policy() {
    emitted(test_subprocess::name!("emitted_reads_jruby_policy"), BuildTarget::Jruby);
}

#[test]
fn direct_ruby_and_spinel_emit_use_their_defaults() {
    let mut app = roundhouse::ingest::ingest_app(std::path::Path::new("fixtures/tiny-blog"))
        .expect("tiny-blog");
    roundhouse::session::analyze_and_lower(&mut app);
    for (label, files, binds) in [
        ("Ruby", roundhouse::emit::ruby::emit_lowered_models(&app), false),
        ("Spinel", roundhouse::emit::ruby::emit_spinel(&app), true),
    ] {
        let models: Vec<_> = files.iter()
            .filter(|f| f.content.contains("  def self._adapter_find_by_id(id)\n"))
            .collect();
        assert!(!models.is_empty(), "{label}: no synthesized reads");
        for model in models {
            assert_bound(&model.content, "self._adapter_find_by_id(id)", "bind_int", binds);
        }
    }
}

fn method_body<'a>(source: &'a str, method: &str) -> &'a str {
    let header = format!("  def {method}\n");
    source
        .split_once(&header)
        .unwrap_or_else(|| panic!("missing {header}"))
        .1
        .split_once("\n  end")
        .unwrap()
        .0
}

fn assert_bound(source: &str, method: &str, bind: &str, enabled: bool) {
    let body = method_body(source, method);
    assert_eq!(
        body.contains(&format!("Db.{bind}(")),
        enabled,
        "{method}\n{body}"
    );
}

fn run_script(dir: &std::path::Path, script: &str, native: bool) {
    std::fs::write(dir.join("bind_gate.rb"), script).unwrap();
    println!("gate tree: {}", dir.display());
    if native {
        let compiler = std::env::var("SPINEL").unwrap_or_else(|_| "spinel".into());
        let (seen, mark) = emit_and_run::native_seen(dir);
        if seen {
            println!("the same program already passed natively");
            return;
        }
        let mut command = Command::new(compiler);
        command
            .args(["bind_gate.rb", "-o", "bind_gate"])
            .current_dir(dir);
        let compiled = command.output().expect("spawn spinel");
        std::fs::write(dir.join("compile.stdout"), &compiled.stdout).unwrap();
        std::fs::write(dir.join("compile.stderr"), &compiled.stderr).unwrap();
        check_success(&command, &compiled);
        success(
            Command::new(dir.join("bind_gate"))
                .current_dir(dir)
                // The runtime's environment override wins over pool_size:
                // a caller's value of 1 would deadlock our four-lease barrier.
                .env("DATABASE_POOL_SIZE", "4"),
        );
        // Not a failure of the probe: a mark that cannot be written only costs the next mode its build.
        if let Some(mark) = mark {
            let _ = std::fs::write(mark, "");
        }
    } else {
        success(emit_and_run::ruby().arg("bind_gate.rb").current_dir(dir));
    }
}

struct ScratchDir(PathBuf);
impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn runtime(native: bool) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let base = option_env!("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!(
        "roundhouse-bind-runtime-{}-{native}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let _cleanup = ScratchDir(dir.clone());
    let prelude = if native {
        for name in ["db.rb", "active_support_time_parsing.rb", "active_support_interval.rb", "active_support_duration.rb"] {
            std::fs::copy(root.join("runtime/spinel").join(name), dir.join(name)).unwrap();
        }
        "require_relative \"db\"\n".to_string()
    } else {
        format!(
            "require {:?}\nrequire {:?}\n",
            root.join("runtime/ruby/active_record/connection_pool.rb"),
            root.join("runtime/spinel/db_cruby.rb")
        )
    };
    // The shims raise ActiveRecord's statement errors, which an app gets
    // from runtime/ruby/active_record/errors.rb; stub them as the other
    // shim harnesses do.
    let prelude = format!("{prelude}{STATEMENT_ERRORS}");
    let clear = r#"
# Both shims clear bindings on release. Probe a missing bind on idle reuse
# directly, since a generated reader overwrites every slot and cannot see it.
stmt = Db.prepare("SELECT COALESCE(?, -99)")
Db.bind_int(stmt, 1, 73)
raise "missing clear seed" if !Db.step?(stmt)
expect_int("clear seed", 73, Db.column_int(stmt, 0))
Db.finalize(stmt)
stmt = Db.prepare("SELECT COALESCE(?, -99)")
raise "missing clear probe" if !Db.step?(stmt)
expect_int("finalize clears bindings", -99, Db.column_int(stmt, 0))
Db.finalize(stmt)
puts "runtime: finalize clears bindings passed"
"#;
    let lifecycle = if native {
        ""
    } else {
        r#"
# Finalize must release a partially consumed reader's lock before this
# connection is reused. Holding its lease forces the writer onto another
# connection; a prepare-time reset cannot mask a missing finalize reset.
Db.exec("CREATE TABLE bind_lock_rows (id INTEGER PRIMARY KEY)")
Db.exec("INSERT INTO bind_lock_rows VALUES (1), (2)")
Db.with_connection do
  stmt = Db.prepare("SELECT id FROM bind_lock_rows WHERE id >= ? ORDER BY id")
  Db.bind_int(stmt, 1, 1)
  raise "missing lock probe" unless Db.step?(stmt)
  expect_int("partial reader", 1, Db.column_int(stmt, 0))
  Db.finalize(stmt)
  writer = Thread.new do
    Db.with_connection do
      Db.exec("UPDATE bind_lock_rows SET id = 3 WHERE id = 2")
      Db.changes
    end
  end
  expect_int("finalize releases read lock", 1, writer.value)
end
puts "runtime: CRuby finalize releases partial reader before another connection writes"

# An interrupted reader still owns its cached statement. A nested read uses
# a transient sibling; it must neither reset nor rebind the live owner.
Db.with_connection do
  interrupted = nil
  begin
    begin
      interrupted = Db.prepare("SELECT id, label FROM bind_rows WHERE id = ?")
      Db.bind_int(interrupted, 1, 1)
      raise "missing interrupted reader" unless Db.step?(interrupted)
      expect_int("interrupted reader", 1, Db.column_int(interrupted, 0))
      raise "deliberately interrupted before finalize"
    rescue RuntimeError => error
      raise unless error.message == "deliberately interrupted before finalize"
    end
    read_bound_id(19)
  ensure
    Db.finalize(interrupted)
  end
end
puts "runtime: CRuby interrupted reader keeps ownership across a different id"
"#
    };
    // Run CRuby's lifecycle probes before any other reader can hold a lock.
    // Check Spinel cleanup before NUL, so missing clear has its own failure.
    let body = include_str!("param_binds_runtime.rb");
    let marker = if native {
        "# Observe bytes as a BLOB"
    } else {
        "# A live outer cursor"
    };
    assert_eq!(
        body.matches(marker).count(),
        1,
        "missing or ambiguous lifecycle probe marker"
    );
    let nil_contract = include_str!("param_binds_nil.rb");
    let body = body.replace(marker, &format!("{nil_contract}\n{lifecycle}\n{marker}"));
    let body = body.replace(
        "# Observe bytes as a BLOB",
        &format!("{clear}\n# Observe bytes as a BLOB"),
    );
    let cache_cases = include_str!("../runtime/spinel/test/statement_cache_cases.rb");
    let ownership = if native {
        include_str!("param_binds_spinel_cache.rb")
    } else {
        include_str!("param_binds_cruby_cache.rb")
    };
    // Spinel's existing inline writer cannot put NUL in SQL text. Its
    // bind-byte contract above still covers NUL; the gem/JDBC writers use
    // BLOB literals, so the gem path also checks writer/reader parity.
    let nul_writer = if native {
        ""
    } else {
        r#"
inline_bound_string("NUL UTF-8", "a\0b")
inline_bound_string("NUL binary", "a\0b".b)
inline_bound_string("invalid UTF-8 tag", "\xFFa".force_encoding(Encoding::UTF_8))
inline_bound_string("gem BLOB wrapper", SQLite3::Blob.new("plain-ascii"))
puts "runtime: NUL inline writes and bound reads agree"
"#
    };
    let script = format!(
        "{prelude}\nENV[\"DATABASE_POOL_SIZE\"] = \"1\"\n\
         Db.configure(\"file:cache_cases?mode=memory&cache=shared\", pool_size: 1)\n\
         {cache_cases}\nStatementCacheTest.new.run\n\
         puts \"runtime: 20 statement cache ownership and error tests passed\"\nDb.close\n\
         ENV[\"DATABASE_POOL_SIZE\"] = \"4\"\n\
         Db.configure(\"file:bind_runtime?mode=memory&cache=shared\", pool_size: 4)\n{body}\n{nul_writer}\n{ownership}\nDb.close\n"
    );
    run_script(&dir, &script, native);
    std::fs::remove_dir_all(dir).expect("remove successful runtime probe");
}

#[test]
fn varying_binds_ruby() {
    emitted(test_subprocess::name!("varying_binds_ruby"), BuildTarget::Ruby);
}

#[test]
fn bind_runtime_ruby() {
    runtime(false);
}

#[test]
#[ignore = "requires Spinel (SPINEL=/path/to/spinel)"]
fn varying_binds_spinel() {
    emitted(test_subprocess::name!("varying_binds_spinel"), BuildTarget::Spinel);
}

#[test]
#[ignore = "requires Spinel (SPINEL=/path/to/spinel)"]
fn bind_runtime_spinel() {
    runtime(true);
}

// A String-only override exposes the inherited Integer adapter seed that
// SQLite's escape helpers otherwise hide. Compile the actual emitted RBS;
// an unseeded native compile does not exercise this boundary.
fn string_key_adapter(test: &str, target: BuildTarget) {
    if std::env::var_os("ROUNDHOUSE_BINDS_CHILD").is_none() {
        for mode in ["0", "1"] {
            println!("{test}: ROUNDHOUSE_PARAM_BINDS={mode}");
            success(
                Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", test, "--include-ignored", "--nocapture"])
                    .env("ROUNDHOUSE_BINDS_CHILD", "1")
                    .env("ROUNDHOUSE_PARAM_BINDS", mode),
            );
        }
        return;
    }
    let (dir, errors) = emit_and_run::empty_app()
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n",
        )
        .write(
            "app/models/widget.rb",
            "class Widget < ApplicationRecord\n  self.primary_key = \"identifier\"\nend\n",
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"widgets\", primary_key: \"identifier\", id: :string do |t|\n    t.string \"name\"\n  end\nend\n",
        )
        .emit(target);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let _cleanup = ScratchDir(dir.parent().unwrap().to_path_buf());
    let script = r#"require_relative "boot"
class Widget
  def self._adapter_find_by_id(id)
    record = Widget.new
    record.name = id.upcase
    record
  end
  def self._adapter_exists_by_id?(id)
    id.upcase == "LITERAL_KEY"
  end
end
raise "String adapter input" unless Widget.find("literal_key").name == "LITERAL_KEY"
raise "empty String key" unless Widget.find("").name == ""
raise "zero String key" unless Widget.find("0").name == "0"
raise "String exists adapter" unless Widget.exists?("literal_key")
raise "missing String exists adapter" if Widget.exists?("other")
raise "nil exists guard" if Widget.exists?(nil)
begin
  Widget.find(nil)
  raise "nil reached adapter"
rescue ActiveRecord::RecordNotFound
end
puts "PASS seeded String-only find/exists adapter boundary and nil guards"
"#;
    if target == BuildTarget::Spinel {
        std::fs::write(dir.join("strict_adapter.rb"), script).unwrap();
        let compiler = std::env::var("SPINEL").unwrap_or_else(|_| "spinel".into());
        let mut command = Command::new(compiler);
        command
            .args(["--rbs", ".", "strict_adapter.rb", "-o", "strict_adapter"])
            .current_dir(&dir);
        let output = command.output().expect("compile seeded String adapter");
        assert!(
            !String::from_utf8_lossy(&output.stderr).contains("type seeds are unavailable"),
            "RBS extractor is required: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        check_success(&command, &output);
        success(Command::new(dir.join("strict_adapter")).current_dir(&dir));
    } else {
        run_script(&dir, script, false);
    }
}

#[test]
fn string_key_adapter_ruby() {
    string_key_adapter(test_subprocess::name!("string_key_adapter_ruby"), BuildTarget::Ruby);
}

#[test]
#[ignore = "requires Spinel and its RBS extractor"]
fn string_key_adapter_spinel() {
    string_key_adapter(test_subprocess::name!("string_key_adapter_spinel"), BuildTarget::Spinel);
}

fn nullable_associations(test: &str, target: BuildTarget) {
    if std::env::var_os("ROUNDHOUSE_BINDS_CHILD").is_none() {
        for mode in [None, Some("0"), Some("1")] {
            println!("{test}: ROUNDHOUSE_PARAM_BINDS={mode:?}");
            let mut child = Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", test, "--include-ignored", "--nocapture"])
                .env("ROUNDHOUSE_BINDS_CHILD", "1")
                .env_remove("ROUNDHOUSE_PARAM_BINDS");
            if let Some(mode) = mode {
                child.env("ROUNDHOUSE_PARAM_BINDS", mode);
            }
            success(&mut child);
        }
        return;
    }
    let app = apps::associations(apps::base())
        .write("config/routes.rb", apps::EMPTY_ROUTES)
        .write("db/schema.rb", &apps::schema(&[apps::ASSOCIATION_TABLES]));
    let (dir, errors) = app.emit(target);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let binds_on = expected_binds(target);
    let link = std::fs::read_to_string(dir.join("app/models/link.rb")).unwrap();
    assert_bound(&link, "account", "bind_int", binds_on);
    assert_bound(&link, "article", "bind_text", binds_on);
    let tagging = std::fs::read_to_string(dir.join("app/models/tagging.rb")).unwrap();
    assert_bound(&tagging, "taggable", "bind_int", binds_on);
    // Not built here on Spinel: `native_gates_spinel` builds it with the other probes, once per mode.
    if target == BuildTarget::Ruby {
        run_script(&dir, &apps::program(&[apps::associations_gate(false)]), false);
    }
}

#[test]
fn nullable_associations_ruby() {
    nullable_associations(test_subprocess::name!("nullable_associations_ruby"), BuildTarget::Ruby);
}

#[test]
#[ignore = "requires Spinel (SPINEL=/path/to/spinel)"]
fn nullable_associations_spinel() {
    nullable_associations(test_subprocess::name!("nullable_associations_spinel"), BuildTarget::Spinel);
}

#[test]
fn raw_where_substitution_ruby() {
    let (dir, errors) = overlay().emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    run_script(&dir, &apps::program(&[apps::raw_where_gate()]), false);
    std::fs::remove_dir_all(dir.parent().unwrap()).expect("remove successful overlay");
}

// Not one native build per probe and mode: each build analyzes the whole runtime, and the probes' apps share no table.
#[test]
#[ignore = "requires Spinel (SPINEL=/path/to/spinel)"]
fn native_gates_spinel() {
    let test = test_subprocess::name!("native_gates_spinel");
    if std::env::var_os("ROUNDHOUSE_BINDS_CHILD").is_none() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let run = format!("{}-{nanos}", std::process::id());
        for mode in [None, Some("0"), Some("1")] {
            println!("{test}: ROUNDHOUSE_PARAM_BINDS={mode:?}");
            let mut child = Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", test, "--include-ignored", "--nocapture"])
                .env("ROUNDHOUSE_BINDS_CHILD", "1")
                .env(emit_and_run::NATIVE_RUN, &run)
                .env_remove("ROUNDHOUSE_PARAM_BINDS");
            if let Some(mode) = mode {
                child.env("ROUNDHOUSE_PARAM_BINDS", mode);
            }
            success(&mut child);
        }
        return;
    }
    let app = apps::readings(apps::associations(apps::parents(apps::base())))
        .write("db/schema.rb", &apps::schema(&[apps::PARENT_TABLES, apps::ASSOCIATION_TABLES, apps::READING_TABLES]));
    let (dir, errors) = app.emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let mut gates = vec![apps::emit_gate()];
    // Only where binds are on, as it ran at Spinel's default alone: the default and `1` then build one program.
    if expected_binds(BuildTarget::Spinel) {
        gates.push(apps::raw_where_gate());
    }
    gates.push(apps::associations_gate(true));
    gates.push(apps::values_gate());
    run_script(&dir, &apps::program(&gates), true);
    std::fs::remove_dir_all(dir.parent().unwrap()).expect("remove successful overlay");
}

#[test]
fn typescript_profiles_keep_inline_reads() {
    use roundhouse::profile::DeploymentProfile;
    let mut app = roundhouse::ingest::ingest_app(std::path::Path::new("fixtures/tiny-blog"))
        .expect("tiny-blog");
    roundhouse::session::analyze_and_lower(&mut app);
    for profile in [
        DeploymentProfile::node_sync(),
        DeploymentProfile::node_async(),
        DeploymentProfile::worker(),
    ] {
        let files = roundhouse::emit::typescript::emit_with_profile(&app, &profile);
        let models: Vec<_> = files.iter()
            .filter(|f| f.content.contains("_adapter_find_by_id"))
            .collect();
        assert!(!models.is_empty(), "{} must exercise synthesized reads", profile.name);
        assert!(models.iter().any(|f| f.content.contains("Db.escape_int(")), "{}", profile.name);
        assert!(models.iter().all(|f| !f.content.contains("Db.bind_")), "{}", profile.name);
    }
}
