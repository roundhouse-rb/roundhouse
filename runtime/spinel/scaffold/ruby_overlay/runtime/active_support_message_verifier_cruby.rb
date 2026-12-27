# frozen_string_literal: true

# Not in the shared verifier: `serializer:` takes any object with `dump` and `load`, which the strict targets cannot type.
module ActiveSupport
  module Messages
    module Metadata
      class << self
        attr_accessor :use_message_serializer_for_metadata
      end
      self.use_message_serializer_for_metadata = true
    end
  end

  class MessageVerifier
    LEGACY_ENVELOPE = '{"_rails":{"message":'

    module DefaultSerializer
      def self.dump(value) = ActiveSupport::JSON.encode(value)
      def self.load(text) = ActiveSupport::JSON.decode(text)
    end

    def initialize(secret, digest: "SHA1", serializer: DefaultSerializer, url_safe: false)
      # Not Rails' other names for one (`:marshal`, `:message_pack`): JSON under their name would sign tokens they cannot read.
      serializer = DefaultSerializer if serializer == :json
      raise ArgumentError, "serializer #{serializer.inspect} is not supported" unless serializer.respond_to?(:dump) && serializer.respond_to?(:load)
      @secret = secret
      @digest = digest.nil? ? "SHA1" : digest.to_s
      @url_safe = !!url_safe
      @serializer = serializer
    end

    def generate(value, purpose: nil, expires_in: nil, expires_at: nil)
      expiry = expires_at
      expiry = ::Time.now + expiry_seconds(expires_in) if expiry.nil? && !expires_in.nil?
      # Not `iso8601_ms(expiry)`: its `utc` would turn the caller's own Time to UTC.
      expiry = ActionController::MessageVerifier.iso8601_ms(expiry.to_time.dup) unless expiry.nil?
      encoded = encode(serialize_with_metadata(value, purpose, expiry))
      encoded + "--" + generate_digest(encoded)
    end

    def verify(message, purpose: nil)
      text = decode(signed_text(message))
      if text.start_with?(LEGACY_ENVELOPE)
        metadata = checked_metadata(ActiveSupport::JSON.decode(text), purpose)
        return @serializer.load(decode(metadata["message"].to_s))
      end
      value = @serializer.load(text)
      return checked_metadata(value, purpose)["data"] if value.is_a?(Hash) && value.key?("_rails")
      raise InvalidSignature, "missing metadata" unless purpose.nil?
      value
    end

    private

    def encode(text)
      @url_safe ? Base64.urlsafe_encode64(text, padding: false) : Base64.strict_encode64(text)
    end

    def generate_digest(data)
      if @digest.casecmp("SHA1") == 0
        MessageDigest.hmac_sha1_hex(@secret, data)
      else
        require "openssl" unless defined?(::OpenSSL::HMAC)
        ::OpenSSL::HMAC.hexdigest(@digest, @secret, data)
      end
    end

    def digest_hex_length
      return SHA1_HEX_LENGTH if @digest.casecmp("SHA1") == 0
      require "openssl" unless defined?(::OpenSSL::Digest)
      ::OpenSSL::Digest.new(@digest).digest_length * 2
    end

    def serialize_with_metadata(value, purpose, expiry)
      return @serializer.dump(value) if purpose.nil? && expiry.nil?
      unless Messages::Metadata.use_message_serializer_for_metadata
        message = encode(@serializer.dump(value))
        return ActiveSupport::JSON.encode({ "_rails" => { "message" => message, "exp" => expiry, "pur" => purpose } })
      end
      metadata = { "data" => value }
      metadata["exp"] = expiry unless expiry.nil?
      metadata["pur"] = purpose.to_s unless purpose.nil?
      @serializer.dump({ "_rails" => metadata })
    end

    def signed_text(message)
      raise InvalidSignature, "invalid message string" if message.nil? || !message.valid_encoding?
      hex_len = digest_hex_length
      separator_at = message.length - hex_len - 2
      raise InvalidSignature, "mismatched digest" if separator_at < 1 || message[separator_at, 2] != "--"
      encoded = message[0, separator_at]
      digest = message[separator_at + 2, hex_len]
      raise InvalidSignature, "mismatched digest" unless MessageDigest.secure_compare(digest, generate_digest(encoded))
      encoded
    end

    def checked_metadata(envelope, purpose)
      metadata = envelope["_rails"]
      raise InvalidSignature, "invalid metadata" unless metadata.is_a?(Hash)
      expiry = metadata["exp"]
      raise InvalidSignature, "expired" if !expiry.nil? && expiry.to_s <= ActionController::MessageVerifier.iso8601_ms(::Time.now)
      raise InvalidSignature, "mismatched purpose" if metadata["pur"].to_s != purpose.to_s
      metadata
    end
  end
end
