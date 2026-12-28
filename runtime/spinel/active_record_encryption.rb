# frozen_string_literal: true
# Active Record Encryption (`encrypts :attr`) wire-compatible with Rails 7.1–8.1.
#
# Wire format (AES-256-GCM, PBKDF2-HMAC-SHA256 65_536 iterations, 32-byte key):
#   {"p":"<strict_b64(ciphertext)>","h":{"iv":"<strict_b64(12B)>","at":"<strict_b64(16B)>"}}
# When compressed (plain.bytesize > compression_threshold, default 140), the
# payload is Zlib.deflate(plain) and header `"c":true` is added. Deterministic
# columns derive the 12-byte IV via HMAC-SHA256(derived_key, payload_bytes)[0, 12]
# (after compression, matching Rails' ActiveRecord::Encryption::Encryptor).
#
# Shared by Spinel and the CRuby/JRuby trees (uses OpenSSL::Cipher, MessageDigest,
# Base64, Zlib, and JSON — all available on both).
require "json"
require "zlib"

module ActiveRecord
  module Encryption
    PBKDF2_ITERATIONS = 65536
    KEY_LEN = 32
    IV_LEN = 12
    TAG_LEN = 16
    DEFAULT_COMPRESSION_THRESHOLD = 140

    class Config
      attr_accessor :primary_key, :deterministic_key, :key_derivation_salt,
                    :support_unencrypted_data, :extend_queries,
                    :compress, :compression_threshold

      def initialize
        @primary_key = nil
        @deterministic_key = nil
        @key_derivation_salt = nil
        @support_unencrypted_data = false
        @extend_queries = false
        @compress = true
        @compression_threshold = DEFAULT_COMPRESSION_THRESHOLD
      end

      def [](key)
        case key.to_s
        when "primary_key" then @primary_key
        when "deterministic_key" then @deterministic_key
        when "key_derivation_salt" then @key_derivation_salt
        when "support_unencrypted_data" then @support_unencrypted_data
        when "extend_queries" then @extend_queries
        when "compress" then @compress
        when "compression_threshold" then @compression_threshold
        else
          raise KeyError, "unknown ActiveRecord::Encryption config key: #{key.inspect}"
        end
      end

      def []=(key, value)
        case key.to_s
        when "primary_key" then @primary_key = value
        when "deterministic_key" then @deterministic_key = value
        when "key_derivation_salt" then @key_derivation_salt = value
        when "support_unencrypted_data" then @support_unencrypted_data = value ? true : false
        when "extend_queries" then @extend_queries = value ? true : false
        when "compress" then @compress = value ? true : false
        when "compression_threshold" then @compression_threshold = value.to_i
        else
          raise KeyError, "unknown ActiveRecord::Encryption config key: #{key.inspect}"
        end
      end
    end

    class Encryptor
      def encrypted?(text)
        return false unless text.is_a?(String)
        Encryption.encrypted_payload?(text)
      end

      def encrypt(clear_text, key_provider: nil, cipher_options: nil, deterministic: false, compress: true)
        det = deterministic == true || (cipher_options.is_a?(Hash) && cipher_options[:deterministic] == true)
        Encryption.encrypt_column(clear_text, det, false, compress, -1)
      end

      def decrypt(encrypted_text, key_provider: nil, cipher_options: nil, deterministic: false)
        det = deterministic == true || (cipher_options.is_a?(Hash) && cipher_options[:deterministic] == true)
        Encryption.decrypt_column(encrypted_text, det, false)
      end
    end

    @config = Config.new
    @derived_cache = {}
    @encryptor = Encryptor.new

    def self.encryptor
      @encryptor ||= Encryptor.new
    end

    def self.config
      @config ||= Config.new
    end

    def self.configure(options = {})
      cfg = config
      if options.key?(:primary_key)
        cfg.primary_key = options[:primary_key]
      end
      if options.key?(:deterministic_key)
        cfg.deterministic_key = options[:deterministic_key]
      end
      if options.key?(:key_derivation_salt)
        cfg.key_derivation_salt = options[:key_derivation_salt]
      end
      if options.key?(:support_unencrypted_data)
        cfg.support_unencrypted_data = options[:support_unencrypted_data] ? true : false
      end
      if options.key?(:extend_queries)
        cfg.extend_queries = options[:extend_queries] ? true : false
      end
      if options.key?(:compress)
        cfg.compress = options[:compress] ? true : false
      end
      if options.key?(:compression_threshold)
        cfg.compression_threshold = options[:compression_threshold].to_i
      end
      @derived_cache = {}
      nil
    end

    def self.reset_config!
      @config = Config.new
      @derived_cache = {}
      nil
    end

    def self.encrypt_column(value, deterministic, downcase, compress, compression_threshold)
      return nil if value.nil?
      plain = value.to_s
      plain = plain.downcase if downcase
      enc_name = plain.encoding.name

      cfg = config
      should_compress = compress && cfg.compress
      threshold = compression_threshold >= 0 ? compression_threshold : cfg.compression_threshold
      compressed = false
      payload = plain
      if should_compress && plain.bytesize > threshold
        payload = Zlib.deflate(plain)
        compressed = true
      end

      keys = derived_keys(deterministic)
      key = keys[keys.length - 1]
      iv = if deterministic
             MessageDigest.hmac_sha256(key, payload).byteslice(0, IV_LEN)
           else
             MessageDigest.secure_random_bytes(IV_LEN)
           end

      cipher = OpenSSL::Cipher.new("aes-256-gcm")
      cipher.encrypt
      cipher.key = key
      cipher.iv = iv
      cipher.auth_data = ""
      ct = payload.empty? ? cipher.final : (cipher.update(payload) + cipher.final)
      tag = cipher.auth_tag

      p_b64 = Base64.strict_encode64(ct)
      iv_b64 = Base64.strict_encode64(iv)
      at_b64 = Base64.strict_encode64(tag)
      headers = "\"iv\":\"#{iv_b64}\",\"at\":\"#{at_b64}\""
      if !deterministic && enc_name != "UTF-8"
        e_b64 = Base64.strict_encode64(enc_name)
        headers = "#{headers},\"e\":\"#{e_b64}\""
      end
      if compressed
        headers = "#{headers},\"c\":true"
      end
      "{\"p\":\"#{p_b64}\",\"h\":{#{headers}}}"
    end

    # Values a deterministic `where` query compares against. Always includes the
    # deterministic ciphertext; when `extend_queries` and `support_unencrypted_data`
    # are both enabled, also includes the legacy plaintext value so unmigrated
    # rows continue to match.
    def self.encrypt_query_values(value, downcase, compress, compression_threshold, support_unencrypted)
      return [] if value.nil?
      encrypted = encrypt_column(value, true, downcase, compress, compression_threshold)
      return [] if encrypted.nil?
      cfg = config
      allow_plain = support_unencrypted.nil? ? cfg.support_unencrypted_data : (support_unencrypted ? true : false)
      if cfg.extend_queries && allow_plain
        plain = value.to_s
        plain = plain.downcase if downcase
        return plain == encrypted ? [encrypted] : [encrypted, plain]
      end
      [encrypted]
    end

    # `support_unencrypted` is `true`, `false`, or `nil` (inherit config).
    def self.decrypt_column(raw, deterministic, support_unencrypted)
      return nil if raw.nil?
      raw_str = raw.to_s
      allow_plain = support_unencrypted.nil? ? config.support_unencrypted_data : (support_unencrypted ? true : false)

      parsed = nil
      begin
        parsed = JSON.parse(raw_str)
      rescue StandardError
        return raw_str if allow_plain
        raise Errors::Decryption, "invalid encrypted payload"
      end

      unless parsed.is_a?(Hash)
        return raw_str if allow_plain
        raise Errors::Decryption, "invalid encrypted payload"
      end

      p_val = parsed["p"]
      h_val = parsed["h"]
      unless p_val.is_a?(String) && h_val.is_a?(Hash)
        return raw_str if allow_plain
        raise Errors::Decryption, "invalid encrypted payload"
      end

      iv_val = h_val["iv"]
      at_val = h_val["at"]
      unless iv_val.is_a?(String) && at_val.is_a?(String)
        return raw_str if allow_plain
        raise Errors::Decryption, "invalid encrypted payload"
      end

      encoding_name = "UTF-8"
      e_val = h_val["e"]
      unless e_val.nil?
        unless e_val.is_a?(String)
          return raw_str if allow_plain
          raise Errors::Decryption, "invalid encryption header"
        end
      end

      ct = ""
      iv = ""
      tag = ""
      begin
        ct = Base64.strict_decode64(p_val.to_s)
        iv = Base64.strict_decode64(iv_val.to_s)
        tag = Base64.strict_decode64(at_val.to_s)
        unless e_val.nil?
          encoding_name = Base64.strict_decode64(e_val.to_s)
        end
      rescue ArgumentError
        return raw_str if allow_plain
        raise Errors::Decryption, "invalid encrypted payload"
      end

      if iv.bytesize != IV_LEN || tag.bytesize != TAG_LEN
        return raw_str if allow_plain
        raise Errors::Decryption, "invalid encryption header"
      end

      keys = derived_keys(deterministic)
      i = keys.length - 1
      while i >= 0
        key = keys[i]
        begin
          cipher = OpenSSL::Cipher.new("aes-256-gcm")
          cipher.decrypt
          cipher.key = key
          cipher.iv = iv
          cipher.auth_tag = tag
          cipher.auth_data = ""
          plain = ct.empty? ? cipher.final : (cipher.update(ct) + cipher.final)
          if h_val["c"] == true
            plain = Zlib.inflate(plain)
          end
          return plain.dup.force_encoding(encoding_name)
        rescue OpenSSL::OpenSSLError
          # Try older key when key rotation is configured.
        rescue Zlib::Error
          return raw_str if allow_plain
          raise Errors::Decryption, "invalid compressed payload"
        rescue ArgumentError
          return raw_str if allow_plain
          raise Errors::Decryption, "invalid encryption header"
        end
        i -= 1
      end

      return raw_str if allow_plain
      raise Errors::Decryption, "failed to decrypt encrypted attribute"
    end

    def self.derived_keys(deterministic)
      cfg = config
      raw = deterministic ? cfg.deterministic_key : cfg.primary_key
      salt = cfg.key_derivation_salt
      if raw.nil? || salt.nil? || salt.to_s.empty?
        kind = deterministic ? "deterministic_key" : "primary_key"
        raise Errors::Configuration, "ActiveRecord::Encryption #{kind} and key_derivation_salt must be configured"
      end
      salt_str = salt.to_s
      list = raw.is_a?(Array) ? raw : [raw]
      if list.empty?
        raise Errors::Configuration, "ActiveRecord::Encryption key list cannot be empty"
      end
      if deterministic && list.length > 1
        raise Errors::Configuration, "ActiveRecord::Encryption deterministic_key does not support multiple keys"
      end
      @derived_cache ||= {}
      out = []
      idx = 0
      while idx < list.length
        k_str = list[idx].to_s
        if k_str.empty?
          raise Errors::Configuration, "ActiveRecord::Encryption key cannot be empty"
        end
        cache_key = "#{k_str.bytesize}:#{k_str}:#{salt_str}"
        derived = @derived_cache[cache_key]
        if derived.nil?
          derived = MessageDigest.pbkdf2_sha256(k_str, salt_str, PBKDF2_ITERATIONS, KEY_LEN)
          @derived_cache[cache_key] = derived
        end
        out << derived
        idx += 1
      end
      out
    end

    # Structural check for an ActiveRecord::Encryption JSON envelope
    # (`{"p":"<b64>","h":{"iv":"<12B b64>","at":"<16B b64>"}}`), matching
    # Rails' `ActiveRecord::Encryption.encryptor.encrypted?(text)`.
    def self.encrypted_payload?(raw)
      return false unless raw.is_a?(String) && raw.valid_encoding?

      parsed = nil
      begin
        stripped = raw.strip
        return false unless stripped.start_with?("{") && stripped.end_with?("}")
        parsed = JSON.parse(stripped)
      rescue StandardError
        return false
      end
      return false unless parsed.is_a?(Hash)

      p_val = parsed["p"]
      h_val = parsed["h"]
      return false unless p_val.is_a?(String) && h_val.is_a?(Hash)

      iv_val = h_val["iv"]
      at_val = h_val["at"]
      return false unless iv_val.is_a?(String) && at_val.is_a?(String)

      e_val = h_val["e"]
      return false if !e_val.nil? && !e_val.is_a?(String)

      begin
        Base64.strict_decode64(p_val.to_s)
        iv = Base64.strict_decode64(iv_val.to_s)
        tag = Base64.strict_decode64(at_val.to_s)
        Base64.strict_decode64(e_val.to_s) unless e_val.nil?
      rescue ArgumentError
        return false
      end

      iv.bytesize == IV_LEN && tag.bytesize == TAG_LEN
    end
  end
end
