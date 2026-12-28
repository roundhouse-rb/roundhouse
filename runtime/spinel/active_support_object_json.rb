# frozen_string_literal: true
# `ActiveSupport::JSON` for a value that answers its own `as_json`, on Spinel; CRuby's is
# scaffold/ruby_overlay/runtime/active_support_json_cruby.rb, where every object has one.
# Not left to the boot: `module JSON` with no require here reads as the program's own JSON (project.rs `bundled_require_gaps`).
require "json"

module ActiveSupport
  module JSON
    def self.encode(value)
      JsonBuilder.escape_html_entities(::JSON.generate(ActiveSupport::JSON.jsonified(value)))
    end

    def self.encode_without_escape(value)
      ::JSON.generate(ActiveSupport::JSON.jsonified(value))
    end

    # `as_json` of a list or a Hash: each object's own answer, not asked again.
    def self.jsonable(value)
      case value
      when Array then value.map { |item| ActiveSupport::JSON.jsonable(item) }
      when Hash
        out = {}
        value.each { |key, item| out[key.to_s] = ActiveSupport::JSON.jsonable(item) }
        out
      when Float then value.finite? ? value : nil
      when Symbol then value.to_s
      when Time then ActiveSupport::JSON.time_json(value)
      when nil, true, false, Integer, String then value
      when Numeric then value.to_s
      else
        return value.as_json if value.respond_to?(:as_json)
        # Left to the generator, which asks an object its own `to_json`.
        return value if value.respond_to?(:to_json)
        # Not an object's instance variables, which Rails writes where no `as_json` is defined: Spinel cannot list them.
        raise ArgumentError, "ActiveSupport::JSON.encode: #{value.class} values are not supported yet"
      end
    end

    # Rails' `jsonify`: what an `as_json` answers is asked again, until only JSON's own values are left.
    def self.jsonified(value)
      case value
      when Array then value.map { |item| ActiveSupport::JSON.jsonified(item) }
      when Hash
        out = {}
        value.each { |key, item| out[key.to_s] = ActiveSupport::JSON.jsonified(item) }
        out
      when nil, true, false, Numeric, String, Symbol, Time then ActiveSupport::JSON.jsonable(value)
      else
        answered = ActiveSupport::JSON.jsonable(value)
        # Not asked again where it answers itself: that has no end.
        answered.equal?(value) ? value : ActiveSupport::JSON.jsonified(answered)
      end
    end
  end
end
