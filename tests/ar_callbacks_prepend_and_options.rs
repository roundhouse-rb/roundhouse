//! ActiveRecord callback enhancements:
//! - `prepend: true` on `before_*` callbacks (including running ahead of `dependent: :destroy`
//!   so `throw :abort` prevents deleting children, and matching ActiveSupport's per-target LIFO
//!   prepend order for `before_destroy :a, :b, prepend: true`)
//! - `after_commit ..., on: %i[create update]` (and single-element array `on: %i[create]`)
//! - `if:` / `unless:` / `on:` / `prepend:` options on block and lambda-argument callbacks
//! - `after_touch` (symbol and block/lambda forms)

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const SCHEMA: &str = r#"ActiveRecord::Schema[8.0].define(version: 1) do
  create_table "parents" do |t|
    t.string "name"
    t.string "visibility"
    t.string "note"
    t.boolean "locked", default: false
    t.datetime "updated_at"
  end

  create_table "children" do |t|
    t.integer "parent_id"
    t.string "label"
  end
end
"#;

const PARENT_MODEL: &str = r#"class Parent < ApplicationRecord
  has_many :children, dependent: :destroy

  before_destroy :log_base
  before_destroy :log_a, :log_b, prepend: true
  before_destroy :refuse_when_locked, prepend: true

  before_save -> { self.note = "private_note" }, if: -> { visibility == "private" }
  after_save { @save_touched = true }
  after_commit :record_save_commit, on: %i[create update], if: -> { @save_touched }
  after_update_commit -> { EVENTS << "update_lambda:#{name}" }, if: -> { name == "updated" }
  after_commit -> { EVENTS << "commit_lambda:#{name}" }, unless: :quiet?
  after_touch :note_touch, unless: -> { @blind_touch }

  EVENTS = []

  def quiet?
    visibility == "quiet"
  end

  def blind_touch!
    @blind_touch = true
    touch
    @blind_touch = false
  end

  private

  def log_base
    EVENTS << "bd:base"
  end

  def log_a
    EVENTS << "bd:a"
  end

  def log_b
    EVENTS << "bd:b"
  end

  def refuse_when_locked
    EVENTS << "bd:guard"
    if locked
      errors.add(:base, "locked")
      throw :abort
    end
  end

  def record_save_commit
    @save_touched = nil
    EVENTS << "save_commit:#{name}"
  end

  def note_touch
    EVENTS << "touched:#{name}"
  end
end
"#;

const CHILD_MODEL: &str = r#"class Child < ApplicationRecord
  belongs_to :parent
end
"#;

#[test]
fn callbacks_prepend_options_and_after_touch_run_on_ruby() {
    let app = emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write("app/models/parent.rb", PARENT_MODEL)
        .write("app/models/child.rb", CHILD_MODEL);

    let probe = r#"
# 1. before_save lambda with if:, after_commit on: %i[create update], after_commit lambda unless:
p1 = Parent.create!(name: "one", visibility: "private", locked: true)
raise "before_save lambda if: failed: #{p1.note.inspect}" unless p1.note == "private_note"
raise "unexpected create events: #{Parent::EVENTS.inspect}" unless Parent::EVENTS == ["save_commit:one", "commit_lambda:one"]

Parent::EVENTS.clear
p2 = Parent.create!(name: "silent", visibility: "quiet", locked: false)
raise "before_save lambda if: should skip: #{p2.note.inspect}" unless p2.note.nil?
raise "unless: :quiet? should skip commit_lambda: #{Parent::EVENTS.inspect}" unless Parent::EVENTS == ["save_commit:silent"]

# 2. after_update_commit lambda with if:
Parent::EVENTS.clear
p1.update!(name: "updated")
raise "unexpected update events: #{Parent::EVENTS.inspect}" unless Parent::EVENTS == ["save_commit:updated", "update_lambda:updated", "commit_lambda:updated"]

# 3. after_touch with unless: -> { @blind_touch } (Rails touch also fires update/commit callbacks)
Parent::EVENTS.clear
p1.touch
raise "touch should fire after_touch first: #{Parent::EVENTS.inspect}" unless Parent::EVENTS == ["touched:updated", "update_lambda:updated", "commit_lambda:updated"]

Parent::EVENTS.clear
p1.blind_touch!
raise "blind_touch should skip after_touch: #{Parent::EVENTS.inspect}" unless Parent::EVENTS == ["update_lambda:updated", "commit_lambda:updated"]

# 4. before_destroy prepend: true halts BEFORE dependent: :destroy
Child.create!(parent_id: p1.id, label: "keep_me")
Parent::EVENTS.clear
res = p1.destroy
raise "locked parent should not be destroyed" if res
raise "dependent child must survive aborted destroy" unless Child.where(parent_id: p1.id).count == 1
raise "guard must run first: #{Parent::EVENTS.inspect}" unless Parent::EVENTS == ["bd:guard"]

# 5. Unlocked destroy runs prepend chain in exact ActiveRecord LIFO order ahead of base + does NOT fire on: %i[create update]
p1.update!(locked: false)
Parent::EVENTS.clear
p1.destroy!
raise "dependent child must be deleted on successful destroy" unless Child.where(parent_id: p1.id).count == 0
expected_destroy = ["bd:guard", "bd:b", "bd:a", "bd:base", "commit_lambda:updated"]
raise "unexpected destroy order: #{Parent::EVENTS.inspect}" unless Parent::EVENTS == expected_destroy

puts "OK"
"#;

    let run = app.run_ruby(probe);
    assert!(run.errors.is_empty(), "emit errors: {:#?}", run.errors);
    run.assert_passes();
    assert_eq!(run.stdout.trim(), "OK", "stderr: {}", run.stderr);
}

#[test]
fn unsupported_callback_prepend_and_on_combinations_stay_declined() {
    let source = r#"class BadCallbacks < ApplicationRecord
  after_save :x, prepend: true
  after_create_commit :x, on: :create
  after_commit :x, on: []
  after_touch :x, on: :create
  before_save -> { 1 }, if: [:a, :b]
  after_save -> { 1 }, prepend: true
  def x; end
end
"#;
    let schema = r#"ActiveRecord::Schema[8.0].define(version: 1) do
  create_table "bad_callbacks" do |t|
    t.string "name"
  end
end
"#;
    let (_, errors) = emit_and_run::empty_app()
        .write("db/schema.rb", schema)
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write("app/models/bad_callbacks.rb", source)
        .emit(roundhouse::project::BuildTarget::Ruby);
    for hook in ["after_save", "after_create_commit", "after_commit", "after_touch", "before_save"] {
        assert!(
            errors.iter().any(|e| e.contains(&format!("`{hook}`"))),
            "expected `{hook}` to be reported unsupported; got: {errors:#?}"
        );
    }
}

#[test]
fn condition_lambda_capturing_outer_local_stays_declined() {
    let source = r#"class CapturedCond < ApplicationRecord
  enabled = true
  before_save(if: -> { enabled }) { self.name = "x" }
  after_save(if: ->(r) { enabled && r.name == "x" }) { self.name = "y" }
end
"#;
    let schema = r#"ActiveRecord::Schema[8.0].define(version: 1) do
  create_table "captured_conds" do |t|
    t.string "name"
  end
end
"#;
    let (_, errors) = emit_and_run::empty_app()
        .write("db/schema.rb", schema)
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write("app/models/captured_cond.rb", source)
        .emit(roundhouse::project::BuildTarget::Ruby);
    for hook in ["before_save", "after_save"] {
        assert!(
            errors.iter().any(|e| e.contains(&format!("`{hook}`"))),
            "expected `{hook}` with captured outer local in condition lambda to stay declined; got: {errors:#?}"
        );
    }
}

#[test]
fn condition_lambda_defined_record_or_outer_stays_declined_while_defined_method_substitutes() {
    let schema = r#"ActiveRecord::Schema[8.0].define(version: 1) do
  create_table "defined_conds" do |t|
    t.string "name"
  end
end
"#;
    let (_, errors) = emit_and_run::empty_app()
        .write("db/schema.rb", schema)
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/models/defined_cond.rb",
            r#"class DefinedCond < ApplicationRecord
  outer = true
  before_save(if: ->(r) { defined?(r) }) { self.name = "x" }
  after_save(if: -> { defined?(outer) }) { self.name = "y" }
end
"#,
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    for hook in ["before_save", "after_save"] {
        assert!(
            errors.iter().any(|e| e.contains(&format!("`{hook}`"))),
            "expected `{hook}` with defined?(record/outer) to stay declined; got: {errors:#?}"
        );
    }

    let app = emit_and_run::empty_app()
        .write("db/schema.rb", schema)
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/models/defined_cond.rb",
            r#"class DefinedCond < ApplicationRecord
  before_save(if: ->(r) { defined?(r.name) && r.name == "go" }) { self.name = "ran" }
end
"#,
        );
    let probe = r#"
rec = DefinedCond.create!(name: "go")
raise "expected callback to fire, got #{rec.name.inspect}" unless rec.name == "ran"
puts "OK"
"#;
    let run = app.run_ruby(probe);
    assert!(run.errors.is_empty(), "emit errors: {:#?}", run.errors);
    run.assert_passes();
    assert_eq!(run.stdout.trim(), "OK", "stderr: {}", run.stderr);
}
