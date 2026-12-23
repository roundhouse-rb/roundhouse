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

    def self.encode(value, escape = Rails.application.action_controller_escape_json_responses)
      JsonBuilder.escape_json_response(encode_raw_json(value), escape)
    end

    def self.encode_escaped(value)
      JsonBuilder.escape_json_response(encode_raw_json(value), true)
    end

    def self.encode_raw_json(value)
      ::JSON.generate(value, STRICT_GENERATE)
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
    return json unless json.include?("<") || json.include?(">") || json.include?("&")
    json = json.split("<", -1).join("\\u003c") if json.include?("<")
    json = json.split(">", -1).join("\\u003e") if json.include?(">")
    json = json.split("&", -1).join("\\u0026") if json.include?("&")
    json
  end

  def self.escape_json_response(json, escape = Rails.application.action_controller_escape_json_responses)
    return json unless escape
    if Rails.application.active_support_escape_html_entities_in_json
      json = escape_html_entities(json)
    end
    if Rails.application.active_support_escape_js_separators_in_json
      json = json.gsub("\u2028", "\\u2028") if json.include?("\u2028")
      json = json.gsub("\u2029", "\\u2029") if json.include?("\u2029")
    end
    json
  end
end
