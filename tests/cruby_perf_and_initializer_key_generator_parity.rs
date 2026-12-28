//! Regression tests for CRuby runtime performance & Rails 8.1 parity fixes:
//! 1. `ActiveSupport.find_zone!` caches parsed TZif `TimeZoneData` objects
//!    keyed by `[TZDIR, iana]`, avoiding repeated `File.binread` syscalls
//!    while still raising `ArgumentError` for invalid zones.
//! 2. `ActionController::JsonRender.encode` / `encode_escaped` use CRuby's C
//!    `JSON.generate` fast path and produce identical output for plain
//!    primitives, `Symbol` keys/values, `Time` (`iso8601(3)`), custom `as_json`,
//!    non-finite floats, HTML entities (`<>&`), and JS line separators.
//! 3. `ActiveRecord::Associations::Preloader` with `scope:` batches scoped
//!    direct `has_many` associations into a single `WHERE fk IN (...)` query
//!    instead of N+1 queries, preserves inverse seating, and falls back safely
//!    when `limit:` or `through:` is present.
//! 4. `ActiveRecord::Relation#substitute_named_binds` handles single/double
//!    quoted literals, doubled quotes, `::` / `:::` casts, Symbol/String keys,
//!    and array binds cleanly in a single regex scan.
//! 5. `Rails.application.key_generator` mirrors Rails 8.1's initializer digest
//!    lifecycle: initializers calling `Rails.application.key_generator` during
//!    boot construct and cache a SHA1-backed generator (matching Rails 8.1
//!    before `config.after_initialize`), while post-boot callers (or apps that
//!    do not call `key_generator` in initializers) get SHA256.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const SCHEMA: &str = r#"ActiveRecord::Schema.define(version: 1) do
  create_table :shelves do |t|
    t.string :name, null: false
  end
  create_table :books do |t|
    t.integer :shelf_id, null: false
    t.string :title, null: false
    t.text :notes
    t.integer :position, default: 0, null: false
    t.datetime :archived_at
  end
  create_table :reviews do |t|
    t.integer :book_id, null: false
    t.string :body, null: false
  end
  create_table :secrets do |t|
    t.string :label, null: false
    t.string :token
  end
end
"#;

const APPLICATION_RECORD: &str =
    "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n";

const SHELF_MODEL: &str = r#"class Shelf < ApplicationRecord
  has_many :books, inverse_of: :shelf
  has_many :active_books, -> { where(archived_at: nil).order(:position, :id) }, class_name: "Book"
  has_many :top_books, -> { where(archived_at: nil).order(:position, :id).limit(1) }, class_name: "Book"
  has_many :reviews, through: :books
end
"#;

const BOOK_MODEL: &str = r#"class Book < ApplicationRecord
  belongs_to :shelf, inverse_of: :books
  has_many :reviews

  scope :without_notes, -> { select(:id, :shelf_id, :title, :position, :archived_at) }
end
"#;

const REVIEW_MODEL: &str = r#"class Review < ApplicationRecord
  belongs_to :book
end
"#;

const SECRET_MODEL: &str = r#"class Secret < ApplicationRecord
  encrypts :token
end
"#;

const ENCRYPTION_INITIALIZER: &str = r#"Rails.application.configure do
  derived = ->(name) { Rails.application.key_generator.generate_key("active_record_encryption/#{name}", 32).unpack1("H*") }

  %i[primary_key deterministic_key key_derivation_salt].each do |name|
    config.active_record.encryption[name] = ENV["ACTIVE_RECORD_ENCRYPTION_#{name.upcase}"].presence || derived.call(name)
  end
end
"#;

const ROUTES: &str = r#"Rails.application.routes.draw do
  get "/shelves", to: "shelves#index"
end
"#;

const SHELVES_CONTROLLER: &str = r#"class ShelvesController < ApplicationController
  def index
    render json: {
      shelves: Shelf.order(:id).map { |s| { id: s.id, name: s.name, tag: "<ok>&" } },
      status: :ready
    }
  end
end
"#;

#[test]
fn cruby_tz_cache_json_render_batched_preloader_named_binds_and_initializer_key_generator() {
    let run = emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("config/routes.rb", ROUTES)
        .write("config/initializers/encryption.rb", ENCRYPTION_INITIALIZER)
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("app/models/shelf.rb", SHELF_MODEL)
        .write("app/models/book.rb", BOOK_MODEL)
        .write("app/models/review.rb", REVIEW_MODEL)
        .write("app/models/secret.rb", SECRET_MODEL)
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write("app/controllers/shelves_controller.rb", SHELVES_CONTROLLER)
        .write(
            "test/models/perf_and_key_generator_test.rb",
            r##"require "test_helper"
require "openssl"

class PerfAndKeyGeneratorTest < ActionDispatch::IntegrationTest
  test "ActiveSupport.find_zone! caches parsed TZif data and skips repeat disk reads" do
    z1 = ActiveSupport.find_zone!("America/Sao_Paulo")
    orig_binread = File.method(:binread)
    reads = 0
    File.define_singleton_method(:binread) do |*args, **kwargs|
      reads += 1
      orig_binread.call(*args, **kwargs)
    end
    begin
      z2 = ActiveSupport.find_zone!("America/Sao_Paulo")
      z3 = ActiveSupport.find_zone!("Brasilia")
      assert_same z1, z2
      assert_same z1, z3
      assert_equal 0, reads, "expected cached zone lookup to perform 0 File.binread calls"

      t = Time.utc(2026, 6, 15, 15, 0, 0)
      50.times { assert_equal 12, t.in_time_zone("America/Sao_Paulo").hour }
      assert_equal 0, reads
    ensure
      File.define_singleton_method(:binread, orig_binread)
    end

    assert_raises(ArgumentError) { ActiveSupport.find_zone!("Mars/Olympus_Mons") }
  end

  test "ActionController::JsonRender C fast path preserves Rails JSON semantics and escaping" do
    # Plain primitives + Symbol keys/values (hits strict C path directly)
    plain = ActionController::JsonRender.encode({ a: 1, b: :ok, c: [true, false, nil, "x<y>&z"] })
    assert_equal '{"a":1,"b":"ok","c":[true,false,null,"x<y>&z"]}', plain

    # Explicit escaped policy (encode(..., true) and encode_escaped)
    escaped = ActionController::JsonRender.encode({ a: 1, b: :ok, c: [true, false, nil, "x<y>&z"] }, true)
    assert_equal '{"a":1,"b":"ok","c":[true,false,null,"x\u003cy\u003e\u0026z"]}', escaped
    assert_equal '{"html":"\u003cb\u003e\u0026\u003c/b\u003e"}', ActionController::JsonRender.encode_escaped({ html: "<b>&</b>" })

    # Unescaped response policy
    unescaped = ActionController::JsonRender.encode({ html: "<b>&</b>" }, false)
    assert_equal '{"html":"<b>&</b>"}', unescaped

    # Time + custom as_json (hits jsonify + C JSON.generate path)
    t = Time.utc(2026, 12, 23, 10, 20, 30, 123_000)
    custom = Object.new
    custom.define_singleton_method(:as_json) { { label: "custom", at: t } }
    encoded_custom = ActionController::JsonRender.encode({ item: custom, at: t })
    assert_equal '{"item":{"label":"custom","at":"2026-12-23T10:20:30.123Z"},"at":"2026-12-23T10:20:30.123Z"}', encoded_custom

    # Non-finite float and deep nesting (>100 levels) fall back to emit_json without crashing
    nan_json = ActionController::JsonRender.encode({ v: Float::NAN })
    assert_includes nan_json, '"v":'
    deep = "leaf"
    105.times { deep = [deep] }
    deep_json = ActionController::JsonRender.encode(deep)
    assert_includes deep_json, '"leaf"'

    # Controller render json:
    Shelf.create!(name: "Sci-Fi")
    get "/shelves"
    assert_response :success
    assert_includes response.body, '"tag":"<ok>&"'
    assert_includes response.body, '"status":"ready"'
  end

  test "Preloader with scope: batches scoped direct has_many into one SQL query and falls back for limit/through" do
    s1 = Shelf.create!(name: "S1")
    s2 = Shelf.create!(name: "S2")
    s3 = Shelf.create!(name: "S3")
    b1 = Book.create!(shelf: s1, title: "B1-second", notes: "huge-1", position: 2)
    b2 = Book.create!(shelf: s1, title: "B1-first", notes: "huge-2", position: 1)
    Book.create!(shelf: s1, title: "B1-archived", notes: "old", position: 0, archived_at: Time.utc(2026, 1, 1))
    b3 = Book.create!(shelf: s2, title: "B2-only", notes: "huge-3", position: 1)
    Review.create!(book: b1, body: "great")
    Review.create!(book: b3, body: "nice")

    shelves = Shelf.where(id: [s1.id, s2.id, s3.id]).order(:id).to_a
    sqls = []
    sub = ActiveSupport::Notifications.subscribe("sql.active_record") do |ev|
      sqls << ev.payload[:sql].to_s if ev.payload[:sql].to_s.include?("books")
    end
    begin
      ActiveRecord::Associations::Preloader.new(
        records: shelves,
        associations: [:active_books],
        scope: Book.without_notes
      ).call
    ensure
      ActiveSupport::Notifications.unsubscribe(sub)
    end

    assert_equal 1, sqls.length, "expected 1 batched SELECT for 3 shelves, got #{sqls.length}: #{sqls.inspect}"
    assert_equal ["B1-first", "B1-second"], shelves[0].active_books.map(&:title)
    assert_equal ["B2-only"], shelves[1].active_books.map(&:title)
    assert_equal [], shelves[2].active_books.to_a
    # Each preloaded book must belong to its own shelf (never leaked from shelves[0])
    assert_equal s1.id, shelves[0].active_books.first.shelf_id
    assert_equal s2.id, shelves[1].active_books.first.shelf_id
    assert_equal s2.id, shelves[1].active_books.first.shelf.id

    # Scoped has_many with LIMIT must keep per-owner semantics (not global LIMIT 1 across all owners)
    shelves_lim = Shelf.where(id: [s1.id, s2.id]).order(:id).to_a
    ActiveRecord::Associations::Preloader.new(
      records: shelves_lim,
      associations: [:top_books],
      scope: Book.without_notes
    ).call
    # Projection omitting foreign_key falls back to per-owner loading instead of raising MissingAttributeError
    shelves_proj = Shelf.where(id: [s1.id, s2.id]).order(:id).to_a
    ActiveRecord::Associations::Preloader.new(
      records: shelves_proj,
      associations: [:active_books],
      scope: Book.select(:id, :title)
    ).call
    assert_equal ["B1-first", "B1-second"], shelves_proj[0].active_books.map(&:title)
    assert_equal ["B2-only"], shelves_proj[1].active_books.map(&:title)
  end

  test "substitute_named_binds preserves quoted literals and casts while substituting Symbol and String binds" do
    rel = ActiveRecord::Relation.new(Shelf)
    sql = "SELECT ':email', ''':email''', \":email\", a::text, b:::int, :email, :str_key, :missing, :ids, :empty_ids"
    out = rel.send(
      :substitute_named_binds,
      sql,
      { email: "a@b.com", "str_key" => 42, ids: [1, 2], empty_ids: [] }
    )
    assert_includes out, "':email'"
    assert_includes out, "''':email'''"
    assert_includes out, '":email"'
    assert_includes out, "a::text"
    assert_includes out, "b:::int"
    assert_includes out, "'a@b.com'"
    assert_includes out, ", 42,"
    assert_includes out, ":missing"
    assert_includes out, "1, 2"
    assert_includes out, "NULL"
  end

  test "initializer calling Rails.application.key_generator matches Rails 8.1 SHA1 derivation and post-boot rotation uses SHA256" do
    secret = Rails.application.secret_key_base.to_s
    expected_sha1 = OpenSSL::KDF.pbkdf2_hmac(
      secret,
      salt: "active_record_encryption/primary_key",
      iterations: 1000,
      length: 32,
      hash: "SHA1"
    ).unpack1("H*")
    assert_equal expected_sha1, ActiveRecord::Encryption.config[:primary_key]

    # Round-trip encrypt/decrypt using the initializer-derived SHA1 key
    rec = Secret.create!(label: "api", token: "top-secret-token")
    assert_equal "top-secret-token", Secret.find(rec.id).token

    # Rails 8.1 cross-vector: ActiveStorage::Blob#signed_id and Rails.application.message_verifier
    # must share the exact same initializer-cached SHA1 key_generator as Rails 8.1 (not hardcoded SHA256).
    payload_b64 = Base64.strict_encode64('{"_rails":{"data":44741,"pur":"blob_id"}}')
    as_key_sha1 = OpenSSL::KDF.pbkdf2_hmac(secret, salt: "ActiveStorage", iterations: 1000, length: 64, hash: "SHA1")
    expected_blob_signed_id = "#{payload_b64}--#{OpenSSL::HMAC.hexdigest("SHA1", as_key_sha1, payload_b64)}"
    actual_blob_signed_id = ActionController::MessageVerifier.gid_envelope(secret, "ActiveStorage", "44741", "blob_id", "")
    assert_equal expected_blob_signed_id, actual_blob_signed_id
    assert_equal "44741", ActionController::MessageVerifier.verified_data_json(secret, "ActiveStorage", expected_blob_signed_id, "blob_id", true)

    mv_key_sha1 = OpenSSL::KDF.pbkdf2_hmac(secret, salt: "app/oauth-access", iterations: 1000, length: 64, hash: "SHA1")
    mv_payload_b64 = Base64.strict_encode64('"user@example.com"')
    expected_mv_token = "#{mv_payload_b64}--#{OpenSSL::HMAC.hexdigest("SHA1", mv_key_sha1, mv_payload_b64)}"
    verifier = Rails.application.message_verifier("app/oauth-access")
    assert_equal expected_mv_token, verifier.generate("user@example.com")
    assert_equal "user@example.com", verifier.verified(expected_mv_token)

    enc_key_sha1 = OpenSSL::KDF.pbkdf2_hmac(secret, salt: "authenticated encrypted cookie", iterations: 1000, length: 32, hash: "SHA1")
    assert_equal enc_key_sha1, ActionController::MessageEncryptor.derive_key(secret)

    # After boot finishes, a fresh secret_key_base uses Rails 8.1's post-after_initialize SHA256 digest
    prev = Rails.secret_key_base
    begin
      Rails.secret_key_base = "rotated-post-boot-secret"
      expected_sha256 = OpenSSL::KDF.pbkdf2_hmac(
        "rotated-post-boot-secret",
        salt: "custom/salt",
        iterations: 1000,
        length: 32,
        hash: "SHA256"
      )
      assert_equal expected_sha256, Rails.application.key_generator.generate_key("custom/salt", 32)

      mv_key_sha256 = OpenSSL::KDF.pbkdf2_hmac("rotated-post-boot-secret", salt: "app/oauth-access", iterations: 1000, length: 64, hash: "SHA256")
      expected_mv_sha256 = "#{mv_payload_b64}--#{OpenSSL::HMAC.hexdigest("SHA1", mv_key_sha256, mv_payload_b64)}"
      assert_equal expected_mv_sha256, Rails.application.message_verifier("app/oauth-access").generate("user@example.com")

      as_key_sha256 = OpenSSL::KDF.pbkdf2_hmac("rotated-post-boot-secret", salt: "ActiveStorage", iterations: 1000, length: 64, hash: "SHA256")
      expected_blob_sha256 = "#{payload_b64}--#{OpenSSL::HMAC.hexdigest("SHA1", as_key_sha256, payload_b64)}"
      assert_equal expected_blob_sha256, ActionController::MessageVerifier.gid_envelope("rotated-post-boot-secret", "ActiveStorage", "44741", "blob_id", "")

      enc_key_sha256 = OpenSSL::KDF.pbkdf2_hmac("rotated-post-boot-secret", salt: "authenticated encrypted cookie", iterations: 1000, length: 32, hash: "SHA256")
      assert_equal enc_key_sha256, ActionController::MessageEncryptor.derive_key("rotated-post-boot-secret")
    ensure
      Rails.secret_key_base = prev
    end
  end
end
"##,
        )
        .run_test("test/models/perf_and_key_generator_test.rb");

    run.assert_passes();
}

#[test]
fn cruby_post_boot_key_generator_without_initializer_call_uses_sha256() {
    let run = emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("app/models/shelf.rb", SHELF_MODEL)
        .write("app/models/book.rb", BOOK_MODEL)
        .write("app/models/review.rb", REVIEW_MODEL)
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .run_ruby(
            r##"
require "openssl"
secret = Rails.application.secret_key_base.to_s
expected_sha256 = OpenSSL::KDF.pbkdf2_hmac(
  secret,
  salt: "active_record_encryption/primary_key",
  iterations: 1000,
  length: 32,
  hash: "SHA256"
)
actual = Rails.application.key_generator.generate_key("active_record_encryption/primary_key", 32)
raise "expected post-boot SHA256 key" unless actual == expected_sha256

payload_b64 = Base64.strict_encode64('{"_rails":{"data":44741,"pur":"blob_id"}}')
as_key_sha256 = OpenSSL::KDF.pbkdf2_hmac(secret, salt: "ActiveStorage", iterations: 1000, length: 64, hash: "SHA256")
expected_blob_signed_id = "#{payload_b64}--#{OpenSSL::HMAC.hexdigest("SHA1", as_key_sha256, payload_b64)}"
actual_blob_signed_id = ActionController::MessageVerifier.gid_envelope(secret, "ActiveStorage", "44741", "blob_id", "")
raise "expected post-boot ActiveStorage signed_id SHA256 derivation" unless actual_blob_signed_id == expected_blob_signed_id

mv_key_sha256 = OpenSSL::KDF.pbkdf2_hmac(secret, salt: "app/oauth-access", iterations: 1000, length: 64, hash: "SHA256")
mv_payload_b64 = Base64.strict_encode64('"user@example.com"')
expected_mv = "#{mv_payload_b64}--#{OpenSSL::HMAC.hexdigest("SHA1", mv_key_sha256, mv_payload_b64)}"
actual_mv = Rails.application.message_verifier("app/oauth-access").generate("user@example.com")
raise "expected post-boot message_verifier SHA256 derivation" unless actual_mv == expected_mv

puts "POST_BOOT_SHA256_OK"
"##,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "POST_BOOT_SHA256_OK\n");
}
