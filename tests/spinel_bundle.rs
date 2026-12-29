//! The shared Spinel builds of the spinel-framework lane (`scripts/ci-spinel-framework.sh`).

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use emit_and_run::bundle::merged_listing;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn spinel_bundle_build() {
    let (Some(collected), Some(out)) =
        (std::env::var_os("RH_SPINEL_BUNDLE_COLLECT"), std::env::var_os("RH_SPINEL_BUNDLE_OUT"))
    else {
        return;
    };
    emit_and_run::bundle::build_all(std::path::Path::new(&collected), std::path::Path::new(&out));
}

fn merged(path: &str, a: &str, b: &str) -> Option<String> {
    merged_listing(path, a.as_bytes(), b.as_bytes()).map(|m| String::from_utf8(m).unwrap())
}

#[test]
fn two_schemas_share_a_build_when_their_tables_differ() {
    let a = "ActiveRecord::Schema.define do\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"name\"\n  end\n  add_index \"widgets\", [\"name\"]\nend\n";
    let b = "ActiveRecord::Schema.define do\n  create_table \"members\", force: :cascade do |t|\n    t.string \"email\"\n  end\nend\n";
    assert_eq!(
        merged("db/schema.rb", a, b).unwrap(),
        "ActiveRecord::Schema.define do\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"name\"\n  end\n  add_index \"widgets\", [\"name\"]\n  create_table \"members\", force: :cascade do |t|\n    t.string \"email\"\n  end\nend\n"
    );
    assert_eq!(merged("db/schema.rb", a, a).unwrap(), a);
}

#[test]
fn a_table_declared_twice_differently_does_not_share_a_build() {
    let a = "ActiveRecord::Schema.define do\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"name\"\n  end\nend\n";
    let b = "ActiveRecord::Schema.define do\n  create_table \"widgets\", force: :cascade do |t|\n    t.integer \"rank\"\n  end\nend\n";
    assert_eq!(merged("db/schema.rb", a, b), None);
    let symbol = "ActiveRecord::Schema.define do\n  create_table :widgets, force: :cascade do |t|\n    t.integer \"rank\"\n  end\nend\n";
    assert_eq!(merged("db/schema.rb", a, symbol), None);
}

#[test]
fn a_schema_shares_a_build_with_one_that_names_a_version_but_not_two_versions() {
    let schema = |head: &str, table: &str| format!("{head} do\n  create_table \"{table}\" do |t|\n  end\nend\n");
    let both = "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"a\" do |t|\n  end\n  create_table \"b\" do |t|\n  end\nend\n";
    let one = schema("ActiveRecord::Schema[8.1].define(version: 1)", "a");
    for bare in ["ActiveRecord::Schema.define", "ActiveRecord::Schema[8.1].define"] {
        assert_eq!(merged("db/schema.rb", &one, &schema(bare, "b")).as_deref(), Some(both));
        assert!(merged("db/schema.rb", &schema(bare, "b"), &one).unwrap().starts_with("ActiveRecord::Schema[8.1].define(version: 1) do\n"));
    }
    assert_eq!(merged("db/schema.rb", &one, &schema("ActiveRecord::Schema[8.1].define(version: 2)", "b")), None);
    assert_eq!(merged("db/schema.rb", &one, &schema("ActiveRecord::Schema[7.0].define", "b")), None);
}

#[test]
fn routes_share_a_build_unless_one_request_goes_two_ways() {
    let a = "Rails.application.routes.draw do\n  get \"/search\", to: \"searches#show\"\nend\n";
    let b = "Rails.application.routes.draw do\n  resources :widgets, only: [:show]\nend\n";
    assert_eq!(
        merged("config/routes.rb", a, b).unwrap(),
        "Rails.application.routes.draw do\n  get \"/search\", to: \"searches#show\"\n  resources :widgets, only: [:show]\nend\n"
    );
    let empty = "Rails.application.routes.draw do\nend\n";
    assert_eq!(merged("config/routes.rb", empty, a).unwrap(), a);
    let elsewhere = "Rails.application.routes.draw do\n  get \"/search\", to: \"finds#show\"\nend\n";
    assert_eq!(merged("config/routes.rb", a, elsewhere), None);
    assert_eq!(merged("app/models/widget.rb", a, b), None);
}

#[test]
fn a_shared_case_waits_on_its_own_group_only() {
    let dir = std::env::temp_dir().join(format!("rh-bundle-wait-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("done")).unwrap();
    std::fs::write(dir.join("pending.json"), r#"["built", "refused", "unsettled"]"#).unwrap();
    assert_eq!(emit_and_run::bundle::shared_case(&dir, "alone"), None);
    std::fs::write(dir.join("done/refused.json"), "null").unwrap();
    assert_eq!(emit_and_run::bundle::shared_case(&dir, "refused"), None);
    let writer = {
        let dir = dir.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(700));
            std::fs::write(dir.join("done/built.json"), r#"["g0", 1]"#).unwrap();
        })
    };
    assert_eq!(emit_and_run::bundle::shared_case(&dir, "built"), Some(("g0".to_string(), 1)));
    writer.join().unwrap();
    std::fs::write(dir.join("finished"), "").unwrap();
    assert_eq!(emit_and_run::bundle::shared_case(&dir, "unsettled"), None);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn contract_cases_editing_one_app_file_share_a_build_while_the_edits_compose() {
    let dir = std::env::temp_dir().join(format!("rh-bundle-routes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (base, collected) = (dir.join("base"), dir.join("collected"));
    std::fs::create_dir_all(base.join("config")).unwrap();
    std::fs::create_dir_all(&collected).unwrap();
    std::fs::write(base.join("config/routes.rb"), "Rails.application.routes.draw do\n  resources :articles do\n  end\nend\n").unwrap();
    let anchor = "  resources :articles do";
    let case = |key: &str, with: &str, file: &str| {
        let v = serde_json::json!({
            "key": key, "test": key, "base": base.to_str().unwrap(), "flags": [], "script": "",
            "edits": [
                {"write": file, "content": "class Probe\nend\n"},
                {"replace": "config/routes.rb", "find": anchor, "with": with},
            ],
        });
        std::fs::write(collected.join(format!("{key}.json")), v.to_string()).unwrap();
    };
    case("kinds", "  get \"kinds\" => \"kinds#index\"\n  resources :articles do", "app/controllers/kinds_controller.rb");
    case("json", "  get \"article_json/:id\" => \"article_json#show\"\n  resources :articles do", "app/controllers/article_json_controller.rb");
    case("rewritten", "  resources :articles, only: [:index] do", "app/controllers/other_controller.rb");
    let v = serde_json::json!({
        "key": "inline", "test": "inline", "base": base.to_str().unwrap(), "flags": [], "script": "",
        "edits": [{"replace": "config/routes.rb", "find": "  resources :articles", "with": "  resources :articles, only: [:show]"}],
    });
    std::fs::write(collected.join("inline.json"), v.to_string()).unwrap();
    let out = dir.join("plan.json");
    emit_and_run::bundle::plan(&collected, &out);
    let units: Vec<Vec<String>> = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
    // Not `inline`: it rewrites the line the others find their text in.
    assert_eq!(units, vec![vec!["json".to_string(), "kinds".to_string(), "rewritten".to_string()]]);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn each_case_runs_in_a_method_of_its_own_so_its_locals_are_its_own() {
    use emit_and_run::bundle::case_entry;
    assert_eq!(
        case_entry(2, "klass = Widget\np klass.new"),
        "def __rh_case_2\nklass = Widget\np klass.new\nend\nif ARGV[0] == \"2\"\n  __rh_case_2\nend\n"
    );
}

#[test]
fn a_script_a_method_body_cannot_hold_stays_at_the_top_level() {
    use emit_and_run::bundle::{case_entry, runs_in_a_method};
    for script in [
        "class Helper\nend\np Helper",
        "  class Helper\n  end\np Helper",
        "[1].each do\n  module Kit; end\nend",
        "A, B = 1, 2\np A",
        "x, LIMIT = 1, 2",
        "x = 1; class Helper; end\np Helper",
        "p(X = 1)",
        "def helper = 1\np helper",
        "LIMIT = 3\np LIMIT",
        "[1].each { |x| return if x }",
        "p binding.local_variables",
        "p __method__",
    ] {
        assert!(!runs_in_a_method(script), "{script}");
        assert_eq!(case_entry(0, script), format!("if ARGV[0] == \"0\"\n{script}\nend\n"));
    }
    for script in [
        "x = Widget.new\np x == Widget.new",
        "  class_name = \"Widget\"\np class_name",
        "p(defined?(Foo))",
        "a, b = 1, 2\np a + b",
        "h = {}\nh[:k] ||= 1\np h",
        "p(Widget.count >= 1)",
        "Config::LIMIT ||= 3",
        "klass = Class.new\nobj = class << klass; self; end\np obj",
    ] {
        assert!(runs_in_a_method(script), "{script}");
    }
}

#[test]
fn a_scripts_own_methods_are_defined_outside_its_condition() {
    use emit_and_run::bundle::{contract, defs_agree, scripts_refused, top_level_defs};
    let check = "def check(a, b)\n  raise a unless a == b\nend\n";
    let (one, two) = (format!("{check}check(\"x\", \"x\")"), format!("y = \"y\"\n{check}check(y, \"y\")"));
    let built = contract(&[&one, "p 1", &two]);
    assert_eq!(
        built,
        format!(
            "require_relative \"boot\"\n{check}def __rh_case_0\ncheck(\"x\", \"x\")\nend\nif ARGV[0] == \"0\"\n  __rh_case_0\nend\n\
             def __rh_case_1\np 1\nend\nif ARGV[0] == \"1\"\n  __rh_case_1\nend\n\
             def __rh_case_2\ny = \"y\"\ncheck(y, \"y\")\nend\nif ARGV[0] == \"2\"\n  __rh_case_2\nend\n"
        )
    );
    assert_eq!(scripts_refused(&["contract.rb:3: refused"], &[&one, "p 1", &two]), [0, 2]);
    assert_eq!(scripts_refused(&["contract.rb:12: refused"], &[&one, "p 1", &two]), [1]);
    assert!(defs_agree(&[&one, &two]));
    assert!(!defs_agree(&[&one, "def check(a, b) = a == b\np check(1, 1)"]));
    assert!(!defs_agree(&[&one, "p respond_to?(:check, true)\ndef check\n  2\nend # kept in place"]));
    assert!(!defs_agree(&["p respond_to?(:check, true)", &one]));
    assert!(defs_agree(&[&one, "p 1"]));
    assert!(top_level_defs("x = [\n  1,\n]\nx.each do |n|\n  p n\nend\ndef one\n  1\nend\np one").is_some());
    assert_eq!(top_level_defs("def one = 1\ndef two(a); a; end\np one").unwrap().1, "p one");
    for moved in ["def one\n1\nend\np one", "def one = (\n  1\n)\np one", "def one = [1]\n  .first\np one", "def one\n  <<~T\n    end\n  T\nend\np one"] {
        assert_eq!(top_level_defs(moved).unwrap().1, "p one", "{moved}");
    }
    for kept in [
        "p 1",
        "def self.one = 1\np one",
        "def one = 1\ndef one = 2\np one",
        "def ==(other) = true",
        "x = <<~TEXT\ndef shown\nend\nTEXT\np x",
        "def one\n  1",
        "class Probe\ndef one = 1\nend\np Probe",
        "if false\ndef one = 1\nend\np 1",
        "x = if true\ndef one = 1\nend\np 1",
        "[1].each do |n|\ndef one = 1\nend\np one",
        "p defined?(one)\ndef one = 1",
        "x = <<text\ndef one\nend\ntext\np x",
        "x = \"\ndef one = 1\n\"\np x",
        "=begin\ndef one = 1\n=end\np 1",
        "public\ndef one = 1\np one",
        "def one = 1; p 2",
        "on = true\ndef one = 1 if on\np one",
        "x = if false\ndef one\n  1\nend\n  end\np x",
        "def one\n  defined?(two)\nend\np one\ndef two = 1",
        "def one = <<~T\n  text\nT\np one",
    ] {
        assert!(top_level_defs(kept).is_none(), "{kept}");
    }
}

#[test]
fn a_method_two_cases_add_with_different_bodies_is_named_for_the_merge_to_refuse() {
    use emit_and_run::bundle::added_methods;
    let find = "class Article < ApplicationRecord\n";
    let a = added_methods(find, "class Article < ApplicationRecord\n  def label\n    \"a\"\n  end\n");
    let b = added_methods(find, "class Article < ApplicationRecord\n  def label\n    \"b\"\n  end\n  def other = 1\n");
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].0, "label");
    assert_eq!(b.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["label", "other"]);
    assert_ne!(a[0].1, b[0].1);
    let one_line = added_methods(find, "class Article < ApplicationRecord\n  def label; \"c\"; end\n");
    assert_eq!(one_line[0].0, "label");
}

#[test]
fn a_refusal_names_the_case_whose_file_or_test_it_reports() {
    use emit_and_run::bundle::{refusal_lines, refusal_names};
    let c = "app/models/other.rb:3: warning: uninitialized constant X\napp/app/services/stdlib_probe.rb:52: error: incompatible type\n";
    let lines = refusal_lines(c);
    assert_eq!(lines.len(), 1);
    assert!(refusal_names(&lines, &["app/services/stdlib_probe.rb"], "StdlibProbe.run"));
    assert!(!refusal_names(&lines, &["app/models/other.rb"], "Other.run"));
    let t = "FAIL rh_bundle_test.rb (exit status 1)\nBacksControllerTest: 1 tests passed\nFAIL SingletonUrlsControllerTest#test_host: assert_match failed\n";
    let lines = refusal_lines(t);
    assert!(refusal_names(&lines, &[], "test/controllers/singleton_urls_controller_test.rb"));
    assert!(!refusal_names(&lines, &[], "test/controllers/backs_controller_test.rb"));
}

#[test]
fn a_case_that_writes_over_one_of_the_apps_files_shares_a_build_only_with_cases_that_write_it_too() {
    let dir = std::env::temp_dir().join(format!("rh-bundle-app-file-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (base, collected) = (dir.join("base"), dir.join("collected"));
    std::fs::create_dir_all(base.join("app/controllers")).unwrap();
    std::fs::create_dir_all(&collected).unwrap();
    let (file, own) = ("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n");
    std::fs::write(base.join(file), own).unwrap();
    let case = |key: &str, edits: serde_json::Value| {
        let v = serde_json::json!({"key": key, "test": key, "base": base.to_str().unwrap(), "flags": [], "script": "", "edits": edits});
        std::fs::write(collected.join(format!("{key}.json")), v.to_string()).unwrap();
    };
    let api = serde_json::json!({"write": file, "content": "class ApplicationController < ActionController::API\nend\n"});
    let probe = |name: &str| serde_json::json!({"write": format!("app/controllers/{name}_controller.rb"), "content": "class Probe\nend\n"});
    case("a_untouched", serde_json::json!([probe("a")]));
    case("b_api", serde_json::json!([api.clone(), probe("b")]));
    case("c_api", serde_json::json!([api, probe("c")]));
    case("d_untouched", serde_json::json!([probe("d")]));
    // Written as the app has it: nothing another case runs changes.
    case("e_same", serde_json::json!([{"write": file, "content": own}, probe("e")]));
    assert_eq!(
        emit_and_run::bundle::planned_keys(&collected, &[]),
        vec![vec!["a_untouched", "d_untouched", "e_same"], vec!["b_api", "c_api"]]
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_case_that_edits_a_file_it_wrote_shares_a_build_as_if_it_wrote_the_result() {
    let dir = std::env::temp_dir().join(format!("rh-bundle-own-edits-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (base, collected) = (dir.join("base"), dir.join("collected"));
    std::fs::create_dir_all(&base).unwrap();
    std::fs::create_dir_all(&collected).unwrap();
    let case = |key: &str, edits: serde_json::Value| {
        let v = serde_json::json!({"key": key, "test": key, "base": base.to_str().unwrap(), "flags": [], "script": "", "edits": edits});
        std::fs::write(collected.join(format!("{key}.json")), v.to_string()).unwrap();
    };
    let write = |content: &str| serde_json::json!({"write": "lib/gem.rb", "content": content});
    let edit = |find: &str, with: &str| serde_json::json!({"replace": "lib/gem.rb", "find": find, "with": with});
    case("a_edited", serde_json::json!([write("one\n"), edit("one\n", "one\ntwo\n")]));
    case("b_whole", serde_json::json!([write("one\ntwo\n")]));
    case("c_rewritten", serde_json::json!([write("zero\n"), write("one\n"), edit("one\n", "one\ntwo\n")]));
    case("d_unedited", serde_json::json!([write("one\n")]));
    case("e_ambiguous", serde_json::json!([write("one\none\n"), edit("one\n", "two\n")]));
    assert_eq!(
        emit_and_run::bundle::planned_keys(&collected, &[]),
        vec![vec!["a_edited", "b_whole", "c_rewritten"], vec!["d_unedited"], vec!["e_ambiguous"]]
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn tests_of_one_app_and_script_are_each_planned_and_share_its_build() {
    let dir = std::env::temp_dir().join(format!("rh-bundle-one-app-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let collected = dir.join("collected");
    // As two tests collect it: each on a thread of its own name.
    for test in ["one", "two"] {
        let dir = collected.clone();
        std::thread::Builder::new()
            .name(test.into())
            .spawn(move || emit_and_run::bundle::record(&dir, &emit_and_run::empty_app(), "puts 1", &[]))
            .unwrap()
            .join()
            .unwrap();
    }
    assert_eq!(std::fs::read_dir(&collected).unwrap().count(), 2);
    let out = dir.join("bundle-plan.json");
    emit_and_run::bundle::plan(&collected, &out);
    let read = |path: &std::path::Path| -> Vec<Vec<String>> { serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap() };
    assert_eq!(read(&out), vec![vec!["one", "two"]]);
    // One case, though: the build holds the app once.
    assert_eq!(read(&emit_and_run::bundle::groups_path(&out)).concat().len(), 1);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_shard_builds_the_groups_the_plan_made_not_ones_of_its_own_cases() {
    let dir = std::env::temp_dir().join(format!("rh-bundle-groups-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (base, collected) = (dir.join("base"), dir.join("collected"));
    std::fs::create_dir_all(&base).unwrap();
    std::fs::create_dir_all(&collected).unwrap();
    for key in ["a", "b", "c"] {
        let v = serde_json::json!({
            "key": key, "test": key, "base": base.to_str().unwrap(), "flags": [], "script": "",
            "edits": [{"write": format!("app/models/{key}.rb"), "content": "class Probe\nend\n"}],
        });
        std::fs::write(collected.join(format!("{key}.json")), v.to_string()).unwrap();
    }
    let keys = |groups: &[&[&str]]| {
        let groups: Vec<Vec<String>> = groups.iter().map(|g| g.iter().map(|k| k.to_string()).collect()).collect();
        emit_and_run::bundle::planned_keys(&collected, &groups)
    };
    assert_eq!(keys(&[]), vec![vec!["a", "b", "c"]], "without a plan the shard groups its own cases");
    assert_eq!(keys(&[&["a", "c"]]), vec![vec!["a", "c"], vec!["b"]], "the plan's group is built as planned");
    // Not half a group: `z` is another shard's case, so this shard's own grouping stands.
    assert_eq!(keys(&[&["a", "z"]]), vec![vec!["a", "b", "c"]]);
    let out = dir.join("bundle-plan.json");
    emit_and_run::bundle::plan(&collected, &out);
    let groups: Vec<Vec<String>> =
        serde_json::from_str(&std::fs::read_to_string(emit_and_run::bundle::groups_path(&out)).unwrap()).unwrap();
    assert_eq!(groups, vec![vec!["a", "b", "c"]]);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[path = "support/scratch.rs"]
mod scratch_dirs;

#[test]
fn a_named_scratch_directory_is_the_same_place_until_it_is_taken() {
    let name = format!("named-{}", std::process::id());
    let first = scratch_dirs::dir_named("rh-scratch-named", &name);
    assert!(first.ends_with(format!("rh-scratch-named-{name}")), "{}", first.display());
    // Not adopted: a directory that is there, ours or planted, is left alone.
    let second = scratch_dirs::dir_named("rh-scratch-named", &name);
    assert_ne!(first, second);
    assert!(second.is_dir());
    let token = std::fs::read_to_string(first.join(".scratch-owner")).unwrap();
    assert!(scratch_dirs::still_owned(&first, &token));
    std::fs::remove_dir_all(&first).unwrap();
    assert!(!scratch_dirs::still_owned(&first, &token));
    let again = scratch_dirs::dir_named("rh-scratch-named", &name);
    assert_eq!(again, first, "once it is gone the name is free again");
    assert!(!scratch_dirs::still_owned(&first, &token), "the first maker's exit must leave the next one's tree");
    for dir in [second, again] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(unix)]
mod objects {
    use super::emit_and_run::objects::{compile_in, key};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    /// A scratch tree and a compiler that counts its runs, refuses a tree holding `refuse`, and copies `contract.rb` to `contract`.
    /// Asked for its load graph, it names the files `graph` lists beside the tree, or fails when there is no such list.
    struct Fixture {
        root: PathBuf,
        compiler: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("rh-objects-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("tree/runtime")).unwrap();
            std::fs::write(root.join("tree/contract.rb"), "puts 1\n").unwrap();
            std::fs::write(root.join("tree/runtime/base.rb"), "class Base; end\n").unwrap();
            let compiler = format!(
                "#!/bin/sh\nfor arg; do\n  if [ \"$arg\" = --dump-load-graph ]; then\n    [ -f '{graph}' ] || exit 1\n    n=0\n    while read -r name; do echo \"file $n $PWD/$name\"; n=$((n + 1)); done < '{graph}'\n    cat '{sites}' 2> /dev/null\n    exit 0\n  fi\ndone\necho run >> '{runs}'\nif [ -f refuse ]; then echo refused >&2; exit 1; fi\ncat contract.rb > contract\nchmod +x contract\necho \"compiled $*\"\n",
                graph = root.join("graph").display(),
                sites = root.join("sites").display(),
                runs = root.join("runs").display()
            );
            std::fs::write(root.join("spinel"), compiler).unwrap();
            std::fs::set_permissions(root.join("spinel"), std::fs::Permissions::from_mode(0o755)).unwrap();
            Fixture { compiler: root.join("spinel"), root }
        }

        fn tree(&self) -> PathBuf {
            self.root.join("tree")
        }

        fn store(&self) -> PathBuf {
            self.root.join("store")
        }

        fn compile(&self, store: Option<&Path>, toolchain: &str, flags: &[&str]) -> std::process::Output {
            compile_in(store, toolchain, &self.tree(), self.compiler(), flags).unwrap()
        }

        fn compiler(&self) -> &str {
            self.compiler.to_str().unwrap()
        }

        fn loads(&self, names: &[&str]) {
            std::fs::write(self.root.join("graph"), names.iter().map(|n| format!("{n}\n")).collect::<String>()).unwrap();
        }

        fn runs(&self) -> usize {
            std::fs::read_to_string(self.root.join("runs")).map_or(0, |runs| runs.lines().count())
        }

        fn marked(&self, what: &str) -> usize {
            std::fs::read_dir(self.store().join(format!(".{what}"))).map_or(0, |d| d.count())
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn an_unchanged_tree_takes_the_binary_it_compiled_to_before() {
        let f = Fixture::new("reuse");
        let store = f.store();
        let first = f.compile(Some(&store), "rev-a", &["--rbs", "sig"]);
        assert!(first.status.success());
        std::fs::remove_file(f.tree().join("contract")).unwrap();
        // As an artifact's upload leaves the kept binary: without its executable bit.
        for entry in std::fs::read_dir(&store).unwrap().flatten().filter(|e| e.path().join("contract").is_file()) {
            std::fs::set_permissions(entry.path().join("contract"), std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        // Not part of the key: the harness writes these beside the program after each compile.
        std::fs::write(f.tree().join("compile.stdout"), "left by the first run").unwrap();
        let second = f.compile(Some(&store), "rev-a", &["--rbs", "sig"]);
        assert_eq!(f.runs(), 1, "the second compile is the first one's binary");
        assert!(second.status.success());
        assert_eq!(second.stdout, first.stdout);
        assert_eq!(std::fs::read_to_string(f.tree().join("contract")).unwrap(), "puts 1\n");
        assert_ne!(std::fs::metadata(f.tree().join("contract")).unwrap().permissions().mode() & 0o111, 0);
        assert_eq!((f.marked("used"), f.marked("new")), (1, 1));
        let kept = std::fs::read_dir(&store).unwrap().flatten().find(|e| e.path().join("contract").is_file()).unwrap().path();
        let listing = std::fs::read_to_string(kept.join("listing.txt")).unwrap();
        assert!(listing.starts_with("toolchain  rev-a\nflags  --rbs sig\n"), "{listing}");
        assert!(listing.lines().any(|line| line.ends_with("  runtime/base.rb") && line.len() == 64 + 2 + "runtime/base.rb".len()), "{listing}");
    }

    #[test]
    fn a_changed_file_flag_or_toolchain_compiles_again() {
        let f = Fixture::new("changes");
        let store = f.store();
        f.compile(Some(&store), "rev-a", &[]);
        std::fs::write(f.tree().join("runtime/base.rb"), "class Base; def x; end; end\n").unwrap();
        f.compile(Some(&store), "rev-a", &[]);
        assert_eq!(f.runs(), 2, "a runtime file changed");
        f.compile(Some(&store), "rev-a", &["--rbs", "sig"]);
        assert_eq!(f.runs(), 3, "the flags changed");
        f.compile(Some(&store), "rev-b", &["--rbs", "sig"]);
        assert_eq!(f.runs(), 4, "the compiler changed");
        std::fs::write(f.tree().join("runtime/added.rb"), "").unwrap();
        f.compile(Some(&store), "rev-b", &["--rbs", "sig"]);
        assert_eq!(f.runs(), 5, "a file was added");
        f.compile(Some(&store), "rev-b", &["--rbs", "sig"]);
        assert_eq!(f.runs(), 5);
        assert_eq!((f.marked("used"), f.marked("new")), (5, 5));
    }

    #[test]
    fn a_failed_compile_is_not_kept() {
        let f = Fixture::new("failed");
        let store = f.store();
        std::fs::write(f.tree().join("refuse"), "").unwrap();
        let refused = f.compile(Some(&store), "rev-a", &[]);
        assert!(!refused.status.success());
        assert_eq!(refused.stderr, b"refused\n");
        f.compile(Some(&store), "rev-a", &[]);
        assert_eq!(f.runs(), 2, "the refusal is asked for again");
        assert_eq!((f.marked("used"), f.marked("new")), (1, 0));
    }

    #[test]
    fn without_a_store_every_compile_runs() {
        let f = Fixture::new("plain");
        f.compile(None, "", &[]);
        f.compile(None, "", &[]);
        assert_eq!(f.runs(), 2);
        assert!(!f.store().exists());
    }

    #[test]
    fn two_fields_do_not_read_as_one_joined_differently() {
        let f = Fixture::new("fields");
        let key = |toolchain: &str, flags: &[&str]| key(toolchain, &f.tree(), f.compiler(), flags).unwrap();
        assert_ne!(key("rev-a", &["ab", "c"]), key("rev-a", &["a", "bc"]));
        assert_ne!(key("rev-a", &[]), key("rev-ab", &[]));
        assert_eq!(key("rev-a", &["x"]).len(), 64);
    }

    #[test]
    fn a_file_the_contract_does_not_load_leaves_its_binary_in_place() {
        let f = Fixture::new("graph");
        let store = f.store();
        f.loads(&["contract.rb", "runtime/base.rb"]);
        std::fs::create_dir_all(f.tree().join("test")).unwrap();
        std::fs::write(f.tree().join("test/test_helper.rb"), "# first\n").unwrap();
        f.compile(Some(&store), "rev-a", &[]);
        std::fs::write(f.tree().join("test/test_helper.rb"), "# changed\n").unwrap();
        std::fs::write(f.tree().join("db_seed.sql"), "INSERT;\n").unwrap();
        f.compile(Some(&store), "rev-a", &[]);
        assert_eq!(f.runs(), 1, "neither file is in the load graph");
        std::fs::write(f.tree().join("runtime/base.rb"), "class Base; def x; end; end\n").unwrap();
        f.compile(Some(&store), "rev-a", &[]);
        assert_eq!(f.runs(), 2, "a loaded file changed");
        let kept = std::fs::read_dir(&store).unwrap().flatten().find(|e| e.path().join("contract").is_file()).unwrap().path();
        let listing = std::fs::read_to_string(kept.join("listing.txt")).unwrap();
        assert!(listing.contains("inputs  the load graph\n"), "{listing}");
        assert!(!listing.contains("test_helper.rb"), "{listing}");
    }

    #[test]
    fn a_signature_is_an_input_only_under_rbs() {
        let f = Fixture::new("rbs");
        let store = f.store();
        f.loads(&["contract.rb", "runtime/base.rb"]);
        std::fs::write(f.tree().join("runtime/base.rbs"), "class Base\nend\n").unwrap();
        f.compile(Some(&store), "rev-a", &[]);
        f.compile(Some(&store), "rev-a", &["--rbs", "."]);
        assert_eq!(f.runs(), 2);
        std::fs::write(f.tree().join("runtime/base.rbs"), "class Base\n  def x: () -> Integer\nend\n").unwrap();
        f.compile(Some(&store), "rev-a", &[]);
        assert_eq!(f.runs(), 2, "without --rbs no signature is read");
        f.compile(Some(&store), "rev-a", &["--rbs", "."]);
        assert_eq!(f.runs(), 3, "--rbs reads the directory's signatures");
    }

    #[test]
    fn a_require_that_finds_its_file_later_names_another_program() {
        let f = Fixture::new("sites");
        f.loads(&["contract.rb", "runtime/base.rb"]);
        std::fs::write(f.root.join("sites"), "site 0:1 require \"extra\" -> unresolved\n").unwrap();
        let before = key("rev-a", &f.tree(), f.compiler(), &[]).unwrap();
        std::fs::write(f.root.join("sites"), "site 0:1 require \"extra\" -> 2\n").unwrap();
        assert_ne!(before, key("rev-a", &f.tree(), f.compiler(), &[]).unwrap());
    }

    #[test]
    fn the_same_tree_in_another_place_has_the_same_name() {
        let f = Fixture::new("moved");
        f.loads(&["contract.rb", "runtime/base.rb"]);
        let here = key("rev-a", &f.tree(), f.compiler(), &[]).unwrap();
        let there = f.root.join("elsewhere");
        std::fs::create_dir_all(there.join("runtime")).unwrap();
        for name in ["contract.rb", "runtime/base.rb"] {
            std::fs::copy(f.tree().join(name), there.join(name)).unwrap();
        }
        assert_eq!(here, key("rev-a", &there, f.compiler(), &[]).unwrap());
    }
}

#[test]
fn a_build_that_does_not_combine_says_how_it_ended() {
    let killed = "a.rb:1: warning: --rbs: ignored\n\nspinel: compiling\nsignal: 9 (SIGKILL)";
    assert_eq!(emit_and_run::bundle::last_lines(killed), "spinel: compiling | signal: 9 (SIGKILL)");
    let long = format!("{}\nsignal: 9 (SIGKILL)", "x".repeat(900));
    assert!(emit_and_run::bundle::last_lines(&long).ends_with(" | signal: 9 (SIGKILL)"));
    assert_eq!(emit_and_run::bundle::last_lines(""), "");
}

#[test]
fn a_refusal_names_the_case_whose_script_or_file_it_points_into() {
    use emit_and_run::bundle::{contract, refusal_lines, refusal_names, scripts_refused};
    let scripts = ["puts 1\nputs 2\n", "def helper\n  3\nend\nputs helper\n", "puts 4\n"];
    let program = contract(&scripts);
    let line = 1 + program.lines().position(|l| l == "def helper").unwrap();
    let refusal = format!("a.rb:1: warning: --rbs: ignored\nspinel: contract.rb:{line}: a def under a condition only the run time decides\nspinel: 1 refusal, nothing written\n");
    assert_eq!(scripts_refused(&refusal_lines(&refusal), &scripts), [1]);
    for (i, text) in ["puts 1", "puts helper", "puts 4"].iter().enumerate() {
        let line = 1 + program.lines().position(|l| l.trim() == *text).unwrap();
        assert_eq!(scripts_refused(&[&format!("spinel: contract.rb:{line}: no")], &scripts), [i], "{program}");
    }
    assert!(scripts_refused(&["spinel: contract.rb:1: the boot", "spinel: app/models/contract.rb:4: no"], &scripts).is_empty());
    let call = "spinel: app/app/models/config_operation.rb:7: unsupported call: node 1 (CallNode `send`)\n";
    assert!(refusal_names(&refusal_lines(call), &["app/models/config_operation.rb"], ""));
    assert!(!refusal_names(&refusal_lines(call), &["app/models/note.rb"], ""));
}
