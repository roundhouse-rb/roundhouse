//! Exercise the query policy at the CLI boundary and in the residue ledger.
#[path = "support/prerequisite.rs"]
mod prerequisite;
#[path = "support/scratch.rs"]
mod scratch;

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::lower::arel::QueryOptimization;
use std::fs;
use std::process::Command;

const APP: &[(&str, &str)] = &[
    (
        "app/models/application_record.rb",
        "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n",
    ),
    (
        "app/models/article.rb",
        r#"class Article < ApplicationRecord
  def self.featured_count
    Article.where(title: "Ruby").count
  end
end
"#,
    ),
    (
        "db/schema.rb",
        r#"ActiveRecord::Schema.define do
  create_table "articles" do |t|
    t.string "title", null: false
  end
end
"#,
    ),
    (
        "config/routes.rb",
        "Rails.application.routes.draw do\nend\n",
    ),
];

fn write_app(dir: &std::path::Path) -> std::path::PathBuf {
    let input = dir.join("input");
    for (name, body) in APP {
        let path = input.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    input
}

#[test]
fn ruby_cli_keeps_optimized_reads_by_default() {
    let dir = scratch::dir("query-policy");
    let input = write_app(&dir);
    let body = |label: &str, flags: &[&str]| {
        let out = dir.join(label);
        let result = Command::new(env!("CARGO_BIN_EXE_roundhouse"))
            .args(["--target", "ruby"])
            .args(flags)
            .arg(&input)
            .arg("-o")
            .arg(&out)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let model = fs::read_to_string(out.join("app/models/article.rb")).unwrap();
        model
            .split_once("def self.featured_count\n")
            .unwrap()
            .1
            .split_once("\n  end")
            .unwrap()
            .0
            .to_owned()
    };
    let default = body("default", &[]);
    assert!(
        default.contains("SELECT COUNT(*) FROM articles WHERE title"),
        "{default}"
    );
    assert_eq!(body("on", &["--query-optimization", "on"]), default);
    let off = body("off", &["--query-optimization=off"]);
    assert!(!off.contains("SELECT "), "{off}");
    assert!(
        off.contains("ActiveRecord::Relation.new(Article).where(") && off.contains(".count"),
        "{off}"
    );

    if !Command::new("ruby")
        .args(["-rsqlite3", "-e", "1"])
        .status()
        .is_ok_and(|s| s.success())
    {
        prerequisite::missing("ruby with the sqlite3 gem not available");
        return;
    }
    for label in ["on", "off"] {
        let run = Command::new("ruby")
            .current_dir(dir.join(label))
            .arg("-e")
            .arg(r#"
require File.expand_path("main", Dir.pwd)
Main.configure_default_adapter!
Db.exec("INSERT INTO articles (title) VALUES ('Ruby'), ('C'), ('Ruby')")
raise "wrong count" unless Article.featured_count == 2
"#)
            .output()
            .unwrap();
        assert!(run.status.success(), "{label}: {}", String::from_utf8_lossy(&run.stderr));
    }
}

#[test]
fn the_ledger_uses_the_same_query_policy_as_emission() {
    let count = || {
        let mut app = ingest_app_from_tree(
            APP.iter()
                .map(|(name, body)| ((*name).into(), body.as_bytes().to_vec()))
                .collect(),
        )
        .unwrap();
        roundhouse::session::analyze_and_lower(&mut app)
            .iter()
            .filter(|d| d.message.contains("relation chain stays dynamic"))
            .count()
    };
    assert_eq!(QueryOptimization::Off.with(count), 1);
    assert_eq!(count(), 0);
}

#[test]
fn cli_rejects_unknown_policies_and_unsupported_modes() {
    for flags in [
        &["--target", "ruby", "--query-optimization=maybe"][..],
        &["--target", "rust", "--query-optimization=off"],
        &["--target", "ruby", "--query-optimization"],
        &["--site", "--query-optimization=off"],
        &["--archives", "ruby,rust", "--query-optimization=off"],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_roundhouse"))
            .args(flags)
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(
            String::from_utf8_lossy(&result.stderr).starts_with("roundhouse: --query-optimization")
        );
    }
}
