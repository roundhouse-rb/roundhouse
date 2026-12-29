# frozen_string_literal: true

# Runtime encoder behind inline `render json: <expr>` on the CRuby, JRuby
# and spinel trees (the controller rewrite lowers that to
# `render(ActionController::JsonRender.encode(v), content_type:
# "application/json")`).
#
# Mirrors Rails' to_json pipeline shape: `as_json` first (a model's
# custom serialization hook — lobsters' Story#as_json builds its API
# hash), then a structural walk that JSON-primitivizes the values.
# Time renders as iso8601(3), the ActiveSupport as_json format.
#
# Serializes its own JSON text (`emit_json`) rather than calling
# `JSON.generate`: the transpiled runtime ships a `JSON` shim module
# (runtime/json.rb, for targets without a json stdlib) whose `generate`
# shadows the gem's — routing through it here would `to_s` the payload
# into Ruby-inspect notation, not JSON.
#
# A site whose value the compiler typed as a class it could write an
# `as_json_str` writer for
# — declared readers, or a model's own `as_json` in a shape
# lower::as_json_shape reads, or a collection of either — never reaches
# this: lower::as_json_poro respells it `render plain: <text>,
# content_type: "application/json"`, on every target. What is left here
# — a Hash literal, an untyped value, an `as_json` outside those shapes
# — surfaces on the strict targets as an unresolved constant until the
# writer covers it.
module ActionController
  module JsonRender
    def self.encode(value, escape = Rails.application.action_controller_escape_json_responses)
      JsonBuilder.escape_json_response(emit_json(jsonify(value)), escape)
    end

    # Not the application's setting alone: the controller rendering the response may set its own `escape_json_responses`.
    def self.response_escape
      controller = ActionController::Current.controller
      controller.nil? ? Rails.application.action_controller_escape_json_responses : controller.json_render_escape
    end

    def self.encode_for_callback(value)
      encode_escaped(value)
    end

    # General serialization (including Inertia props) is not the JSON
    # renderer, so its escaping does not follow escape_json_responses.
    def self.encode_escaped(value)
      JsonBuilder.escape_json_response(emit_json(jsonify(value)), true)
    end

    # Not in `encode`: Inertia's props encode a String, and only the json renderer sends one as it is.
    def self.body(value, escape = Rails.application.action_controller_escape_json_responses)
      value.is_a?(String) ? value : encode(value, escape)
    end

    def self.body_for_callback(value)
      value.is_a?(String) ? value : encode_for_callback(value)
    end

    def self.jsonify(value)
      # A custom as_json wins, whatever the object (Rails semantics).
      # Guard on arity-tolerant call: Rails' as_json takes an options
      # hash; model-emitted ones declare `(options = {})`.
      if !value.is_a?(Hash) && !value.is_a?(Array) && value.respond_to?(:as_json)
        return jsonify_structural(value.as_json)
      end
      jsonify_structural(value)
    end

    def self.jsonify_structural(value)
      case value
      when Hash
        out = {}
        value.each { |k, v| out[k.to_s] = jsonify(v) }
        out
      when Array
        value.map { |v| jsonify(v) }
      when Time
        value.iso8601(3)
      when String, Integer, Float, TrueClass, FalseClass, NilClass
        value
      when Symbol
        value.to_s
      else
        # Last resort: an object with no as_json — its to_s is more
        # useful in a payload than a crash. (ActiveRecord rows always
        # have accessors; this arm is for stray value objects.)
        value.to_s
      end
    end

    # JSON text from an already-jsonified tree (String/Numeric/bool/
    # nil/Array/Hash-with-string-keys only).
    def self.emit_json(value)
      case value
      when Hash
        "{" + value.map { |k, v| "#{emit_json(k.to_s)}:#{emit_json(v)}" }.join(",") + "}"
      when Array
        "[" + value.map { |v| emit_json(v) }.join(",") + "]"
      when String
        quote_json(value)
      when NilClass
        "null"
      else # Integer, Float, true, false
        value.to_s
      end
    end

    JSON_ESCAPES = {
      "\"" => "\\\"", "\\" => "\\\\", "\b" => "\\b", "\f" => "\\f",
      "\n" => "\\n", "\r" => "\\r", "\t" => "\\t"
    }.freeze

    def self.quote_json(s)
      escaped = s.gsub(/["\\\x00-\x1f]/) do |c|
        JSON_ESCAPES[c] || format("\\u%04x", c.ord)
      end
      "\"#{escaped}\""
    end
  end
end

# Configuration-aware response policy for the Rails-compatible runtime trees.
module JsonBuilder
  # Not in json_builder.rb: not every target that takes it has a Time.
  def self.encode_other(value)
    value.is_a?(Time) ? "\"#{ActiveSupport::JSON.time_json(value)}\"" : "\"#{encode_string(value.to_s)}\""
  end

  # Rails' renderer can disable all extra escaping. JSONP retains the
  # encoder's escaping, including its separate JS separator setting.
  def self.escape_json_response(json, escape = Rails.application.action_controller_escape_json_responses)
    escape ? escape_html_entities(json) : json
  end

  # Not in the response's policy alone: `to_json` and `ActiveSupport::JSON.encode` go by the same two settings.
  def self.escape_html_entities(json)
    json = escape_angles(json) if Rails.application.active_support_escape_html_entities_in_json
    if Rails.application.active_support_escape_js_separators_in_json
      json = json.gsub("\u2028", "\\u2028").gsub("\u2029", "\\u2029")
    end
    json
  end

  HTML_UNESCAPES = { "\\u003c" => "<", "\\u003e" => ">", "\\u0026" => "&" }.freeze

  # Not the writer's text as written: its strings escape <>& whatever the setting, so they are unescaped first and the
  # response's own policy (the controller's `escape_json_responses`) applied, as Rails' renderer does.
  def self.render_json_text(json)
    escape_json_response(unescape_html_entities(json), ActionController::JsonRender.response_escape)
  end

  # Not a plain gsub of `\u003c`: a backslash the text escaped (`\\`) is taken whole, so the `u003c` after it stays text.
  def self.unescape_html_entities(json)
    return json unless json.include?("\\u00")
    json.gsub(/\\(?:u003c|u003e|u0026|.)/m) { |m| HTML_UNESCAPES[m] || m }
  end
end
