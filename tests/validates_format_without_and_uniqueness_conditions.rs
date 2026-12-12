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
    t.integer "account_id"
    t.datetime "revoked_at"
    t.datetime "archived_at"
  end
end
"#;

const MODEL: &str = r#"class Item < ApplicationRecord
  scope :active, -> { where(revoked_at: nil) }

  validates :label, format: { without: /\p{Cntrl}/, message: "no control chars" }
  validates_format_of :code, without: /\s/, allow_blank: true

  validates :name, uniqueness: { conditions: -> { active } }, allow_nil: true
  validates :email, uniqueness: { conditions: -> { where(archived_at: nil) }, case_sensitive: false }, allow_nil: true
  validates :slug, uniqueness: { conditions: ->(record) { where(kind: record.kind) } }, allow_nil: true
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

    for attr in ["bad_both", "bad_macro_both", "bad_arity", "bad_ivar", "bad_return", "bad_non_lambda"] {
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

puts "OK"
"#;

    let run = app.run_ruby(probe);
    assert!(run.errors.is_empty(), "emit errors: {:#?}", run.errors);
    run.assert_passes();
    assert_eq!(run.stdout.trim(), "OK", "stderr: {}", run.stderr);
}
