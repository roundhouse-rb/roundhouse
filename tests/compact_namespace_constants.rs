//! A constant of a top-level compact class (`class Feeds::Catalog`) whose
//! namespace no file declares: Zeitwerk defines `Feeds` from the
//! directory, and the class only loads where `Feeds` exists, so the path
//! resolves and the constant folds where a body reads it. Before, the
//! unknown `Feeds` stopped the lookup, and `inclusion: { in:
//! Feeds::Catalog::KINDS }` was a "validation option not lowered" gap.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

#[test]
fn a_compact_class_constant_folds_without_its_namespace_declared() {
    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"kind\"\n  end\nend\n")
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/lib/feeds/catalog.rb", "class Feeds::Catalog\n  KINDS = %w[news blog].freeze\nend\n")
        .write("app/models/widget.rb", "class Widget < ApplicationRecord\n  validates :kind, inclusion: { in: Feeds::Catalog::KINDS }\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .run_ruby(
            r#"raise "news rejected" unless Widget.new(kind: "news").valid?
raise "other accepted" if Widget.new(kind: "other").valid?
puts "PASS"
"#,
        )
        .assert_passes();
}

/// Inside another body the compact path resolves lexically, so nothing
/// is assumed about the enclosing names there (`module Wrapper; class
/// Catalog::Kinds` reopens a top-level `Catalog`, not `Wrapper::Catalog`).
#[test]
fn a_nested_compact_path_assumes_no_namespace() {
    let tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = [
        ("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"kind\"\n  end\nend\n"),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n"),
        ("app/lib/wrapper.rb", "module Wrapper\n  class Catalog::Kinds\n    LIST = %w[news blog].freeze\n  end\nend\n"),
        ("app/models/widget.rb", "class Widget < ApplicationRecord\n  validates :kind, inclusion: { in: Wrapper::Catalog::Kinds::LIST }\nend\n"),
        ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
    ]
    .into_iter()
    .map(|(p, s)| (std::path::PathBuf::from(p), s.as_bytes().to_vec()))
    .collect();
    let app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest");
    let widget = app.models.iter().find(|m| m.name.0.as_str() == "Widget").expect("Widget");
    assert!(
        !format!("{:?}", widget.validations().collect::<Vec<_>>()).contains("\"news\""),
        "a nested compact path must not fold through an assumed namespace: {:?}",
        widget.validations().collect::<Vec<_>>()
    );
}

#[test]
fn derived_list_and_alias_of_escaped_foreign_constant_lower_as_live_inclusion() {
    let tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = [
        (
            "db/schema.rb",
            r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "comments", force: :cascade do |t|
    t.string "author_kind"
  end
  create_table "activities", force: :cascade do |t|
    t.string "actor_kind"
  end
  create_table "events", force: :cascade do |t|
    t.string "actor_kind"
  end
  create_table "requests", force: :cascade do |t|
    t.string "author_kind"
  end
end
"#,
        ),
        (
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        ),
        (
            "app/models/comment.rb",
            "class Comment < ApplicationRecord\n  AUTHOR_KINDS = %w[user agent api].freeze\nend\n",
        ),
        (
            "app/models/activity.rb",
            "class Activity < ApplicationRecord\n  ACTOR_KINDS = (Comment::AUTHOR_KINDS + %w[system]).freeze\n  validates :actor_kind, inclusion: { in: ACTOR_KINDS }\nend\n",
        ),
        (
            "app/models/event.rb",
            "class Event < ApplicationRecord\n  validates :actor_kind, inclusion: { in: Activity::ACTOR_KINDS }\nend\n",
        ),
        (
            "app/models/request.rb",
            "class Request < ApplicationRecord\n  AUTHOR_KINDS = Comment::AUTHOR_KINDS\n  validates :author_kind, inclusion: { in: AUTHOR_KINDS }\nend\n",
        ),
        (
            "app/services/schema_doc.rb",
            "class SchemaDoc\n  def self.expose\n    leaked = Comment::AUTHOR_KINDS\n    leaked\n  end\nend\n",
        ),
        ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
    ]
    .into_iter()
    .map(|(p, s)| (std::path::PathBuf::from(p), s.as_bytes().to_vec()))
    .collect();
    let app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest");
    for model_name in ["Activity", "Event", "Request"] {
        let model = app
            .models
            .iter()
            .find(|m| m.name.0.as_str() == model_name)
            .unwrap_or_else(|| panic!("missing model {model_name}"));
        let rules = format!("{:?}", model.validations().collect::<Vec<_>>());
        assert!(
            rules.contains("InclusionCall"),
            "{model_name} must lower inclusion against live derived/aliased constant, got: {rules}"
        );
    }
}

#[test]
fn non_namespace_constant_writes_do_not_block_live_inclusion_lists() {
    let base: Vec<(&str, &str)> = vec![
        (
            "db/schema.rb",
            r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "boards", force: :cascade do |t|
    t.string "memory_mode"
  end
  create_table "script_runs", force: :cascade do |t|
    t.string "mode"
  end
  create_table "change_requests", force: :cascade do |t|
    t.string "kind"
  end
end
"#,
        ),
        (
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        ),
        (
            "app/models/memory_store.rb",
            "class MemoryStore\n  MODES = %w[none solo all].freeze\n  def self.piece_max = 65536\nend\n",
        ),
        (
            "app/models/board.rb",
            "class Board < ApplicationRecord\n  validates :memory_mode, inclusion: { in: MemoryStore::MODES }\nend\n",
        ),
        (
            "app/models/step_column.rb",
            "class StepColumn\n  SCRIPT_MODES = %w[automation validation].freeze\n  MONITOR_MODE = \"monitor\".freeze\n  RUN_MODES = [ *SCRIPT_MODES, MONITOR_MODE ].freeze\nend\n",
        ),
        (
            "app/models/script_run.rb",
            "class ScriptRun < ApplicationRecord\n  validates :mode, inclusion: { in: StepColumn::RUN_MODES }\nend\n",
        ),
        (
            "app/models/change_op.rb",
            "module ChangeOp\n  KINDS = %w[update move].freeze\n  def self.run(kind, payload)\n    raise ArgumentError unless KINDS.include?(kind)\n    send(kind, payload)\n  end\nend\n",
        ),
        (
            "app/models/change_request.rb",
            "class ChangeRequest < ApplicationRecord\n  ITEMS = { \"StepColumn\" => StepColumn }.freeze\n  validates :kind, inclusion: { in: ChangeOp::KINDS }\nend\n",
        ),
        (
            "app/models/disk_sweep.rb",
            "class DiskSweep\n  KINDS = { \"tmp\" => \"Temp\" }.freeze\n  Line = Data.define(:kind) do\n    def label = DiskSweep.label(kind)\n  end\n  def self.label(kind) = KINDS.fetch(kind, kind)\nend\n",
        ),
        (
            "app/services/doc_tool.rb",
            "class DocTool\n  DESCRIPTION = \"up to #{MemoryStore.piece_max / 1024} KB\".freeze\n  INPUT_SCHEMA = { mode: MemoryStore::MODES, script_mode: StepColumn::SCRIPT_MODES }.freeze\n  def self.leak = (x = MemoryStore::MODES; y = StepColumn::SCRIPT_MODES; [x, y])\nend\n",
        ),
        (
            "app/services/path_tool.rb",
            "class PathTool\n  INPUT_SCHEMA = { path: Rails.root.join(\"x\"), repo: ENV.fetch(\"REPO\", \"a\") }.freeze\nend\n",
        ),
        (
            "config/initializers/boot_env.rb",
            "module AppSettings\n  URL = ENV.fetch(\"APP_URL\", \"http://localhost\").freeze\n  ROOT = Rails.root.join(\"storage\")\n  def self.encode(x) = JSON.generate(x)\nend\n",
        ),
        ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
    ];
    let tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = base
        .iter()
        .map(|(p, s)| (std::path::PathBuf::from(p), s.as_bytes().to_vec()))
        .collect();
    let app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest");
    for model_name in ["Board", "ScriptRun", "ChangeRequest"] {
        let model = app
            .models
            .iter()
            .find(|m| m.name.0.as_str() == model_name)
            .unwrap_or_else(|| panic!("missing model {model_name}"));
        let rules = format!("{:?}", model.validations().collect::<Vec<_>>());
        assert!(
            rules.contains("InclusionCall"),
            "{model_name} must lower inclusion against live constant despite non-namespace writes and boot framework calls, got: {rules}"
        );
    }

    // A real boot mutation of the constant itself MUST still block live inclusion.
    let mut boot_mut_tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = base
        .iter()
        .map(|(p, s)| (std::path::PathBuf::from(p), s.as_bytes().to_vec()))
        .collect();
    boot_mut_tree.insert(
        std::path::PathBuf::from("config/initializers/mutate_modes.rb"),
        b"MemoryStore::MODES << \"extra\"\n".to_vec(),
    );
    let boot_mut_app = roundhouse::ingest::ingest_app_from_tree(boot_mut_tree).expect("ingest");
    let board_mut = boot_mut_app
        .models
        .iter()
        .find(|m| m.name.0.as_str() == "Board")
        .expect("Board");
    assert!(
        board_mut.validations().next().is_none(),
        "boot initializer mutating MemoryStore::MODES must still block live inclusion"
    );

    // Reflective reopen through a container holding the class MUST still block live inclusion.
    let mut reopened_tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = base
        .iter()
        .map(|(p, s)| (std::path::PathBuf::from(p), s.as_bytes().to_vec()))
        .collect();
    reopened_tree.insert(
        std::path::PathBuf::from("app/services/mutator.rb"),
        b"class Mutator\n  def self.run = ChangeRequest::ITEMS[\"StepColumn\"].class_eval(\"RUN_MODES = %w[x]\")\nend\n".to_vec(),
    );
    let reopened_app = roundhouse::ingest::ingest_app_from_tree(reopened_tree).expect("ingest");
    let script_run = reopened_app
        .models
        .iter()
        .find(|m| m.name.0.as_str() == "ScriptRun")
        .expect("ScriptRun");
    assert!(
        script_run.validations().next().is_none(),
        "reflective reopen via container holding StepColumn must block live inclusion"
    );
}

#[test]
fn unrelated_nested_value_const_does_not_taint_stdlib_boot_call() {
    let base: Vec<(&str, &str)> = vec![
        (
            "db/schema.rb",
            r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "boards", force: :cascade do |t|
    t.string "memory_mode"
  end
end
"#,
        ),
        (
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        ),
        (
            "app/models/memory_store.rb",
            "class MemoryStore\n  MODES = %w[none solo all].freeze\nend\n",
        ),
        (
            "app/models/board.rb",
            "class Board < ApplicationRecord\n  validates :memory_mode, inclusion: { in: MemoryStore::MODES }\nend\n",
        ),
        // An unrelated library/gem defines a nested value constant named `JSON`
        // and another constant references both `JSON` and `MemoryStore::MODES`
        // through a shared schema name.
        (
            "app/lib/schema_validator/content.rb",
            "module SchemaValidator\n  module Content\n    JSON = proc { |x| x }\n  end\nend\n",
        ),
        (
            "app/services/mode_tool.rb",
            "class ModeTool\n  INPUT_SCHEMA = { mode: MemoryStore::MODES, codec: SchemaValidator::Content::JSON }.freeze\n  def self.leak = (x = MemoryStore::MODES; x)\nend\n",
        ),
        (
            "config/initializers/app_tokens.rb",
            "module AppTokens\n  def self.encode(payload) = JSON.generate(payload)\n  def self.decode(raw) = JSON.parse(raw)\nend\n",
        ),
        ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
    ];

    let tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = base
        .iter()
        .map(|(p, s)| (std::path::PathBuf::from(p), s.as_bytes().to_vec()))
        .collect();
    let app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest");
    let board = app.models.iter().find(|m| m.name.0.as_str() == "Board").expect("Board");
    let rules = format!("{:?}", board.validations().collect::<Vec<_>>());
    assert!(
        rules.contains("InclusionCall"),
        "nested SchemaValidator::Content::JSON must not cause JSON.generate in AppTokens to taint boot_taint, got: {rules}"
    );

    // A boot initializer that reaches MemoryStore::MODES via `include` in a
    // later-sorting initializer must still taint `MODES` and block live inclusion.
    let mut included_tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = base
        .iter()
        .map(|(p, s)| (std::path::PathBuf::from(p), s.as_bytes().to_vec()))
        .collect();
    included_tree.insert(
        std::path::PathBuf::from("app/lib/mode_helper.rb"),
        b"module ModeHelper\n  MODES = MemoryStore::MODES\nend\n".to_vec(),
    );
    included_tree.insert(
        std::path::PathBuf::from("config/initializers/a_mutate.rb"),
        b"module BootMutator\n  def self.patch = MODES << \"extra\"\nend\n".to_vec(),
    );
    included_tree.insert(
        std::path::PathBuf::from("config/initializers/z_include.rb"),
        b"module BootMutator\n  include ModeHelper\nend\n".to_vec(),
    );
    let included_app = roundhouse::ingest::ingest_app_from_tree(included_tree).expect("ingest");
    let board_inc = included_app.models.iter().find(|m| m.name.0.as_str() == "Board").expect("Board");
    assert!(
        board_inc.validations().next().is_none(),
        "boot mutation reaching MODES via an included module must still block live inclusion"
    );

    // A boot initializer mutating a constant inside `class << self` must stay
    // conservative and block live inclusion.
    let mut sclass_tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = base
        .iter()
        .map(|(p, s)| (std::path::PathBuf::from(p), s.as_bytes().to_vec()))
        .collect();
    sclass_tree.insert(
        std::path::PathBuf::from("app/lib/mode_helper.rb"),
        b"module ModeHelper\n  MODES = MemoryStore::MODES\nend\n".to_vec(),
    );
    sclass_tree.insert(
        std::path::PathBuf::from("config/initializers/sclass_mutate.rb"),
        b"module BootSclass\n  class << self\n    include ModeHelper\n    MODES << \"extra\"\n  end\nend\n".to_vec(),
    );
    let sclass_app = roundhouse::ingest::ingest_app_from_tree(sclass_tree).expect("ingest");
    let board_sc = sclass_app.models.iter().find(|m| m.name.0.as_str() == "Board").expect("Board");
    assert!(
        board_sc.validations().next().is_none(),
        "boot mutation inside class << self must still block live inclusion"
    );

    // 1. Reopening a namespace alias (`Alias = MemoryStore; module Alias; MODES << ...`)
    // must conservatively taint `MODES`.
    let mut alias_tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = base
        .iter()
        .map(|(p, s)| (std::path::PathBuf::from(p), s.as_bytes().to_vec()))
        .collect();
    alias_tree.insert(
        std::path::PathBuf::from("config/initializers/alias_mutate.rb"),
        b"StoreAlias = MemoryStore\nmodule StoreAlias\n  MODES << \"extra\"\nend\n".to_vec(),
    );
    let alias_app = roundhouse::ingest::ingest_app_from_tree(alias_tree).expect("ingest");
    let board_alias = alias_app.models.iter().find(|m| m.name.0.as_str() == "Board").expect("Board");
    assert!(
        board_alias.validations().next().is_none(),
        "boot mutation inside reopened namespace alias must block live inclusion"
    );

    // 2. Inside `class << self`, an unrelated namespace named `MODES` must not
    // mask a mutation of `MODES`.
    let mut collide_tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = base
        .iter()
        .map(|(p, s)| (std::path::PathBuf::from(p), s.as_bytes().to_vec()))
        .collect();
    collide_tree.insert(
        std::path::PathBuf::from("app/lib/other/modes.rb"),
        b"module Other\n  module MODES\n  end\nend\n".to_vec(),
    );
    collide_tree.insert(
        std::path::PathBuf::from("config/initializers/sclass_collide.rb"),
        b"class MemoryStore\n  class << self\n    MODES << \"extra\"\n  end\nend\n".to_vec(),
    );
    let collide_app = roundhouse::ingest::ingest_app_from_tree(collide_tree).expect("ingest");
    let board_collide = collide_app.models.iter().find(|m| m.name.0.as_str() == "Board").expect("Board");
    assert!(
        board_collide.validations().next().is_none(),
        "unknown-scope fallback must be value-first even when an unrelated namespace shares leaf name MODES"
    );

    // 3. A namespace declared in a later boot file must not suppress an earlier
    // boot file's mutation of an outer value constant.
    let mut later_ns_tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = base
        .iter()
        .map(|(p, s)| (std::path::PathBuf::from(p), s.as_bytes().to_vec()))
        .collect();
    later_ns_tree.insert(
        std::path::PathBuf::from("config/initializers/a_mutate.rb"),
        b"class MemoryStore\n  module Inner\n    MODES << \"extra\"\n  end\nend\n".to_vec(),
    );
    later_ns_tree.insert(
        std::path::PathBuf::from("config/initializers/z_namespace.rb"),
        b"module MemoryStore::Inner\n  module MODES\n  end\nend\n".to_vec(),
    );
    let later_ns_app = roundhouse::ingest::ingest_app_from_tree(later_ns_tree).expect("ingest");
    let board_later = later_ns_app.models.iter().find(|m| m.name.0.as_str() == "Board").expect("Board");
    assert!(
        board_later.validations().next().is_none(),
        "later boot namespace declaration must not suppress earlier boot mutation"
    );

    // 4. An included module declaring namespace `Codecs::JSON` must not collide
    // with unrelated value constant `SchemaValidator::Content::JSON`.
    let mut anc_ns_tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = base
        .iter()
        .map(|(p, s)| (std::path::PathBuf::from(p), s.as_bytes().to_vec()))
        .collect();
    anc_ns_tree.insert(
        std::path::PathBuf::from("app/lib/codecs.rb"),
        b"module Codecs\n  module JSON\n  end\nend\n".to_vec(),
    );
    anc_ns_tree.insert(
        std::path::PathBuf::from("config/initializers/app_tokens.rb"),
        b"module AppTokens\n  include Codecs\n  def self.encode(payload) = JSON.generate(payload)\nend\n".to_vec(),
    );
    let anc_ns_app = roundhouse::ingest::ingest_app_from_tree(anc_ns_tree).expect("ingest");
    let board_anc = anc_ns_app.models.iter().find(|m| m.name.0.as_str() == "Board").expect("Board");
    let rules_anc = format!("{:?}", board_anc.validations().collect::<Vec<_>>());
    assert!(
        rules_anc.contains("InclusionCall"),
        "ancestor namespace Codecs::JSON must not falsely match unrelated SchemaValidator::Content::JSON, got: {rules_anc}"
    );
}
