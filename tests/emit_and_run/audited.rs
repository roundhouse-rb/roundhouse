//! The Ruby half of `support/audited_app.rs`.

use roundhouse::project::BuildTarget;

use super::audited_app::{app, files, oracle, script};

#[test]
fn an_audited_model_writes_the_gem_s_rows() {
    let run = app().run_ruby(&script());
    run.assert_passes();
    assert!(run.stdout.contains("audited passed"), "{}", run.stdout);
}

/// The expected lines are what the installed gem answers now.
#[test]
fn the_gem_answers_the_expected_lines() {
    oracle(&["--check"]);
}

fn refused(model: &str, initializer: &str) -> String {
    let own = [("app/models/user.rb", model), ("config/initializers/zz_audited.rb", initializer)];
    let tree = files().into_iter().filter(|(path, _)| *path != "app/models/user.rb").chain(own);
    let tree = tree.map(|(path, text)| (std::path::PathBuf::from(path), text.as_bytes().to_vec())).collect();
    roundhouse::ingest::ingest_app_from_tree(tree).err().map(|e| e.to_string()).unwrap_or_default()
}

/// Each spelling of the table and of the app's own class is read as the one in `support/audited`.
#[test]
fn the_table_and_the_class_are_found_however_they_are_written() {
    let mut lost = Vec::new();
    for (table, class) in [
        ("create_table \"audits\", force: :cascade do |t|", "class ShopAudit < Audited::Audit\n"),
        ("create_table :audits do |t|", "class ShopAudit < ::Audited::Audit; "),
        ("create_table(\"audits\") do |t|", "class ShopAudit <\n  Audited::Audit\n"),
    ] {
        let tree = files().into_iter().map(|(path, text)| {
            let text = text.replace("create_table('audits', force: :cascade) do |t|", table).replace("class ShopAudit < Audited::Audit # the app's own\n", class);
            (std::path::PathBuf::from(path), text.into_bytes())
        });
        if let Err(e) = roundhouse::ingest::ingest_app_from_tree(tree.collect()) {
            lost.push(format!("{table} {class}: {e}"));
        }
    }
    assert!(lost.is_empty(), "{}", lost.join("\n"));
}

/// An app whose schema is SQL, or its migrations alone, has the gem's model too; one whose superclass is a value's does not.
#[test]
fn the_table_is_found_in_whatever_the_schema_is_read_from() {
    let audits = include_str!("../support/audited/schema.rb").split("  end\n").next().unwrap().split_once('\n').unwrap().1;
    let sql = "CREATE TABLE public.audits (id bigint NOT NULL, action character varying, auditable_id bigint, auditable_type character varying, associated_id bigint, associated_type character varying, audited_changes jsonb, comment character varying, created_at timestamp without time zone, remote_address character varying, request_uuid character varying, user_id bigint, user_type character varying, username character varying, version integer DEFAULT 0);\nCREATE TABLE public.shops (id bigint NOT NULL, name character varying);\n";
    let migration = format!("class CreateAudits < ActiveRecord::Migration[8.1]\n  def change\n{audits}  end\n    create_table :shops do |t|\n      t.string :name\n    end\n  end\nend\n");
    let read = |schema: (&str, &str), class: &str| {
        let tree = [
            ("Gemfile.lock", super::audited_app::LOCK),
            schema,
            ("config/initializers/audited.rb", "Audited.config { |config| config.audit_class = \"ShopAudit\" }\n"),
            ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n"),
            ("app/models/shop.rb", "class Shop < ApplicationRecord\n  audited\nend\n"),
            ("app/models/shop_audit.rb", class),
        ];
        let tree = tree.map(|(path, text)| (std::path::PathBuf::from(path), text.as_bytes().to_vec()));
        roundhouse::ingest::ingest_app_from_tree(tree.into_iter().collect()).err().map(|e| e.to_string()).unwrap_or_default()
    };
    let class = "class ShopAudit < Audited::Audit\nend\n";
    assert_eq!(read(("db/structure.sql", sql), class), "");
    assert_eq!(read(("db/migrate/20250101000000_create_audits.rb", &migration), class), "");
    assert_eq!(read(("db/migrate-2010/20100101000000_create_audits.rb", &migration), class), "");
    let other = read(("db/structure.sql", sql), "class ShopAudit < namespace::Audited::Audit\nend\n");
    assert!(other.contains("ShopAudit"), "{other}");
}

/// A later migration that drops the table leaves the app without the gem's model.
#[test]
fn a_dropped_table_brings_no_model() {
    let tree = |last: &str| {
        let files = [
            ("Gemfile.lock", super::audited_app::LOCK),
            ("db/migrate/1_create_audits.rb", "class CreateAudits < ActiveRecord::Migration[8.1]\n  def change\n    create_table :audits do |t|\n      t.json :audited_changes\n    end\n  end\nend\n"),
            ("db/migrate/2_last.rb", last),
            ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n"),
        ];
        let app = roundhouse::ingest::ingest_app_from_tree(files.map(|(path, text)| (std::path::PathBuf::from(path), text.as_bytes().to_vec())).into_iter().collect());
        app.expect("the app ingests").models.iter().any(|m| m.name.0.as_str() == "Audited::Audit")
    };
    assert!(tree("class Last < ActiveRecord::Migration[8.1]\n  def change\n    add_column :audits, :version, :integer\n  end\nend\n"));
    assert!(!tree("class Last < ActiveRecord::Migration[8.1]\n  def up\n    drop_table :audits\n  end\nend\n"));
}

#[test]
fn what_is_not_modelled_is_reported() {
    let model = |body: &str| format!("class User < ApplicationRecord\n  {body}\nend\n");
    let mut silent = Vec::new();
    for (body, why) in [
        ("audited max_audits: 5", "`max_audits:` is not modelled"),
        ("audited if: :name", "`if:` is not modelled"),
        ("audited comment_required: true", "`comment_required:` is not modelled"),
        ("audited(**OPTIONS)", "its options are not written out"),
        ("audited associated_with: :nothing", "names no association or method"),
        ("audited\n  def after_audit = nil", "its `after_audit` is not modelled"),
        ("audited\n  encrypts :name", "it encrypts a column"),
    ] {
        let refused = refused(&model(body), "");
        if !refused.contains(why) {
            silent.push(format!("{body}: {refused}"));
        }
    }
    for (setting, why) in [("Audited.max_audits = 3", "`max_audits` is not modelled"), ("Audited.config { |c| c.audit_class = \"Nothing\" }", "`Nothing` is not a class of `app/models`"), ("Audited.config { |c| c.ignored_attributes = COLUMNS }", "`ignored_attributes` is not written out")] {
        let refused = refused(&model("audited"), setting);
        if !refused.contains(why) {
            silent.push(format!("{setting}: {refused}"));
        }
    }
    assert!(silent.is_empty(), "{}", silent.join("\n"));
}

#[test]
fn a_method_not_carried_is_an_error() {
    let mut clean = Vec::new();
    for call in ["Shop.new.revisions", "Shop.new.revision(1)", "ShopAudit.new.undo", "ShopAudit.audited_classes", "ShopAudit.collection_cache_key", "Shop.non_audited_columns = []"] {
        let errors = app().write("app/models/caller.rb", &format!("class Caller\n  def self.run = {call}\nend\n")).emit(BuildTarget::Ruby).1;
        if errors.is_empty() {
            clean.push(call);
        }
    }
    assert!(clean.is_empty(), "{clean:?}");
}

/// The controller's `current_user`, a concern's private method, the address and the request's id, as the gem's Sweeper stores them.
#[test]
fn an_audit_names_the_request_s_user() {
    let run = app()
        .write("config/routes.rb", "Rails.application.routes.draw do\n  post \"/shops\", to: \"shops#create\"\n  post \"/plain\", to: \"plain#create\"\nend\n")
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\n  skip_forgery_protection\n\n  include Signed\nend\n",
        )
        .write(
            "app/controllers/concerns/signed.rb",
            "module Signed\n  extend ActiveSupport::Concern\n\n  private\n\n  def current_user\n    RunCount.add\n    @current_user ||= User.find_by(name: params[:user])\n  end\nend\n",
        )
        .write("config/initializers/other.rb", "Rails.application.config.after_initialize do |config|\n  config.log_level = :debug if config.respond_to?(:log_level=)\nend\n")
        .write("app/models/run_count.rb", "class RunCount\n  @runs = 0\n  def self.runs = @runs\n  def self.add = @runs += 1\nend\n")
        .write("app/controllers/shops_controller.rb", "class ShopsController < ApplicationController\n  def create\n    Shop.create!(name: \"web\") if params[:save]\n    head :created\n  end\nend\n")
        .write("app/controllers/plain_controller.rb", "class PlainController < ActionController::Base\n  skip_forgery_protection\n\n  def create\n    Shop.create!(name: \"plain\")\n    head :created\n  end\nend\n")
        .write(
            "test/controllers/shops_controller_test.rb",
            r#"require "test_helper"

class ShopsControllerTest < ActionDispatch::IntegrationTest
  test "who, where from and which request" do
    user = User.create!(name: "ann")
    post "/shops", params: { user: "ann" }
    assert_equal 0, RunCount.runs
    post "/shops", params: { user: "ann", save: "1" }
    audit = ShopAudit.order(:id).last
    assert_equal ["User", user.id], [audit.user_type, audit.user_id]
    assert_equal "ann", audit.user.name
    assert_equal "127.0.0.1", audit.remote_address
    assert_equal 36, audit.request_uuid.length
    post "/plain"
    audit = ShopAudit.order(:id).last
    assert_nil audit.user
    assert_equal "127.0.0.1", audit.remote_address
    Shop.create!(name: "no request")
    audit = ShopAudit.order(:id).last
    assert_nil audit.user
    assert_nil audit.remote_address
  end
end
"#,
        )
        .run_test("test/controllers/shops_controller_test.rb");
    run.assert_passes();
}

#[test]
fn audited_instance_methods_redacted_constant_is_available() {
    let run = app()
        .write(
            "app/models/redaction_check.rb",
            "class RedactionCheck\n  PLACEHOLDER = Audited::Auditor::AuditedInstanceMethods::REDACTED\n  def self.value = PLACEHOLDER\nend\n",
        )
        .run_ruby("raise \"got #{RedactionCheck.value.inspect}\" unless RedactionCheck.value == \"[REDACTED]\"\nputs \"redacted_ok\"\n");
    run.assert_passes();
    assert!(run.stdout.contains("redacted_ok"), "{}", run.stdout);
}

#[test]
fn audited_redacted_constant_survives_without_audits_table_and_on_reopen() {
    let without_table = super::emit_and_run::real_blog()
        .write("Gemfile.lock", "GEM\n  specs:\n    audited (5.8.0)\n")
        .write(
            "app/models/redaction_check.rb",
            "class RedactionCheck\n  def self.value = Audited::Auditor::AuditedInstanceMethods::REDACTED\nend\n",
        )
        .run_ruby("raise \"got #{RedactionCheck.value.inspect}\" unless RedactionCheck.value == \"[REDACTED]\"\nputs \"no_table_ok\"\n");
    without_table.assert_passes();
    assert!(without_table.stdout.contains("no_table_ok"), "{}", without_table.stdout);

    let reopened = app()
        .write(
            "app/models/audited/auditor/audited_instance_methods.rb",
            "module Audited\n  module Auditor\n    module AuditedInstanceMethods\n      def self.custom_placeholder = REDACTED\n    end\n  end\nend\n",
        )
        .run_ruby("got = Audited::Auditor::AuditedInstanceMethods.custom_placeholder\nraise \"got #{got.inspect}\" unless got == \"[REDACTED]\"\nputs \"reopened_ok\"\n");
    reopened.assert_passes();
    assert!(reopened.stdout.contains("reopened_ok"), "{}", reopened.stdout);

    let overridden = app()
        .write(
            "app/models/audited/auditor/audited_instance_methods.rb",
            "module Audited\n  module Auditor\n    module AuditedInstanceMethods\n      REDACTED = \"[CUSTOM]\"\n    end\n  end\nend\n",
        )
        .run_ruby("got = Audited::Auditor::AuditedInstanceMethods::REDACTED\nraise \"got #{got.inspect}\" unless got == \"[CUSTOM]\"\nputs \"override_ok\"\n");
    overridden.assert_passes();
    assert!(overridden.stdout.contains("override_ok"), "{}", overridden.stdout);
}

#[test]
fn base_typed_receiver_can_read_and_write_audit_comment_when_audited_is_locked() {
    let run = app()
        .write(
            "app/models/comment_tagger.rb",
            "module CommentTagger\n  #: (ActiveRecord::Base record) -> String?\n  def self.tag(record)\n    return nil unless record.respond_to?(:audit_comment=)\n    record.audit_comment = [\"tagged\", record.audit_comment].compact.join(\": \")\n    record.audit_comment\n  end\nend\n",
        )
        .run_ruby("shop = Shop.new(name: \"a\")\nshop.audit_comment = \"orig\"\ngot = CommentTagger.tag(shop)\nraise \"got #{got.inspect}\" unless got == \"tagged: orig\"\nputs \"tagger_ok\"\n");
    run.assert_passes();
    assert!(run.stdout.contains("tagger_ok"), "{}", run.stdout);
}
