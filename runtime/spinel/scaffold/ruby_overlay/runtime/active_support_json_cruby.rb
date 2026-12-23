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

module ActiveSupport
  module JSON
    class << self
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
        return json unless escape
        json = json.split("<", -1).join("\\u003c") if json.include?("<")
        json = json.split(">", -1).join("\\u003e") if json.include?(">")
        json = json.split("&", -1).join("\\u0026") if json.include?("&")
        json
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
        return invoke_custom_to_json(value) if custom_to_json?(value)
        begin
          ::JSON.generate(ActiveSupport::JSON.jsonable(value))
        rescue ArgumentError
          raise unless contains_custom_to_json?(value)
          ::JSON.generate(cruby_jsonable(value))
        end
      end

      private

      def contains_custom_to_json?(value)
        return true if custom_to_json?(value)
        case value
        when Array then value.any? { |item| contains_custom_to_json?(item) }
        when Hash then value.each_value.any? { |item| contains_custom_to_json?(item) }
        else false
        end
      end

      def cruby_jsonable(value)
        case value
        when Array then value.map { |item| cruby_jsonable(item) }
        when Hash
          out = {}
          value.each { |key, item| out[key.to_s] = cruby_jsonable(item) }
          out
        when Float then value.finite? ? value : nil
        when Symbol then value.to_s
        when Time then ActiveSupport::JSON.time_json(value)
        when NilClass, TrueClass, FalseClass, Integer, String then value
        else
          return RawJsonFragment.new(invoke_custom_to_json(value)) if custom_to_json?(value)
          raise ArgumentError, "ActiveSupport::JSON.encode: #{value.class} values are not supported yet"
        end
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
      return super() if state.is_a?(Hash) && state[:escape] == false
      JsonBuilder.escape_html_entities(super)
    end
  end
end
[String, Symbol, Array, Hash].each { |owner| owner.prepend(ActiveSupport::ToJsonEscapingEntities) }
