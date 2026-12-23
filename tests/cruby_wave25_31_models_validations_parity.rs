//! Wave 25-31 model/validation/ingest/object_extend parity:
//! - lazy `ActiveRecord::Relation` inverse seating (`_inversed_from`) + `has_one`/`belongs_to` writer seating
//! - `validates` unrolling inside `define_method` loops
//! - receiverless `has_many` `.new` inside model methods
//! - cross-class immutable constants (integers, frozen lists, frozen hash keys, ranges) & qualified `inclusion:` constants
//! - `ActiveModel::Model` synthesized `#invalid?`
//! - custom public 1-arg `def foo=` setters invoked in `initialize`
//! - uniqueness validator dirty guard skipping redundant SQL queries on unchanged persisted records
//! - `Class.new(Superclass) { def ... }` anonymous class hoisting in tests
#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn cruby_models_validations_ingest_and_object_extend_parity() {
    let app = emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define(version: 1) do
  create_table :authors do |t|
    t.string :name
    t.string :slug
    t.string :handle
    t.string :tier
    t.index :slug, unique: true
  end
  create_table :profiles do |t|
    t.integer :author_id
    t.string :bio
  end
  create_table :posts do |t|
    t.integer :author_id
    t.string :title
    t.string :status
  end
end
"#,
        )
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\nend\n",
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/models/tier_catalog.rb",
            r#"class TierCatalog
  TIERS = %w[free pro enterprise].freeze
  LIMITS = { free: 1, pro: 10, enterprise: 100 }.freeze
  MAX_NAME_LEN = 40
end
"#,
        )
        .write(
            "app/models/author.rb",
            r##"class Author < ApplicationRecord
  has_many :posts
  has_one :profile, inverse_of: :author

  validates :slug, uniqueness: true
  validates :handle, uniqueness: true, allow_nil: true
  validates :tier, inclusion: { in: TierCatalog::TIERS }, allow_nil: true
  validates :name, length: { maximum: TierCatalog::MAX_NAME_LEN }

  %i[name slug].each do |attr|
    validates attr, presence: true
    define_method(:"#{attr}_label") do
      public_send(attr).to_s.upcase
    end
  end

  def draft_post(title)
    posts.new(title: title, status: "draft")
  end
end
"##,
        )
        .write(
            "app/models/profile.rb",
            r#"class Profile < ApplicationRecord
  belongs_to :author, inverse_of: :profile
end
"#,
        )
        .write(
            "app/models/post.rb",
            r#"class Post < ApplicationRecord
  belongs_to :author
end
"#,
        )
        .write(
            "app/models/signup_form.rb",
            r#"class SignupForm
  include ActiveModel::Model
  include ActiveModel::Attributes

  attribute :email, :string
  attr_reader :normalized_code, :code_assigned

  validates :email, presence: true

  def code=(val)
    @code_assigned = true
    @normalized_code = val.nil? ? nil : val.strip.upcase
  end
end
"#,
        )
        .write(
            "app/models/base_runner.rb",
            r#"class BaseRunner
  def run_step
    "base"
  end
end
"#,
        )
        .write(
            "app/models/other_runner.rb",
            r#"class OtherRunner
  def run_step
    "other"
  end
end
"#,
        )
        .write(
            "test/models/models_validations_parity_test.rb",
            r#"require "test_helper"

class ModelsValidationsParityTest < ActiveSupport::TestCase
  test "unrolled validates, cross-class immutable constants, receiverless has_many new, and lazy inverse seating" do
    author = Author.new(name: "", slug: "ada")
    assert author.invalid?

    bad_tier = Author.new(name: "Ada", slug: "ada", tier: "bogus")
    assert bad_tier.invalid?

    too_long = Author.new(name: "a" * 41, slug: "ada")
    assert too_long.invalid?

    good = Author.create!(name: "Ada", slug: "ada", tier: "pro")
    assert_equal "ADA", good.name_label
    assert_equal "ADA", good.slug_label

    draft = good.draft_post("Notes")
    assert draft.new_record?
    assert_equal good.id, draft.author_id
    draft.save!

    # Lazy relation inverse seating: where does not load all posts eagerly,
    # and loaded posts have their inverse author seated.
    loaded = good.posts.where(status: "draft").to_a
    assert_equal 1, loaded.length
    assert_equal good.object_id, loaded.first.author.object_id

    # belongs_to writer seats has_one inverse
    profile = Profile.new(bio: "Mathematician")
    profile.author = good
    assert_equal profile.object_id, good.profile.object_id
  end

  test "ActiveModel#invalid? and custom 1-arg writer in initialize" do
    omitted = SignupForm.new(email: "a@b.com")
    assert_not omitted.invalid?
    assert_nil omitted.code_assigned

    explicit_nil = SignupForm.new(email: "a@b.com", code: nil)
    assert explicit_nil.code_assigned
    assert_nil explicit_nil.normalized_code

    form = SignupForm.new(email: "", code: "  ab-12 ")
    assert form.invalid?
    assert_equal "AB-12", form.normalized_code

    valid_form = SignupForm.new(email: "a@b.com", code: "ok")
    assert_not valid_form.invalid?
    assert_equal "OK", valid_form.normalized_code
  end

  test "uniqueness skips EXISTS only with covering unique index and keeps query without one" do
    author = Author.create!(name: "Grace", slug: "grace", handle: "ghopper", tier: "free")
    queries = []
    sub = ActiveSupport::Notifications.subscribe("sql.active_record") do |_n, _s, _f, _id, payload|
      queries << payload[:sql].to_s
    end
    begin
      author.name = "Grace Hopper"
      assert author.valid?
    ensure
      ActiveSupport::Notifications.unsubscribe(sub)
    end
    assert queries.none? { |sql| sql.include?("SELECT 1") && sql.include?("slug") }, "unexpected indexed uniqueness query: #{queries.inspect}"
    assert queries.any? { |sql| sql.include?("SELECT 1") && sql.include?("handle") }, "expected unindexed uniqueness query: #{queries.inspect}"
  end

  test "anonymous Class.new(Superclass) hoisted in tests" do
    custom_class = Class.new(BaseRunner) do
      def run_step
        "custom:" + super
      end
    end
    assert_equal "custom:base", custom_class.new.run_step
  end
end

class SecondAnonHostTest < ActiveSupport::TestCase
  class LocalBase
    def tag
      "local"
    end
  end

  test "hoisting in a second test class avoids constant collision and inner superclass stays inline" do
    other_sub = Class.new(OtherRunner) do
      def run_step
        "second:" + super
      end
    end
    assert_equal "second:other", other_sub.new.run_step

    inner_sub = Class.new(LocalBase) do
      def tag
        "wrapped:" + super
      end
    end
    assert_equal "wrapped:local", inner_sub.new.tag
  end
end
"#,
        );

    let run = app.run_test("test/models/models_validations_parity_test.rb");
    run.assert_passes();
}

#[test]
fn validates_loop_with_return_in_lambda_is_declined_not_invalid_syntax() {
    let (_emitted, errors) = emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema.define(version: 1) do\n  create_table :items do |t|\n    t.string :a\n    t.string :b\n  end\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/models/item.rb",
            r#"class Item < ApplicationRecord
  %i[a b].each do |attr|
    validates attr, presence: true, if: -> { return true }
  end
end
"#,
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(
        !errors.is_empty(),
        "expected validates loop with `return` in lambda to be declined cleanly, not unrolled into invalid syntax"
    );
}
