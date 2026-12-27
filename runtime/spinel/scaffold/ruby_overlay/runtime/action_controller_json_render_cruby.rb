# frozen_string_literal: true
# CRuby fast path for `ActionController::JsonRender` and `JsonBuilder` response
# escaping. Loaded right after `runtime/action_controller_json_render` in the
# CRuby overlay's `boot.rb`.
#
# `runtime/spinel/action_controller_json_render.rb` implements its own pure-Ruby
# `emit_json` because strict/Spinel targets ship a `JSON` shim instead of the C
# `json` gem. On CRuby, `::JSON.generate` runs in C: trying strict generation
# first avoids even walking plain Hash/Array/String/Integer/Symbol/bool/nil
# payloads in Ruby, and falling back to `::JSON.generate(jsonify(value))` still
# emits the JSON text in C for payloads carrying `Time` or custom `as_json`
# objects (with the original `emit_json` as final fallback for non-finite floats
# or anything else the C generator rejects).
require "json"

module ActionController
  module JsonRender
    STRICT_GENERATE = { strict: true }.freeze
    DEFAULT_TIME_AS_JSON = (::Time.instance_method(:as_json) rescue nil)

    if defined?(::JSON::Coder)
      # Single-pass C encoder for plain Hash/Array/String/Integer/Float/Symbol/
      # bool/nil payloads that also handles Time and custom as_json leaves
      # without raising JSON::GeneratorError or cloning parent Hashes.
      FAST_CODER = ::JSON::Coder.new do |obj, is_key = false|
        next obj.to_s if is_key
        case obj
        when ::Time
          if obj.instance_of?(::Time) && obj.singleton_methods.empty? &&
             DEFAULT_TIME_AS_JSON && (::Time.instance_method(:as_json) == DEFAULT_TIME_AS_JSON rescue false)
            obj.utc? ? obj.xmlschema(3) : ActiveSupport::JSON.time_json(obj)
          else
            obj.respond_to?(:as_json) ? obj.as_json : ActiveSupport::JSON.time_json(obj)
          end
        when ::Hash, ::Array
          jsonify_structural(obj)
        when ::String
          val = obj.respond_to?(:as_json) ? obj.as_json : obj
          val.is_a?(::String) ? ::String.new(val) : jsonify_structural(val)
        when ::Float
          obj.finite? ? obj : nil
        else
          obj.respond_to?(:as_json) ? jsonify_structural(obj.as_json) : obj.to_s
        end
      end
    end

    def self.encode(value, escape = Rails.application.action_controller_escape_json_responses)
      JsonBuilder.escape_json_response(encode_raw_json(value), escape)
    end

    def self.encode_escaped(value)
      JsonBuilder.escape_json_response(encode_raw_json(value), true)
    end

    def self.encode_raw_json(value)
      if defined?(FAST_CODER)
        FAST_CODER.dump(value)
      else
        ::JSON.generate(value, STRICT_GENERATE)
      end
    rescue ::JSON::GeneratorError, ::JSON::NestingError
      jsonified = jsonify(value)
      begin
        ::JSON.generate(jsonified, STRICT_GENERATE)
      rescue ::JSON::GeneratorError, ::JSON::NestingError
        emit_json(jsonified)
      end
    end
  end
end

module JsonBuilder
  def self.escape_html_entities(json)
    if Rails.application.active_support_escape_html_entities_in_json
      json = json.split("<", -1).join("\\u003c") if json.include?("<")
      json = json.split(">", -1).join("\\u003e") if json.include?(">")
      json = json.split("&", -1).join("\\u0026") if json.include?("&")
    end
    if Rails.application.active_support_escape_js_separators_in_json
      json = json.gsub("\u2028", "\\u2028") if json.include?("\u2028")
      json = json.gsub("\u2029", "\\u2029") if json.include?("\u2029")
    end
    json
  end

  def self.escape_json_response(json, escape = Rails.application.action_controller_escape_json_responses)
    escape ? escape_html_entities(json) : json
  end
end
