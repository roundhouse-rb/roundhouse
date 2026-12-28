# frozen_string_literal: true
# `Hash#to_query`'s nested grammar and ordering, for the ruby family: a
# Hash value renders as `outer[inner]=…`, an Array as repeated
# `key[]=…`, an empty container as nothing, and the strings at each
# Hash level are SORTED (Rails sorts them, except under an Array
# namespace) — exactly what `CgiIo.parse_form_into` reads back on this
# family's router, byte for byte what activesupport 8.1 writes. The
# shared `ActionView::ViewHelpers.to_query` (runtime/ruby) renders every
# value as a scalar in insertion order and says why the rest lives
# here: a poly walk over untyped values and an `Array#sort` are not
# shapes every strict target's emit answers, and the other families'
# routers do not read brackets anyway.
#
# Two methods reopened, the pair the shared file splits `to_query` into,
# and `button_to_params`, which the shared file writes flat for the same
# reason; this family's needs `button_to_param_entry` behind it.
# Each value's rendering is ONE string, and `to_query_pairs` orders the
# strings at its level — so `{a: [2, 1]}` keeps its array order inside
# the one string and `{b: …, a: …}` puts `a` first, as Rails does.
#
# Required by BOTH boots (the spinel scaffold's and the CRuby overlay's)
# after the chain that defines the shared methods, and `walk_dir_flat`
# copies it into every tree under runtime/hash_to_query.rb. campfire's
# tests write the shape twice: `rooms_closed_url(room, params: { room: {
# name: … }, user_ids: [ … ] })` and `user_push_subscriptions_url(params:
# { push_subscription: { … } })`.
module ActionView
  module ViewHelpers
    def self.to_query_pairs(params, namespace)
      pairs = []
      params.each do |key, value|
        name = namespace.empty? ? key.to_s : "#{namespace}[#{key.to_s}]"
        pair = to_query_value(name, value)
        pairs << pair unless pair.empty?
      end
      pairs = pairs.sort unless namespace.include?("[]")
      pairs.join("&")
    end

    def self.to_route_query(params)
      pairs = []
      params.each do |key, value|
        next if value.nil?
        pair = to_query_value(key.to_s, value)
        pairs << pair unless pair.empty?
      end
      pairs = pairs.sort
      pairs.join("&")
    end

    # Rails route-helper format+query+fragment suffix (`.format?a=1#anchor`):
    # lifts `:format` / `"format"` into `.format` and `:anchor` / `"anchor"`
    # into `#<fragment>`, merges `:params` into the query, omits top-level `nil`
    # entries, and appends `?query`. What names the host is no path's
    # (`ActionDispatch::Routing::RouteSet::RESERVED_OPTIONS`).
    def self.route_query_suffix(params)
      return "" unless params.is_a?(Hash) && !params.empty?
      fmt = ""
      anchor = ""
      slash = false
      rest = {}
      more = nil
      params.each do |k, v|
        if k == :format || k == "format"
          fmt = v.nil? ? "" : v.to_s
        elsif k == :anchor || k == "anchor"
          anchor = v.nil? ? "" : v.to_s
        elsif k == :script_name || k == "script_name" || k == :original_script_name || k == "original_script_name"
          # Reserved routing option; never serialized as a query parameter.
        elsif [:host, :protocol, :port, :subdomain, :domain, :tld_length, :only_path].include?(k)
          # Not under a String either: Rails' options are Symbols, and a request's own `"host"` is a parameter.
        elsif k == :trailing_slash
          slash = v ? true : false
        elsif k == :params
          more = v
        elsif !v.nil?
          rest[k] = v
        end
      end
      if more.is_a?(Hash)
        more.each do |k, v|
          rest.delete(k)
          rest[k] = v unless v.nil?
        end
      elsif !more.nil?
        rest[:params] = more
      end
      query = to_query_pairs(rest, "")
      out = fmt.empty? ? "" : ".#{escape_segment(fmt)}"
      out = "/" if slash && fmt.empty?
      out = "#{out}?#{query}" unless query.empty?
      anchor.empty? ? out : "#{out}##{escape_fragment(anchor)}"
    end

    def self.to_query_value(name, value)
      case value
      when Hash
        to_query_pairs(value, name)
      when Array
        parts = []
        value.each { |v| parts << to_query_value("#{name}[]", v) }
        parts.join("&")
      when nil
        url_encode(name)
      else
        "#{url_encode(name)}=#{url_encode(value.to_s)}"
      end
    end

    # Rails' `to_form_params`: a nested Hash's keys `outer[inner]`, an
    # Array's elements `name[]`, each value's `to_param`, a nil value's
    # attribute omitted, and the pairs sorted by name. Three levels (a
    # Hash or Array value, and an Array inside that Hash), the forms
    # written in the corpus; a deeper value is written as its string.
    def self.button_to_params(params)
      # Each input behind its name and its position, NUL-separated, so
      # sorting the strings sorts by name and keeps an Array's elements in
      # their order (a Range, a `sort_by` block and a `while` are not every
      # target's).
      entries = [""].drop(1)
      return "" unless params.is_a?(Hash)
      params.each do |key, value|
        if value.is_a?(Hash)
          value.each do |inner_key, inner|
            if inner.is_a?(Array)
              inner.each do |element|
                entries << button_to_param_entry("#{key}[#{inner_key}][]", entries.length, element)
              end
            else
              entries << button_to_param_entry("#{key}[#{inner_key}]", entries.length, inner)
            end
          end
        elsif value.is_a?(Array)
          value.each do |inner|
            entries << button_to_param_entry("#{key}[]", entries.length, inner)
          end
        else
          entries << button_to_param_entry(key.to_s, entries.length, value)
        end
      end
      entries.sort.map { |entry| entry.split("\u0000", 3).last.to_s }.join
    end

    def self.button_to_param_entry(name, position, value)
      param_val = if value.nil?
        nil
      elsif value.respond_to?(:to_param)
        value.to_param
      else
        ActiveSupport.to_param(value)
      end
      value_attr = param_val.nil? ? "" : %( value="#{button_to_attr_escape(param_val.to_s)}")
      "#{name.split("\u0000").join}\u0000#{position.to_s.rjust(9, "0")}\u0000<input type=\"hidden\" name=\"#{button_to_attr_escape(name)}\"#{value_attr}#{hidden_autocomplete_attr} />"
    end
  end
end
