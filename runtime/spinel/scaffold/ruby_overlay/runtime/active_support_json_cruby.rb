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
        json.match?(JsonBuilder::JSON_HTML_ESCAPE_PATTERN) ? JsonBuilder.escape_html_entities(json) : json
      end

      def encode_without_escape(value)
        ::JSON.generate(value, strict: true)
      rescue ::JSON::GeneratorError
        if custom_to_json?(value)
          begin
            return value.to_json(escape: false)
          rescue ArgumentError
            return value.to_json
          end
        end
        ::JSON.generate(ActiveSupport::JSON.jsonable(value))
      end

      private

      def custom_to_json?(value)
        return false if value.nil? || value == true || value == false ||
          value.is_a?(String) || value.is_a?(Integer) || value.is_a?(Float) ||
          value.is_a?(Symbol) || value.is_a?(Time) || value.is_a?(Array) || value.is_a?(Hash)
        return false unless value.respond_to?(:to_json)
        owner = value.method(:to_json).owner
        owner != Object && owner != Kernel && !owner.name.to_s.start_with?("JSON::")
      end
    end
  end
end
