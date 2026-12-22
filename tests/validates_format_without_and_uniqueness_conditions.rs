//! `validates ..., format: { without: ... }` (and `validates_format_of ..., without: ...`)
//! and `validates ..., uniqueness: { conditions: -> { ... } }` (including 1-arity
//! `->(record) { ... }`, scopes, `case_sensitive: false`, and `allow_nil:` / `allow_blank:`).

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const SCHEMA: &str = r#"ActiveRecord::Schema[8.0].define(version: 1) do
  create_table "items" do |t|
    t.string "label"
    t.string "code"
    t.string "name"
    t.string "email"
    t.string "slug"
    t.string "kind"
    t.string "token"
    t.string "reassigned_key"
    t.string "exec_key"
    t.string "local_key_a"
    t.string "local_key_b"
    t.string "defined_key"
    t.string "bare_key"
    t.string "wrapped_key"
    t.integer "account_id"
    t.datetime "revoked_at"
    t.datetime "archived_at"
  end
end
"#;

const MODEL: &str = r#"class Item < ApplicationRecord
  scope :active, -> { where(revoked_at: nil) }

  def self.active_only
    where(revoked_at: nil)
  end

  def self.live_only
    active_only
  end

  validates :bare_key, uniqueness: { conditions: -> { active_only } }, allow_nil: true
  validates :wrapped_key, uniqueness: { conditions: -> { live_only } }, allow_nil: true

  validates :label, format: { without: /\p{Cntrl}/, message: "no control chars" }
  validates_format_of :code, without: /\s/, allow_blank: true

  validates :name, uniqueness: { conditions: -> { active } }, allow_nil: true
  validates :email, uniqueness: { conditions: -> { where(archived_at: nil) }, case_sensitive: false }, allow_nil: true
  validates :slug, uniqueness: { conditions: ->(record) { where(kind: record.kind) } }, allow_nil: true
  validates :reassigned_key, uniqueness: { conditions: ->(r) { r = r.kind; where(kind: r) } }, allow_nil: true
  validates :exec_key, uniqueness: { conditions: ->(r) { where(kind: r.instance_exec { kind }) } }, allow_nil: true
  validates :local_key_a, uniqueness: { conditions: ->(r) { k ||= r.kind; where(kind: k) } }, allow_nil: true
  validates :local_key_b, uniqueness: { conditions: ->(r) { k ||= "other"; where(kind: k) } }, allow_nil: true
  validates :defined_key, uniqueness: { conditions: ->(r) { where(kind: defined?(r.kind) ? "a" : "b") } }, allow_nil: true
  validates :token, uniqueness: { scope: :account_id, conditions: -> { active }, allow_nil: true }
end
"#;

#[test]
fn format_without_and_uniqueness_conditions_ingest_and_reject_invalid_forms() {
    let source = r#"class Check < ApplicationRecord
  scope :active, -> { where(revoked_at: nil) }

  validates :ok_without, format: { without: /\p{Cntrl}/ }
  validates_format_of :ok_macro, without: /\s/
  validates :bad_both, format: { with: /\Aa\z/, without: /\Ab\z/ }
  validates_format_of :bad_macro_both, with: /\Aa\z/, without: /\Ab\z/
  validates :ok_cond, uniqueness: { conditions: -> { active } }
  validates :ok_param, uniqueness: { conditions: ->(r) { where(kind: r.kind) } }
  validates :bad_arity, uniqueness: { conditions: ->(a, b) { active } }
  validates :bad_ivar, uniqueness: { conditions: -> { where(x: @y) } }
  validates :bad_ivar_assign, uniqueness: { conditions: -> { @name = "changed"; where(kind: "a") } }
  validates :bad_ivar_op_assign, uniqueness: { conditions: -> { @name ||= "changed"; where(kind: "a") } }
  validates :bad_ivar_multi_assign, uniqueness: { conditions: -> { @name, k = ["x", "a"]; where(kind: k) } }
  validates :bad_survey_class, uniqueness: { conditions: -> { where(kind: (class Tag; "a"; end)) } }
  validates :bad_return, uniqueness: { conditions: -> { return active } }
  validates :bad_non_lambda, uniqueness: { conditions: :active }
end
"#;
    roundhouse::ingest::survey::activate();
    let (model, diags) = roundhouse::ingest::prism::scope(|| {
        roundhouse::ingest::ingest_model(
            source.as_bytes(),
            "app/models/check.rb",
            &roundhouse::schema::Schema::default(),
            &Default::default(),
        )
        .unwrap()
        .unwrap()
    });
    let _ = roundhouse::ingest::survey::drain();
    let warnings: Vec<String> = diags
        .into_iter()
        .filter(|d| d.severity == roundhouse::diagnostic::Severity::Warning)
        .map(|d| d.message)
        .collect();

    let has_rule = |attr: &str| {
        model.body.iter().any(|item| matches!(item,
            roundhouse::dialect::ModelBodyItem::Validation { validation, .. }
                if validation.attribute.as_str() == attr && !validation.rules.is_empty()))
    };

    for attr in ["ok_without", "ok_macro", "ok_cond", "ok_param"] {
        assert!(has_rule(attr), "{attr} should lower: {warnings:?}");
        assert!(
            !warnings.iter().any(|w| w.contains(&format!("validates :{attr},")) || w.contains(&format!("validates_format_of :{attr},"))),
            "{attr} should not warn: {warnings:?}"
        );
    }

    for attr in [
        "bad_both",
        "bad_macro_both",
        "bad_arity",
        "bad_ivar",
        "bad_ivar_assign",
        "bad_ivar_op_assign",
        "bad_ivar_multi_assign",
        "bad_survey_class",
        "bad_return",
        "bad_non_lambda",
    ] {
        assert!(!has_rule(attr), "{attr} should stay a gap, not lower");
        assert!(
            warnings.iter().any(|w| w.contains(&format!(":{attr},"))),
            "{attr} should emit a warning: {warnings:?}"
        );
    }
}

#[test]
fn format_without_and_uniqueness_conditions_run_on_ruby() {
    let app = emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write("app/models/item.rb", MODEL);

    let probe = r#"
# 1. format: { without: /\p{Cntrl}/ } and validates_format_of :code, without: /\s/, allow_blank: true
ok = Item.new(label: "Clean label", code: "abc123")
raise "expected valid: #{ok.errors.full_messages}" unless ok.valid?

bad_label = Item.new(label: "bad\nline", code: "abc")
raise "expected invalid control char" if bad_label.valid?
raise "wrong msg: #{bad_label.errors[:label]}" unless bad_label.errors[:label] == ["no control chars"]

bad_code = Item.new(label: "ok", code: "has space")
raise "expected invalid space" if bad_code.valid?

blank_code = Item.new(label: "ok", code: "   ")
raise "expected blank code valid: #{blank_code.errors.full_messages}" unless blank_code.valid?

nil_label = Item.new(label: nil)
raise "expected nil label valid (to_s is empty): #{nil_label.errors.full_messages}" unless nil_label.valid?

# 2. uniqueness: { conditions: -> { active } }
revoked = Item.create!(label: "r1", name: "alpha", revoked_at: "2026-01-01 00:00:00")
active1 = Item.new(label: "a1", name: "alpha")
raise "revoked row must not block active name: #{active1.errors.full_messages}" unless active1.valid?
active1.save!

dup_active = Item.new(label: "a2", name: "alpha")
raise "active row must block duplicate name" if dup_active.valid?
raise "expected taken error on :name" if dup_active.errors[:name].empty?

# Updating the active row itself must remain valid
raise "self update must remain valid: #{active1.errors.full_messages}" unless active1.valid?

# 3. uniqueness: { conditions: -> { where(archived_at: nil) }, case_sensitive: false }
Item.create!(label: "e1", email: "User@Example.com", archived_at: "2026-01-01 00:00:00")
e_live = Item.new(label: "e2", email: "user@example.com")
raise "archived row must not block live email: #{e_live.errors.full_messages}" unless e_live.valid?
e_live.save!

e_dup = Item.new(label: "e3", email: "USER@EXAMPLE.COM")
raise "case-insensitive live email must collide" if e_dup.valid?

# 4. uniqueness: { conditions: ->(record) { where(kind: record.kind) } }
Item.create!(label: "s1", slug: "shared", kind: "a")
s_other = Item.new(label: "s2", slug: "shared", kind: "b")
raise "different kind must not collide: #{s_other.errors.full_messages}" unless s_other.valid?
s_other.save!

s_same = Item.new(label: "s3", slug: "shared", kind: "a")
raise "same kind must collide" if s_same.valid?

# 5. uniqueness: { scope: :account_id, conditions: -> { active }, allow_nil: true }
Item.create!(label: "t1", token: "tok", account_id: 1, revoked_at: "2026-01-01 00:00:00")
t_live = Item.new(label: "t2", token: "tok", account_id: 1)
raise "revoked token in same account must not collide: #{t_live.errors.full_messages}" unless t_live.valid?
t_live.save!

t_other_acct = Item.new(label: "t3", token: "tok", account_id: 2)
raise "other account must not collide: #{t_other_acct.errors.full_messages}" unless t_other_acct.valid?

t_same_acct = Item.new(label: "t4", token: "tok", account_id: 1)
raise "same account active token must collide" if t_same_acct.valid?

# 6. Parameter reassignment inside conditions lambda: ->(r) { r = r.kind; where(kind: r) }
Item.create!(label: "ra1", reassigned_key: "rk", kind: "alpha")
ra_other = Item.new(label: "ra2", reassigned_key: "rk", kind: "beta")
raise "different kind must not collide on reassigned param: #{ra_other.errors.full_messages}" unless ra_other.valid?
ra_same = Item.new(label: "ra3", reassigned_key: "rk", kind: "alpha")
raise "same kind must collide on reassigned param" if ra_same.valid?

# 7. Self-rebinding instance_exec inside conditions lambda: ->(r) { where(kind: r.instance_exec { kind }) }
Item.create!(label: "ex1", exec_key: "ek", kind: "alpha")
ex_other = Item.new(label: "ex2", exec_key: "ek", kind: "beta")
raise "different kind must not collide on instance_exec: #{ex_other.errors.full_messages}" unless ex_other.valid?
ex_same = Item.new(label: "ex3", exec_key: "ek", kind: "alpha")
raise "same kind must collide on instance_exec" if ex_same.valid?

# 8. Separate conditions must isolate local variable scopes (`k ||= r.kind` vs `k ||= "other"`).
Item.create!(label: "lk1", local_key_b: "lk", kind: "other")
lk_probe = Item.new(label: "lk2", local_key_a: "fresh_a", local_key_b: "lk", kind: "alpha")
raise "second condition must keep its own k='other' and catch duplicate" if lk_probe.valid?
raise "expected taken error on :local_key_b, got #{lk_probe.errors.to_hash}" if lk_probe.errors[:local_key_b].empty?

# 9. `defined?(r.kind)` inside conditions lambda must see the renamed parameter.
Item.create!(label: "df1", defined_key: "dk", kind: "a")
df_dup = Item.new(label: "df2", defined_key: "dk", kind: "z")
raise "defined?(r.kind) must pick 'a' and catch duplicate" if df_dup.valid?
raise "expected taken error on :defined_key, got #{df_dup.errors.to_hash}" if df_dup.errors[:defined_key].empty?

# 10. A bare class method in the condition runs on the uniqueness relation (its delegate is surveyed).
Item.create!(label: "bk1", bare_key: "bk", revoked_at: "2026-01-01 00:00:00")
bk_live = Item.new(label: "bk2", bare_key: "bk")
raise "revoked row must not block a bare-class-method condition: #{bk_live.errors.full_messages}" unless bk_live.valid?
bk_live.save!
bk_dup = Item.new(label: "bk3", bare_key: "bk")
raise "active row must block via the bare class method" if bk_dup.valid?

# 11. The same through a class method that only wraps the querying one.
Item.create!(label: "wk1", wrapped_key: "wk", revoked_at: "2026-01-01 00:00:00")
wk_live = Item.new(label: "wk2", wrapped_key: "wk")
raise "revoked row must not block a wrapped condition: #{wk_live.errors.full_messages}" unless wk_live.valid?
wk_live.save!
wk_dup = Item.new(label: "wk3", wrapped_key: "wk")
raise "active row must block via the wrapping class method" if wk_dup.valid?

puts "OK"
"#;

    let run = app.run_ruby(probe);
    assert!(run.errors.is_empty(), "emit errors: {:#?}", run.errors);
    run.assert_passes();
    assert_eq!(run.stdout.trim(), "OK", "stderr: {}", run.stderr);
}

#[test]
fn strict_target_uniqueness_conditions_gap_identifies_conditions_and_roda_uses_blank_object() {
    use std::collections::HashMap;
    use std::path::PathBuf;

    let mut tree: HashMap<PathBuf, Vec<u8>> = HashMap::new();
    tree.insert(PathBuf::from("db/schema.rb"), SCHEMA.as_bytes().to_vec());
    tree.insert(
        PathBuf::from("app/models/application_record.rb"),
        b"class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n".to_vec(),
    );
    tree.insert(
        PathBuf::from("app/models/item.rb"),
        r#"class Item < ApplicationRecord
  validates :code, format: { without: /[[:space:]]/, allow_blank: true, message: "bad %% sign" }
  validates :name, uniqueness: { conditions: -> { where(archived_at: nil) } }
end
"#
        .as_bytes()
        .to_vec(),
    );
    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest");
    roundhouse::analyze::Analyzer::new(&app).analyze(&mut app);

    let gaps = roundhouse::lower::relation_residue::uniqueness_gaps_for_target(
        &app,
        roundhouse::build_target::BuildTarget::Rust,
    );
    let cond_gap = gaps
        .iter()
        .find(|d| d.message.contains("validates :name, uniqueness:"))
        .expect("expected strict-target uniqueness gap for :name");
    assert!(
        cond_gap.message.contains("conditions:"),
        "expected gap message to identify conditions:, got: {}",
        cond_gap.message
    );

    let roda_files = roundhouse::emit::roda::emit(&app);
    let item_rb = roda_files
        .iter()
        .find(|f| f.path.ends_with("item.rb"))
        .map(|f| f.content.as_str())
        .expect("expected emitted roda item.rb");
    assert!(
        item_rb.contains("!db.send(:blank_object?, __val)"),
        "expected Roda without + allow_blank to call db.send(:blank_object?, __val), got:\n{item_rb}"
    );
    assert!(
        item_rb.contains("\"bad % sign\"") && !item_rb.contains("\"bad %% sign\""),
        "expected Roda without message to normalize %% to %, got:\n{item_rb}"
    );
    // A conditioned uniqueness is left out on Roda with a warning, not written unconditional.
    assert!(!item_rb.contains("validates_unique :name"), "Roda wrote the conditioned uniqueness unconditionally:\n{item_rb}");
    let roda_gaps = roundhouse::lower::relation_residue::uniqueness_gaps_for_target(
        &app,
        roundhouse::build_target::BuildTarget::Roda,
    );
    assert!(
        roda_gaps.iter().any(|d| d.message.contains("validates :name, uniqueness:") && d.message.contains("conditions:")),
        "expected a Roda gap for the conditioned uniqueness, got: {roda_gaps:#?}"
    );
}
