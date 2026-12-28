# frozen_string_literal: true

# Memoized signed-value verification for the CRuby/JRuby trees.
#
# A browser sends the same signed cookies (the session token, the session
# itself) on every request, and `MessageVerifier.verified_json` re-derives
# the same answer each time: an HMAC over the payload, a base64 decode and
# a scan of the envelope. The answer depends only on its arguments, except
# for an expiry, so it is kept per thread, keyed by the arguments, with the
# envelope's `exp` re-checked against the clock on every hit. Rejections
# ("") are not kept: they are rare, and keeping them would let a flood of
# forged values fill the cache.
#
# Shared runtime/ruby stays as it is for the strict targets and Spinel.
module ActionController
  module MessageVerifier
    VERIFIED_CACHE_CAP = 1024
    # What the shared `json_string` writes in place of each byte it does
    # not copy, asked of the walk itself once: it reads one byte at a
    # time, so a byte's escape is the same wherever the byte stands.
    JSON_STRING_ESCAPES = (0..255).each_with_object({}) { |byte, escapes|
      one = byte.chr.b
      written = json_string(one).b
      escapes[one.freeze] = written[1, written.bytesize - 2].freeze unless written == "\"".b + one + "\""
    }.freeze
    # One pattern for the ASCII-only messages, matched as they are, and one
    # for binary copies of the others: CRuby recompiles a regexp in place
    # when the encoding it is matched in changes (header_validation_cruby.rb).
    JSON_STRING_REWRITTEN = Regexp.new("[" + JSON_STRING_ESCAPES.keys.select(&:ascii_only?).map { |one| format("\\x%02x", one.ord) }.join + "]").freeze
    JSON_STRING_REWRITTEN_BYTES = Regexp.new("[" + JSON_STRING_ESCAPES.keys.map { |one| format("\\x%02x", one.ord) }.join + "]", Regexp::NOENCODING).freeze

    class << self
      alias_method :derive_key_sha256, :derive_key

      # Delegate to Rails::Application's cached KeyGenerator when signing with
      # the app's secret_key_base so ActiveStorage signed_ids, message_verifier,
      # signed cookies, GlobalID, and Turbo Streams inherit Rails 8.1's exact
      # PBKDF2 digest (SHA1 if an initializer primed key_generator, else SHA256).
      def derive_key(secret, salt)
        if defined?(Rails::Application) && Rails::Application.respond_to?(:key_generator_for)
          kg = Rails::Application.key_generator_for(secret)
          return kg.generate_key(salt.to_s, KEY_SIZE) if kg
        end
        derive_key_sha256(secret, salt)
      end

      def _key_digest_tag(secret)
        if defined?(Rails::Application) && Rails::Application.respond_to?(:key_generator_digest_for)
          Rails::Application.key_generator_digest_for(secret)
        else
          "SHA256"
        end
      end

      alias_method :verified_json_uncached, :verified_json

      def verified_json(secret, salt, signed, purpose, sha1)
        cache = (Thread.current[:rh_verified_json] ||= {})
        key = [signed, salt, purpose, sha1, secret, _key_digest_tag(secret)]
        hit = cache[key]
        if !hit.nil?
          exp = hit[1]
          return hit[0] if exp == "" || exp > iso8601_ms(Time.now)
          cache.delete(key)
          return ""
        end
        json = verified_json_uncached(secret, salt, signed, purpose, sha1)
        return json if json == ""
        sep = signed.index("--")
        exp = extract(Base64.strict_decode64(signed[0, sep]), "\"exp\":\"")
        cache.clear if cache.size >= VERIFIED_CACHE_CAP
        cache[key] = [json.freeze, exp.freeze].freeze
        json
      end

      # The decoded message, from the JSON verified_json just answered:
      # json_value builds the String a character at a time (Integer#chr
      # per byte, ~30% of a signed-in request's allocations). A copy is
      # returned, as the shared method returns a fresh String.
      alias_method :verified_uncached, :verified

      def verified(secret, salt, signed, purpose, sha1)
        json = verified_json(secret, salt, signed, purpose, sha1)
        return "" if json == ""
        cache = (Thread.current[:rh_verified_value] ||= {})
        hit = cache[json]
        return hit.dup unless hit.nil?
        value = verified_uncached(secret, salt, signed, purpose, sha1)
        cache.clear if cache.size >= VERIFIED_CACHE_CAP
        cache[json] = value.dup.freeze
        value
      end

      # Signing is deterministic here: `generate` always writes an
      # unexpiring envelope (`"exp":null`), so the same arguments sign to
      # the same String. A browser's unchanged session is re-signed on
      # every response.
      alias_method :generate_uncached, :generate

      def generate(secret, salt, value, purpose, sha1)
        cache = (Thread.current[:rh_generated] ||= {})
        key = [value, salt, purpose, sha1, secret, _key_digest_tag(secret)]
        hit = cache[key]
        return hit.dup unless hit.nil?
        signed = generate_uncached(secret, salt, value, purpose, sha1)
        cache.clear if cache.size >= VERIFIED_CACHE_CAP
        cache[key] = signed.dup.freeze
        signed
      end

      # The message's bytes between two quotes, the bytes the shared walk
      # rewrites replaced in one pass (JSON_STRING_ESCAPES, read off the
      # walk itself). The walk appends every byte on its own, an
      # Integer#chr and a `<<` each: 2.3 us for a 61-byte session.
      alias_method :json_string_walk, :json_string

      def json_string(value)
        bytes = value.to_s
        if bytes.ascii_only?
          bytes = bytes.gsub(JSON_STRING_REWRITTEN, JSON_STRING_ESCAPES) if bytes.match?(JSON_STRING_REWRITTEN)
        else
          bytes = bytes.b
          bytes = bytes.gsub(JSON_STRING_REWRITTEN_BYTES, JSON_STRING_ESCAPES) if bytes.match?(JSON_STRING_REWRITTEN_BYTES)
        end
        out = "\"".b
        out << bytes << "\""
        out.force_encoding(Encoding::UTF_8)
      end

      # Signed ids (an avatar token, a blob key) are verified the same way
      # as signed cookies: kept per thread, exp re-checked on every hit,
      # rejections never kept.
      alias_method :verified_data_json_uncached, :verified_data_json

      def verified_data_json(secret, salt, signed, purpose, sha1)
        cache = (Thread.current[:rh_verified_data_json] ||= {})
        key = [signed, salt, purpose, sha1, secret, _key_digest_tag(secret)]
        hit = cache[key]
        if !hit.nil?
          exp = hit[1]
          return hit[0] if exp == "" || exp > iso8601_ms(Time.now)
          cache.delete(key)
          return ""
        end
        json = verified_data_json_uncached(secret, salt, signed, purpose, sha1)
        return json if json == ""
        sep = signed.index("--")
        exp = extract(Base64.urlsafe_decode64(signed[0, sep]), "\"exp\":\"")
        cache.clear if cache.size >= VERIFIED_CACHE_CAP
        cache[key] = [json.freeze, exp.freeze].freeze
        json
      end
    end
  end

  if defined?(ActionController::MessageEncryptor)
    module MessageEncryptor
      class << self
        alias_method :derive_key_sha256, :derive_key

        def derive_key(secret)
          if defined?(Rails::Application) && Rails::Application.respond_to?(:key_generator_for)
            kg = Rails::Application.key_generator_for(secret)
            return kg.generate_key(SALT, KEY_SIZE) if kg
          end
          derive_key_sha256(secret)
        end
      end
    end
  end
end

# Rack::ETag's body digest through OpenSSL, which takes the CPU's SHA
# instructions where `Digest::SHA256` does not: the same hex, 1.65 ms ->
# 0.23 ms for a 396 KB campfire room page on the bench box (29% of a
# render whose message fragments were cached).
#
# One digest object per THREAD, reset by `hexdigest(body)` itself, rather
# than one per call: building it is half the cost of digesting a small
# body (`/up`'s: 740 -> 400 ns). A thread variable, not `Thread.current[]`,
# which is per fiber — under Falcon, per request.
require "openssl"

module ActionController
  class Base
    def self.body_sha256_hex(body)
      sha256_digest.hexdigest(body)
    end

    def self.sha256_digest
      thread = Thread.current
      thread.thread_variable_get(:roundhouse_sha256) ||
        thread.thread_variable_set(:roundhouse_sha256, OpenSSL::Digest.new("SHA256"))
    end
  end
end

# The app's OWN `Digest::SHA256.hexdigest(string)` calls, through the same
# digest. campfire's messages#index ETags its body that way
# (`fresh_when etag: Digest::SHA256.hexdigest(body)`), and its message
# fragment keys digest a JSON encoding per message: the digest gem's
# portable C took 1.04 ms for the 367 KB messages page where OpenSSL takes
# 0.15, 46% of that page's render. Same bytes, same encodings (US-ASCII
# hex, binary raw). Anything but one String argument keeps the gem's own
# path.
require "digest"

module RoundhouseOpenSSLSHA256
  def hexdigest(*args)
    return super unless args.length == 1 && args[0].instance_of?(String)
    ActionController::Base.sha256_digest.hexdigest(args[0])
  end

  def digest(*args)
    return super unless args.length == 1 && args[0].instance_of?(String)
    ActionController::Base.sha256_digest.digest(args[0])
  end
end
Digest::SHA256.singleton_class.prepend(RoundhouseOpenSSLSHA256)
