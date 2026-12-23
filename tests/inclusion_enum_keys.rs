//! `validates :attr, inclusion: { in: <enum plural>.keys }` — an enum the
//! class body declared, whose `keys` are its labels — folds to that list,
//! as an `in:` list constant does. Before, the call was "inclusion: in: not
//! supported". The enum may be named through the class (`Login.statuses`).
//! Rails validates the label; the lowered check reads the stored value, so
//! it lists what those labels store. Answers are activerecord 8.1.4's
//! (`rails_answers_the_table`, `rails_answers_the_stored_value_script`).

#[path = "support/prerequisite.rs"]
mod prerequisite;
#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

use std::process::Command;

const MODEL: &str = r#"class Login < ApplicationRecord
  enum :method_name, { password: "password", otp: "otp" }
  enum :channel, { web: "web", app: "app" }

  validates :method_name, inclusion: { in: method_names.keys }
  validates :channel, inclusion: { in: self.channels.keys }
end
"#;

/// `(method_name, channel)` → error messages.
const CASES: &[(&str, &str, &str)] = &[
    ("nil", "nil", r#"["Method name is not included in the list", "Channel is not included in the list"]"#),
    (r#""password""#, r#""web""#, "[]"),
    (":otp", r#""app""#, "[]"),
    (r#""otp""#, "nil", r#"["Channel is not included in the list"]"#),
];

fn assertions() -> String {
    CASES
        .iter()
        .map(|(m, c, want)| {
            format!(
                "l = Login.new(method_name: {m}, channel: {c})\nl.valid?\ngot = messages(l).inspect\nraise %q({m}/{c}: ) + got unless got == {want:?}\n"
            )
        })
        .collect()
}

fn app(model: &str) -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"logins\", force: :cascade do |t|\n    t.string \"method_name\"\n    t.string \"channel\"\n    t.integer \"status\"\n  end\nend\n",
        )
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/login.rb", model)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
}

#[test]
fn the_ruby_target_checks_an_enums_keys_as_rails_does() {
    app(MODEL)
        .run_ruby(&format!("def messages(r)\n  r.errors\nend\n{}puts \"PASS\"\n", assertions()))
        .assert_passes();
}

/// Enums that store something other than their label, named through the
/// class, bare, and as a literal list of labels.
const STORED_MODEL: &str = r#"class Parcel < ApplicationRecord
  enum :status, { active: 1, inactive: 2 }
  enum :size, { small: "S", large: "L" }
  enum :zone, { dry: "dry", cold: "cold" }
  enum :kind, { box: 0, tube: 1, bag: 2 }
  enum :grade, { good: 1, bad: 2 }
  enum :color, { red: 1, blue: 2 }

  validates :status, presence: true, inclusion: { in: Parcel.statuses.keys }
  validates :size, inclusion: { in: sizes.keys }
  validates :zone, inclusion: { in: ::Parcel.zones.keys }, allow_nil: true
  validates :kind, inclusion: { in: %w[box tube] }
  validates :grade, exclusion: { in: ["bad"] }
  validates :color, inclusion: { in: Parcel.colors.keys }

  def color = super
end
"#;

const STORED_SCRIPT: &str = r##"
def check(want, **attrs)
  parcel = Parcel.new(**{ status: "active", size: "small", zone: "dry", kind: "box", grade: "good", color: "red" }.merge(attrs))
  parcel.valid?
  got = messages(parcel)
  raise "#{attrs.inspect}: #{got.inspect}" unless got == want
end
check([])
check([], status: :inactive, size: :large, zone: "cold", kind: :tube, color: :blue)
check([], status: 2, size: "L", kind: 1)
check([], zone: nil, grade: nil)
check(["Status can't be blank", "Status is not included in the list"], status: nil)
check(["Size is not included in the list"], size: nil)
check(["Kind is not included in the list"], kind: "bag")
check(["Kind is not included in the list"], kind: nil)
check(["Grade is reserved"], grade: :bad)
check(["Color is not included in the list"], color: nil)
saved = Parcel.create!(status: "inactive", size: "large", kind: "tube", grade: "good", color: "blue")
again = Parcel.find(saved.id)
raise "reloaded: #{messages(again).inspect}" unless again.valid? && again.status == "inactive" && again.size == "large"
"##;

const STORED_COLUMNS: &str = "t.integer :status; t.string :size; t.string :zone; t.integer :kind; t.integer :grade; t.integer :color";

#[test]
fn an_enum_that_stores_another_value_is_checked_by_its_label() {
    app(MODEL)
        .write(
            "db/schema.rb",
            &format!("ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"parcels\", force: :cascade do |t|\n    {}\n  end\nend\n", STORED_COLUMNS.replace("; ", "\n    ")),
        )
        .remove("app/models/login.rb")
        .write("app/models/parcel.rb", STORED_MODEL)
        .run_ruby(&format!("def messages(r)\n  r.errors\nend\n{STORED_SCRIPT}"))
        .assert_passes();
}

/// The warnings `validates` gets for `model` over `column`.
fn gaps(column: &str, model: &str) -> Vec<String> {
    gaps_beside(column, model, "")
}

/// As `gaps`, beside an initializer.
fn gaps_beside(column: &str, model: &str, initializer: &str) -> Vec<String> {
    let schema = format!("ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"logins\", force: :cascade do |t|\n    {column}\n  end\nend\n");
    let tree = [
        ("db/schema.rb", schema.as_str()),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n"),
        ("app/models/login.rb", model),
        ("config/initializers/patch.rb", initializer),
        ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
    ];
    roundhouse::ingest::survey::activate();
    let (app, _) = roundhouse::ingest::prism::scope(|| {
        roundhouse::ingest::ingest_app_from_tree(tree.into_iter().map(|(p, s)| (std::path::PathBuf::from(p), s.as_bytes().to_vec())).collect())
    });
    let mut out: Vec<String> = roundhouse::ingest::survey::drain().into_iter().map(|e| e.to_string()).collect();
    let app = app.expect("ingest");
    out.extend(
        roundhouse::lower::validations::presence_gaps_for_target(&app, roundhouse::project::BuildTarget::Ruby)
            .into_iter()
            .chain(roundhouse::lower::validations::enum_alias_gaps_for_target(&app, roundhouse::project::BuildTarget::Ruby))
            .map(|d| d.message),
    );
    out
}

/// A NOT NULL column with no default starts at 0 here, where Rails reads
/// nil. That passes the check when a listed label stores 0, so it is
/// reported.
#[test]
fn an_unassigned_not_null_enum_that_reads_as_a_label_is_reported() {
    let model = |mapping: &str| format!("class Login < ApplicationRecord\n  enum :status, {mapping}\n  validates :status, inclusion: {{ in: Login.statuses.keys }}\nend\n");
    let zero = model("{ draft: 0, live: 1 }");
    let reported = gaps("t.integer \"status\", null: false", &zero);
    assert!(reported.iter().any(|m| m.contains("starts at 0")), "{reported:?}");
    for (column, model) in [
        ("t.integer \"status\", null: false, default: 0", zero.clone()),
        ("t.integer \"status\"", zero.clone()),
        ("t.integer \"status\", null: false", model("{ draft: 1, live: 2 }")),
    ] {
        let reported = gaps(column, &model);
        assert!(reported.is_empty(), "{column}: {reported:?}");
    }
}

/// A class method the model writes over the enum's answers `keys` itself.
#[test]
fn a_redefined_enum_method_stays_a_gap() {
    let reported = gaps(
        "t.integer \"status\"",
        "class Login < ApplicationRecord\n  enum :status, { draft: 1, live: 2 }\n  def self.statuses = { \"draft\" => 1 }\n  validates :status, inclusion: { in: Login.statuses.keys }\nend\n",
    );
    assert!(reported.iter().any(|m| m.contains("inclusion: in")), "{reported:?}");
}

/// So does it for the bare and `self.` reads, which name the same method.
#[test]
fn a_redefined_enum_method_read_bare_stays_a_gap() {
    for redefinition in [
        "def self.statuses = { \"draft\" => 1 }",
        "class << self\n    def statuses = { \"draft\" => 1 }\n  end",
        "define_singleton_method(:statuses) { { \"draft\" => 1 } }",
    ] {
        for read in ["statuses", "self.statuses"] {
            let reported = gaps(
                "t.integer \"status\"",
                &format!("class Login < ApplicationRecord\n  enum :status, {{ draft: 1, live: 2 }}\n  {redefinition}\n  validates :status, inclusion: {{ in: {read}.keys }}\nend\n"),
            );
            assert!(reported.iter().any(|m| m.contains("inclusion: in")), "{redefinition} / {read}: {reported:?}");
        }
    }
}

/// Other class-level code, or a concern's enum of the same name, is no
/// redefinition of the model's own.
#[test]
fn a_bare_read_beside_other_class_code_still_folds() {
    let model = "class Login < ApplicationRecord\n  enum :status, { draft: 1, live: 2 }\n  class << self\n    attr_accessor :label\n    def other = 1\n  end\n  validates :status, inclusion: { in: statuses.keys }\nend\n";
    let concern = "module Staged\n  extend ActiveSupport::Concern\n  included do\n    enum :status, { a: 1 }\n  end\nend\n";
    let reported = gaps_beside("t.integer \"status\"", model, concern);
    assert!(reported.is_empty(), "{reported:?}");
}

/// Two labels over one stored value: the slot no longer says which was
/// assigned, so a list with only one of them is reported, and that label
/// is not checked as the value they share.
#[test]
fn a_list_that_splits_labels_sharing_a_value_is_reported() {
    let model = |rule: &str| format!("class Login < ApplicationRecord\n  enum :status, {{ early: 1, late: 1, other: 3 }}\n  validates :status, {rule}\nend\n");
    for rule in ["inclusion: { in: %w[late other] }", "exclusion: { in: %w[late] }"] {
        let reported = gaps("t.integer \"status\"", &model(rule));
        assert!(reported.iter().any(|m| m.contains("same value")), "{rule}: {reported:?}");
    }
    for rule in ["inclusion: { in: statuses.keys }", "inclusion: { in: %w[early late] }", "exclusion: { in: %w[other] }"] {
        let reported = gaps("t.integer \"status\"", &model(rule));
        assert!(reported.is_empty(), "{rule}: {reported:?}");
    }
    // Rails validates through a reader the model writes, and so does the check.
    let reader = model("inclusion: { in: %w[late] }").replace("\nend\n", "\n  def status = super\nend\n");
    assert!(gaps("t.integer \"status\"", &reader).is_empty());
}

#[test]
fn a_label_sharing_its_value_with_an_unlisted_one_does_not_let_that_one_pass() {
    app("class Login < ApplicationRecord\n  enum :status, { early: 1, late: 1, other: 3 }\n  validates :status, inclusion: { in: %w[late other] }\nend\n")
        .run_ruby("raise \"early passed\" if Login.new(status: \"early\").valid?\nraise \"other refused\" unless Login.new(status: \"other\").valid?\nputs \"PASS\"\n")
        .assert_passes();
}

/// A singleton opened on some object the pass can't name (as gems do) says
/// nothing about the model's own enum; one that defines the enum's method
/// by name may.
#[test]
fn an_unrelated_singleton_does_not_refuse_the_models_own_enum() {
    let model = "class Login < ApplicationRecord\n  enum :status, { draft: 1, live: 2 }\n  validates :status, inclusion: { in: Login.statuses.keys }\nend\n";
    let reported = gaps_beside("t.integer \"status\"", model, "class << Object.new\n  def label = \"x\"\nend\n");
    assert!(reported.is_empty(), "{reported:?}");
    let reported = gaps_beside("t.integer \"status\"", model, "def Login.statuses = {}\n");
    assert!(reported.iter().any(|m| m.contains("inclusion")), "{reported:?}");
}

/// The table itself, against activerecord 8.1.4 on sqlite3.
#[test]
fn rails_answers_the_table() {
    rails_agrees("t.string :method_name; t.string :channel; t.integer :status", "logins", MODEL, &assertions());
}

#[test]
fn rails_answers_the_stored_value_script() {
    rails_agrees(STORED_COLUMNS, "parcels", STORED_MODEL, STORED_SCRIPT);
}

fn rails_agrees(columns: &str, table: &str, model: &str, asserts: &str) {
    let probe = r#"gem "activerecord", "8.1.4"; require "active_record"; require "sqlite3""#;
    if !Command::new("ruby").args(["-e", probe]).status().is_ok_and(|s| s.success()) {
        prerequisite::missing("ruby with activerecord 8.1.4 and sqlite3 not available");
        return;
    }
    let script = format!(
        r##"gem "activerecord", "8.1.4"
require "active_record"
require "sqlite3"
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Schema.verbose = false
ActiveRecord::Schema.define do
  create_table(:{table}) {{ |t| {columns} }}
end
class ApplicationRecord < ActiveRecord::Base
  primary_abstract_class
end
{model}
def messages(r)
  r.errors.full_messages
end
{asserts}puts "Rails agrees"
"##
    );
    let output = Command::new("ruby").arg("-e").arg(&script).output().expect("ruby is on PATH");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("Rails agrees"),
        "activerecord 8.1.4 disagrees\n=== stdout ===\n{stdout}\n=== stderr ===\n{stderr}"
    );
}
