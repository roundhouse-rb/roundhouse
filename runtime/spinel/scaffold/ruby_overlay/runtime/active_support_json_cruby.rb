# frozen_string_literal: true
# ActiveSupport::JSON.encode without the jsonable walk when it would
# change nothing. The shared encoder copies the value into JSON-native
# shapes first (Symbols to Strings, Times to Rails' format, a non-finite
# Float to nil), then generates. Most values handed to it already are
# native: campfire's fragment keys digest record attributes, which the
# emit keeps as their stored Strings and Integers. `JSON.generate(value,
# strict: true)` encodes exactly those (and Symbols as their names, which
# is what the walk makes of them) and raises on everything else, a Time,
# NaN, a non-String key, or any subclass of String or Hash, which then
# takes the shared walk as before. The same bytes either way.
#
# A campfire fragment key on rubix2 (2026-10-22): 5.85 -> 4.55 us, and
# with `escape: false` (encode_without_escape) 0.77.
require "json"
require "time"

module ActiveSupport
  module JSON
    class << self
      # O(1) lookup set for UTC zone names (replaces linear Array#include?).
      UTC_ZONE_NAME_SET = {
        "UTC" => true,
        "Etc/UTC" => true,
        "Universal" => true,
        "Etc/Universal" => true,
        "Zulu" => true,
        "Etc/Zulu" => true,
        "UCT" => true,
        "Etc/UCT" => true,
      }.freeze

      def utc_zone_name?(name)
        UTC_ZONE_NAME_SET.key?(name)
      end

      # Single-allocation C `Time#xmlschema(3)` fast path matching shared
      # `ActiveSupport::JSON.time_json` byte-for-byte (3 truncated fractional
      # digits, `Z` for UTC or zero-offset under a UTC app zone, `±HH:MM`
      # otherwise).
      def time_json(t)
        return t.xmlschema(3) if t.utc?
        if t.zone == "UTC"
          return t.utc_offset == 0 ? t.getutc.xmlschema(3) : "#{t.strftime("%Y-%m-%dT%H:%M:%S.%3N")}Z"
        end
        return t.xmlschema(3) if t.utc_offset != 0
        utc_zone? ? t.getutc.xmlschema(3) : t.xmlschema(3)
      end

      # The generated document is fresh and unfrozen, as `gsub`'s copy of it
      # would be: with none of the three characters in it, it is the answer.
      # Looked for with `include?`, not the shared ASCII pattern: CRuby builds
      # that regexp again for a document in another encoding, and a document
      # with one non-ASCII character paid it on every encode (1.6 us for a
      # 515-byte fragment key against 0.09).
      #
      # A character it holds is escaped by cutting the document at it and
      # joining the pieces with the escape, not by the shared `gsub` with a
      # Hash, which makes and looks up a String at every match: the nine
      # fragment-key documents of a campfire room page (about 570 bytes and
      # four tags each) took 27-34 us that way and 6 split and joined. The
      # pieces keep the document's encoding, and the joined String is new.
      UNSUPPORTED_ENCODE_OPTIONS = %i[only except methods include root].freeze

      def encode(value, options = nil)
        escape = true
        unless options.nil?
          raise ArgumentError, "options must be a Hash" unless options.is_a?(Hash)
          UNSUPPORTED_ENCODE_OPTIONS.each do |opt|
            if options.key?(opt) || options.key?(opt.to_s)
              raise ArgumentError, "ActiveSupport::JSON.encode does not support #{opt.inspect}"
            end
          end
          escape = false if options[:escape] == false
        end
        json = encode_without_escape(value)
        escape ? JsonBuilder.escape_html_entities(json) : json
      end

      # One frozen Hash: a literal `strict: true` was a new Hash for every
      # document, and json 3's `JSON.generate` copies options that are not frozen.
      STRICT_GENERATE = { strict: true }.freeze

      class RawJsonFragment
        def initialize(raw)
          @raw = raw
        end

        def to_json(*)
          @raw
        end
      end

      def encode_without_escape(value)
        ::JSON.generate(value, STRICT_GENERATE)
      rescue ::JSON::GeneratorError
        return invoke_custom_to_json(value) if writes_itself?(value)
        ::JSON.generate(jsonified(value))
      end

      alias_method :rh_shared_jsonable, :jsonable

      # Not a JSON number: Rails writes a decimal as a String, so that no reader rounds it.
      def jsonable(value)
        case value
        when ::BigDecimal then value.finite? ? value.to_s("F") : nil
        when Array, Hash, NilClass, TrueClass, FalseClass, Numeric, String, Symbol, Time then rh_shared_jsonable(value)
        else
          raise ArgumentError, "ActiveSupport::JSON.encode: #{value.class} values are not supported yet" unless value.respond_to?(:as_json)
          value.as_json
        end
      end

      private

      # Rails' `jsonify`: what an `as_json` answers is asked again, until only JSON's own values are left.
      def jsonified(value)
        case value
        when Array then value.map { |item| jsonified(item) }
        when Hash
          out = {}
          value.each { |key, item| out[key.to_s] = jsonified(item) }
          out
        when Float then value.finite? ? value : nil
        when ::BigDecimal then jsonable(value)
        when Symbol then value.to_s
        when Time then jsonable(value)
        when NilClass, TrueClass, FalseClass, Integer, String then value
        else
          return RawJsonFragment.new(invoke_custom_to_json(value)) if writes_itself?(value)
          answered = jsonable(value)
          return jsonified(answered) unless answered.equal?(value)
          # Not asked again where it answers itself: that has no end.
          raise ArgumentError, "ActiveSupport::JSON.encode: #{value.class}#as_json answers itself" unless custom_to_json?(value)
          RawJsonFragment.new(invoke_custom_to_json(value))
        end
      end

      # Its own `to_json`, and no `as_json` of its own, which Rails asks first.
      def writes_itself?(value)
        custom_to_json?(value) && !(value.respond_to?(:as_json) && value.method(:as_json).owner != Object)
      end

      def custom_to_json?(value)
        return false if value.is_a?(NilClass) || value.is_a?(TrueClass) || value.is_a?(FalseClass) ||
          value.is_a?(String) || value.is_a?(Integer) || value.is_a?(Float) ||
          value.is_a?(Symbol) || value.is_a?(Time) || value.is_a?(Array) || value.is_a?(Hash)
        return false unless value.respond_to?(:to_json)
        owner = value.method(:to_json).owner
        owner != Object && owner != Kernel && !owner.name.to_s.start_with?("JSON::")
      end

      def invoke_custom_to_json(value)
        params = value.method(:to_json).parameters
        has_nokey = params.any? { |kind, _| kind == :nokey }
        has_explicit_kw = params.any? { |kind, _| kind == :key || kind == :keyreq }
        accepts_escape = if has_nokey
          false
        elsif params.any? { |kind, name| kind == :keyrest || ((kind == :key || kind == :keyreq) && name == :escape) }
          true
        elsif has_explicit_kw
          false
        else
          params.any? { |kind, _| kind == :rest || kind == :req || kind == :opt }
        end
        accepts_escape ? value.to_json(escape: false) : value.to_json
      end
    end
  end
end

# Rails' `ToJsonWithActiveSupportEncoder`, for a receiver `lower::to_json` left alone: a page holds the text in a
# `<script>`, and `</script>` inside a String would close it.
module ActiveSupport
  module ToJsonEscapingEntities
    def to_json(state = nil, *)
      # Not inside another document: the generator passes its state, and the outer call escapes the whole.
      return super if state.is_a?(::JSON::State)
      # Not `super()`: a Symbol's is Object's below, which escapes.
      return ActiveSupport::JSON.encode_without_escape(self) if state.is_a?(Hash) && state[:escape] == false
      return ActiveSupport::JSON.encode(state.is_a?(Hash) ? as_json(state) : self) if is_a?(Array) || is_a?(Hash)
      JsonBuilder.escape_html_entities(super)
    end
  end
end
[String, Symbol, Array, Hash].each { |owner| owner.prepend(ActiveSupport::ToJsonEscapingEntities) }

# Rails' `Enumerable#as_json` and `Struct#as_json`, for the two the json gem writes as their `to_s`. Not on Enumerable
# itself: a Relation and an app's own collection have their `to_json`.
module ActiveSupport
  module ToJsonThroughCollection
    def to_json(state = nil, *)
      value = is_a?(Struct) ? to_h : to_a
      # Not Rails' `to_s` for `JSON.generate(set)`: a Set inside a Hash comes here with the same state, and is an Array there.
      return ActiveSupport::JSON.encode_without_escape(value) if state.is_a?(::JSON::State) || state.is_a?(Hash) && state[:escape] == false
      ActiveSupport::JSON.encode(value)
    end
  end
end
[Set, Struct].each { |owner| owner.prepend(ActiveSupport::ToJsonThroughCollection) }

class BigDecimal
  def as_json(_options = nil)
    ActiveSupport::JSON.jsonable(self)
  end
end

class Time
  def as_json(_options = nil)
    ActiveSupport::JSON.time_json(self)
  end
end

# Rails' `Object#to_json`: what `as_json` answers, not Ruby's `to_s`. A class with its own `to_json` keeps it.
class Object
  def to_json(state = nil, *)
    # Not for `JSON.generate(object)`: Ruby's own generator asks with its state, and Rails leaves that call as it is.
    return super if state.is_a?(::JSON::State)
    options = state.is_a?(Hash) ? state.reject { |key, _| key == :escape } : {}
    value = options.empty? ? as_json : as_json(options)
    return ActiveSupport::JSON.encode_without_escape(value) if state.is_a?(Hash) && state[:escape] == false
    ActiveSupport::JSON.encode(value)
  end
end

class Range
  def as_json(_options = nil)
    to_s
  end
end

class Struct
  def as_json(options = nil)
    options ? to_h.as_json(options) : to_h.as_json
  end
end

class Float
  def as_json(_options = nil)
    finite? ? self : nil
  end
end
