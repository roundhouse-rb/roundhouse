//! End-to-end tests for Wave 16 CRuby parity fixes:
//!  1. `normalizes` lambda parameter reassignment (`items = items.map { ... }`)
//!  2. `Model#update!` string-keyed attrs normalization
//!  3. Direct `has_one` reader memoization (1 query across repeated reads, cleared on reload)
//!  4. `ActiveModel::Model` `def self.model_name` i18n attribute lookup + `config/i18n_translations`
//!  5. Non-output ERB block wrapper (`<% TimingWrapper.span(...) do %> ... HTML ... <% end %>`)
//!  6. Form builder `f.text_field :col, **dynamic_opts_helper(...)` (including `value: nil`)
//!  7. Carried `test/support/` module `Model.prepend(Mod) unless Model.ancestors.include?(Mod)`
//!  8. Test class helper `def helper(arg = @default, **extra)` keeping keyword-rest ABI
//!  9. Controller `around_action` declaration order + block `before_action` indirect `halt_check`
//! 10. Encrypted model `_attributes_snapshot` rescuing corrupt ciphertext lazily on hydration
//! 11. `ActiveSupport::Logger::SimpleFormatter` default, `ActionText::Content#attachables`,
//!     and `ActionController::Base#response_body.sum(&:bytesize)`

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const SCHEMA: &str = r##"ActiveRecord::Schema[8.1].define(version: 2026_12_20_000001) do
  create_table "articles", force: :cascade do |t|
    t.string "title"
    t.text "body"
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end

  create_table "comments", force: :cascade do |t|
    t.string "commenter"
    t.text "body"
    t.integer "article_id", null: false
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end

  create_table "items", force: :cascade do |t|
    t.string "title"
    t.string "note"
    t.json "options", default: [], null: false
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end

  create_table "profiles", force: :cascade do |t|
    t.integer "item_id", null: false
    t.string "label"
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end

  create_table "secrets", force: :cascade do |t|
    t.string "name"
    t.text "token"
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end

  create_table "active_storage_blobs", force: :cascade do |t|
    t.string "key", null: false
    t.string "filename", null: false
    t.string "content_type"
    t.text "metadata"
    t.string "service_name", null: false
    t.bigint "byte_size", null: false
    t.string "checksum"
    t.datetime "created_at", null: false
    t.index ["key"], name: "index_active_storage_blobs_on_key", unique: true
  end

  create_table "active_storage_attachments", force: :cascade do |t|
    t.string "name", null: false
    t.string "record_type", null: false
    t.bigint "record_id", null: false
    t.bigint "blob_id", null: false
    t.datetime "created_at", null: false
  end

  create_table "active_storage_variant_records", force: :cascade do |t|
    t.bigint "blob_id", null: false
    t.string "variation_digest", null: false
  end
end
"##;

const APPLICATION_RB: &str = r##"require_relative "boot"
require "rails/all"

module Blog
  class Application < Rails::Application
    config.load_defaults 8.1
    config.i18n.default_locale = :"pt-BR"
    config.active_record.encryption.primary_key = "0123456789abcdef0123456789abcdef"
    config.active_record.encryption.deterministic_key = "fedcba9876543210fedcba9876543210"
    config.active_record.encryption.key_derivation_salt = "abcdef0123456789abcdef0123456789"
  end
end
"##;

const PT_BR_LOCALE: &str = r##"pt-BR:
  activemodel:
    attributes:
      item:
        steps: "Etapas"
        note: "Observação"
  wave16:
    hello: "Olá mundo"
"##;

const ITEM_MODEL: &str = r##"class Item < ApplicationRecord
  has_one :profile, dependent: :destroy

  normalizes :options, with: ->(items) {
    items = Array(items).map { |v| v.to_s.strip }
    items.reject(&:empty?)
  }
end
"##;

const ENCRYPTION_INITIALIZER: &str = r##"generator = ActiveSupport::KeyGenerator.new(
  Rails.application.secret_key_base,
  hash_digest_class: OpenSSL::Digest::SHA256
)

ActiveRecord::Encryption.configure(
  primary_key: generator.generate_key("app active record encryption primary key", 32),
  deterministic_key: generator.generate_key("app active record encryption deterministic key", 32),
  key_derivation_salt: generator.generate_key("app active record encryption key derivation salt", 32)
)
"##;

const PROFILE_MODEL: &str = r##"class Profile < ApplicationRecord
  belongs_to :item
end
"##;

const SECRET_MODEL: &str = r##"class Secret < ApplicationRecord
  encrypts :token
end
"##;

const ITEM_FORM_MODEL: &str = r##"class ItemForm
  include ActiveModel::Model
  include ActiveModel::Attributes

  attribute :steps, :string
  attribute :note, :string

  validate :check_steps

  def self.model_name
    ActiveModel::Name.new(self, nil, "Item")
  end

  private

  def check_steps
    errors.add(:steps, "precisa ter ao menos uma") if steps.blank?
  end
end
"##;

const TIMING_WRAPPER_MODEL: &str = r##"class TimingWrapper
  def self.events
    @events ||= []
  end

  def self.reset!
    @events = []
  end

  def self.span(name)
    events << :"start_#{name}"
    yield
  ensure
    events << :"end_#{name}"
  end
end
"##;

const PICKER_HELPER: &str = r##"module PickerHelper
  def picker_input(list_id, aria: {}, data: {}, **options)
    options.merge(
      role: "combobox",
      autocomplete: "off",
      aria: aria.merge(controls: list_id),
      data: data.merge(picker_target: "input")
    )
  end
end
"##;

const WAVE16_CONTROLLER: &str = r##"class Wave16Controller < ApplicationController
  around_action :record_trace
  before_action -> { bounce_if_blank }, only: :guarded

  def page
    @item = Item.find(params[:id])
    render :page
  end

  def guarded
    TimingWrapper.events << :action_ran
    render plain: "ok"
  end

  def json_bytes
    render json: { greeting: "hello world" }
    TimingWrapper.events << response_body.sum(&:bytesize)
  end

  private

  def record_trace
    TimingWrapper.events << :around_before
    yield
  ensure
    TimingWrapper.events << :"around_after_#{response.status}"
  end

  def bounce_if_blank
    return if params[:q].present?
    TimingWrapper.events << :before_redirect
    redirect_to "/wave16/guarded?q=1"
  end
end
"##;

const WAVE16_PAGE_VIEW: &str = r##"<% TimingWrapper.span(:section) do %>
  <section id="wrapped_box">
    <%= form_with model: @item, url: "/wave16/page/#{@item.id}" do |f| %>
      <%= f.text_field :note, **picker_input("note_list", placeholder: "Buscar", aria: { label: "Nota" }) %>
      <%= f.text_field :title, **picker_input("title_list", value: nil, id: "custom_title") %>
    <% end %>
  </section>
<% end %>
"##;

const SUPPORT_SAVE_INTERCEPTOR: &str = r##"module SaveInterceptor
  module FailSave
    class << self
      attr_accessor :armed
    end

    def save(*, **)
      if FailSave.armed
        errors.add(:base, "intercepted")
        raise ActiveRecord::RecordInvalid, self
      end
      super
    end
  end
  Item.prepend(FailSave) unless Item.ancestors.include?(FailSave)

  def with_failing_item_save
    FailSave.armed = true
    yield
  ensure
    FailSave.armed = false
  end
end
"##;

const WAVE16_TEST: &str = r##"require "test_helper"
require_relative "../support/save_interceptor"

class Wave16Test < ActionDispatch::IntegrationTest
  include SaveInterceptor

  def helper_params(item = @item, **extra)
    { id: item.id }.merge(extra)
  end

  test "1. normalizes reassigning param, update! string keys, and has_one memoization" do
    item = Item.create!(title: "Alpha", note: "old", options: ["  one ", "", " two  "])
    assert_equal ["one", "two"], item.options

    item.update!(**{ title: "Beta" }.merge("note" => "kept_via_string_key"))
    item.reload
    assert_equal "Beta", item.title
    assert_equal "kept_via_string_key", item.note

    item.create_profile!(label: "Main")
    fresh = Item.find(item.id)
    sqls = []
    sub = ActiveSupport::Notifications.subscribe("sql.active_record") do |*, payload|
      sqls << payload[:sql] if payload[:sql].include?("profiles")
    end
    begin
      p1 = fresh.profile
      p2 = fresh.profile
      assert_equal "Main", p1.label
      assert_same p1, p2
      assert_equal 1, sqls.size
      fresh.reload
      assert_equal "Main", fresh.profile.label
      assert_equal 2, sqls.size
    ensure
      ActiveSupport::Notifications.unsubscribe(sub)
    end
  end

  test "2. ActiveModel model_name i18n lookup and runtime I18n translations" do
    form = ItemForm.new(steps: "")
    assert_not form.valid?
    assert_equal ["Etapas precisa ter ao menos uma"], form.errors.full_messages
    assert_equal "Observação", ItemForm.human_attribute_name(:note)
    assert_equal "Olá mundo", I18n.t("wave16.hello")
  end

  test "3. ERB wrapper block renders HTML and form builder splat helper sets attributes" do
    TimingWrapper.reset!
    item = Item.create!(title: "SavedTitle", note: "SavedNote")
    get "/wave16/page/#{item.id}"
    assert_response :success
    assert_includes TimingWrapper.events, :start_section
    assert_includes TimingWrapper.events, :end_section
    assert_select "section#wrapped_box"
    assert_select "input[name='item[note]'][id='item_note'][type='text'][role='combobox'][autocomplete='off'][placeholder='Buscar'][aria-label='Nota'][aria-controls='note_list'][data-picker-target='input'][value='SavedNote']"
    assert_select "input#custom_title[name='item[title]'][role='combobox'][aria-controls='title_list']"
    assert_select "input#custom_title[value]", count: 0
  end

  test "4. carried support module prepend and test helper kwrest with optional positional" do
    @item = Item.create!(title: "Guard", note: "n")
    assert_equal({ id: @item.id, choice: "approve", to: 9 }, helper_params(choice: "approve", to: 9))

    assert_raises(ActiveRecord::RecordInvalid) do
      with_failing_item_save do
        Item.create!(title: "Blocked")
      end
    end
  end

  test "5. around_action wraps halted block before_action and response_body.sum(&:bytesize) counts bytes" do
    TimingWrapper.reset!
    get "/wave16/guarded"
    assert_response :redirect
    assert_equal [:around_before, :before_redirect, :around_after_302], TimingWrapper.events

    TimingWrapper.reset!
    get "/wave16/json_bytes"
    assert_response :success
    assert_equal response.body.bytesize, TimingWrapper.events.find { |e| e.is_a?(Integer) }
  end

  test "6. encrypted model hydrates corrupt ciphertext lazily and raises on read" do
    good = Secret.create!(name: "ok", token: "top-secret")
    assert_equal "top-secret", Secret.find(good.id).token

    now = Time.now.utc.strftime("%Y-%m-%d %H:%M:%S")
    ActiveRecord::Base.connection.exec_insert(
      "INSERT INTO secrets (name, token, created_at, updated_at) VALUES (?, ?, ?, ?)",
      "corrupt",
      ["broken", "not-valid-ciphertext", now, now]
    )
    loaded = Secret.where(name: "broken").to_a
    assert_equal 1, loaded.size
    assert_raises(ActiveRecord::Encryption::Errors::Base) { loaded.first.token }
  end

  test "7. ActiveSupport::Logger SimpleFormatter default and ActionText::Content#attachables" do
    io = StringIO.new
    logger = ActiveSupport::Logger.new(io)
    logger.info("mcp.call tool=list")
    assert_equal "mcp.call tool=list\n", io.string

    b1 = ActiveStorage::Blob.create_and_upload!(io: StringIO.new("one"), filename: "one.txt", content_type: "text/plain")
    b2 = ActiveStorage::Blob.create_and_upload!(io: StringIO.new("two"), filename: "two.txt", content_type: "text/plain")
    html = %(<p>Hi</p><action-text-attachment sgid="#{b1.attachable_sgid}"></action-text-attachment><action-text-attachment sgid="#{b2.attachable_sgid}"></action-text-attachment>)
    content = ActionText::Content.new(html)
    assert_equal [b1.id, b2.id], content.attachables.map(&:id)
  end
end
"##;

#[test]
fn cruby_wave16_all_fixes_end_to_end() {
    let run = emit_and_run::real_blog()
        .write("db/schema.rb", SCHEMA)
        .write("config/application.rb", APPLICATION_RB)
        .write("config/initializers/encryption.rb", ENCRYPTION_INITIALIZER)
        .write("config/locales/pt-BR.yml", PT_BR_LOCALE)
        .write("app/models/item.rb", ITEM_MODEL)
        .write("app/models/profile.rb", PROFILE_MODEL)
        .write("app/models/secret.rb", SECRET_MODEL)
        .write("app/models/item_form.rb", ITEM_FORM_MODEL)
        .write("app/models/timing_wrapper.rb", TIMING_WRAPPER_MODEL)
        .write("app/helpers/picker_helper.rb", PICKER_HELPER)
        .write("app/controllers/wave16_controller.rb", WAVE16_CONTROLLER)
        .write("app/views/wave16/page.html.erb", WAVE16_PAGE_VIEW)
        .write("test/support/save_interceptor.rb", SUPPORT_SAVE_INTERCEPTOR)
        .write("test/integration/wave16_test.rb", WAVE16_TEST)
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"/wave16/page/:id\", to: \"wave16#page\"\n  get \"/wave16/guarded\", to: \"wave16#guarded\"\n  get \"/wave16/json_bytes\", to: \"wave16#json_bytes\"\n",
        )
        .run_test("test/models/wave16_test.rb");

    run.assert_passes();
}
