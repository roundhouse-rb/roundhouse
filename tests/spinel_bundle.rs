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
    let versioned = "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"members\" do |t|\n  end\nend\n";
    assert_eq!(merged("db/schema.rb", a, versioned), None);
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
