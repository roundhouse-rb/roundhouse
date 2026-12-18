# frozen_string_literal: true
# Reopens `OpenSSL::PKey::RSA#initialize` over spinel's `packages/openssl`
# so CRuby's PEM/DER constructors (`OpenSSL::PKey::RSA.new(pem)` and
# `OpenSSL::PKey::RSA.new(pem, "")`) parse keys through `OpenSSL::PKey.read`
# while preserving the package's raw `(n_bytes, e_bytes, private_der = "")`
# constructor used by `from_public_components`, `from_read`, and `public_key`.
#
# THE RUBY FAMILY NEVER LOADS THIS FILE (`project::ruby_family_runtime_files`
# swaps it for a bare `require "openssl"`).
require "openssl"

module OpenSSL
  module PKey
    class RSA
      def initialize(n_or_pem, e_or_pass = nil, private_der = "")
        if private_der.empty? && (e_or_pass.nil? || e_or_pass == "" || n_or_pem.to_s.include?("-----BEGIN"))
          parsed = OpenSSL::PKey.read(n_or_pem.to_s)
          raise PKeyError, "Neither PUB key nor PRIV key: not an RSA key" unless parsed.is_a?(RSA)
          @n_bytes = parsed.n_bytes
          @e_bytes = parsed.e_bytes
          @private_der = parsed.private? ? parsed.to_der : ""
          return
        end
        raise PKeyError, "an RSA public key needs a modulus and an exponent" if n_or_pem.empty? || e_or_pass.empty?
        @n_bytes = n_or_pem
        @e_bytes = e_or_pass
        @private_der = private_der
      end
    end
  end
end
