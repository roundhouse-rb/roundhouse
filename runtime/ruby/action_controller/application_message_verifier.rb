# frozen_string_literal: true
module ActiveSupport
  # The verifier `Rails.application.message_verifier(name)` answers, with
  # the options an app on `load_defaults` 7.1 or later gives it: an HMAC-SHA1
  # hex digest (`MessageVerifier#initialize`'s default), strict base64 on
  # write, the JSON serializer (`active_support.message_serializer`), and a
  # purpose carried in the `_rails` envelope inside the serialized value
  # (`use_message_serializer_for_metadata`). `secret` is the key the
  # application derived for the verifier's name. The cookie jar and signed
  # ids keep their own wire forms in `ActionController::MessageVerifier`.
  class MessageVerifier
    SHA1_HEX_LENGTH = 40

    def initialize(secret)
      @secret = secret
    end

    def generate(value, purpose: nil, expires_in: nil, expires_at: nil)
      json = ActiveSupport::JSON.encode(value)
      exp = if !expires_at.nil?
              ActionController::MessageVerifier.iso8601_ms(expires_at)
            elsif !expires_in.nil?
              ActionController::MessageVerifier.iso8601_ms(::Time.now + expiry_seconds(expires_in))
            else
              nil
            end
      if !purpose.nil? || !exp.nil?
        inner = +"\"data\":" + json
        inner << ",\"exp\":" + ActiveSupport::JSON.encode(exp) unless exp.nil?
        inner << ",\"pur\":" + ActiveSupport::JSON.encode(purpose.to_s) unless purpose.nil?
        json = "{\"_rails\":{" + inner + "}}"
      end
      encoded = Base64.strict_encode64(json)
      encoded + "--" + MessageDigest.hmac_sha1_hex(@secret, encoded)
    end

    def expiry_seconds(expires_in)
      expires_in.to_f
    end

    def verified(message, purpose: nil)
      verify(message, purpose: purpose)
    rescue InvalidSignature
      nil
    end

    def verify(message, purpose: nil)
      raise InvalidSignature, "invalid message string" if message.nil? || !message.valid_encoding?
      separator_at = message.length - SHA1_HEX_LENGTH - 2
      raise InvalidSignature, "mismatched digest" if separator_at < 1 || message[separator_at, 2] != "--"
      encoded = message[0, separator_at]
      digest = message[separator_at + 2, SHA1_HEX_LENGTH]
      raise InvalidSignature, "mismatched digest" unless MessageDigest.secure_compare(digest, MessageDigest.hmac_sha1_hex(@secret, encoded))
      value = ActiveSupport::JSON.decode(decode(encoded))
      unless value.is_a?(Hash) && value.key?("_rails")
        raise InvalidSignature, "missing metadata" unless purpose.nil?
        return value
      end
      metadata = value["_rails"]
      raise InvalidSignature, "invalid metadata" unless metadata.is_a?(Hash)
      expiry = metadata["exp"]
      # The envelope's `exp` is `iso8601(3)` in UTC, whose text order is time order.
      raise InvalidSignature, "expired" if !expiry.nil? && expiry.to_s <= ActionController::MessageVerifier.iso8601_ms(Time.now)
      raise InvalidSignature, "mismatched purpose" if metadata["pur"].to_s != purpose.to_s
      metadata["data"]
    end

    # Rails' `decode`: strict base64, and where that fails the URL-safe
    # alphabet with its padding optional, as `Base64.urlsafe_decode64`
    # reads it. Rails reports the decoder's ArgumentError, "invalid base64".
    def decode(encoded)
      decoded = ActionController::MessageVerifier.strict_decode(encoded)
      decoded = ActionController::MessageVerifier.strict_decode(url_safe_as_strict(encoded)) if decoded == ""
      raise InvalidSignature, "invalid base64" if decoded == ""
      decoded
    end

    def url_safe_as_strict(encoded)
      strict = encoded.tr("-_", "+/")
      return strict if encoded.end_with?("=") || strict.length % 4 == 0
      strict + "=" * (4 - strict.length % 4)
    end

    def inspect
      "#<#{self.class.name}:#{'%#016x' % (object_id << 1)}>"
    end
  end
end
