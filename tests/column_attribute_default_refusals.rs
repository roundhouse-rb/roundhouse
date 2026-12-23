//! The `attribute :column, default:` shapes `ingest::column_attribute_defaults`
//! and the STI subclass pass do not take, so each stays a reported
//! declaration rather than a default read in the wrong context or order.
//! `emit_and_run::column_attribute_default` covers the shapes they do take.

#[path = "support/scratch.rs"]
mod scratch;
use std::fs;
use std::path::Path;
use std::process::Command;

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// One model per refused shape, each on a table of its own (`title` String, `published_at` datetime, `type`), its name
/// one whose table Rails names by adding an `s`.
const MODELS: &[(&str, &str, &str)] = &[
    // A receiverless call the class does not define publicly.
    ("Converter", "ApplicationRecord", "  attribute :title, default: -> { Integer(\"12\").to_s }\n"),
    // The class's instance variable, not the record's.
    ("Seeded", "ApplicationRecord", "  @seed = \"class seed\"\n  attribute :title, default: -> { @seed }\n"),
    // A block that rebinds `self`.
    ("Rebound", "ApplicationRecord", "  attribute :title, default: -> { String.instance_eval { name } }\n"),
    // A temporal column: modelled by the Ruby-family constructor (which formats the default), refused by a strict
    // target's (`stamped_temporal_default_is_modelled_on_ruby_and_refused_on_rust`).
    ("Stamped", "ApplicationRecord", "  attribute :published_at, :datetime, default: -> { Time.now }\n"),
    // The framework's configuration.
    ("Configured", "ApplicationRecord", "  attribute :title, default: -> { Rails.application.config.x.title }\n"),
    // STI subclasses whose base keeps Rails' order out of reach.
    ("OwnBase", "ApplicationRecord", ""),
    ("OwnConstructor", "OwnBase", "  attribute :title, default: \"child\"\n\n  def initialize(attrs = {})\n    super(attrs)\n  end\n"),
    ("CallbackBase", "ApplicationRecord", "  after_initialize :remember\n\n  def remember\n    @seen = title\n  end\n"),
    ("AfterCallback", "CallbackBase", "  attribute :title, default: \"child\"\n"),
    ("ScopedBase", "ApplicationRecord", "  default_scope { where(title: \"scoped\") }\n"),
    ("UnderScope", "ScopedBase", "  attribute :title, default: \"child\"\n"),
    ("ComputedBase", "ApplicationRecord", "  attribute :title, default: -> { seed }\n\n  def self.seed\n    \"seed\"\n  end\n"),
    ("OverComputed", "ComputedBase", "  attribute :title, default: \"child\"\n"),
    // A literal of another type than the column's, which Rails casts.
    ("Mistyped", "ApplicationRecord", "  attribute :published_at, default: \"2024-01-01\"\n  attribute :type, default: 12\n"),
    // A subclass default that would run through the base's own writer.
    ("WriterBase", "ApplicationRecord", "  def title=(value)\n    super(value.upcase)\n  end\n"),
    ("UnderWriter", "WriterBase", "  attribute :title, default: \"child\"\n"),
    // A sibling's constructor, which hydration's `HYDRATE_ATTRS` would reach.
    ("SharedBase", "ApplicationRecord", ""),
    ("OwnSibling", "SharedBase", "  def initialize(attrs = {})\n    super(attrs)\n  end\n"),
    ("NextToSibling", "SharedBase", "  attribute :title, default: \"child\"\n"),
];

fn tables() -> String {
    MODELS
        .iter()
        .filter(|(_, parent, _)| *parent == "ApplicationRecord")
        .map(|(name, _, _)| {
            format!(
                "  create_table \"{}\", force: :cascade do |t|\n    t.string \"title\", default: \"\", null: false\n    t.datetime \"published_at\"\n    t.string \"type\"\n  end\n",
                roundhouse_table(name)
            )
        })
        .collect()
}

fn roundhouse_table(name: &str) -> String {
    let mut snake = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_uppercase() && i > 0 {
            snake.push('_');
        }
        snake.push(c.to_ascii_lowercase());
    }
    format!("{snake}s")
}

#[test]
fn defaults_read_in_another_context_or_order_stay_reported() {
    let src = scratch::dir("roundhouse-column-default-refusals-src");
    let out = scratch::dir("roundhouse-column-default-refusals-out");
    write(&src, "Gemfile", "source \"https://rubygems.org\"\ngem \"rails\"\n");
    write(&src, "db/schema.rb", &format!("ActiveRecord::Schema.define do\n{}end\n", tables()));
    write(&src, "app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n");
    for (name, parent, body) in MODELS {
        write(&src, &format!("app/models/{}.rb", roundhouse_table(name).trim_end_matches('s')), &format!("class {name} < {parent}\n{body}end\n"));
    }
    let run = Command::new(env!("CARGO_BIN_EXE_roundhouse"))
        .args(["--target", "ruby", "--allow-unsupported", "--survey", "-o"])
        .arg(&out)
        .arg(&src)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&run.stderr);
    for model in ["Converter", "Seeded", "Rebound", "Configured", "Mistyped"] {
        assert!(stderr.contains(&format!("`attribute` in the body of `{model}` is not modelled")), "{model}: {stderr}");
    }
    for subclass in ["OwnConstructor", "AfterCallback", "UnderScope", "OverComputed", "UnderWriter", "NextToSibling"] {
        assert!(stderr.contains(&format!("`attribute` in the body of `{subclass}` is not modelled and is dropped")), "{subclass}: {stderr}");
    }
    let _ = fs::remove_dir_all(&src);
    let _ = fs::remove_dir_all(&out);
}

#[test]
fn stamped_temporal_default_is_modelled_on_ruby_and_refused_on_rust() {
    let src = scratch::dir("roundhouse-column-default-temporal-src");
    write(&src, "Gemfile", "source \"https://rubygems.org\"\ngem \"rails\"\n");
    write(&src, "db/schema.rb", &format!("ActiveRecord::Schema.define do\n{}end\n", tables()));
    write(&src, "app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n");
    let (name, parent, body) = MODELS.iter().find(|(n, _, _)| *n == "Stamped").unwrap();
    write(&src, &format!("app/models/{}.rb", roundhouse_table(name).trim_end_matches('s')), &format!("class {name} < {parent}\n{body}end\n"));
    let run = |target: &str| {
        let out = scratch::dir(&format!("roundhouse-column-default-temporal-{target}"));
        let run = Command::new(env!("CARGO_BIN_EXE_roundhouse"))
            .args(["--target", target, "--allow-unsupported", "-o"])
            .arg(&out)
            .arg(&src)
            .output()
            .unwrap();
        let _ = fs::remove_dir_all(&out);
        String::from_utf8_lossy(&run.stderr).into_owned()
    };
    let ruby = run("ruby");
    assert!(!ruby.contains("`attribute` in the body of `Stamped`") && !ruby.contains("over a date/time column"), "{ruby}");
    let rust = run("rust");
    assert!(rust.contains("`attribute :published_at, default:` over a date/time column is lowered for the Ruby-family targets only"), "{rust}");
    let _ = fs::remove_dir_all(&src);
}

/// An array column's type is its element's, which its default is not cast to.
#[test]
fn an_array_columns_default_is_not_cast_to_its_element() {
    let src = scratch::dir("roundhouse-column-default-array-src");
    let out = scratch::dir("roundhouse-column-default-array-out");
    write(&src, "Gemfile", "source \"https://rubygems.org\"\ngem \"rails\"\n");
    write(&src, "db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"posts\", force: :cascade do |t|\n    t.integer \"tag_ids\", array: true\n    t.integer \"score\"\n  end\nend\n");
    write(&src, "app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n");
    write(&src, "app/models/post.rb", "class Post < ApplicationRecord\n  attribute :tag_ids, default: -> { [1] }\n  attribute :score, default: -> { 1 + 1 }\nend\n");
    let run = Command::new(env!("CARGO_BIN_EXE_roundhouse"))
        .args(["--target", "ruby", "--allow-unsupported", "-o"])
        .arg(&out)
        .arg(&src)
        .output()
        .unwrap();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    let post = fs::read_to_string(out.join("app/models/post.rb")).unwrap();
    assert!(post.contains("__rh_attr_default_score") && !post.contains("__rh_attr_default_tag_ids"), "{post}");
    let _ = fs::remove_dir_all(&src);
    let _ = fs::remove_dir_all(&out);
}
