# frozen_string_literal: true
require "digest"

# `ActiveSupport::Digest` — Rails' truncated hex digest helper
# (`ActiveSupport::Digest.hexdigest(arg)` returns the first 32 hex chars of
# `hash_digest_class.hexdigest(arg)`, defaulting to SHA-256 per Rails 7+/8.1).
module ActiveSupport
  class Digest
    @hash_digest_class = nil

    def self.hash_digest_class
      @hash_digest_class || ::Digest::SHA256
    end

    def self.hash_digest_class=(klass)
      unless klass.respond_to?(:hexdigest)
        raise ArgumentError, "#{klass} is expected to implement hexdigest class method"
      end
      @hash_digest_class = klass
      klass
    end

    def self.hexdigest(arg)
      klass = @hash_digest_class
      hex = klass.nil? ? ::Digest::SHA256.hexdigest(arg.to_s) : klass.hexdigest(arg.to_s).to_s
      hex[0, 32].to_s
    end
  end
end
