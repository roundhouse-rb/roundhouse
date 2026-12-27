# frozen_string_literal: true
require "digest"
require "json"
require "securerandom"
# CRuby overlay session codec (`from_cookie` / `to_cookie`). CSRF
# minting lives in `runtime/ruby/action_controller/authenticity_token.rb`.
#
# The dispatchers no longer write this encoding: the session cookie is
# Rails' encrypted JSON (`runtime/cookie_store.rb`). `to_cookie` stays
# for callers that want a flat, deterministic text of a session.
module ActionDispatch
  class Session
    # Rails' `ActionDispatch::Session::SessionId` (`Rack::Session::SessionId`):
    # identifies a browser session independently of its stored hash entries and
    # rotates whenever `reset_session` / `clear` / `destroy` runs.
    class SessionId
      attr_reader :public_id

      def initialize(public_id = SecureRandom.hex(16))
        @public_id = public_id.to_s
      end

      def private_id
        "2::#{Digest::SHA256.hexdigest(@public_id)}"
      end

      def to_s
        @public_id
      end

      def empty?
        @public_id.empty?
      end

      def ==(other)
        case other
        when SessionId
          @public_id == other.public_id
        when String
          @public_id == other
        else
          false
        end
      end
      alias_method :eql?, :==

      def hash
        @public_id.hash
      end

      def inspect
        "#<ActionDispatch::Session::SessionId #{@public_id.inspect}>"
      end
    end

    module SessionIdMethods
      def _rh_init_lazy(raw_cookie, cookie_name)
        @data = nil
        @__rh_lazy_raw = raw_cookie
        @__rh_lazy_name = cookie_name
        @__rh_mutated = false
        @__rh_initial_payload = nil
        @__rh_exposed_strings = nil
        self
      end

      def _rh_mark_clean(initial_payload = nil)
        @__rh_mutated = false
        @__rh_initial_payload = initial_payload
        @__rh_exposed_strings = nil
        self
      end

      def _rh_empty_unloaded?
        @data.nil? && @__rh_lazy_raw == ""
      end

      def _rh_mutated?
        # Untracked sessions (e.g. `ActionDispatch::Session.new("k" => "v")`
        # created directly by middleware) have `@__rh_mutated == nil` and must
        # still run the normal payload-diff commit path.
        return true if @__rh_mutated.nil? || @__rh_mutated == true
        if @__rh_exposed_strings
          @__rh_exposed_strings.any? { |cur, orig| cur != orig }
        else
          false
        end
      end

      def _rh_initial_payload
        @__rh_initial_payload
      end

      def _rh_track_exposed(val)
        return val if @__rh_mutated != false
        if val.is_a?(Array) || val.is_a?(Hash)
          _rh_note_mutation unless val.frozen?
        elsif val.is_a?(String) && !val.frozen?
          (@__rh_exposed_strings ||= []) << [val, val.dup]
        end
        val
      end
      private :_rh_track_exposed

      def _rh_ensure_loaded
        return @data unless @data.nil?
        raw = @__rh_lazy_raw
        cname = @__rh_lazy_name
        @__rh_lazy_raw = nil
        @__rh_lazy_name = nil
        @data = {}
        if raw.is_a?(String) && !raw.empty?
          json = ActionController::MessageEncryptor.decrypted_json(
            Rails.application.secret_key_base, raw, "cookie." + cname
          )
          if json != ""
            parsed = ActionController::EncryptedCookieJar.parse(json)
            if parsed.is_a?(Hash)
              parsed.each { |k, v| @data[k.to_s] = v }
              sid = @data["session_id"]
              @_session_id = SessionId.new(sid) if sid.is_a?(String) && !sid.empty?
            end
          end
        end
        @data
      end

      def _rh_note_mutation
        _rh_ensure_loaded if @data.nil?
        if @__rh_mutated == false
          # Flip before calling `CookieStore.payload(self)` because `payload`
          # invokes `to_hash`, which otherwise re-enters `_rh_track_exposed`
          # on Hash/Array values (e.g. `session["flash"]`) and recurses.
          @__rh_mutated = true
          if @__rh_initial_payload.nil?
            if @__rh_exposed_strings && !@__rh_exposed_strings.empty?
              orig_by_id = {}.compare_by_identity
              @__rh_exposed_strings.each { |cur, orig| orig_by_id[cur] ||= orig }
              saved_data = @data
              @data = saved_data.transform_values { |v| orig_by_id.key?(v) ? orig_by_id[v] : v }
              begin
                @__rh_initial_payload = ActionDispatch::CookieStore.payload(self)
              ensure
                @data = saved_data
              end
            else
              @__rh_initial_payload = ActionDispatch::CookieStore.payload(self)
            end
          end
        end
      end
      private :_rh_note_mutation

      def [](key)
        return nil if @data.nil? && @__rh_lazy_raw == ""
        _rh_ensure_loaded if @data.nil?
        _rh_track_exposed(super)
      end

      def []=(key, value)
        _rh_note_mutation
        super
      end

      def fetch(key, default = nil)
        return default if @data.nil? && @__rh_lazy_raw == ""
        _rh_ensure_loaded if @data.nil?
        _rh_track_exposed(super)
      end

      def key?(key)
        return false if @data.nil? && @__rh_lazy_raw == ""
        _rh_ensure_loaded if @data.nil?
        super
      end
      alias_method :has_key?, :key?
      alias_method :include?, :key?

      def delete(key)
        return nil if @data.nil? && @__rh_lazy_raw == ""
        _rh_ensure_loaded if @data.nil?
        k = key.to_s
        return nil unless @data.key?(k)
        _rh_note_mutation
        super
      end

      def length
        return 0 if @data.nil? && @__rh_lazy_raw == ""
        _rh_ensure_loaded if @data.nil?
        super
      end
      alias_method :size, :length

      def empty?
        return true if @data.nil? && @__rh_lazy_raw == ""
        _rh_ensure_loaded if @data.nil?
        super
      end

      def keys
        return [] if @data.nil? && @__rh_lazy_raw == ""
        _rh_ensure_loaded if @data.nil?
        super
      end

      def values
        return [] if @data.nil? && @__rh_lazy_raw == ""
        _rh_ensure_loaded if @data.nil?
        res = super
        res.each { |v| _rh_track_exposed(v) } if @__rh_mutated == false
        res
      end

      def each(&block)
        return self if @data.nil? && @__rh_lazy_raw == ""
        _rh_ensure_loaded if @data.nil?
        @data.each_value { |v| _rh_track_exposed(v) } if @__rh_mutated == false && block
        super
      end

      def to_hash
        return {} if @data.nil? && @__rh_lazy_raw == ""
        _rh_ensure_loaded if @data.nil?
        @data.each_value { |v| _rh_track_exposed(v) } if @__rh_mutated == false
        super
      end
      alias_method :to_h, :to_hash

      def merge(other)
        _rh_ensure_loaded if @data.nil?
        super
      end

      def merge!(other)
        _rh_note_mutation
        other.each { |k, v| @data[k.to_s] = v } if other
        self
      end
      alias_method :update, :merge!

      def replace(other)
        return self if other.equal?(self)
        _rh_note_mutation
        @data = {}
        other.each { |k, v| @data[k.to_s] = v } if other
        self
      end

      def id
        _rh_ensure_loaded if @data.nil?
        stored = self["session_id"]
        if stored.is_a?(String) && !stored.empty?
          @_session_id = SessionId.new(stored) if @_session_id.nil? || @_session_id.public_id != stored
        elsif @_session_id.nil?
          @_session_id = SessionId.new
        end
        @_session_id
      end

      def _rh_set_session_id(sid)
        @_session_id = sid.is_a?(SessionId) ? sid : SessionId.new(sid)
      end

      def clear
        _rh_note_mutation
        res = super
        @_session_id = SessionId.new
        res
      end

      def destroy
        clear
      end
    end
    prepend SessionIdMethods

    def self._rh_lazy(raw_cookie, cookie_name)
      allocate._rh_init_lazy(raw_cookie, cookie_name)
    end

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

    def dig(key, *rest)
      val = self[key]
      return val if val.nil? || rest.empty?
      rest.each_with_index do |k, idx|
        return nil if val.nil?
        if val.is_a?(Hash)
          val = val.key?(k) ? val[k] : (val.key?(k.to_s) ? val[k.to_s] : (k.is_a?(String) && val.key?(k.to_sym) ? val[k.to_sym] : nil))
        elsif val.respond_to?(:dig)
          return val.dig(k, *rest[(idx + 1)..])
        else
          return nil
        end
      end
      val
    end
  end

  # Keep `Session#id` and `CookieStore`'s persisted `"session_id"` entry
  # bound to the same identity across browser requests and `reset_session`.
  if defined?(ActionDispatch::CookieStore)
    module CookieStoreSessionIdSync
      def restore(raw, name)
        session = super
        sid = session["session_id"]
        session._rh_set_session_id(sid) if sid.is_a?(String) && !sid.empty?
        session._rh_mark_clean if session.respond_to?(:_rh_mark_clean)
        session
      end

      def cookie_value(session, name)
        data = session.to_hash
        if !data.key?("session_id") || data["session_id"].to_s.empty?
          sid = session.respond_to?(:id) ? session.id.public_id : ActionDispatch::CookieStore.generate_sid
          data = { "session_id" => sid }.merge(data)
        end
        ActionController::MessageEncryptor.encrypt(
          Rails.application.secret_key_base,
          ActiveSupport::JSON.encode(data),
          "cookie." + name, "null"
        )
      end
    end
    CookieStore.singleton_class.prepend(CookieStoreSessionIdSync)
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
