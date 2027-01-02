//! Compile the same method set exercised by the unmodified Ruby runtime.
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use roundhouse::{emit::rust::emit_relation_library, lower::shared_relation::METHODS};
#[path = "support/prerequisite.rs"]
mod prerequisite;
#[path = "support/scratch.rs"]
mod scratch;

fn run(command: &mut Command) -> std::process::Output {
    let output = command.output().unwrap();
    assert!(output.status.success(), "{command:?}\n{}", String::from_utf8_lossy(&output.stderr));
    output
}

fn build(dir: &Path, source: &str) {
    std::fs::write(dir.join("main.rs"), source).unwrap();
    run(Command::new("rustc").current_dir(dir).args(["--edition=2024", "main.rs", "-o", "read"]));
}

#[test]
fn the_read_is_lazy_and_executes_the_same_statements_as_ruby() {
    let rust = emit_relation_library().unwrap();
    assert!(rust.contains("pub fn first(&mut self) -> Option<M>"));
    assert!(rust.contains("pub model: ModelDescriptor<M>"));
    let dir = scratch::dir("standalone-relation");
    let driver = include_str!("../examples/standalone_relation/driver.rs");
    build(&dir, &format!("{rust}\n{driver}"));
    let read = dir.join("read");
    run(Command::new(&read).current_dir(&dir));

    let Some(sqlite) = prerequisite::output_of(Command::new("sqlite3").arg("-version")) else {
        return;
    };
    assert!(sqlite.status.success());
    let seed = include_str!("../examples/standalone_relation/seed.sql");
    let seed_db = |cwd: &Path| {
        run(Command::new("sqlite3").current_dir(cwd).args(["entries.db", seed]));
    };
    seed_db(&dir);
    let native = run(Command::new(&read).current_dir(&dir).arg("sqlite"));
    let reversed_dir = scratch::dir("standalone-relation-reversed");
    seed_db(&reversed_dir);
    let reversed = run(Command::new(&read).current_dir(&reversed_dir).args(["sqlite", "reverse"]));
    assert_eq!(native.stdout, reversed.stdout);
    let reference = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/standalone_relation/reference.rb");
    let ruby_dir = scratch::dir("reference-relation");
    seed_db(&ruby_dir);
    let Some(ruby) = prerequisite::output_of(Command::new("ruby").current_dir(&ruby_dir).arg(reference))
    else {
        return;
    };
    assert!(ruby.status.success(), "{}", String::from_utf8_lossy(&ruby.stderr));
    let trace = std::fs::read_to_string(ruby_dir.join("trace.txt")).unwrap();
    let mut methods: Vec<_> = METHODS.split_whitespace().collect();
    methods.sort();
    assert_eq!(trace.trim(), methods.join(" "));
    assert_eq!(String::from_utf8(native.stdout).unwrap(), String::from_utf8(ruby.stdout).unwrap());
}

const FLAG: &str = "--with-ar-shared-runtime";
const RECORD: &str = "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n";

fn app(methods: &str, schema: &str, record: &str, ancestor: &str) -> PathBuf {
    let dir = scratch::dir("relation-app");
    let model = format!("class Article < ApplicationRecord\n  self.table_name = 'entries'\n{methods}\nend\n");
    for (path, body) in [
        ("db/schema.rb", schema),
        ("app/models/application_record.rb", record),
        ("app/models/scoped_base.rb", ancestor),
        ("app/models/article.rb", &model),
        ("sig/article.rbs", "class Article\n  def self.lookup: (Integer key) -> Article?\n  def self.lookup_list: (Integer key) -> Article?\nend\n"),
    ] {
        if body.is_empty() {
            continue;
        }
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    dir
}

fn cli(input: &Path, out: &Path, target: &str, flags: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_roundhouse"));
    cmd.args(["--target", target]).args(flags).arg(input).arg("-o").arg(out);
    cmd
}

fn rejected(input: &Path, target: &str, flags: &[&str]) -> String {
    let out = scratch::dir("rejected-read");
    let result = cli(input, &out, target, flags).output().unwrap();
    assert!(!result.status.success(), "unexpected success for {target} {flags:?}");
    assert!(!out.join("src/relation.rs").exists());
    String::from_utf8(result.stderr).unwrap()
}

const SCHEMA: &str = r#"ActiveRecord::Schema.define do
  create_table :entries do |t|
    t.string :title, null: false
    t.string :subtitle
    t.boolean :published, null: false
    t.integer :rank, null: false
  end
end
"#;
const CALLS: &str = r#"
  def self.lookup(key)
    Article.where("id = ?", key).first
  end

  def others
    Article.where("id != ?", id).to_a
  end

  def self.lookup_list(key)
    Article.where(id: [key]).first
  end

  def self.ranked
    Article.where(rank: [1, 2]).first
  end

  def self.count_key
    Article.where("id = ?", 7).count
  end

  def self.stats
    [Article.where("rank >= ?", 0).count, Article.where("rank >= ?", 0).minimum(:rank)]
  end

  def self.empty_stats
    n = Article.where("rank > ?", 2).count
    [Article.where("rank > ?", 2).maximum(:rank), n]
  end

  def self.featured
    Article.where("published = ?", 1).where("rank >= ? AND rank < ?", 1, 3).first
  end

  def self.drafts
    Article.where("").where("published = 0").to_a
  end

  def self.by_rank(rank)
    Article.where(rank: rank).first
  end

  def self.by_id(key)
    Article.where(id: key).where.not(subtitle: nil).first
  end

  def flagged(flag)
    rows = Article.where(rank: [0, 2])
    rows = rows.where(published: flag) if flag.present?
    rows.order(:id).pluck(:id)
  end

  def unflagged(flag)
    rows = Article.where(rank: [0, 2])
    rows = rows.where.not(published: flag) if flag.present?
    rows.order(:id).pluck(:id)
  end

  def cast(key)
    Article.where(id: key.to_i).first
  end

  def comparison(key)
    Article.where("rank + 0 >= ?", key.to_i).count
  end

  def excluding(key)
    Article.where.not(id: key).count
  end

  def self.by_title
    Article.where("title" => "O'Hare").first
  end

  def self.remaining
    Article.where.not(published: true, rank: 0).to_a
  end

  def self.mixed
    Article.where("rank >= ?", 0).where(published: true).where.not(id: 8).to_a
  end
"#;

fn linked_project(flags: &[&str]) -> PathBuf {
    let dir = scratch::dir("linked-relation");
    let methods = format!("{CALLS}{}", r#"
  def change_rows
    Article.transaction do
      Article.where(rank: 1).update_all(rank: 42)
      Article.where(rank: 42, id: 2).delete_all
    end
    Article.order(:id).pluck(:id, :rank)
  end
"#);
    let mut schema = SCHEMA.strip_suffix("end\n").unwrap().to_string();
    let names = [
        ("query_parameter", "QueryParameter"),
        ("relation", "Relation"),
        ("transaction_outcome", "TransactionOutcome"),
    ];
    for (stem, _) in names {
        schema.push_str(&format!("  create_table :{stem}s do |t|\n    t.string :label\n  end\n"));
    }
    let input = app(&methods, &(schema + "end\n"), RECORD, "");
    for (stem, name) in names {
        fs::write(input.join(format!("app/models/{stem}.rb")),
            format!("class {name} < ApplicationRecord\nend\n")).unwrap();
    }
    run(&mut cli(&input, &dir, "rust", flags));
    let model = fs::read_to_string(dir.join("src/models/article.rs")).unwrap();
    let lookup = model
        .split_once("pub fn lookup(key: i64) -> Option<Article> {")
        .unwrap()
        .1
        .split_once('}')
        .unwrap()
        .0
        .trim();
    assert_eq!(lookup, r#"Article::where_sql("id = ?", vec![key]).first()"#);
    assert!(model.contains("pub fn featured() -> Option<Article>"));
    assert!(model.contains("pub fn drafts() -> Vec<Article>"));
    assert!(model.contains("pub fn by_rank(rank: i64) -> Option<Article>"));
    assert!(model.contains("Article::r#where(std::collections::HashMap::from("));
    assert!(model.contains(".where_not(std::collections::HashMap::from("));
    let library = fs::read_to_string(dir.join("src/relation.rs")).unwrap();
    assert!(library.contains("pub fn filter_hash("));
    assert!(library.contains("pub fn exclude_hash("));
    dir
}

#[test]
fn shared_runtime_is_opt_in_and_leaves_other_targets_alone() {
    linked_project(&[FLAG]);
    let input = app(CALLS, SCHEMA, RECORD, "");
    assert!(rejected(&input, "rust", &[]).contains("relation chain stays dynamic"));
    let regular = rejected(&input, "kotlin", &[]);
    assert!(regular.contains("relation chain stays dynamic"), "{regular}");
    assert_eq!(regular, rejected(&input, "kotlin", &[FLAG]));
}

#[test]
fn shared_runtime_requires_a_single_transpile_target() {
    for flags in [&[FLAG][..], &[FLAG, "--site"], &[FLAG, "--archives", "rust,kotlin"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_roundhouse")).args(flags).output().unwrap();
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.starts_with("roundhouse: one of --target")
                || error.starts_with("roundhouse: --with-ar-shared-runtime requires"),
            "{error}"
        );
    }
}

fn unchanged_model(input: &Path) -> String {
    let normal = scratch::dir("normal-read");
    let shared = scratch::dir("shared-read");
    run(&mut cli(input, &normal, "rust", &[]));
    run(&mut cli(input, &shared, "rust", &[FLAG]));
    let model = |dir: &Path| fs::read_to_string(dir.join("src/models/article.rs")).unwrap();
    assert_eq!(model(&normal), model(&shared));
    assert!(!shared.join("src/relation.rs").exists());
    model(&shared)
}

#[test]
fn ordinary_optimized_reads_do_not_link_the_runtime() {
    let input = app("def self.featured; Article.where(published: true).count; end", SCHEMA, RECORD, "");
    assert!(unchanged_model(&input).contains("SELECT COUNT(*) FROM entries WHERE published = 1"));
}

#[test]
fn only_successfully_bound_sites_lose_their_diagnostic() {
    let mixed = format!("{CALLS}\n def self.other; Article.where(\"id = ?\", 4).maximum(:title); end");
    let input = app(&mixed, SCHEMA, RECORD, "");
    let normal = rejected(&input, "rust", &[]);
    let shared = rejected(&input, "rust", &[FLAG]);
    let errors = |s: &str| s.lines().filter(|l| l.contains("relation chain stays dynamic")).count();
    assert!(errors(&normal) > 1, "{normal}");
    assert_eq!(errors(&shared), 1, "{shared}");
    assert!(
        shared.lines().any(|line| line.contains("relation chain stays dynamic") && normal.contains(line))
    );
}

#[test]
fn a_concern_read_must_be_unambiguous_before_binding() {
    let input = app("  include Featured", SCHEMA, RECORD, "");
    let models = input.join("app/models");
    fs::create_dir_all(models.join("concerns")).unwrap();
    fs::write(
        models.join("concerns/featured.rb"),
        r#"module Featured
  extend ActiveSupport::Concern
  class_methods do
    def featured
      Article.where("rank >= ?", 0).first
    end
  end
end
"#,
    )
    .unwrap();

    // A single owner can bind this read.
    let out = scratch::dir("one-concern-owner");
    run(&mut cli(&input, &out, "rust", &[FLAG]));
    assert!(out.join("src/relation.rs").exists());

    // The same span now also belongs to Report, where the Article read
    // cannot bind. A third copy must not make the span unique again.
    for name in ["Report", "Summary"] {
        fs::write(
            models.join(format!("{}.rb", name.to_lowercase())),
            format!(
                "class {name} < ApplicationRecord\n  self.table_name = 'entries'\n  include Featured\nend\n"
            ),
        )
        .unwrap();
        let normal = rejected(&input, "rust", &[]);
        assert!(
            normal.contains("featured.rb") && normal.contains("relation chain stays dynamic"),
            "{normal}"
        );
        assert_eq!(rejected(&input, "rust", &[FLAG]), normal);
    }
}

#[test]
fn a_custom_inherited_where_is_not_an_active_record_read() {
    let inherited_where = r#"
class ScopedBase < ActiveRecord::Base
  self.abstract_class = true
  def self.where(sql, key)
    [Article.new]
  end
end
"#;
    let derived = "class ApplicationRecord < ScopedBase\n  primary_abstract_class\nend";
    let input = app(
        r#"def self.lookup(key); Article.where("id = ?", key).first; end"#,
        SCHEMA,
        derived,
        inherited_where,
    );
    unchanged_model(&input);
}

#[test]
fn unsupported_reads_keep_the_regular_errors() {
    let scoped = "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\n  default_scope { where(published: true) }\nend";
    for base in ["class ApplicationRecord < ActiveRecord::Base\nend", scoped] {
        let input = app(CALLS, SCHEMA, base, "");
        let error = rejected(&input, "rust", &[FLAG]);
        assert!(error.contains("relation chain stays dynamic") || error.contains("default_scope"), "{error}");
    }
    for (methods, schema) in [
        (CALLS.replace("\"id = ?\"", "\"id = ? OR id = ?\""), SCHEMA.to_owned()),
        (CALLS.replace("\"id = ?\", key", "id: [key, nil]"), SCHEMA.to_owned()),
        (format!("default_scope {{ where(published: true) }}\n{CALLS}"), SCHEMA.to_owned()),
        (CALLS.to_owned(), SCHEMA.replace(":entries do", ":entries, id: false do")),
        (CALLS.to_owned(), SCHEMA.replace(":entries do", ":entries, id: :uuid do")),
        (format!("def where(condition, key)\n  nil\nend\n{CALLS}"), SCHEMA.to_owned()),
    ] {
        let input = app(&methods, &schema, RECORD, "");
        let error = rejected(&input, "rust", &[FLAG, "--query-optimization=off"]);
        assert!(error.contains("relation chain stays dynamic") || error.contains("default_scope"), "{error}");
    }
}

#[test]
fn shared_model_methods_do_not_overwrite_application_methods() {
    let query = "def self.featured; Article.where(published: true).first; end";
    for declaration in [
        "def self.none; 7; end",
        "def where_from; 7; end",
        "def self._load_path; 7; end",
        "scope :order_column, -> { where(published: true) }",
    ] {
        let input = app(&format!("{declaration}\n{query}"), SCHEMA, RECORD, "");
        let error = rejected(&input, "rust", &[FLAG, "--query-optimization=off"]);
        assert!(error.contains("relation chain stays dynamic"), "{declaration}: {error}");
    }
    let schema = SCHEMA.replace(":rank", ":reorder_column");
    let input = app(query, &schema, RECORD, "");
    assert!(rejected(&input, "rust", &[FLAG, "--query-optimization=off"])
        .contains("relation chain stays dynamic"));
}

#[test]
fn optional_entry_points_respect_instance_methods() {
    let schema = SCHEMA.replace(":entries", ":articles").replace(
        "  end\nend", "  end\n  create_table :notes do |t|\n    t.integer :article_id\n  end\nend",
    );
    for (name, query) in [
        ("transaction", r#"
          Article.transaction do
            Article.where(rank: 1).update_all(rank: 2)
            Article.where(rank: 2, id: 2).delete_all
          end
          Article.order(:id).pluck(:id, :rank)"#),
        ("preload", r#"
          rows = Article.preload(:notes).order(:id).to_a
          Note.delete_all
          rows.map { |row| row.notes.map { |note| note.id }.sort }"#),
    ] {
        let input = app("", &schema, RECORD, "");
        let models = input.join("app/models");
        fs::write(models.join("note.rb"), "class Note < ApplicationRecord; belongs_to :article; end").unwrap();
        let write = |custom: &str| fs::write(models.join("article.rb"), format!(r#"
class Article < ApplicationRecord
  has_many :notes
  {custom}
  def query_rows
    {query}
  end
end
"#)).unwrap();
        write("");
        let flags = &[FLAG, "--query-optimization=off"];
        run(&mut cli(&input, &scratch::dir("available-entry"), "rust", flags));
        write(&format!("def {name}; 7; end"));
        let output = cli(&input, &scratch::dir("occupied-entry"), "rust", flags).output().unwrap();
        assert!(!output.status.success(), "{name}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("relation chain stays dynamic"));
    }
}

#[test]
fn a_second_filter_cannot_replace_the_first_filters_state_class() {
    let filter = |field: &str| format!(r#"
  def keep_{field}
    @{field} = @{field}.where(published: true)
    self
  end
  def rank_{field}(rank)
    @{field} = @{field}.where(rank: rank)
    self
  end
  def read_{field}(rank)
    @{field} = Article.all
    keep_{field}.rank_{field}(rank)
    @{field}.order(:id).pluck(:id)
  end
"#);
    // Only unsigned models are eligible for the stateful helper path.
    let unsigned = |methods: &str| {
        let input = app(methods, SCHEMA, RECORD, "");
        fs::remove_file(input.join("sig/article.rbs")).unwrap();
        input
    };
    let first = filter("drafts");
    let input = unsigned(&first);
    let out = scratch::dir("first-query-state");
    run(&mut cli(&input, &out, "rust", &[FLAG, "--query-optimization=off"]));
    assert!(out.join("src/models/article_query_state.rs").is_file());

    let input = unsigned(&(first + &filter("others")));
    let error = rejected(&input, "rust", &[FLAG, "--query-optimization=off"]);
    assert!(error.contains("relation chain stays dynamic"));
}

#[test]
fn empty_write_result_keeps_the_unsupported_diagnostic() {
    let source = "def cleanup(ids); n = Article.where(id: ids).delete_all; []; end";
    let input = app(source, SCHEMA, RECORD, "");
    for mode in ["--query-optimization=off", "--query-optimization=on"] {
        let error = rejected(&input, "rust", &[FLAG, mode]);
        assert!(error.contains("relation chain stays dynamic"), "{error}");
    }
}

#[test]
fn rejected_conditions_leave_the_original_diagnostic() {
    for call in [
        r#"where(" ")"#,
        "where(rank: [1, 'bad'])",
        "where.not(rank: '1')",
        "where(rank: 1).where.not(other: 2)",
        "where(title: { one: 1 })",
        "where('entries.rank' => 3)",
        "where(rank: key).where(title: key)",
        "where(id: 4).not(rank: 1)",
    ] {
        let input = app(&format!("def self.search(key); Article.{call}.first; end"), SCHEMA, RECORD, "");
        let error = rejected(&input, "rust", &[FLAG, "--query-optimization=off"]);
        assert!(error.contains("relation chain stays dynamic"), "{call}: {error}");
    }
}

#[test]
#[ignore = "builds the emitted Cargo project and executes its SQLite adapter"]
fn generated_model_reads_sqlite_through_the_ruby_relation() {
    let dir = linked_project(&[FLAG, "--query-optimization=off"]);
    std::fs::create_dir_all(dir.join("src/bin")).unwrap();
    std::fs::write(dir.join("src/bin/read.rs"), r#"
use app::{db::{setup_test_db, Db}, models::Article, schema_sql::CREATE_TABLES};
fn main() {
    setup_test_db(CREATE_TABLES);
    Db::exec("INSERT INTO entries VALUES (7, 'draft', NULL, 0, 0), (8, 'post', 'sub', 1, 2)");
    Db::exec("PRAGMA reverse_unordered_selects=ON");
    let mut all = Article::where_sql("id >= ?", vec![7]);
    assert_eq!(all.first().unwrap().id, 7);
    let loaded = all.to_a();
    assert_eq!(loaded[0].id, 8);
    assert_eq!(all.first().unwrap().id, 8);
    Db::exec("PRAGMA reverse_unordered_selects=OFF");

    Db::capture_sql_start();
    let mut lazy = Article::where_sql("id = ?", vec![7]);
    assert!(Db::capture_sql_take().is_empty());
    assert_eq!(lazy.first().unwrap().id, 7);

    Db::capture_sql_start();
    let hit: Option<Article> = Article::lookup(7);
    let queries = Db::capture_sql_take();
    assert_eq!(queries.len(), 1);
    assert!(queries[0].ends_with("WHERE (id = 7) ORDER BY \"entries\".\"id\" ASC LIMIT 1"), "{queries:?}");
    let row = hit.unwrap();
    assert_eq!((row.id, row.title.as_str(), row.subtitle, row.published, row.rank), (7, "draft", None, false, 0));
    assert!(Article::lookup(9).is_none());
    use serde_json::json;
    assert_eq!(Article::flagged(json!("true")), [8]);
    assert_eq!(Article::flagged(json!("OFF")), [7]);
    assert_eq!(Article::flagged(json!(2)), [8]);
    assert_eq!(Article::flagged(json!(2.1)), [8]);
    assert_eq!(Article::flagged(json!(false)), [7, 8]);
    assert_eq!(Article::flagged(json!(["true", "0"])), [7, 8]);
    assert_eq!(Article::unflagged(json!(["true", ""])), [7]);
    assert_eq!(Article::unflagged(json!(["", "0", null])), [8]);
    assert!(Article::unflagged(json!(["", ""])).is_empty());
    assert_eq!(Article::flagged(json!([[false]])), [7]);
    assert_eq!(Article::flagged(json!([[false], true])), [8]);
    assert_eq!(Article::cast(json!(" +8posts")).unwrap().id, 8);
    assert_eq!(Article::excluding(json!([[7]])), 1);
    assert_eq!(Article::excluding(json!([[7, 8], null])), 0);
    assert_eq!(Article::excluding(json!([[7], 8])), 1);
    assert_eq!(Article::excluding(json!(["7a", "8b"])), 0);
    assert_eq!(Article::excluding(json!("bogus")), 0);
    assert_eq!(Article::change_rows(), [(7, 0), (8, 2)]);
    let others = Article::find(7).others();
    assert_eq!(others.iter().map(|r| r.id).collect::<Vec<_>>(), [8]);
    assert_eq!(Article::lookup_list(7).unwrap().id, 7);
    assert!(Article::lookup_list(9).is_none());
    assert_eq!(Article::ranked().unwrap().id, 8);
    assert_eq!(Article::count_key(), 1);
    assert_eq!(Article::stats(), vec![Some(2), Some(0)]);
    assert_eq!(Article::empty_stats(), vec![None, Some(0)]);
    let post = Article::featured().unwrap();
    assert_eq!((post.id, post.subtitle.as_deref()), (8, Some("sub")));
    let drafts = Article::drafts();
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].id, 7);
    assert_eq!(Article::by_rank(2).unwrap().id, 8);
    assert!(Article::by_id(7).is_none());
    assert_eq!(Article::by_id(8).unwrap().id, 8);
    Db::exec("INSERT INTO entries VALUES (9, 'O''Hare', NULL, 1, 0)");
    assert_eq!(Article::by_title().unwrap().id, 9);
    let mut ids = Article::remaining().into_iter().map(|r| r.id).collect::<Vec<_>>();
    ids.sort();
    assert_eq!(ids, [7, 8]);
    assert_eq!(Article::mixed().into_iter().map(|r| r.id).collect::<Vec<_>>(), [9]);
    Db::exec("UPDATE entries SET title = 'edited' WHERE id = 7");
    assert_eq!(Article::lookup(7).unwrap().title, "edited");
    Db::exec("INSERT INTO entries VALUES (9223372036854775807, 'max', NULL, 0, 0), (-9223372036854775808, 'min', NULL, 0, 0)");
    for key in ["9223372036854775808", "-9223372036854775809"] {
        assert!(Article::cast(json!(key)).is_none());
        assert_eq!(Article::excluding(json!(key)), 5);
    }
    assert_eq!(Article::comparison(json!("-9223372036854775809")), 5);
    assert_eq!(Article::comparison(json!("9223372036854775808")), 0);
    assert_eq!(Article::excluding(json!(["9223372036854775808", "-9223372036854775809"])), 0);
    assert_eq!(Article::cast(json!(i64::MAX.to_string())).unwrap().id, i64::MAX);
    assert_eq!(Article::cast(json!(i64::MIN.to_string())).unwrap().id, i64::MIN);
}
"#).unwrap();
    run(Command::new("cargo").current_dir(&dir).args(["run", "--quiet", "--bin", "read"]));
}

#[test]
#[ignore = "builds a standalone Cargo project for scalar hash reads and runs SQLite"]
fn scalar_conditions_and_grouped_negation() {
    let source = roundhouse::emit::rust::emit_hash_relation_library().unwrap();
    for helper in ["predicate_column_sql", "association_join_tail", "reselect", "select_specs_bang", "format_select_specs", "extreme", "select_symbols", "append_select_specs_bang", "format_symbol_specs"] {
        assert!(source.contains(&format!("    fn {helper}(")), "{helper} must be internal");
    }
    let driver = include_str!("../examples/standalone_relation/hash_driver.rs");
    run_hash_driver("standalone-hash-read", &source, driver, true);
}

#[test]
#[ignore = "builds a standalone Cargo project with serde_json"]
fn hash_iteration_handles_borrowed_keys_owned_entries_and_nested_comparisons() {
    let source = br#"
class Membership
  def self.compare(source, other)
    source.each { |k, left| other.each { |j, right| left == right } }
    source.each { |k, left| other.each { |j, right| right == left } }
    source.each { |k, left| other.each { |j, right| left != right } }
    source.each { |k, left| other.each { |j, right| right != left } }
    nil
  end
  def self.probe(source, other)
    source.each { |key, value| other.include?(key) }
    nil
  end
  def self.intersection(source, other)
    result = {}
    source.each { |key, value| result[key] = value if other.include?(key) }
    result
  end
  def self.allowed(source, names)
    source.each { |key, value| names.include?(key) }
    nil
  end
end
"#;
    let rbs = r#"
class Membership
  def self.compare: (Hash[String, untyped] source, Hash[String, untyped] other) -> nil
  def self.probe: (Hash[String, untyped] source, Hash[String, untyped] other) -> nil
  def self.intersection: (Hash[String, untyped] source, Hash[String, untyped] other) -> Hash[String, untyped]
  def self.allowed: (Hash[String, untyped] source, Array[String] names) -> nil
end
"#;
    let classes = roundhouse::runtime_src::parse_library_with_rbs(source, rbs, "membership.rb").unwrap();
    let rust = roundhouse::emit::rust::emit_library_classes(&classes).unwrap();
    let driver = r#"
fn main() {
    use serde_json::json;
    use std::collections::HashMap;
    let source = HashMap::from([("a".to_string(), json!(1)), ("b".to_string(), json!(2))]);
    let other = HashMap::from([("b".to_string(), json!(3))]);
    Membership::compare(source.clone(), other.clone());
    Membership::probe(source.clone(), other.clone());
    Membership::allowed(source.clone(), vec!["a".to_string()]);
    assert_eq!(Membership::intersection(source, other), HashMap::from([("b".to_string(), json!(2))]));
}
"#;
    run_hash_driver("hash-membership", &rust, driver, false);
}

#[test]
fn standalone_writes_need_no_association_owner() {
    let source = roundhouse::emit::rust::emit_write_relation_library().unwrap();
    assert!(source.contains("pub fn update_all("));
    assert!(source.contains("pub fn delete_all("));
    for owner_only in ["joined_list_pred", "take_off_list", "whole_list", "self.reset("] {
        assert!(!source.contains(owner_only), "unexpected owner dependency: {owner_only}");
    }
}

#[test]
#[ignore = "runs the separately compiled write surface against SQLite"]
fn closed_writes_leave_the_read_only_host_unchanged() {
    let reads = roundhouse::emit::rust::emit_hash_relation_library().unwrap();
    assert!(!reads.contains("pub fn update_all("));
    assert!(!reads.contains("pub fn delete_all("));
    let source = roundhouse::emit::rust::emit_write_relation_library().unwrap();
    let driver = concat!(
        include_str!("../examples/standalone_relation/hash_driver.rs"),
        "\n",
        include_str!("../examples/standalone_relation/write_driver.rs")
    );
    run_driver("standalone-bulk-writes", &source, driver, true, &["test"]);
}

#[test]
#[ignore = "executes the standalone collection and creation contracts on SQLite"]
fn collection_records_survive_loading_and_creation() {
    use roundhouse::emit::rust::emit_collection_relation_library;
    let reads = emit_collection_relation_library(false).unwrap();
    assert!(!reads.contains("pub fn first_or_create("));
    let source = emit_collection_relation_library(true).unwrap();
    let driver = concat!(
        include_str!("../examples/standalone_relation/hash_driver.rs"),
        "\n",
        include_str!("../examples/standalone_relation/write_driver.rs"),
        "\n",
        include_str!("../examples/standalone_relation/collection_driver.rs")
    );
    run_driver("standalone-collections", &reads, driver, true, &["test", "collection_records"]);
    let creation = concat!(
        "\nmod hash_ext {\n",
        include_str!("../runtime/rust/hash_ext.rs"),
        "\n}\n",
        include_str!("../examples/standalone_relation/creation_driver.rs")
    );
    run_driver("standalone-creation", &source, &format!("{driver}{creation}"), true, &["test", "scoped_creation"]);
}

fn run_hash_driver(name: &str, source: &str, driver: &str, seed: bool) {
    run_driver(name, source, driver, seed, &["run"]);
}

fn run_driver(name: &str, source: &str, driver: &str, seed: bool, command: &[&str]) {
    let dir = scratch::dir(name);
    std::fs::write(dir.join("main.rs"), format!("{source}\n{driver}")).unwrap();
    std::fs::write(
        dir.join("Cargo.toml"),
        r#"
[package]
name = "scalar-read"
version = "0.1.0"
edition = "2024"
[[bin]]
name = "scalar-read"
path = "main.rs"
[dependencies]
serde_json = "1"
"#,
    )
    .unwrap();
    if seed {
        run(Command::new("sqlite3")
            .current_dir(&dir)
            .args(["entries.db", include_str!("../examples/standalone_relation/seed.sql")]));
    }
    let output = run(Command::new("cargo").current_dir(&dir).args(command).args([
        "--offline",
        "--quiet",
        "--target-dir",
        "target",
    ]));
    if let ["test", test] = command {
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("1 passed;"), "expected one test matching {test}: {stdout}");
    }
}
