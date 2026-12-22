# frozen_string_literal: true
require "json"
# CRuby overlay session codec (`from_cookie` / `to_cookie`). CSRF
# minting lives in `runtime/ruby/action_controller/authenticity_token.rb`.
#
# The dispatchers no longer write this encoding: the session cookie is
# Rails' encrypted JSON (`runtime/cookie_store.rb`). `to_cookie` stays
# for callers that want a flat, deterministic text of a session.
module ActionDispatch
  class Session
    # Decode a `_session` cookie value into a Session. Tolerates a
    # missing/garbled cookie by starting empty — the benchmark never
    # sends one on first contact, and a stale cookie shape after a
    # redeploy should mean "logged out", not a 500.
    def self.from_cookie(raw)
      data = {}
      raw.to_s.split("&").each do |pair|
        eq = pair.index("=")
        next if eq.nil?
        k = CgiIo.url_decode(pair[0, eq])
        v = CgiIo.url_decode(pair[(eq + 1)..].to_s)
        data[k] = Session.json_value(v) unless k.empty?
      end
      Session.new(data)
    end

    # Not a 500 for a cookie of the earlier shape, whose values were their `to_s`: that text is the value.
    def self.json_value(text)
      JSON.parse(text)
    rescue JSON::ParserError
      text
    end

    # Inverse of from_cookie. Deterministic (insertion order), so
    # dispatch can compare inbound-vs-outbound encodings to decide
    # whether a Set-Cookie is needed at all.
    # Not `v.to_s`: Rails' cookie store keeps each value as JSON, so Devise's `[[id], salt]` reads back as an Array.
    def to_cookie
      to_h.map { |k, v| "#{CgiIo.url_encode(k)}=#{CgiIo.url_encode(JSON.generate(v))}" }.join("&")
    end
  end
end

# Rails' `ActionController::Base#response_body` is an Array of body chunks,
# so callers like `response_body.sum(&:bytesize)` expect `Enumerable#sum` over
# chunks rather than `String#sum`'s 16-bit ASCII checksum, while existing
# callers/tests expect String methods (`strip`, `==`, `to_s`) on `response_body`.
if defined?(ActionController::Base)
  module ActionController
    class ResponseBodyString < String
      DEFAULT_SUM = Object.new.freeze

      def sum(init = DEFAULT_SUM, &block)
        if block
          [self].sum(init.equal?(DEFAULT_SUM) ? 0 : init, &block)
        else
          init.equal?(DEFAULT_SUM) ? super() : super(init)
        end
      end
    end

    module ResponseBodyStringMethods
      def response_body
        ResponseBodyString.new(super.to_s)
      end

      def __rh_response_body
        ResponseBodyString.new(super.to_s)
      end
    end
    Base.prepend(ResponseBodyStringMethods)
  end
end
