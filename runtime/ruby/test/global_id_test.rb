# frozen_string_literal: true
require_relative "test_helper"

# globalid's objects as the CRuby and JRuby trees carry them (runtime/spinel/scaffold/ruby_overlay). The gem's own
# tests run from tests/upstream/globalid; these hold what they do not reach: the tokens Rails and this runtime have
# already issued, and the runtime's compiled entry points.
#
# The tokens were minted by globalid 1.5.0 over activesupport 8.1.4, with `secret_key_base = "test-secret"`:
#
#   key = ActiveSupport::KeyGenerator.new("test-secret", iterations: 1000, hash_digest_class: OpenSSL::Digest::SHA256)
#     .generate_key("signed_global_ids", 64)
#   SignedGlobalID.verifier = GlobalID::Verifier.new(key, serializer: JSON)
class GlobalIdTest < Minitest::Test
  RAILS_71_LOGIN = "eyJfcmFpbHMiOnsiZGF0YSI6ImdpZDovL2JjeC9HbG9iYWxJZFBlcnNvbi81IiwicHVyIjoibG9naW4ifX0=--77204338e5ddca78f5f6c6d40d7cc97c21b86abf"
  RAILS_70_LOGIN = "eyJfcmFpbHMiOnsibWVzc2FnZSI6IkltZHBaRG92TDJKamVDOUhiRzlpWVd4SlpGQmxjbk52Ymk4MUlnPT0iLCJleHAiOm51bGwsInB1ciI6ImxvZ2luIn19--783ffc8b39e56310fb5b68651591fb2307a23b56"
  RAILS_71_EXPIRES_2100 = "eyJfcmFpbHMiOnsiZGF0YSI6ImdpZDovL2JjeC9HbG9iYWxJZFBlcnNvbi81IiwiZXhwIjoiMjEwMC0wMS0wMVQwMDowMDowMC4wMDBaIiwicHVyIjoiZGVmYXVsdCJ9fQ==--8c3cb60016ba75befb512974cc55ec7e05321582"
  RAILS_70_EXPIRED_2001 = "eyJfcmFpbHMiOnsibWVzc2FnZSI6IkltZHBaRG92TDJKamVDOUhiRzlpWVd4SlpGQmxjbk52Ymk4MUlnPT0iLCJleHAiOiIyMDAxLTAxLTAxVDAwOjAwOjAwLjAwMFoiLCJwdXIiOiJkZWZhdWx0In19--bf9a08ecce41692fb614ce224e84b0b7afdad154"
  BEFORE_1_0_LOGIN = "eyJnaWQiOiJnaWQ6Ly9iY3gvR2xvYmFsSWRQZXJzb24vNSIsInB1cnBvc2UiOiJsb2dpbiIsImV4cGlyZXNfYXQiOm51bGx9--4648cc859cde0b31e5cd83e01648eed5a9fd55db"
  BEFORE_1_0_EXPIRED = "eyJnaWQiOiJnaWQ6Ly9iY3gvR2xvYmFsSWRQZXJzb24vNSIsInB1cnBvc2UiOiJsb2dpbiIsImV4cGlyZXNfYXQiOiIyMDAxLTAxLTAxVDAwOjAwOjAwWiJ9--3162c601c04279bdfe1184e027605685234d20f6"

  # In a fork: the files reopen classes the other tests here hold to the shared runtime's own answers.
  def with_global_id
    reader, writer = IO.pipe
    pid = fork do
      reader.close
      overlay = File.expand_path("../../spinel/scaffold/ruby_overlay/runtime", __dir__)
      failure = begin
        load File.expand_path("../../spinel/global_id_locator.rb", __dir__)
        %w[active_support_core_ext active_support_message_verifier_cruby global_id_cruby].each { |f| load "#{overlay}/#{f}.rb" }
        Rails.secret_key_base = "test-secret"
        GlobalID.app = "bcx"
        yield
        ""
      rescue Exception => e
        "#{e.class}: #{e.message}\n#{e.backtrace.first(5).join("\n")}"
      end
      writer.write(failure)
      writer.close
      exit!(0)
    end
    writer.close
    failure = reader.read
    Process.wait(pid)
    assert_equal "", failure
    assert_predicate $?, :success?
  end

  def person_class
    Object.const_set(:GlobalIdPerson, Class.new do
      include GlobalID::Identification
      attr_reader :id

      def self.find(id) = new(id)
      def initialize(id) = @id = id
    end)
  end

  def test_signed_ids_are_the_tokens_rails_mints
    with_global_id do
      gid = "gid://bcx/GlobalIdPerson/5"
      assert_equal RAILS_71_LOGIN, SignedGlobalID.new(gid, for: :login, expires_in: nil).to_s
      assert_equal RAILS_71_EXPIRES_2100, SignedGlobalID.new(gid, expires_at: Time.utc(2100)).to_s
      ActiveSupport::Messages::Metadata.use_message_serializer_for_metadata = false
      assert_equal RAILS_70_LOGIN, SignedGlobalID.new(gid, for: :login, expires_in: nil).to_s
    end
  end

  def test_an_sgid_expires_in_a_month_unless_told
    with_global_id do
      gid = "gid://bcx/GlobalIdPerson/5"
      assert_includes 27..32, (SignedGlobalID.new(gid).expires_at.to_i - Time.now.to_i) / 86_400
      assert_nil SignedGlobalID.new(gid, expires_in: nil).expires_at
    end
  end

  def test_every_envelope_rails_has_signed_is_read
    with_global_id do
      person_class
      [RAILS_71_LOGIN, RAILS_70_LOGIN, BEFORE_1_0_LOGIN].each do |token|
        assert_equal "5", GlobalID::Locator.locate_signed(token, for: "login").id
        assert_equal "gid://bcx/GlobalIdPerson/5", GlobalID::Locator.verified_signed_uri(token, :login)
      end
      assert_equal "5", GlobalID::Locator.locate_signed(RAILS_71_EXPIRES_2100).id
    end
  end

  def test_no_envelope_passes_with_another_purpose_or_key_or_past_its_expiry
    with_global_id do
      person_class
      [RAILS_71_LOGIN, RAILS_70_LOGIN, BEFORE_1_0_LOGIN].each do |token|
        [nil, "", :other].each { |purpose| assert_nil SignedGlobalID.parse(token, for: purpose), "#{purpose.inspect} #{token}" }
        assert_nil SignedGlobalID.parse(token)
        assert_nil SignedGlobalID.parse("A#{token}", for: :login)
        assert_equal "", GlobalID::Locator.verified_signed_uri(token, :other)
      end
      assert_nil SignedGlobalID.parse(RAILS_70_EXPIRED_2001)
      assert_nil SignedGlobalID.parse(BEFORE_1_0_EXPIRED, for: :login)
      assert_equal "", GlobalID::Locator.verified_signed_uri(BEFORE_1_0_EXPIRED, :login)
      Rails.secret_key_base = "rotated"
      assert_nil SignedGlobalID.parse(RAILS_71_LOGIN, for: :login)
    end
  end

  # `GlobalID.signed` and `GlobalID.param` are what compiled code mints.
  def test_tokens_the_shared_runtime_minted_are_still_read
    with_global_id do
      person_class
      GlobalID.app = "app"
      ["5", "a b", "é", "a@b.com", "a+b", "a%20b", "a/b"].each do |key|
        assert_equal key, GlobalID::Locator.locate_signed(GlobalID.signed("GlobalIdPerson", key, :x), for: :x).id
        assert_equal key, GlobalID::Locator.locate(GlobalID.param("GlobalIdPerson", key)).id
        assert_equal key, GlobalID::Locator.parts_from_signed(GlobalID.signed("GlobalIdPerson", key, :x), :x)[2]
      end
      assert_equal GlobalID.signed("GlobalIdPerson", 5, :x), GlobalIdPerson.new(5).to_sgid(for: :x, expires_in: nil).to_s
      assert_equal GlobalID.param("GlobalIdPerson", 5), GlobalIdPerson.new(5).to_gid_param
    end
  end

  def test_a_key_the_shared_runtime_wrote_unescaped_is_still_read
    with_global_id do
      person_class
      GlobalID.app = "app"
      ["a b", "é", "a@b.com"].each do |key|
        assert_equal key, GlobalID::Locator.locate(Base64.urlsafe_encode64("gid://app/GlobalIdPerson/#{key}", padding: false)).id
      end
    end
  end

  def test_a_batch_is_indexed_by_the_primary_key
    with_global_id do
      person_class.class_eval do
        def self.find(ids) = ids.map { |code| new(12).tap { |found| found.instance_variable_set(:@code, code) } }
        def self.primary_key = "code"
        def _primary_key_value = @code
        attr_reader :code
      end
      GlobalID.app = "app"
      found = GlobalID::Locator.locate_many([GlobalID.parse("gid://app/GlobalIdPerson/ABC"), GlobalID.parse("gid://app/GlobalIdPerson/XYZ")])
      assert_equal ["ABC", "XYZ"], found.map(&:code)
    end
  end

  def test_a_marshal_message_is_refused_not_loaded
    with_global_id do
      token = SignedGlobalID.verifier.class.new(SignedGlobalID.verifier.instance_variable_get(:@secret), serializer: Marshal).generate("gid://bcx/GlobalIdPerson/5")
      assert_nil SignedGlobalID.parse(token)
      assert_raises(ArgumentError) { ActiveSupport::MessageVerifier.new("key", serializer: :marshal) }
    end
  end

  def test_singularize_and_safe_constantize_answer_as_rails
    with_global_id do
      assert_equal %w[old_person child movie status address], %w[old_people children movies statuses address].map(&:singularize)
      assert_equal String, "String".safe_constantize
      ["Nope", "Nope::X", "not a const", ""].each { |name| assert_nil name.safe_constantize }
    end
  end
end
