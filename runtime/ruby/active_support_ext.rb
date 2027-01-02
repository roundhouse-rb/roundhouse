# frozen_string_literal: true
# ActiveSupport blank-predicate reopen — ruby-family surface only
# (inflector_ext.rb pattern): shipped to the scaffold trees via the
# project.rs stems list, NOT in the runtime_loader tables, so the
# strict-target transpilers never see the class dispatch below.
#
# String inflection helpers (`underscore` / `demodulize` / …) live in
# `active_support_inflections.rb` for the Ruby/Spinel scaffold. Strict
# targets do not host that char-walk yet — controller_name/path are
# AOT-literalized in the controller lowerer instead. Require it here
# so the scaffold ActiveSupport module is one constant with both
# surfaces.
require_relative "active_support_inflections"
require_relative "hash_deep_merge"
require_relative "active_support_number_helper"
#
# `src/lower/blank.rs` grounds `blank?`/`present?`/`presence` by the
# receiver's static type and every target compiles the result. What it
# CANNOT ground is a receiver it has no type for — an untyped reader, an
# unresolved inference var, a multi-variant union. Those kept their
# dynamic `x.present?` call, which only CRuby could serve (the core_ext
# reopen of Object); on an AOT tree the send had nowhere to land, and
# lobsters' `Pushover.API_TOKEN.present?` — an unassigned `cattr_accessor`
# read, i.e. nil — took every /settings render down with it.
#
# So the residue routes HERE instead. Taking the receiver as an ARGUMENT
# is what makes this legal where the type-directed forms are not: the
# value is evaluated exactly once, so a receiver with effects grounds
# too; the helper checks the value's class and optional `empty?`.
#
# Semantics are Rails', not an approximation — nil, false, and an empty
# String/Array/Hash are blank; `0` and `:sym` are present. Verified shape
# by shape against `Object#blank?`.
#
# The STRING branch uses Rails' whitespace match. ActiveSupport's
# `String#blank?` is `/\A[[:space:]]*\z/`, so `" ".blank?` is true.
# `lower::blank` grounds typed String sites separately. The two must
# agree, because which of them serves a given
# call is a fact about type INFERENCE, not about the program. campfire's
# bot API is what priced it: `raw_request_body.blank?` reaches this
# function (the reader's type is not inferred), and a boost posted with
# a body of three spaces was accepted where Rails answers 422.
#
# Other objects use Rails' optional `empty?` protocol. Their `to_s`
# says nothing about blankness and may even return nil.
# Not left to whichever file loads first: `module JSON` below reads to the require pass as the program's own JSON, so it writes `require "json"` nowhere (project.rs `bundled_require_gaps`).
require "json"
require_relative "json_builder"

module ActiveSupport
  class DelegationError < ::NoMethodError
  end

  # `ActiveSupport::JSON` — Rails' JSON coder over the json library.
  #
  # `encode` is `value.as_json.to_json` with Rails' default HTML-entity
  # escaping (`JsonBuilder.escape_html_entities`; the U+2028/U+2029
  # separators are left alone, as `load_defaults` 8.1+ leaves them).
  # campfire encodes a flat Hash for the unread notice
  # (`ActiveSupport::JSON.encode(roomId: room.id)`, broadcast with
  # `coder: nil`, basecamp/once-campfire#292), and since its response
  # cache an Array of request facts (`CachedResponses#response_cache_key`)
  # and the raw attributes of cached records (`RecordCache.fetch`).
  #
  # `as_json` is spelled out for the values those carry — nil, booleans,
  # numbers, Strings, Symbols, Times, and Arrays/Hashes of them, keys as
  # their `to_s`, a non-finite Float as null, as Rails answers. Anything
  # else (a record) raises rather than encode some other text.
  #
  # `decode` is `JSON.parse`, which is all Rails' is while
  # `ActiveSupport.parse_json_times` keeps its default (off).
  module JSON
    def self.encode(value)
      JsonBuilder.escape_html_entities(::JSON.generate(ActiveSupport::JSON.jsonable(value)))
    end

    # `encode(value, escape: false)`, which `lower::symbolize_keys`
    # routes here: the same document without the HTML-entity escaping,
    # for text no page embeds (a digest's input).
    def self.encode_without_escape(value)
      ::JSON.generate(ActiveSupport::JSON.jsonable(value))
    end

    def self.decode(text)
      ::JSON.parse(text)
    end

    # Rails' aliases (`alias_method :load, :decode`, `:dump, :encode`);
    # solid_queue's recurring task arguments go through them.
    def self.load(text)
      ActiveSupport::JSON.decode(text)
    end

    def self.dump(value)
      ActiveSupport::JSON.encode(value)
    end

    # One `case` rather than a chain of tests: each read of the untyped
    # value is a site the runtime typing gate counts.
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
      # Not a JSON number: Rails writes a decimal as a String, so that no reader rounds it.
      when Numeric then value.to_s
      else raise ArgumentError, "ActiveSupport::JSON.encode: #{value.class} values are not supported yet"
      end
    end

    # A Time as Rails' `TimeWithZone#as_json` writes it: `xmlschema(3)`,
    # three fractional digits (truncated, as xmlschema does) and the
    # offset, with `Z` for UTC. The runtime's Times stand in for
    # TimeWithZone values in the app's zone, and a zone with no offset is
    # taken to be UTC (Rails writes `+00:00` for a non-UTC zone at offset
    # zero, such as London in winter).
    def self.time_json(t)
      # Concatenate onto a fresh local: Spinel refuses a shared String
      # written from a conditional into the format append below.
      zone = (t.zone == "UTC" || (t.utc_offset == 0 && ActiveSupport::JSON.utc_zone?) ? "Z" : t.strftime("%:z")) + ""
      t.strftime("%Y-%m-%dT%H:%M:%S") + format(".%03d", t.usec / 1000) + zone
    end

    # Not inlined at the call site: a strict target has built no written-down encoder, and this ruby-family/spinel seam is what reports it unsupported there.
    def self.written(text)
      text
    end

    # Not offset zero alone: Rails writes `Z` only when the zone is UTC itself, and `+00:00` for London in winter.
    def self.utc_zone?
      zone = ActiveSupport.current_zone
      name = zone.nil? ? Rails.application.config_time_zone : zone.name
      utc_zone_name?(name)
    end

    def self.utc_zone_name?(name)
      UTC_ZONE_NAMES.include?(name)
    end

    UTC_ZONE_NAMES = ["UTC", "Etc/UTC", "Universal", "Etc/Universal", "Zulu", "Etc/Zulu", "UCT", "Etc/UCT"].freeze

    # Not `time_json` at the call site: a nil Time is `null`, and a written-down encoder would otherwise read its value twice.
    def self.time_fragment(t)
      return "null" if t.nil?
      "\"" + ActiveSupport::JSON.time_json(t) + "\""
    end
  end

  # ActiveSupport's `deep_dup` (core_ext/object/deep_dup.rb). One walk,
  # also what `ErrorReporter` hands each subscriber. A Hash is copied
  # into a fresh Hash: String and Symbol keys first, every other key
  # after them, which is where Rails' delete-and-store lands. An Array
  # copies each element. A Method, an UnboundMethod, a Singleton, or
  # anything that answers `duplicable?` with false is itself; anything
  # else is its `dup` (an Integer's, nil's or a Symbol's is itself).
  # `lower::symbolize_keys` routes a typed Hash or Array receiver here.
  # Not a table of hooks to run: an `on_load` block is carried into its class when the app is read, or reported.
  def self.run_load_hooks(name, base = nil)
    nil
  end

  def self.deep_dup(value)
    case value
    when Array then value.map { |item| ActiveSupport.deep_dup(item) }
    when Hash
      # A fresh Hash, not `dup`: String and Symbol keys first, every
      # other key after them. The key class is read once; the second
      # pass used to ask it again.
      out = {}
      deferred_keys = []
      deferred_items = []
      value.each do |key, item|
        if key.is_a?(String) || key.is_a?(Symbol)
          out[key] = ActiveSupport.deep_dup(item)
        else
          deferred_keys << key
          deferred_items << item
        end
      end
      i = 0
      while i < deferred_keys.length
        out[ActiveSupport.deep_dup(deferred_keys[i])] = ActiveSupport.deep_dup(deferred_items[i])
        i += 1
      end
      out
    else
      # Not duplicable? (core_ext/object/duplicable.rb): the value itself.
      if value.is_a?(Method) || value.is_a?(UnboundMethod) || (defined?(::Singleton) && value.is_a?(::Singleton))
        value
      elsif value.respond_to?(:duplicable?) && !value.duplicable?
        value
      else
        value.dup
      end
    end
  end

  def self.blank?(value)
    case value
    when NilClass, FalseClass then true
    when TrueClass, Numeric, Time then false
    when String
      value.empty? || begin
        /\A[[:space:]]*\z/.match?(value)
      rescue Encoding::CompatibilityError
        Regexp.new("\\A[[:space:]]*\\z".encode(value.encoding), Regexp::FIXEDENCODING).match?(value)
      end
    else
      # A record answers for itself. `ActiveRecord::Core` declares both
      # predicates — `def blank? = false` and `def present? = true`, both
      # `:nodoc:` — so a record never reaches `Object#blank?` in Rails and
      # its `empty?` is never asked, whatever it would say. Asked here, an
      # app that declares `empty?` on `ApplicationRecord` answered `blank?`
      # for a record that is there.
      #
      # The question goes to the class, as `case`'s own arms above do:
      # `value.is_a?` is a method, which an app may answer as it likes and
      # a `BasicObject` does not have at all.
      if defined?(::ActiveRecord::Base) && ::ActiveRecord::Base === value
        false
      else
        value.respond_to?(:empty?) ? !!value.empty? : false
      end
    end
  end

  def self.present?(value)
    !blank?(value)
  end

  # ActiveSupport's `Object#to_param`, for a receiver inference could not
  # type — `lower::to_param_residue` routes it here, as `lower::blank`
  # routes an untyped `blank?`. lobsters' anonymous story-list cache key
  # is the shape:
  #
  #     opts.merge(page: page).sort.map { |k, v| "#{k}=#{v.to_param}" }
  #
  # with `true`, an Integer and the `length` Hash as the values. Rails'
  # answers by kind: `to_s` for true/false/numbers/Symbols, the String
  # itself, `to_query` for a Hash, the elements' params joined by "/" for
  # an Array. A record keeps its own `to_param` (Story's is `short_id`),
  # so that one stays a send and dispatches on the model.
  #
  # `nil.to_param` is nil in Rails; the lowering only routes sites whose
  # result is interpolated, where nil renders "", so "" is what this
  # answers and the method stays String-typed.
  #
  # `to_s` IS Rails' answer for every scalar — nil (""), true/false,
  # numbers, Symbols, Strings — so only the containers and records
  # branch. Fewer reads of the untyped parameter is fewer untyped sites
  # (the runtime's typing ceiling counts each one).
  def self.to_param(value)
    return ActionView::ViewHelpers.to_query(value) if value.is_a?(Hash)
    return value.map { |e| ActiveSupport.to_param(e) }.join("/") if value.is_a?(Array)
    return value.to_param.to_s if value.is_a?(ActiveRecord::Base)
    value.to_s
  end

  # `Hash#to_query` (no namespace), for a receiver `lower::symbolize_keys`
  # routes here: a Hash whose values may nest, or one inference could not
  # type (`request.query_parameters.deep_dup.to_query`). It is ONE
  # grammar on every target, activesupport 8.1's
  # `core_ext/object/to_query.rb` rule for rule: `key=value`, both
  # CGI-escaped; a nested Hash is `parent[child]=…`; an Array is
  # `key[]=…` per element; nil is the bare escaped key; an empty Hash or
  # Array VALUE is dropped. The `"k=v"` strings of a level are SORTED —
  # the encoded pairs, not the keys — except under an Array namespace
  # (a `[]` in it), where order is the array's. The result is a 301
  # target in EngineeredAt, so it must be byte-identical to Rails'.
  #
  # Not `ViewHelpers.to_query`: that is the SHARED scalar rendering in
  # insertion order, and the nesting version is a ruby-family reopen. A
  # receiver that is not a Hash raises, as Rails' `Object#to_query`
  # does for want of its `key` argument.
  def self.to_query(value)
    raise ArgumentError, "wrong number of arguments (given 0, expected 1)" unless value.is_a?(Hash)
    query_pairs(value, "")
  end

  def self.query_pairs(hash, namespace)
    pairs = []
    hash.each do |key, item|
      empty_container = (item.is_a?(Hash) && item.empty?) || (item.is_a?(Array) && item.empty?)
      next if empty_container
      # One `to_s` of the untyped key. The ceiling counts each read.
      key_text = key.to_s
      name = namespace.empty? ? key_text : "#{namespace}[#{key_text}]"
      pairs << query_value(name, item)
    end
    pairs = pairs.sort unless namespace.include?("[]")
    pairs.join("&")
  end

  # `CGI.escape`: BYTE-wise, so a non-ASCII character becomes its UTF-8
  # `%XX` run (`é` -> `%C3%A9`) and a control character its `%09`.
  # Unreserved is `A-Za-z0-9 _ . - ~`; a space is `+`. The shared
  # `ViewHelpers.url_encode` is a table over the ASCII punctuation and
  # passes every other byte through, which is fine for a path segment
  # a router reads back and wrong for a 301 target.
  def self.query_escape(text)
    hex = "0123456789ABCDEF"
    out = +""
    i = 0
    n = text.bytesize
    while i < n
      b = text.getbyte(i)
      if (b >= 48 && b <= 57) || (b >= 65 && b <= 90) || (b >= 97 && b <= 122) || b == 45 || b == 46 || b == 95 || b == 126
        out << b.chr
      elsif b == 32
        out << "+"
      else
        out << "%" << hex[b / 16] << hex[b % 16]
      end
      i += 1
    end
    out
  end

  def self.query_value(name, item)
    if item.is_a?(Hash)
      query_pairs(item, name)
    elsif item.is_a?(Array)
      prefix = "#{name}[]"
      return query_escape(prefix) if item.empty?
      parts = []
      item.each { |element| parts << query_value(prefix, element) }
      parts.join("&")
    elsif item.nil?
      query_escape(name)
    else
      "#{query_escape(name)}=#{query_escape(item.to_s)}"
    end
  end

  def self.presence(value)
    blank?(value) ? nil : value
  end

  # Rails' `Object#presence_in(another)` — `in?(another) ? self : nil`,
  # the allow-list spelling for a value that came off the wire
  # (campfire's `params.require(:user)[:role].presence_in(%w[ member
  # administrator ])`). Grounded here rather than as a core_ext reopen
  # so every target has a method to dispatch; the list is a String
  # allow-list in every corpus site, which is what lets the parameter
  # be declared rather than left untyped.
  def self.presence_in(value, list)
    value.is_a?(String) && list.include?(value) ? value : nil
  end

  def self.symbol_presence_in(value, list)
    value.is_a?(Symbol) && list.include?(value) ? value : nil
  end

  # Rails' `ActiveModel::Errors#to_hash`: each attribute with errors, in
  # the order of its first error, to its messages
  # (`{ title: ["can't be blank"] }`). Reached from
  # `src/lower/errors_index.rs` with the record's `error_details`. Takes
  # the details as an ARGUMENT, not a `Base` method: every strict target
  # transpiles `Base`, so a method there would need an implementation and
  # a check on each of them.
  def self.errors_to_hash(details)
    out = {}
    details.each do |detail|
      key = detail.attribute.to_sym
      out[key] = [] unless out.key?(key)
      out[key] << detail.message
    end
    out
  end

  # Not `errors_to_hash` itself: Rails' `messages` answers `[]` for an attribute with no errors, and is frozen.
  def self.errors_messages(details)
    out = errors_to_hash(details)
    out.default = [].freeze
    out.freeze
  end

  def self.errors_attribute_names(details)
    out = []
    details.each do |detail|
      key = detail.attribute.to_sym
      out << key unless out.include?(key)
    end
    out.freeze
  end

  def self.errors_where(details, attribute, type_symbolic, type_kind, optionless)
    out = []
    details.each do |detail|
      next unless detail.attribute == attribute
      next unless type_kind.nil? || (detail.symbolic == type_symbolic && detail.kind == type_kind)
      out << detail if detail.optionless || !optionless
    end
    out
  end

  # Not a `reject!` on each: `errors` holds each detail's full message index for index, so both lose the same entries.
  # A nil `type_kind` is Rails' `delete(attribute)`, every error on it; otherwise only the entries
  # whose type is that one — a Symbol type (type_symbolic true), or the message a String type was
  # added with, which is what Rails' `Error#type` answers for it.
  def self.errors_delete(errors, details, attribute, type_symbolic, type_kind)
    deleted = []
    i = details.length - 1
    while i >= 0
      detail = details[i]
      matched = detail.attribute == attribute
      if matched && !type_kind.nil?
        matched = detail.symbolic == type_symbolic && detail.kind == type_kind
      end
      if matched
        deleted.unshift(detail.message)
        details.delete_at(i)
        errors.delete_at(i)
      end
      i -= 1
    end
    deleted.empty? ? nil : deleted
  end

  # Rails' `group_by_attribute`: each attribute with errors, in the order
  # of its first one, to its `ActiveModel::Error`s — `Enumerable#group_by`
  # over the errors, so a plain Hash with no default, not `details`. Same
  # grouping as `errors_details`; reached from `lower::errors_index`.
  def self.errors_group_by_attribute(details)
    out = {}
    details.each do |detail|
      key = detail.attribute.to_sym
      out[key] = [] unless out.key?(key)
      out[key] << detail
    end
    out
  end

  # Rails' `details`: each attribute's errors, in the order of its first
  # one. `lower::errors_index` reads an entry's `[:error]` as the type.
  def self.errors_details(details)
    out = {}
    details.each do |detail|
      key = detail.attribute.to_sym
      out[key] = [] unless out.key?(key)
      out[key] << detail
    end
    out.default = [].freeze
    out.freeze
  end

  # Rails' `errors.import(error, attribute:)`: the error under
  # `attribute` (its own when nil), its full message named as the
  # importing model names that attribute. `names` is the importing
  # model's translated attribute names, folded from the locale; any other
  # is humanized, as `human_attribute_name` falls back to.
  def self.errors_import(errors, details, error, attribute, names, before, between, after)
    name = attribute.nil? ? error.attribute : attribute
    full = error.message
    unless name == "base"
      human = names.key?(name) ? names[name].to_s : humanize(name.tr(".", "_"))
      key = name.include?("[") ? name.gsub(/\[\d+\]/, "") : name
      dot = key.rindex(".")
      if !dot.nil?
        ns_key = "__format." + key[0, dot].to_s + ".*"
        if names.key?("__format." + key)
          full = interpolate(names["__format." + key].to_s, { "attribute" => human, "message" => error.message })
        elsif names.key?(ns_key)
          full = interpolate(names[ns_key].to_s, { "attribute" => human, "message" => error.message })
        else
          full = before + human + between + error.message + after
        end
      elsif names.key?("__format." + key)
        full = interpolate(names["__format." + key].to_s, { "attribute" => human, "message" => error.message })
      elsif names.key?("__format")
        full = interpolate(names["__format"].to_s, { "attribute" => human, "message" => error.message })
      else
        full = before + human + between + error.message + after
      end
    end
    errors << full
    details << ActiveRecord::ErrorDetail.new(name, error.kind, error.message, full, error.symbolic, error.optionless)
    details
  end

  # Rails' `errors.add(attribute, kind_or_message, **options)` where the
  # attribute or the options are known only at run time (a validator's
  # `validate_each`). The message is looked up as Rails does: the model's
  # own (`overrides`, "<attr>.<kind>" then "<kind>", with its "__scope"),
  # then what the call site baked for its literal kind (`site`):
  # "ar_messages" or "am_messages" (<scope>.errors.messages.<kind>),
  # "attributes.<attr>" (errors.attributes.<attr>.<kind>) and "messages"
  # (errors.messages.<kind>), each with ".one" / ".other" / ".zero" plural
  # forms. A String `message` is used as given; `options["message"]` stands
  # in for all but the model's own text for that attribute, as in Rails.
  # The attribute is named by
  # the model's translated names (`names`), else humanized. Answers the
  # error's detail; the call site pushes it and its full message onto the
  # record's errors.
  def self.error_detail(name, kind, message, options, site, names, overrides, before, between, after)
    count = options["count"]
    if kind.nil?
      template = message.to_s
    elsif options.key?("message")
      template = error_template(overrides, name + "." + kind, count) || options["message"].to_s
    else
      scoped = overrides["__scope"] == "activemodel" ? "am_messages" : "ar_messages"
      template = error_template(overrides, name + "." + kind, count) ||
        error_template(overrides, kind, count) ||
        error_template(site, scoped, count) ||
        error_template(site, "attributes." + name, count) ||
        error_template(site, "messages", count) ||
        ("translation missing: errors.messages." + kind)
    end
    human = names.key?(name) ? names[name].to_s : humanize(name.tr(".", "_"))
    text = template
    # A String message is kept as written, `%{…}` and all. A kind's
    # template takes Rails' default interpolations, an explicit option
    # winning.
    unless kind.nil?
      values = { "attribute" => human, "model" => names.key?("__model") ? names["__model"].to_s : "" }
      values["value"] = options["__value"].to_s if options.key?("__value")
      options.each { |key, value| values[key] = value }
      text = interpolate(template, values)
    end
    # Rails compares an error's options without these.
    implied = 0
    implied += 1 if options.key?("message")
    implied += 1 if options.key?("__value")
    full = text
    unless name == "base"
      key = name.include?("[") ? name.gsub(/\[\d+\]/, "") : name
      dot = key.rindex(".")
      if !dot.nil?
        ns_key = "__format." + key[0, dot].to_s + ".*"
        if overrides.key?("__format." + key)
          full = interpolate(overrides["__format." + key].to_s, { "attribute" => human, "message" => text })
        elsif overrides.key?(ns_key)
          full = interpolate(overrides[ns_key].to_s, { "attribute" => human, "message" => text })
        else
          full = before + human + between + text + after
        end
      elsif overrides.key?("__format." + key)
        full = interpolate(overrides["__format." + key].to_s, { "attribute" => human, "message" => text })
      elsif overrides.key?("__format")
        full = interpolate(overrides["__format"].to_s, { "attribute" => human, "message" => text })
      else
        full = before + human + between + text + after
      end
    end
    ActiveRecord::ErrorDetail.new(name, kind.nil? ? text : kind, text, full, !kind.nil?, options.length == implied)
  end

  # I18n's interpolation, in one pass as its `gsub` makes: each `%{name}`
  # the values give is replaced by its value as written (not rescanned,
  # and not read for `\0` or `\&`), `%%` is a literal `%`, and any other
  # `%{name}` stays as written.
  def self.interpolate(template, values)
    out = ""
    rest = template
    scanning = true
    while scanning
      at = rest.index("%")
      if at.nil? || at + 1 >= rest.length
        scanning = false
      else
        out = out + rest[0, at].to_s
        after = rest[at + 1, 1].to_s
        close = after == "{" ? rest.index("}", at + 2) : nil
        if after == "%"
          out = out + "%"
          rest = rest[at + 2, rest.length - at - 2].to_s
        elsif !close.nil? && values.key?(rest[at + 2, close - at - 2].to_s)
          out = out + values[rest[at + 2, close - at - 2].to_s].to_s
          rest = rest[close + 1, rest.length - close - 1].to_s
        else
          out = out + "%"
          rest = rest[at + 1, rest.length - at - 1].to_s
        end
      end
    end
    out + rest
  end

  # The template under `key` in `table`, its plural form chosen by
  # `count` as English does (zero, one, other), else the plain one.
  def self.error_template(table, key, count)
    unless count.nil?
      form = count.to_s == "1" ? "one" : (count.to_s == "0" && table.key?(key + ".zero") ? "zero" : "other")
      return table[key + "." + form] if table.key?(key + "." + form)
    end
    table[key]
  end

  # Rails' `errors.merge!(other)`: each of the other record's errors
  # imported under its own attribute, and nothing when it is these errors.
  def self.errors_merge(errors, details, others, names, before, between, after)
    return details if others.equal?(details)
    others.each { |error| errors_import(errors, details, error, nil, names, before, between, after) }
    others
  end

  # Rails' `errors.copy!(other)`: the record's own errors go, and each of
  # the other's is taken as a copy — same attribute, kind and message, and
  # a full message naming the attribute as THIS model names it, which is
  # what `errors_import` builds. The copies are this record's own details,
  # so clearing one errors object's leaves the other's whole. Copying a
  # record's own errors is a no-op, as Rails' deep_dup of them is.
  def self.errors_copy(errors, details, others, names, before, between, after)
    return details if others.equal?(details)
    errors.clear
    details.clear
    # Each copy's Strings are its own, as Rails' deep_dup of an error dups its attribute and type.
    others.each do |error|
      copy = ActiveRecord::ErrorDetail.new(error.attribute.dup, error.kind.dup, error.message.dup, error.full_message.dup, error.symbolic, error.optionless)
      errors_import(errors, details, copy, nil, names, before, between, after)
    end
    details
  end

  # `ActiveSupport::MessageVerifier::InvalidSignature` — what a signed
  # value that does not verify raises. Rails hangs it off the verifier
  # class, and the NAME is the whole point: a controller that rescues it
  # is naming this class, so answering some other error means the rescue
  # never fires. campfire's `Users::AvatarsController` is
  # `rescue_from(ActiveSupport::MessageVerifier::InvalidSignature) {
  # head :not_found }` over an avatar URL that carries a signed id.
  #
  # Not `Rails.log_line`, which a host logger may filter, nor `$stderr`
  # or `STDERR` puts, which the runtime's typing cannot type: Kernel#warn,
  # which `-W0` silences where Rails' :stderr behavior would still write.
  def self.deprecation_line(line)
    warn(line)
  end

  # Rails' deprecator a gem keeps for itself (`Devise.deprecator`): `warn`
  # writes Rails' line to stderr, the default behavior of a deprecator
  # the app's `config.active_support.deprecation` has not configured.
  class Deprecation
    attr_reader :deprecation_horizon, :gem_name
    attr_accessor :silenced

    def initialize(deprecation_horizon = "next release", gem_name = "Rails")
      @deprecation_horizon = deprecation_horizon
      @gem_name = gem_name
      @silenced = false
    end

    # Not Rails' "(called from …)" suffix: no target keeps the caller's location.
    def warn(message = nil, callstack = nil)
      return nil if @silenced
      ActiveSupport.deprecation_line("DEPRECATION WARNING: #{message}")
      nil
    end

    # Rails installs a `const_missing` hook that warns and answers the
    # replacement. Not ported: a hook no target has, and a program that
    # reads no deprecated name never calls it (`deprecate_constant` is
    # refused where one is read).
    module DeprecatedConstantAccessor
    end
  end

  # The error keeps Rails' path so app code that names it resolves. The
  # verifier's methods are in action_controller/application_message_verifier.rb,
  # not here: they call Base64 and MessageDigest, which a program that
  # loads only this file does not have.
  class MessageVerifier
    class InvalidSignature < StandardError
      def initialize(message = "ActiveSupport::MessageVerifier::InvalidSignature")
        super(message)
      end
    end
  end

  # Rails' PBKDF2 key derivation (`ActiveSupport::KeyGenerator`): `secret` stretched with each salt it is asked for,
  # 2**16 iterations by default, by the SHA256 digest a `load_defaults 7.0` app sets as its `hash_digest_class`,
  # or by SHA1, the digest an app rotating its pre-7.0 cookies derives their old keys with.
  class KeyGenerator
    def initialize(secret, options = {})
      digest = options[:hash_digest_class].to_s
      @sha1 = digest.end_with?("SHA1")
      # Not a SHA256 key under another digest's name: it would never match the keys that digest derived.
      raise ArgumentError, "hash_digest_class #{digest} is not supported; keys derive by SHA256 or SHA1" unless digest == "" || @sha1 || digest.end_with?("SHA256")
      @secret = secret
      iterations = options[:iterations]
      @iterations = iterations.nil? ? 65536 : iterations.to_i
    end

    def generate_key(salt, key_size = 64)
      return MessageDigest.pbkdf2_sha1(@secret, salt, @iterations, key_size) if @sha1
      MessageDigest.pbkdf2_sha256(@secret, salt, @iterations, key_size)
    end
  end

  # Only the key length of the cookie jar's ciphers: the encryption itself is `ActionController::MessageEncryptor`.
  # Rails' class, as a tree loading the real ActiveSupport reopens it; the analysis answers no `new` on it (`registry::stdlib`).
  class MessageEncryptor
    def self.key_len(cipher = "aes-256-gcm")
      raise ArgumentError, "unsupported cipher #{cipher}" unless cipher == "aes-256-gcm" || cipher == "aes-256-cbc"
      32
    end
  end

  module Messages
    # `config.action_dispatch.cookies_rotations`: the old secrets the signed and encrypted cookie jars also accept.
    # One shared instance, as the app's config has one: this runtime's `Rails.application.config` is built per call.
    class RotationConfiguration
      def self.shared
        @shared ||= RotationConfiguration.new
      end

      def initialize
        @signed = []
        @encrypted = []
      end

      def signed
        @signed
      end

      def encrypted
        @encrypted
      end

      # One secret per rotation: a signed verifier takes no second, and the AES-256-GCM jar ignores a sign secret.
      def rotate(kind, secret)
        if kind == :signed
          @signed << secret
        elsif kind == :encrypted
          @encrypted << secret
        end
        nil
      end
    end
  end

  # `ActiveSupport::CachingKeyGenerator`: each salt and size derived once, as the stretch is the slow part.
  class CachingKeyGenerator
    def initialize(key_generator)
      @key_generator = key_generator
      @cache_keys = {}
    end

    def generate_key(salt, key_size = 64)
      cache_key = "#{salt}|#{key_size}"
      key = @cache_keys[cache_key]
      if key.nil?
        key = @key_generator.generate_key(salt, key_size)
        @cache_keys[cache_key] = key
      end
      key
    end
  end

  # `list.index_by { |x| key }` — the collection as a Hash keyed by the
  # block's value, last write winning on duplicates (Rails' contract).
  #
  # ActiveSupport ships this as an `Enumerable` reopen, which only the
  # CRuby overlay can host. Grounded here by `lower::enumerable_ext`,
  # which takes the receiver as an ARGUMENT for the same reason
  # `blank?` above does: the collection is evaluated exactly once.
  #
  # The `ActiveRecord::Relation` twin (relation.rb) stays where it is —
  # it has a real RBS signature, and routing a typed receiver through
  # this untyped one would trade a typed call for an untyped one to fix
  # nothing. Same body shape as that twin, deliberately: `h[yield x] =
  # x` inside an `each` is the form every target's emitter already
  # compiles.
  def self.index_by(list)
    h = {}
    list.each { |x| h[yield x] = x }
    h
  end

  # `list.index_with { |x| value }` on a receiver the analyzer could not type: each element keyed to the block's
  # value. `lower::enumerable_ext` turns a typed Array into a `to_h` instead; it cannot here, because a Hash yields
  # each pair to `index_with` (the pair is the key) where `to_h` would take the pair apart. `each` yields what
  # Rails' `Enumerable#index_with` iterates for either.
  def self.index_with(list)
    h = {}
    list.each { |x| h[x] = yield x }
    h
  end

  # ActiveSupport's `ERB::Util.json_escape` (core_ext/erb/util.rb), which
  # the `ERB::Util` of the Spinel and CRuby trees calls: the HTML entities
  # as `JsonBuilder.escape_html_entities` escapes them, and the line
  # separators U+2028/U+2029 as `\u2028`/`\u2029`, which Rails escapes
  # here even where `ActiveSupport::JSON.encode` leaves them.
  def self.json_escape(s)
    JsonBuilder.escape_angles(s).gsub("\u2028", "\\u2028").gsub("\u2029", "\\u2029")
  end

  # Rails' `Array#excluding` (`Array#without` is its alias): Array#-
  # preserves the receiver's order and any non-excluded duplicates.
  # Rails flattens one level of the excluded arguments before
  # subtracting them.
  def self.excluding(list, *elements)
    list - elements.flatten(1)
  end

  # AS `Array#extract_options!` (`lower::enumerable_ext`): the trailing
  # Hash, removed from the Array it was called on, or a new empty one.
  # Only a plain Hash, as Rails' `Hash#extractable_options?` answers
  # (`instance_of?(Hash)`): a subclass stays in the Array.
  # AS `Hash#assert_valid_keys`: the first key outside the list raises, naming the list.
  def self.assert_valid_keys(hash, valid_keys)
    # Not the list as given: Rails flattens it, so `assert_valid_keys(KEYS)` and `(:a, [:b])` name the same keys.
    keys = valid_keys.flatten
    hash.keys.each do |key|
      unless keys.include?(key)
        raise ArgumentError, "Unknown key: #{key.inspect}. Valid keys are: #{keys.map { |valid| valid.inspect }.join(", ")}"
      end
    end
    hash
  end

  def self.extract_options!(list)
    last = list.last
    return list.pop if last.instance_of?(Hash)
    {}
  end

  # AS `Enumerable#pluck` on a receiver the analyzer could not type
  # (lobsters' `value.pluck(:term)` over a parslet parse tree). Not
  # `map` for a Relation or a model class: Rails' own `pluck` selects only those columns.
  def self.pluck(list, *keys)
    return list.pluck(*keys) if list.is_a?(ActiveRecord::Relation) || list.is_a?(Class)
    return list.map { |element| keys.map { |key| element[key] } } if keys.length > 1

    list.map { |element| element[keys[0]] }
  end

  def self.pluck_param(list, *keys)
    raise NoMethodError, "undefined method 'pluck' for #{list.nil? ? "nil" : "an instance of #{list.class}"}" unless list.is_a?(Array)
    return list.map { |element| keys.map { |key| param_item(element, key) } } if keys.length > 1

    list.map { |element| param_item(element, keys[0]) }
  end

  def self.param_item(element, key)
    element.is_a?(Hash) && key.is_a?(Symbol) ? element[key.to_s] : element[key]
  end

  # `compact_blank` on a request parameter, an Array or a Hash as the request had it.
  def self.compact_blank(value)
    return value.reject { |item| blank?(item) } if value.is_a?(Array)
    return value.reject { |_key, item| blank?(item) } if value.is_a?(Hash)

    raise NoMethodError, "undefined method 'compact_blank' for #{value.nil? ? "nil" : "an instance of #{value.class}"}"
  end

  # The receiver-first forms of ActiveSupport's Array, String, Hash and Integer methods (`lower::core_ext_calls`).
  def self.array_from(list, position)
    list[position, list.length] || []
  end

  def self.array_to(list, position)
    return list.take(position + 1) if position >= 0

    list[0..position] || []
  end

  def self.in_groups_of(list, number, fill_with = nil)
    raise ArgumentError, "Group size must be a positive integer, was #{number.inspect}" if number.to_i <= 0

    # `to_a` here and below: the list may be a Relation, which Rails has delegate these to its records.
    padded = list.to_a.dup
    unless fill_with == false
      while padded.length % number != 0
        padded << fill_with
      end
    end
    groups = padded.each_slice(number).to_a
    return groups unless block_given?

    groups.each { |group| yield group }
    padded
  end

  def self.in_groups(list, number, fill_with = nil)
    list = list.to_a
    division = list.length / number
    modulo = list.length % number
    groups = []
    start = 0
    number.times do |index|
      length = division + (modulo > 0 && modulo > index ? 1 : 0)
      group = list[start, length] || []
      group << fill_with if fill_with != false && modulo > 0 && length == division
      groups << group
      start = start + length
    end
    groups.each { |group| yield group } if block_given?
    groups
  end

  def self.array_split(list, value = nil)
    array_split_by(list) { |element| element == value }
  end

  def self.array_split_by(list)
    groups = []
    group = []
    # Not the list itself: the block may change it, and Rails walks a copy.
    list.to_a.dup.each do |element|
      if yield element
        groups << group
        group = []
      else
        group << element
      end
    end
    groups << group
  end

  def self.array_extract!(list)
    extracted = []
    list.reject! do |element|
      taken = yield element
      extracted << element if taken
      taken
    end
    extracted
  end

  def self.in_order_of(list, series, filter)
    return list.sort_by { |element| series.index(yield(element)) || series.length } unless filter

    groups = list.group_by { |element| yield element }
    ordered = []
    series.each { |value| ordered.concat(groups[value] || []) }
    ordered
  end

  def self.pick(list, keys)
    # Not `first.nil?`: Rails asks whether anything in the list is truthy, and a leading nil then raises.
    return nil if list.none?

    first = list.first
    keys.length > 1 ? keys.map { |key| first[key] } : first[keys[0]]
  end

  # Not a leading space count: Rails indents with the character the text already uses.
  def self.indent(text, amount, indent_string = nil, indent_empty_lines = false)
    unit = indent_string || text[/^[ \t]/] || " "
    pad = unit * amount
    text.lines.map { |line| indent_empty_lines || line != "\n" ? pad + line : line }.join
  end

  def self.ordinal(number)
    ActiveSupport::Inflector.ordinalize(number).delete_prefix(number.to_s)
  end

  def self.string_from(text, position)
    text[position, text.length]
  end

  def self.string_to(text, position)
    position = position + text.length if position < 0
    text[0, position + 1] || +""
  end

  def self.hash_slice!(hash, keys)
    omitted = hash.except(*keys)
    kept = hash.slice(*keys)
    # Not `replace`: it takes the default of the Hash it is given.
    hash.clear
    kept.each { |key, value| hash[key] = value }
    omitted
  end

  def self.multiple_of?(number, divisor)
    divisor == 0 ? number == 0 : number % divisor == 0
  end

  # AS `Enumerable#many?`: the materialized no-block form is a length
  # check; the block form counts matches and stops at the second hit.
  # Another core_ext reopen the transpiled runtimes cannot host — same
  # home and same rule as `index_by` above, the receiver is evaluated
  # exactly once.
  def self.many?(list)
    return list.length > 1 unless block_given?

    count = 0
    list.each do |item|
      count = count + 1 if yield item
      return true if count > 1
    end
    false
  end

  # AS `String#squish`: runs of whitespace collapsed to one space, and
  # the ends stripped. Rails writes it as
  # `gsub(/[[:space:]]+/, " ").strip` on a `String` reopen — a core_ext
  # the transpiled runtimes cannot host, and a REGEX the targets do not
  # all lower, so the scan is spelled out the way `to_sentence` below
  # is. Match each character against Rails' POSIX whitespace class,
  # including Unicode whitespace. The walk is over `chars`, not
  # `text[i]`: on a multibyte String CRuby finds the i-th character from
  # the start, so indexing the String made the scan quadratic. The
  # result grows in place for the same reason.
  #
  # campfire's `content_filters_test` writes `<<~HTML.squish` to put a
  # multi-line fixture body on one line before handing it to a filter.
  def self.squish(text)
    out = +""
    pending_space = false
    chars = text.chars
    n = chars.length
    i = 0
    while i < n
      c = chars[i]
      if c.match?(/[[:space:]]/)
        pending_space = !out.empty?
      else
        out << " " if pending_space
        pending_space = false
        out << c
      end
      i = i + 1
    end
    out
  end

  # AS `String#first(limit = 1)` / `String#last(limit = 1)`
  # (core_ext/string/access.rb): the leading or trailing `limit`
  # characters, the whole String when it is shorter, and ArgumentError
  # for a negative limit. A String reopen the transpiled runtimes cannot
  # host, as `squish` below. Campfire binds its transfer link to
  # `password_salt&.last(10)`.
  def self.string_first(text, limit)
    head = text[0, limit]
    raise ArgumentError, "negative limit" if head.nil?
    head
  end

  def self.string_last(text, limit)
    tail = text[[text.length - limit, 0].max, limit]
    raise ArgumentError, "negative limit" if tail.nil?
    tail
  end

  # Rails' destructive form always returns the same receiver, including
  # when its contents were already squished.
  def self.squish!(text)
    text.gsub!(/[[:space:]]+/, " ")
    text.strip!
    text
  end

  # AS `String#truncate(truncate_to, omission: "...", separator: nil)`
  # (core_ext/string/filters.rb), with the options positional: the
  # result is at most `truncate_to` characters including the omission,
  # unless the omission alone is longer, in which case it is the
  # omission. A separator cuts at its last occurrence that still leaves
  # room for the omission; when it does not occur there, the cut is
  # where it would have been without one. `nil` for either option means
  # what Rails' `options[:omission] || "..."` and `if
  # options[:separator]` make it mean. A String reopen the transpiled
  # runtimes cannot host - same home and same rule as `squish` above.
  def self.truncate(text, truncate_to, omission, separator)
    return text.dup unless text.length > truncate_to

    mark = omission || "..."
    room = truncate_to - mark.length
    return mark.dup if room <= 0

    stop = room
    if separator
      found = text.rindex(separator, room)
      stop = found if found
    end
    text[0, stop] + mark
  end

  # The whitespace Rails' default `truncate_words` separator (`/\s+/`)
  # splits on, as a byte: space, or \t \n \v \f \r.
  def self.word_space_byte?(b)
    b == 32 || (b >= 9 && b <= 13)
  end

  # AS `String#truncate_words(words_count, omission: "...")`
  # (core_ext/string/filters.rb) for the default separator, with the
  # omission positional. Rails matches `/\A((?>.+?\s+){n-1}.+?)\s+.*/m`:
  # a word is at least one character, so leading whitespace belongs to
  # the first word, and the cut happens only when whitespace follows the
  # n-th word. Built without a Regexp, like `squish` above. A `separator:`
  # call is not grounded here. Same home and same rule as `truncate`.
  # The scan reads bytes: every separator is ASCII and no byte of a
  # multibyte UTF-8 character is below 0x80, so the cuts are the same,
  # and `text[i]` would walk the String from the start on each read.
  def self.truncate_words(text, words_count, omission)
    mark = omission || "..."
    n = text.bytesize
    i = 0
    words = 0
    while i < n
      j = i + 1
      j += 1 while j < n && !word_space_byte?(text.getbyte(j))
      k = j
      k += 1 while k < n && word_space_byte?(text.getbyte(k))
      words += 1
      return text.byteslice(0, j) + mark if words == words_count && k > j
      i = k
    end
    text.dup
  end

  # AS `String#truncate_bytes(truncate_to, omission: "…")`
  # (core_ext/string/filters.rb), with the omission positional: the
  # lowerer passes Rails' default when the call names none.
  def self.truncate_bytes(text, truncate_to, omission)
    mark = omission || ""
    return text.dup if text.bytesize <= truncate_to
    if mark.bytesize > truncate_to
      raise ArgumentError, "Omission #{mark.inspect} is #{mark.bytesize}, larger than the truncation length of #{truncate_to} bytes"
    end
    return mark.dup if mark.bytesize == truncate_to
    cut_at = truncate_to - mark.bytesize
    cut = +""
    text.grapheme_clusters.each do |grapheme|
      break if cut.bytesize + grapheme.bytesize > cut_at
      cut << grapheme
    end
    cut + mark
  end

  # AS `Enumerable#sole`: THE one element, and a raise for any other
  # count — Rails' `SoleItemExpectedError` with its two messages. A
  # core_ext reopen (`Enumerable`) the transpiled runtimes cannot host,
  # same home and same rule as `many?` above. campfire's
  # unread_rooms_channel_test reads `subscription.streams.sole` — the
  # stream a channel confirmed, and the assertion that it confirmed
  # exactly one, in one call; `first` would keep the read and drop the
  # assertion.
  def self.sole(list)
    n = list.length
    raise "no item found" if n == 0
    raise "multiple items found" if n > 1
    list[0]
  end

  # AS `Hash#symbolize_keys` over a String-keyed hash: a NEW hash, each
  # key interned. The core_ext reopen (`Hash`) is out of reach for the
  # same reason as the others here. lobsters reads a raw-SQL row this way
  # (`exec_query(sql).first.symbolize_keys!` in FlaggedCommenters) —
  # rows come back keyed by column name. `lower::symbolize_keys` routes
  # the String-keyed calls here; a Symbol-keyed receiver is the identity
  # and never arrives.
  def self.symbolize_keys(hash)
    out = {}
    hash.each { |k, v| out[k.to_sym] = v }
    out
  end

  def self.stringify_keys(hash)
    out = {}
    hash.each { |k, v| out[k.to_s] = v }
    out
  end

  # AS `Hash#extract!(*keys)`: removes each named key the hash holds and
  # answers those pairs as a new Hash, in the order the keys were passed.
  # An absent key is skipped, and a repeated one is taken once (it is gone
  # by the second time). `lower::symbolize_keys` routes the calls here,
  # including those on a receiver with no static type, so any value
  # other than a plain Hash (a Hash subclass, a class with its own
  # `extract!`) is sent its own method, and nil raises NoMethodError.
  # Not named `extract!`: Spinel then dispatched that fallback call on a
  # poly receiver back to this module function, with the keys splatted
  # into its two parameters, and the generated C did not compile.
  # The class side is asked first (`case`/`when Hash`), so a BasicObject
  # with its own `extract!` and no `instance_of?` still reaches it.
  def self.hash_extract!(hash, keys)
    case hash
    when Hash
      return hash.extract!(*keys) unless hash.instance_of?(Hash)
    else
      return hash.extract!(*keys)
    end
    out = {}
    keys.each do |key|
      out[key] = hash.delete(key) if hash.key?(key)
    end
    out
  end

  def self.deep_stringify_keys(hash)
    out = {}
    hash.each do |key, value|
      converted = case key
                  when Symbol then key.name
                  else key.to_s
                  end
      out[converted] = ActiveSupport.deep_stringify_keys_value(value)
    end
    out
  end

  def self.deep_stringify_keys_value(value)
    if value.is_a?(Hash)
      ActiveSupport.deep_stringify_keys(value)
    elsif value.is_a?(Array)
      value.map { |item| ActiveSupport.deep_stringify_keys_value(item) }
    else
      value
    end
  end

  # AS `Hash#deep_symbolize_keys` over a Hash whose values may nest
  # (`lower::symbolize_keys`): every String key interned, through nested
  # Hashes and Arrays. Rails asks `key.to_sym rescue key`; a String or a
  # Symbol is what answers `to_sym`, and any other key stays.
  # Its own walk, as `deep_stringify_keys`'s, not `deep_transform_keys`
  # with a block: a block forwarded down a recursive walk costs Spinel's
  # analysis far more than the walk itself.
  def self.deep_symbolize_keys(hash)
    out = {}
    hash.each do |key, value|
      converted = if key.is_a?(String)
                    key.to_sym
                  else
                    key
                  end
      out[converted] = ActiveSupport.deep_symbolize_keys_value(value)
    end
    out
  end

  def self.deep_symbolize_keys_value(value)
    if value.is_a?(Hash)
      ActiveSupport.deep_symbolize_keys(value)
    elsif value.is_a?(Array)
      value.map { |item| ActiveSupport.deep_symbolize_keys_value(item) }
    else
      value
    end
  end

  # AS `Hash#deep_transform_values` and `deep_transform_values!`
  # (core_ext/hash/deep_transform_values.rb), and `deep_transform_keys`
  # and `deep_transform_keys!` (core_ext/hash/keys.rb), Rails 8.1. They
  # are Hash reopens no compiled runtime can host, so
  # `lower::symbolize_keys` passes the receiver as the first argument
  # and keeps the block.
  #
  # The values walk yields every value that is neither a Hash nor an
  # Array, through Arrays as well as Hashes; the keys walk yields each
  # Hash key before the keys nested under it. The non-bang forms build
  # new containers and leave the receiver as it was; the bang forms
  # change each Hash and Array in place and answer the receiver itself.
  #
  # Not Rails' recursive walk with `&block` forwarded at every level:
  # a block forwarded down a recursive walk costs Spinel's analysis far
  # more than the walk. Each form walks with its own stack in one loop
  # that calls the block, and reaches each Hash and Array when Rails
  # does, so it sees what the block has changed by then as Rails does:
  #
  # - `transform_values` copies each Hash when it reaches it, so the
  #   block's later changes to that Hash are not seen;
  # - `transform_values!` and the non-bang keys form's `each` go over the
  #   Hash itself: an entry the block deletes before it is reached is
  #   skipped, and one it replaces is read as replaced;
  # - `deep_transform_keys!` takes the Hash's keys when it reaches it, so
  #   a key the block deletes is still taken out (nil) and stored back;
  # - `map` and `map!` read each Array's length and items as they are.
  #
  # Not matched: a key the block adds to a Hash Rails is iterating raises
  # "can't add a new key into hash during iteration" there; these walks
  # do not iterate the Hash, so the key is added and not walked.
  def self.deep_transform_values(hash, &block)
    out = ActiveSupport.deep_walk_shell(hash)
    originals = [hash]
    sources = [ActiveSupport.deep_walk_source(hash)]
    pending = [ActiveSupport.deep_walk_children(sources[0])]
    next_at = [0]
    results = [out]
    places = [hash]
    while originals.length > 0
      top = originals.length - 1
      children = pending[top]
      j = next_at[top]
      if j < children.length
        next_at[top] = j + 1
        source = sources[top]
        place = source.is_a?(Hash) ? children[j] : j
        item = source[place]
        result = results[top]
        if item.is_a?(Hash) || item.is_a?(Array)
          ActiveSupport.deep_walk_cycle(originals, item, false)
          copy = ActiveSupport.deep_walk_source(item)
          originals << item
          sources << copy
          pending << ActiveSupport.deep_walk_children(copy)
          next_at << 0
          results << ActiveSupport.deep_walk_shell(item)
          places << place
        else
          result[place] = block.call(item)
        end
      else
        if top > 0
          owner = results[top - 1]
          owner[places[top]] = results[top]
        end
        originals.pop
        sources.pop
        pending.pop
        next_at.pop
        results.pop
        places.pop
      end
    end
    out
  end

  # Rails' bang form, `transform_values!` on each Hash and `map!` on
  # each Array, so a value is read when the walk reaches it: a Hash
  # reached through two parents has its values transformed again, the
  # second time from the first time's answers, which may themselves be
  # Arrays or Hashes to walk. Each Hash and Array is stored back where it
  # was reached once the walk under it is done, as `transform_values!`
  # and `map!` store what they yield; a Hash entry the block has deleted
  # meanwhile is neither read nor stored.
  def self.deep_transform_values!(hash, &block)
    walking = [hash]
    pending = [ActiveSupport.deep_value_children(hash)]
    next_at = [0]
    places = [hash]
    while walking.length > 0
      top = walking.length - 1
      children = pending[top]
      j = next_at[top]
      if j < children.length
        next_at[top] = j + 1
        container = walking[top]
        in_hash = container.is_a?(Hash)
        place = in_hash ? children[j] : j
        if !in_hash || container.key?(place)
          item = container[place]
          if item.is_a?(Hash) || item.is_a?(Array)
            ActiveSupport.deep_walk_cycle(walking, item, false)
            walking << item
            pending << ActiveSupport.deep_value_children(item)
            next_at << 0
              places << place
          else
            answer = block.call(item)
            container[place] = answer if !in_hash || container.key?(place)
          end
        end
      else
        if top > 0
          owner = walking[top - 1]
          place = places[top]
          owner[place] = walking[top] if owner.is_a?(Array) || owner.key?(place)
        end
        walking.pop
        pending.pop
        next_at.pop
        places.pop
      end
    end
    hash
  end

  # Rails' non-bang form, `each_with_object` over each Hash into a new
  # one, `result[yield(key)] = ...`, and `map` over each Array: an entry
  # goes into the new Hash under the block's answer for its key, a later
  # entry overwriting an earlier one whose key becomes the same.
  def self.deep_transform_keys(hash, &block)
    out = ActiveSupport.deep_walk_shell(hash)
    walking = [hash]
    pending = [ActiveSupport.deep_walk_children(hash)]
    next_at = [0]
    results = [out]
    places = [hash]
    while walking.length > 0
      top = walking.length - 1
      children = pending[top]
      j = next_at[top]
      if j < children.length
        next_at[top] = j + 1
        container = walking[top]
        in_hash = container.is_a?(Hash)
        if !in_hash || container.key?(children[j])
          result = results[top]
          if in_hash
            item = container[children[j]]
            place = block.call(children[j])
          else
            item = container[j]
            place = j
          end
          if item.is_a?(Hash) || item.is_a?(Array)
            ActiveSupport.deep_walk_cycle(walking, item, false)
            walking << item
            pending << ActiveSupport.deep_walk_children(item)
            next_at << 0
            results << ActiveSupport.deep_walk_shell(item)
              places << place
          else
            result[place] = item
          end
        end
      else
        if top > 0
          owner = results[top - 1]
          owner[places[top]] = results[top]
        end
        walking.pop
        pending.pop
        next_at.pop
        results.pop
        places.pop
      end
    end
    out
  end

  # Rails' bang form, `object[yield(key)] = object.delete(key)` for each
  # key a Hash has when the walk reaches it, the renamed key stored once
  # the walk under it is done. Which Hashes the walk then reaches
  # depends on the block's answers: a renamed key can overwrite another
  # key's value, and a Hash reached through two parents has other keys
  # the second time. So no list is made ahead of the loop; the loop
  # keeps its own stack of the Hashes and Arrays it is inside, each with
  # the keys it had when reached and the key or index to store it under
  # in the container below it, as `map!` stores what it yields.
  def self.deep_transform_keys!(hash, &block)
    walking = [hash]
    pending = [ActiveSupport.deep_key_children(hash)]
    next_at = [0]
    owner_keys = [hash]
    while walking.length > 0
      top = walking.length - 1
      children = pending[top]
      j = next_at[top]
      if j < children.length
        next_at[top] = j + 1
        container = walking[top]
        if container.is_a?(Hash)
          item = container.delete(children[j])
          key = block.call(children[j])
          container[key] = item unless item.is_a?(Hash) || item.is_a?(Array)
        else
          item = container[j]
          key = j
        end
        if item.is_a?(Hash) || item.is_a?(Array)
          ActiveSupport.deep_walk_cycle(walking, item, true)
          walking << item
          pending << ActiveSupport.deep_key_children(item)
          next_at << 0
          owner_keys << key
        end
      else
        if top > 0
          owner = walking[top - 1]
          owner[owner_keys[top]] = walking[top]
        end
        walking.pop
        pending.pop
        next_at.pop
        owner_keys.pop
      end
    end
    hash
  end

  # An empty Hash or Array for a non-bang walk to fill.
  def self.deep_walk_shell(value)
    value.is_a?(Hash) ? {} : []
  end

  # What a non-bang walk reads a container from: a copy of a Hash taken
  # when it is reached, as `transform_values` takes one, or the Array
  # itself, which `map` reads as it is at each step.
  def self.deep_walk_source(value)
    value.is_a?(Hash) ? value.dup : value
  end

  # What a walk steps through: a Hash's keys as they are now, or the
  # Array itself, read as it is at each step.
  def self.deep_walk_children(value)
    if value.is_a?(Hash)
      value.keys
    elsif value.is_a?(Array)
      value
    else
      []
    end
  end

  # Rails' bang walks recurse, so a walk that reaches the same container
  # again without end raises SystemStackError there; this one raises it
  # before growing its stack without bound. The value walk repeats
  # whenever it reaches a container it is already inside. The key walk
  # takes each key out of its Hash before walking under it, so it repeats
  # only when the way back to that container passes through Arrays alone.
  def self.deep_walk_cycle(walking, item, through_arrays_only)
    i = walking.length - 1
    while i >= 0
      frame = walking[i]
      if through_arrays_only && !frame.is_a?(Array)
        i = -1
      else
        raise SystemStackError, "stack level too deep" if frame.equal?(item)
        i -= 1
      end
    end
    nil
  end

  # What the bang key walk steps through: a Hash's keys as they are now,
  # or the Array itself, read as it is at each step. Entering a frozen
  # Array raises FrozenError, even an empty one, as Rails' `map!` does; a
  # frozen Hash raises only when a key is taken out of it, as `delete` does.
  def self.deep_key_children(value)
    if value.is_a?(Hash)
      value.keys
    elsif value.is_a?(Array)
      value.concat([]) if value.frozen?
      value
    else
      []
    end
  end

  # What the bang value walk steps through: a Hash's keys, or the Array
  # itself. Entering a frozen Hash or Array raises FrozenError, even an
  # empty one, as Rails' `transform_values!` and `map!` do.
  def self.deep_value_children(value)
    if value.is_a?(Hash)
      value.merge!({}) if value.frozen?
      value.keys
    elsif value.is_a?(Array)
      value.concat([]) if value.frozen?
      value
    else
      []
    end
  end

  # Not `stringify_keys`: Rails' indifferent hash converts only a Symbol key, and its Hash and Array values all the way down.
  def self.indifferent(hash)
    out = {}
    return out if hash.nil?
    hash.each { |key, item| out[ActiveSupport.indifferent_key(key)] = ActiveSupport.indifferent_value(item, false) }
    out
  end

  # A Hash a parameter takes where an indifferent one reaches it too: one keyed by Symbol converted, one keyed by String
  # kept, as the caller's indifferent hash is the one Rails writes in place.
  def self.indifferent_param(hash)
    return hash if hash.nil?
    # Not a value of another class a union lets in (a String): only a Hash has keys to convert.
    return hash unless hash.is_a?(Hash)
    return hash if hash.keys.all? { |key| key.is_a?(String) }
    ActiveSupport.indifferent(hash)
  end

  # Not a copy for every Array: Rails converts one written by `[]=` in place, unless it is frozen.
  def self.indifferent_value(value, in_place)
    if value.is_a?(Hash)
      ActiveSupport.indifferent(value)
    elsif value.is_a?(Array)
      items = in_place && !value.frozen? ? value : value.dup
      # Not `map!`: spinel has no in-place map on a poly Array.
      i = 0
      while i < items.length
        items[i] = ActiveSupport.indifferent_value(items[i], in_place)
        i += 1
      end
      items
    else
      value
    end
  end

  def self.indifferent_key(key)
    key.is_a?(Symbol) ? key.to_s : key
  end

  def self.indifferent_keys(keys)
    keys.map { |key| ActiveSupport.indifferent_key(key) }
  end

  def self.indifferent_to_hash(value)
    if value.is_a?(Hash)
      out = {}
      value.each { |key, item| out[key] = ActiveSupport.indifferent_to_hash(item) }
      out
    elsif value.is_a?(Array)
      value.map { |item| ActiveSupport.indifferent_to_hash(item) }
    else
      value
    end
  end

  # Not `value == false || value == 0`: ActiveModel compares its FALSE_VALUES by string too, so :off and "0" answer false.
  # Only the String "" is nil, as `cast_value`'s `value == ""`: `:""`
  # is not in FALSE_VALUES, so it is true.
  def self.cast_boolean(value)
    return nil if value.nil?
    return nil if value == ""
    text = value.to_s
    !%w[0 f F false FALSE off OFF].include?(text)
  end

  # ActiveModel::Type::String#cast_value. `true`/`false` are the frozen
  # `"t"`/`"f"`; a String is copied so a later mutation is not the
  # attribute; anything else is `to_s`.
  def self.cast_string(value)
    if value.nil?
      nil
    elsif value == true
      "t".freeze
    elsif value == false
      "f".freeze
    elsif value.is_a?(String)
      value.dup
    else
      value.to_s
    end
  end

  # ActiveModel::Type::Integer, through `Helpers::Numeric#cast`. A blank
  # string is nil. A Float that is not finite is nil (`to_i` raises
  # `FloatDomainError`). Any other string is `to_i` of its first 16
  # bytes, Rails' `byteslice(0, limit * 4)` at the default 4-byte limit.
  # A value of another class is what `value.presence` and then
  # `value.to_i rescue nil` answer: a Time, a Duration (its seconds) or another Numeric (a
  # Rational) its `to_i`, anything else nil (a Symbol, an Array, a Hash
  # and an Object have no `to_i`). Each class is named rather than asked
  # with `respond_to?`, so every branch is typed. An Integer is tested
  # first: it is never nil, `true` or `false`, so no answer a writer can
  # be given moves, and an integer column's setter (every foreign key of
  # every loaded record) stops comparing it with `true` and `false`, which
  # `Integer#==` answers through a generic numeric call.
  def self.cast_integer(value)
    if value.is_a?(Integer)
      value
    elsif value.nil?
      nil
    elsif value == true
      1
    elsif value == false
      0
    elsif value.is_a?(Float)
      # Not `finite?`, which not every target's Float answers. NaN and
      # the infinities are the floats for which `v - v` is not 0.0.
      if value - value != 0.0
        nil
      else
        value.to_i
      end
    elsif value.is_a?(String)
      ActiveSupport.integer_from_string(value, 16)
    elsif value.is_a?(Time)
      value.to_i
    elsif value.is_a?(ActiveSupport::Duration)
      value.to_i
    elsif value.is_a?(Numeric)
      value.to_i
    else
      nil
    end
  end

  # Not `cast_integer`: Rails reads `limit * 4` bytes of a String, 32 for an 8-byte column.
  def self.cast_bigint(value)
    value.is_a?(String) ? ActiveSupport.integer_from_string(value, 32) : ActiveSupport.cast_integer(value)
  end

  # `Helpers::Numeric#cast`'s `value.presence` for a value that is not
  # nil, a boolean, a number or a String: `Object#blank?`, which is
  # `empty?` for the classes that answer it (`[]`, `{}`, `:""`, `Set[]`) and
  # false for any other object.
  def self.numeric_blank?(value)
    if value.is_a?(Array)
      value.empty?
    elsif value.is_a?(Hash)
      value.empty?
    elsif value.is_a?(Symbol)
      value.empty?
    elsif value.is_a?(Set)
      value.empty?
    else
      false
    end
  end

  # ActiveModel::Type::Float, through `Helpers::Numeric#cast` (a decimal
  # column is a Float here, so it casts the same, where Rails answers a
  # BigDecimal of the same value). A blank string is nil; `true`/`false`
  # are 1.0/0.0; `"Infinity"`, `"-Infinity"` and `"NaN"` are those floats
  # (`Type::Float#cast_value`); any other string is `to_f`. A value of
  # another class is nil when blank (`[]`, `{}`, `:""`), a Time or
  # another Numeric (a Rational) or a Duration its `to_f`; Rails does not rescue that
  # `to_f`, so anything else (a Symbol, an Array, a Hash, an Object)
  # raises the NoMethodError it raises there. A Float or an Integer is
  # tested first, as in `cast_integer`.
  def self.cast_float(value)
    if value.is_a?(Float)
      value
    elsif value.is_a?(Integer)
      value.to_f
    elsif value.nil?
      nil
    elsif value == true
      1.0
    elsif value == false
      0.0
    elsif value.is_a?(String)
      ActiveSupport.float_from_string(value)
    elsif ActiveSupport.numeric_blank?(value)
      nil
    elsif value.is_a?(Time)
      value.to_f
    elsif value.is_a?(ActiveSupport::Duration)
      value.to_f
    elsif value.is_a?(Numeric)
      value.to_f
    else
      raise NoMethodError, "undefined method 'to_f' for an instance of #{value.class}"
    end
  end

  # ActiveModel::Type::Decimal, as a Float (a decimal column is a Float
  # here). nil, booleans, numbers and Strings cast as `cast_float` does.
  # Another value is nil when blank; another Numeric (a Rational) is its
  # value; anything else is what its `to_s` reads (`cast_value(value.to_s)`),
  # so a Symbol, an Array, a Hash or an Object is 0.0 and `:"5"` is 5.0.
  def self.cast_decimal(value)
    if value.is_a?(Float) || value.is_a?(Integer) || value.is_a?(String) || value.nil? || value == true || value == false
      ActiveSupport.cast_float(value)
    elsif ActiveSupport.numeric_blank?(value)
      nil
    elsif value.is_a?(ActiveSupport::Duration)
      value.to_f
    elsif value.is_a?(Numeric)
      value.to_f
    else
      ActiveSupport.float_from_string(value.to_s)
    end
  end

  def self.cast_decimal_to_scale(value, scale)
    number = ActiveSupport.cast_decimal(value)
    return nil if number.nil?
    return number if number.nan? || number.infinite?
    # Not rounded for scale 0: Rails casts that column as an integer, which drops the fraction.
    scale > 0 ? number.round(scale) : number.truncate.to_f
  end

  # The number ActiveModel 8.1.4's NumericalityValidator checks, or nil
  # when it is "not a number". `raw` is the value the user assigned
  # (`<attr>_before_type_cast`), nil when the attribute did not come from
  # the user, in which case the cast `value` is read (`raw_value ||
  # value`). Then `parse_as_number`: a Numeric as it is; a String of
  # digits (`/\A[+-]?\d+\z/`) its Integer; a hex prefix not a number;
  # anything else what `Kernel.Float` reads, or not a number where it
  # raises. `Kernel.Float`'s grammar is the regexp, since not every
  # target has `Float()`.
  def self.numericality_number(raw, value)
    v = raw.nil? || raw == false ? value : raw
    return nil if v.nil?
    return v if v.is_a?(Integer) || v.is_a?(Float)
    # A Rational, whose text (`1/4`) is no number.
    return v.to_f if v.is_a?(Rational)
    text = v.to_s
    return text.to_i if text.match?(/\A[+-]?\d+\z/)
    return nil if text.match?(/\A[+-]?0[xX]/)
    return nil unless text.match?(/\A[[:space:]]*[+-]?(?:\d+(?:_\d+)*(?:\.(?:\d+(?:_\d+)*)?)?|\.\d+(?:_\d+)*)(?:[eE][+-]?\d+(?:_\d+)*)?[[:space:]]*\z/)
    text.to_f
  end

  # A `numericality:` bound a method or a lambda answered, parsed as the
  # validated value is (`option_as_number`). One that is not a number
  # raises, as `Kernel.Float` does for Rails.
  def self.numericality_bound(value)
    raise TypeError, "can't convert nil into Float" if value.nil?
    number = ActiveSupport.numericality_number(nil, value)
    raise ArgumentError, "invalid value for Float(): " + value.inspect if number.nil?
    number
  end

  # The String half of `cast_float`: the blank scan `integer_from_string`
  # makes, then Rails' three named values, then `to_f`. The named values
  # are divisions rather than `Float::INFINITY`/`NAN`, which not every
  # target defines.
  def self.float_from_string(value)
    i = 0
    n = value.length
    blank = true
    while i < n
      blank = false unless value[i].match?(/[[:space:]]/)
      i = n unless blank
      i = i + 1
    end
    return nil if blank
    zero = 0.0
    return 1.0 / zero if value == "Infinity"
    return -1.0 / zero if value == "-Infinity"
    return zero / zero if value == "NaN"
    value.to_f
  end

  # `String#blank?` is `/\A[[:space:]]*\z/`, which raises ArgumentError
  # on invalid UTF-8 — the integer writer does, in `presence`, before
  # it slices. One character at a time, the same scan `squish` lowers:
  # a counter loop, no `break` or `next` (those stay a Ruby loop, and
  # TypeScript turns `next` into `return`). `value[i]` on a multibyte
  # string walks from the start, so the loop stops at the first
  # character that is not space by moving `i` to the end, then taking
  # the required `i = i + 1` step. A string that is not blank is `to_i`
  # of its first `width` bytes. As many characters are enough: `to_i`
  # reads only an ASCII prefix, and a character is at least one byte.
  def self.integer_from_string(value, width)
    i = 0
    n = value.length
    blank = true
    while i < n
      blank = false unless value[i].match?(/[[:space:]]/)
      i = n unless blank
      i = i + 1
    end
    return nil if blank
    prefix = n > width ? value[0, width] : value
    ActiveSupport.integer_from_bytes(prefix.bytes, width)
  end

  # `byteslice(0, width).to_i`. Strict targets lower `String#bytes`, not
  # `byteslice`. For a string `blank?` accepted, the two slices' `to_i`
  # are the same integer: `to_i` reads only an ASCII prefix, and a
  # non-ASCII byte stops it. Underscores between digits count, as
  # Ruby's `to_i` does (`"1_0"` is 10, `"1__0"` is 1). `phase` 3 ignores
  # the rest of the window so the loop stays a counter (`i = i + 1`).
  def self.integer_from_bytes(raw, width)
    limit = raw.length
    limit = width if limit > width
    i = 0
    phase = 0
    sign = 1
    n = 0
    digits = 0
    while i < limit
      b = raw[i]
      b = -1 if b.nil?
      if phase == 0
        if b == 43 || b == 45
          sign = -1 if b == 45
          phase = 2
        elsif b >= 48 && b <= 57
          n = n * 10 + (b - 48)
          digits = digits + 1
          phase = 2
        elsif b != 32 && b != 9 && b != 10 && b != 11 && b != 12 && b != 13
          phase = 3
        end
      elsif phase == 2
        if b == 95
          nxt = raw[i + 1]
          nxt = -1 if nxt.nil?
          phase = 3 if digits == 0 || nxt < 48 || nxt > 57
        elsif b >= 48 && b <= 57
          n = n * 10 + (b - 48)
          digits = digits + 1
        else
          phase = 3
        end
      end
      i = i + 1
    end
    n * sign
  end

  # AS `Array#to_sentence`: "", "a", "a and b", "a, b, and c" with the
  # :en connectors, which `lower::enumerable_ext` passes when the call
  # site names none. Another core_ext reopen (`Array`) the transpiled
  # runtimes cannot host — same home and same rule as `index_by`, the
  # receiver evaluated exactly once. campfire names a direct room by
  # its other members: `room.users.without(me).pluck(:name).to_sentence`,
  # and a group room's initials with `two_words_connector: '+'`.
  # Elements go through `to_s`, as Rails' `join` does.
  def self.to_sentence(list, words_connector, two_words_connector, last_word_connector)
    n = list.length
    return +"" if n == 0
    # Not `to_s`: a String answers itself, and the caller's `<<` would write into the list.
    return "#{list[0]}" if n == 1
    return "#{list[0]}#{two_words_connector}#{list[1]}" if n == 2
    head = +""
    i = 0
    while i < n - 1
      head = head + words_connector if i > 0
      head = head + list[i].to_s
      i = i + 1
    end
    "#{head}#{last_word_connector}#{list[n - 1]}"
  end

  # Not reopened on `Time` (no built-in reopening), and not `Time#+`: day shifts go through the civil calendar so DST cannot move the clock.
  def self.civil_days(y, m, d)
    yy = m <= 2 ? y - 1 : y
    era = yy / 400
    yoe = yy - era * 400
    doy = (153 * (m > 2 ? m - 3 : m + 9) + 2) / 5 + d - 1
    doe = yoe * 365 + yoe / 4 - yoe / 100 + doy
    era * 146097 + doe - 719468
  end

  def self.local_on(days, hour, min, sec, nsec)
    z = days + 719468
    era = z / 146097
    doe = z - era * 146097
    yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365
    doy = doe - (365 * yoe + yoe / 4 - yoe / 100)
    mp = (5 * doy + 2) / 153
    d = doy - (153 * mp + 2) / 5 + 1
    m = mp < 10 ? mp + 3 : mp - 9
    local_time(yoe + era * 400 + (m <= 2 ? 1 : 0), m, d, hour, min, sec, nsec)
  end

  def self.days_in_month(y, m)
    m == 12 ? civil_days(y + 1, 1, 1) - civil_days(y, 12, 1) : civil_days(y, m + 1, 1) - civil_days(y, m, 1)
  end

  def self.days_since(t, n = 1)
    day = Time.at((civil_days(t.year, t.month, t.day) + n) * 86_400).utc
    civil_time(t, day.year, day.month, day.day, t.hour, t.min, t.sec, t.nsec)
  end

  # Not `local_time` for every receiver: it reads the clock in the app's zone, and a UTC time's is not.
  def self.civil_time(t, year, month, day, hour, min, sec, nsec)
    return local_time(year, month, day, hour, min, sec, nsec) if current_zone.nil? && !t.utc?
    change_time(t, year, month, day, hour, min, sec, nil, nsec)
  end

  # Not `t + seconds` alone: that keeps the offset `t` had, and the zone's may have changed since.
  def self.elapsed(t, seconds)
    return t if seconds == 0
    moved = t + seconds
    zone = current_zone
    return moved if t.utc? || zone.nil? || zone.offset_at(t.to_i) != t.utc_offset
    present_in_zone(moved, zone)
  end

  def self.days_ago(t, n = 1)
    days_since(t, -n)
  end

  def self.yesterday(t)
    days_since(t, -1)
  end

  def self.tomorrow(t)
    days_since(t, 1)
  end

  def self.weeks_since(t, n = 1)
    days_since(t, 7 * n)
  end

  def self.weeks_ago(t, n = 1)
    days_since(t, -7 * n)
  end

  # Not a day shift: ActiveSupport clamps to the target month's last day (Jan 31 + 1 month is Feb 28).
  def self.months_since(t, n = 1)
    total = t.year * 12 + t.month - 1 + n
    y = total / 12
    m = total % 12 + 1
    last = days_in_month(y, m)
    civil_time(t, y, m, t.day > last ? last : t.day, t.hour, t.min, t.sec, t.nsec)
  end

  def self.months_ago(t, n = 1)
    months_since(t, -n)
  end

  def self.years_since(t, n = 1)
    months_since(t, 12 * n)
  end

  def self.years_ago(t, n = 1)
    months_since(t, -12 * n)
  end

  def self.change_time_usec(time, usec)
    raise ArgumentError, "argument out of range" if usec >= 1_000_000
    raise ArgumentError, "argument out of range" if time.sec * 1_000_000 + usec < 0
    changed = Time.at(time.to_i, usec, :usec)
    return changed.getutc if time.utc?
    return changed.getlocal(time.utc_offset) if time.zone.to_s.empty?
    local = Time.at(time.to_i).getlocal
    if local.zone != time.zone || local.utc_offset != time.utc_offset || local.dst? != time.dst?
      raise NotImplementedError, "Time#change with a custom or changed system timezone is not supported"
    end
    changed.getlocal
  end

  # `time.change(year:, month:, day:, hour:, min:, sec:, usec:, nsec:)`,
  # each nil when not given (`lower::time_calendar`). Rails' cascade: a
  # given hour resets min, sec and the fraction; a given min resets sec
  # and the fraction; a given sec resets the fraction. A UTC time stays
  # UTC; one presented in the app's zone is resolved in that zone again,
  # as a TimeWithZone's `change` is; any other offset is kept fixed, as
  # Time's is.
  def self.change_time(time, year, month, day, hour, min, sec, usec, nsec)
    new_year = year.nil? ? time.year : year
    new_month = month.nil? ? time.month : month
    new_day = day.nil? ? time.day : day
    new_hour = hour.nil? ? time.hour : hour
    new_min = min.nil? ? (hour.nil? ? time.min : 0) : min
    new_sec = sec.nil? ? (hour.nil? && min.nil? ? time.sec : 0) : sec
    raise ArgumentError, "Can't change both :nsec and :usec at the same time" unless nsec.nil? || usec.nil?
    new_nsec = time.nsec
    new_nsec = 0 unless hour.nil? && min.nil? && sec.nil?
    new_nsec = usec * 1000 unless usec.nil?
    new_nsec = nsec unless nsec.nil?
    raise ArgumentError, "argument out of range" if new_nsec < 0 || new_nsec >= 1_000_000_000
    if time.utc?
      return Time.at(Time.utc(new_year, new_month, new_day, new_hour, new_min, new_sec).to_i, new_nsec, :nsec).getutc
    end
    zone = current_zone
    if !zone.nil? && zone.offset_at(time.to_i) == time.utc_offset
      return local_time(new_year, new_month, new_day, new_hour, new_min, new_sec, new_nsec)
    end
    wall = Time.utc(new_year, new_month, new_day, new_hour, new_min, new_sec).to_i
    Time.at(wall - time.utc_offset, new_nsec, :nsec).getlocal(time.utc_offset)
  end

  def self.beginning_of_minute(t)
    civil_time(t, t.year, t.month, t.day, t.hour, t.min, 0, 0)
  end

  def self.end_of_minute(t)
    civil_time(t, t.year, t.month, t.day, t.hour, t.min, 59, 999_999_999)
  end

  def self.beginning_of_hour(t)
    civil_time(t, t.year, t.month, t.day, t.hour, 0, 0, 0)
  end

  def self.end_of_hour(t)
    civil_time(t, t.year, t.month, t.day, t.hour, 59, 59, 999_999_999)
  end

  def self.beginning_of_day(t)
    civil_time(t, t.year, t.month, t.day, 0, 0, 0, 0)
  end

  def self.end_of_day(t)
    civil_time(t, t.year, t.month, t.day, 23, 59, 59, 999_999_999)
  end

  def self.noon(t)
    civil_time(t, t.year, t.month, t.day, 12, 0, 0, 0)
  end

  # Not Sunday: `Date.beginning_of_week` defaults to Monday.
  def self.beginning_of_week(t, start = 1)
    day = days_since(t, -((t.wday + 7 - start) % 7))
    civil_time(t, day.year, day.month, day.day, 0, 0, 0, 0)
  end

  def self.end_of_week(t, start = 1)
    end_of_day(days_since(beginning_of_week(t, start), 6))
  end

  def self.next_week(t)
    beginning_of_week(days_since(t, 7))
  end

  def self.prev_week(t)
    beginning_of_week(days_since(t, -7))
  end

  def self.beginning_of_month(t)
    civil_time(t, t.year, t.month, 1, 0, 0, 0, 0)
  end

  def self.end_of_month(t)
    civil_time(t, t.year, t.month, days_in_month(t.year, t.month), 23, 59, 59, 999_999_999)
  end

  def self.beginning_of_year(t)
    civil_time(t, t.year, 1, 1, 0, 0, 0, 0)
  end

  def self.end_of_year(t)
    civil_time(t, t.year, 12, 31, 23, 59, 59, 999_999_999)
  end

  def self.beginning_of_quarter(t)
    civil_time(t, t.year, t.month - (t.month - 1) % 3, 1, 0, 0, 0, 0)
  end

  def self.end_of_quarter(t)
    month = t.month - (t.month - 1) % 3 + 2
    civil_time(t, t.year, month, days_in_month(t.year, month), 23, 59, 59, 999_999_999)
  end

  def self.quarter(t)
    (t.month + 2) / 3
  end

  def self.next_quarter(t)
    months_since(t, 3)
  end

  def self.prev_quarter(t)
    months_since(t, -3)
  end

  def self.next_weekday(t)
    days_since(t, t.wday == 5 ? 3 : (t.wday == 6 ? 2 : 1))
  end

  def self.prev_weekday(t)
    days_since(t, t.wday == 1 ? -3 : (t.wday == 0 ? -2 : -1))
  end

  def self.next_occurring(t, wday)
    days_since(t, (wday - t.wday + 6) % 7 + 1)
  end

  def self.prev_occurring(t, wday)
    days_since(t, -((t.wday - wday + 6) % 7 + 1))
  end

  def self.seconds_since_midnight(t)
    # Not from midnight's epoch: Rails counts by the clock, also on a day it was moved.
    t.hour * 3600 + t.min * 60 + t.sec + t.usec / 1_000_000.0
  end

  def self.seconds_until_end_of_day(t)
    86_399 - t.hour * 3600 - t.min * 60 - t.sec
  end

  # Not one shift of months: Rails moves the years first, so Feb 29 + 1 year + 1 month is Mar 28.
  def self.advance_time(t, years, months, weeks, days, hours, minutes, seconds)
    year = t.year + (years || 0)
    day = [t.day, days_in_month(year, t.month)].min
    total = year * 12 + t.month - 1 + (months || 0)
    year = total / 12
    month = total % 12 + 1
    day = [day, days_in_month(year, month)].min
    # Resolved in the zone once, at the end: a clock change on a day passed over on the way must not move the hour.
    date = Time.at((civil_days(year, month, day) + 7 * (weeks || 0) + (days || 0)) * 86_400).utc
    moved = civil_time(t, date.year, date.month, date.day, t.hour, t.min, t.sec, t.nsec)
    elapsed(moved, (hours || 0) * 3600 + (minutes || 0) * 60 + (seconds || 0))
  end

  def self.same_day?(a, b)
    a.year == b.year && a.month == b.month && a.day == b.day
  end

  # Not `ActiveSupport.now` read here: the caller passes it, since this file's typing sees no clock of its own.
  def self.today?(t, now)
    same_day?(t, now)
  end

  def self.yesterday?(t, now)
    same_day?(t, days_since(now, -1))
  end

  def self.tomorrow?(t, now)
    same_day?(t, days_since(now, 1))
  end

  def self.past?(t, now)
    t < now
  end

  def self.future?(t, now)
    t > now
  end

  def self.on_weekend?(t)
    t.wday == 0 || t.wday == 6
  end

  def self.on_weekday?(t)
    !on_weekend?(t)
  end

  def self.on_wday?(t, wday)
    t.wday == wday
  end

  # Rails zone names (ActiveSupport::TimeZone::MAPPING) to IANA identifiers; an IANA identifier passes through.
  ZONE_NAMES = {
    "International Date Line West" => "Etc/GMT+12",
    "Midway Island" => "Pacific/Midway",
    "American Samoa" => "Pacific/Pago_Pago",
    "Hawaii" => "Pacific/Honolulu",
    "Alaska" => "America/Juneau",
    "Pacific Time (US & Canada)" => "America/Los_Angeles",
    "Tijuana" => "America/Tijuana",
    "Mountain Time (US & Canada)" => "America/Denver",
    "Arizona" => "America/Phoenix",
    "Chihuahua" => "America/Chihuahua",
    "Mazatlan" => "America/Mazatlan",
    "Central Time (US & Canada)" => "America/Chicago",
    "Saskatchewan" => "America/Regina",
    "Guadalajara" => "America/Mexico_City",
    "Mexico City" => "America/Mexico_City",
    "Monterrey" => "America/Monterrey",
    "Central America" => "America/Guatemala",
    "Eastern Time (US & Canada)" => "America/New_York",
    "Indiana (East)" => "America/Indiana/Indianapolis",
    "Bogota" => "America/Bogota",
    "Lima" => "America/Lima",
    "Quito" => "America/Lima",
    "Atlantic Time (Canada)" => "America/Halifax",
    "Caracas" => "America/Caracas",
    "La Paz" => "America/La_Paz",
    "Santiago" => "America/Santiago",
    "Asuncion" => "America/Asuncion",
    "Newfoundland" => "America/St_Johns",
    "Brasilia" => "America/Sao_Paulo",
    "Buenos Aires" => "America/Argentina/Buenos_Aires",
    "Montevideo" => "America/Montevideo",
    "Georgetown" => "America/Guyana",
    "Puerto Rico" => "America/Puerto_Rico",
    "Greenland" => "America/Nuuk",
    "Mid-Atlantic" => "Atlantic/South_Georgia",
    "Azores" => "Atlantic/Azores",
    "Cape Verde Is." => "Atlantic/Cape_Verde",
    "Dublin" => "Europe/Dublin",
    "Edinburgh" => "Europe/London",
    "Lisbon" => "Europe/Lisbon",
    "London" => "Europe/London",
    "Casablanca" => "Africa/Casablanca",
    "Monrovia" => "Africa/Monrovia",
    "UTC" => "Etc/UTC",
    "Belgrade" => "Europe/Belgrade",
    "Bratislava" => "Europe/Bratislava",
    "Budapest" => "Europe/Budapest",
    "Ljubljana" => "Europe/Ljubljana",
    "Prague" => "Europe/Prague",
    "Sarajevo" => "Europe/Sarajevo",
    "Skopje" => "Europe/Skopje",
    "Warsaw" => "Europe/Warsaw",
    "Zagreb" => "Europe/Zagreb",
    "Brussels" => "Europe/Brussels",
    "Copenhagen" => "Europe/Copenhagen",
    "Madrid" => "Europe/Madrid",
    "Paris" => "Europe/Paris",
    "Amsterdam" => "Europe/Amsterdam",
    "Berlin" => "Europe/Berlin",
    "Bern" => "Europe/Zurich",
    "Zurich" => "Europe/Zurich",
    "Rome" => "Europe/Rome",
    "Stockholm" => "Europe/Stockholm",
    "Vienna" => "Europe/Vienna",
    "West Central Africa" => "Africa/Algiers",
    "Bucharest" => "Europe/Bucharest",
    "Cairo" => "Africa/Cairo",
    "Helsinki" => "Europe/Helsinki",
    "Kyiv" => "Europe/Kyiv",
    "Riga" => "Europe/Riga",
    "Sofia" => "Europe/Sofia",
    "Tallinn" => "Europe/Tallinn",
    "Vilnius" => "Europe/Vilnius",
    "Athens" => "Europe/Athens",
    "Istanbul" => "Europe/Istanbul",
    "Minsk" => "Europe/Minsk",
    "Jerusalem" => "Asia/Jerusalem",
    "Harare" => "Africa/Harare",
    "Pretoria" => "Africa/Johannesburg",
    "Kaliningrad" => "Europe/Kaliningrad",
    "Moscow" => "Europe/Moscow",
    "St. Petersburg" => "Europe/Moscow",
    "Volgograd" => "Europe/Volgograd",
    "Samara" => "Europe/Samara",
    "Kuwait" => "Asia/Kuwait",
    "Riyadh" => "Asia/Riyadh",
    "Nairobi" => "Africa/Nairobi",
    "Baghdad" => "Asia/Baghdad",
    "Tehran" => "Asia/Tehran",
    "Abu Dhabi" => "Asia/Muscat",
    "Muscat" => "Asia/Muscat",
    "Baku" => "Asia/Baku",
    "Tbilisi" => "Asia/Tbilisi",
    "Yerevan" => "Asia/Yerevan",
    "Kabul" => "Asia/Kabul",
    "Ekaterinburg" => "Asia/Yekaterinburg",
    "Islamabad" => "Asia/Karachi",
    "Karachi" => "Asia/Karachi",
    "Tashkent" => "Asia/Tashkent",
    "Chennai" => "Asia/Kolkata",
    "Kolkata" => "Asia/Kolkata",
    "Mumbai" => "Asia/Kolkata",
    "New Delhi" => "Asia/Kolkata",
    "Kathmandu" => "Asia/Kathmandu",
    "Dhaka" => "Asia/Dhaka",
    "Sri Jayawardenepura" => "Asia/Colombo",
    "Almaty" => "Asia/Almaty",
    "Astana" => "Asia/Almaty",
    "Novosibirsk" => "Asia/Novosibirsk",
    "Rangoon" => "Asia/Yangon",
    "Bangkok" => "Asia/Bangkok",
    "Hanoi" => "Asia/Bangkok",
    "Jakarta" => "Asia/Jakarta",
    "Krasnoyarsk" => "Asia/Krasnoyarsk",
    "Beijing" => "Asia/Shanghai",
    "Chongqing" => "Asia/Chongqing",
    "Hong Kong" => "Asia/Hong_Kong",
    "Urumqi" => "Asia/Urumqi",
    "Kuala Lumpur" => "Asia/Kuala_Lumpur",
    "Singapore" => "Asia/Singapore",
    "Taipei" => "Asia/Taipei",
    "Perth" => "Australia/Perth",
    "Irkutsk" => "Asia/Irkutsk",
    "Ulaanbaatar" => "Asia/Ulaanbaatar",
    "Seoul" => "Asia/Seoul",
    "Osaka" => "Asia/Tokyo",
    "Sapporo" => "Asia/Tokyo",
    "Tokyo" => "Asia/Tokyo",
    "Yakutsk" => "Asia/Yakutsk",
    "Darwin" => "Australia/Darwin",
    "Adelaide" => "Australia/Adelaide",
    "Canberra" => "Australia/Canberra",
    "Melbourne" => "Australia/Melbourne",
    "Sydney" => "Australia/Sydney",
    "Brisbane" => "Australia/Brisbane",
    "Hobart" => "Australia/Hobart",
    "Vladivostok" => "Asia/Vladivostok",
    "Guam" => "Pacific/Guam",
    "Port Moresby" => "Pacific/Port_Moresby",
    "Magadan" => "Asia/Magadan",
    "Srednekolymsk" => "Asia/Srednekolymsk",
    "Solomon Is." => "Pacific/Guadalcanal",
    "New Caledonia" => "Pacific/Noumea",
    "Fiji" => "Pacific/Fiji",
    "Kamchatka" => "Asia/Kamchatka",
    "Marshall Is." => "Pacific/Majuro",
    "Auckland" => "Pacific/Auckland",
    "Wellington" => "Pacific/Auckland",
    "Nuku'alofa" => "Pacific/Tongatapu",
    "Tokelau Is." => "Pacific/Fakaofo",
    "Chatham Is." => "Pacific/Chatham",
    "Samoa" => "Pacific/Apia",
  }.freeze

  # Not ENV["TZ"] swapped for the block: that is process-wide, and a concurrent request would render in this one's zone.
  class TimeZoneData
    attr_reader :name

    def initialize(name, transitions, offsets, initial_offset, rule, dsts, names, initial_name, rule_names)
      @name = name
      @transitions = transitions
      @offsets = offsets
      @initial_offset = initial_offset
      @rule = rule
      @dsts = dsts
      @names = names
      @initial_name = initial_name
      @rule_names = rule_names
    end

    # The clock's name then: `EST`, `EDT`.
    def abbreviation_at(epoch)
      n = @transitions.length
      return @rule_names[rule_dst?(epoch) ? 1 : 0].to_s if !@rule_names.empty? && (n == 0 || epoch >= @transitions[n - 1])
      i = last_transition(epoch)
      i < 0 ? @initial_name : @names[i].to_s
    end

    def dst_at?(epoch)
      n = @transitions.length
      return rule_dst?(epoch) if !@rule.empty? && (n == 0 || epoch >= @transitions[n - 1])
      i = last_transition(epoch)
      i >= 0 && @dsts[i]
    end

    # The index of the transition in force, -1 before the first.
    def last_transition(epoch)
      i = @transitions.length - 1
      i = i - 1 while i >= 0 && @transitions[i] > epoch
      i
    end

    # Not `offset_at`: Rails' `TimeZone#utc_offset` is the period's BASE offset, the standard time without daylight saving.
    def base_offset_at(epoch)
      n = @transitions.length
      return @rule[0] if !@rule.empty? && (n == 0 || epoch >= @transitions[n - 1])
      return @initial_offset if n == 0 || epoch < @transitions[0]
      i = n - 1
      i = i - 1 while i > 0 && @transitions[i] > epoch
      i = i - 1 while i > 0 && @dsts[i]
      @dsts[i] ? @initial_offset : @offsets[i]
    end

    def offset_at(epoch)
      n = @transitions.length
      return rule_or(epoch, @initial_offset) if n == 0
      return @initial_offset if epoch < @transitions[0]
      return rule_or(epoch, @offsets[n - 1]) if epoch >= @transitions[n - 1]
      lo = 0
      hi = n - 1
      while lo < hi
        mid = (lo + hi + 1) / 2
        if @transitions[mid] <= epoch
          lo = mid
        else
          hi = mid - 1
        end
      end
      @offsets[lo]
    end

    # Past the last transition a slim TZif file leaves DST to its POSIX footer: [std, dst, m, w, d, secs, m, w, d, secs].
    def rule_or(epoch, fallback)
      return fallback if @rule.empty?
      rule_dst?(epoch) ? @rule[1] : @rule[0]
    end

    def rule_dst?(epoch)
      return false if @rule.length < 2
      std = @rule[0]
      dst = @rule[1]
      year = Time.at(epoch + std).utc.year
      start_at = ActiveSupport.rule_instant(year, @rule[2], @rule[3], @rule[4], @rule[5]) - std
      end_at = ActiveSupport.rule_instant(year, @rule[6], @rule[7], @rule[8], @rule[9]) - dst
      start_at < end_at ? (epoch >= start_at && epoch < end_at) : !(epoch >= end_at && epoch < start_at)
    end
  end

  def self.rule_instant(year, month, week, wday, secs)
    first = civil_days(year, month, 1)
    day = 1 + (wday - (first + 4) % 7 + 7) % 7 + (week - 1) * 7
    last = days_in_month(year, month)
    day = day - 7 while day > last
    (first + day - 1) * 86_400 + secs
  end

  def self.be32(b, i)
    v = (b[i] << 24) | (b[i + 1] << 16) | (b[i + 2] << 8) | b[i + 3]
    v >= 2_147_483_648 ? v - 4_294_967_296 : v
  end

  def self.find_zone!(zone)
    raw = zone.to_s
    iana = ZONE_NAMES[raw] || raw
    dir = ENV["TZDIR"] || "/usr/share/zoneinfo"
    path = "#{dir}/#{iana}"
    unless iana.match?(/\A[A-Za-z0-9_+\-]+(\/[A-Za-z0-9_+\-]+)*\z/) && File.file?(path)
      raise ArgumentError, "Invalid Timezone: #{raw}"
    end
    b = File.binread(path).bytes
    raise ArgumentError, "Invalid Timezone: #{raw}" unless b.length > 44 && b[0] == 84 && b[1] == 90 && b[2] == 105 && b[3] == 102
    base = 0
    width = 4
    if b[4] >= 50
      base = 44 + be32(b, 32) * 5 + be32(b, 36) * 6 + be32(b, 40) + be32(b, 28) * 8 + be32(b, 24) + be32(b, 20)
      width = 8
    end
    leapcnt = be32(b, base + 28)
    timecnt = be32(b, base + 32)
    typecnt = be32(b, base + 36)
    charcnt = be32(b, base + 40)
    at = base + 44
    transitions = []
    i = 0
    while i < timecnt
      transitions << (width == 8 ? be32(b, at + i * 8) * 4_294_967_296 + (be32(b, at + i * 8 + 4) & 0xffffffff) : be32(b, at + i * 4))
      i = i + 1
    end
    idx_at = at + timecnt * width
    types_at = idx_at + timecnt
    offsets = []
    dsts = []
    names = []
    chars_at = types_at + typecnt * 6
    i = 0
    while i < timecnt
      offsets << be32(b, types_at + b[idx_at + i] * 6)
      dsts << (b[types_at + b[idx_at + i] * 6 + 4] == 1)
      names << tz_name(b, chars_at + b[types_at + b[idx_at + i] * 6 + 5])
      i = i + 1
    end
    rule = []
    rule_names = []
    if width == 8
      footer_at = types_at + typecnt * 6 + charcnt + leapcnt * 12 + be32(b, base + 24) + be32(b, base + 20)
      spec = File.binread(path)[footer_at..].to_s.strip
      rule = parse_tz_rule(spec)
      rule_names = rule.empty? ? [] : tz_rule_names(spec)
    end
    TimeZoneData.new(iana, transitions, offsets, be32(b, types_at), rule, dsts, names, tz_name(b, chars_at + b[types_at + 5]), rule_names)
  end

  # A zone file's names are bytes, each ended by a zero.
  def self.tz_name(b, at)
    out = ""
    i = at
    while b[i] != 0
      out = out + b[i].chr
      i = i + 1
    end
    out
  end

  # `EST5EDT,…` names both clocks, `<+09>-9` one.
  def self.tz_rule_names(spec)
    m = /\A(<[^>]+>|[A-Za-z]+)[+-]?[\d:]+(<[^>]+>|[A-Za-z]+)?/.match(spec)
    return [] if m.nil?
    std = m[1].to_s.delete("<>")
    m[2].nil? ? [std] : [std, m[2].to_s.delete("<>")]
  end

  # Only the `Mm.w.d` rule form: a `Jn` / `n` footer yields no rule, and the last transition's offset stands.
  def self.parse_tz_rule(spec)
    m = /\A(?:<[^>]+>|[A-Za-z]+)([+-]?\d+(?::\d+){0,2})(?:(?:<[^>]+>|[A-Za-z]+)([+-]?\d+(?::\d+){0,2})?,M(\d+)\.(\d)\.(\d)(?:\/([+-]?\d+(?::\d+){0,2}))?,M(\d+)\.(\d)\.(\d)(?:\/([+-]?\d+(?::\d+){0,2}))?)?\z/.match(spec)
    return [] if m.nil?
    std = -posix_seconds(m[1])
    return [std] if m[3].nil?
    dst = m[2] ? -posix_seconds(m[2]) : std + 3600
    start_secs = m[6] ? posix_seconds(m[6]) : 7200
    end_secs = m[10] ? posix_seconds(m[10]) : 7200
    [std, dst, m[3].to_i, m[4].to_i, m[5].to_i, start_secs, m[7].to_i, m[8].to_i, m[9].to_i, end_secs]
  end

  def self.posix_seconds(text)
    sign = text.start_with?("-") ? -1 : 1
    parts = text.delete("+-").split(":")
    h = parts[0].to_i
    mi = parts.length > 1 ? parts[1].to_i : 0
    s = parts.length > 2 ? parts[2].to_i : 0
    sign * (h * 3600 + mi * 60 + s)
  end

  # The app's `config.time_zone` (Rails' default `Time.zone`), set once at
  # boot by `set_default_zone`; empty until then, which presents in the
  # host's zone. Rails keeps the process zone alone: `Time.now` is the
  # host's local time and only `Time.current` and Active Record values are
  # in the configured zone. The boot used to pin `ENV["TZ"]` to the
  # configured zone instead, which made `Time.now` the configured zone
  # too (an app that names a file after `Time.now.strftime` on a Warsaw
  # host gets the Warsaw time from Rails).
  DEFAULT_ZONE = []

  # UTC needs no tzdata: a zone with no transitions and offset 0, so a
  # container without /usr/share/zoneinfo still boots on Rails' default.
  def self.set_default_zone(name)
    iana = ZONE_NAMES[name.to_s] || name.to_s
    DEFAULT_ZONE.clear
    if iana == "UTC" || iana == "Etc/UTC" || iana == "Etc/UCT" || iana == "GMT" || iana == "Etc/GMT"
      DEFAULT_ZONE << TimeZoneData.new(name.to_s, [], [], 0, [], [], [], "UTC", [])
    else
      DEFAULT_ZONE << find_zone!(name)
    end
    nil
  end

  def self.current_zone
    zone = Thread.current[:rh_time_zone]
    zone.nil? ? DEFAULT_ZONE[0] : zone
  end

  def self.use_zone(zone)
    previous = Thread.current[:rh_time_zone]
    previous_label = Thread.current[:rh_time_zone_label]
    Thread.current[:rh_time_zone] = zone.nil? ? nil : find_zone!(zone)
    Thread.current[:rh_time_zone_label] = zone.nil? ? nil : zone.to_s
    begin
      yield
    ensure
      Thread.current[:rh_time_zone] = previous
      Thread.current[:rh_time_zone_label] = previous_label
    end
  end

  def self.present(t)
    zone = current_zone
    zone.nil? ? t.getlocal : present_in_zone(t, zone)
  end

  def self.present_in_zone(t, zone)
    return t.getutc if ActiveSupport::JSON.utc_zone_name?(zone.name)
    t.getlocal(zone.offset_at(t.to_i))
  end

  def self.zone_of(t)
    current_zone
  end

  # A presented time carries only its offset, so its clock's name is asked of the current zone, where the two agree.
  def self.zone_abbreviation(t)
    zone = zone_of(t)
    return t.zone.to_s if zone.nil? || t.zone == "UTC" || zone.offset_at(t.to_i) != t.utc_offset
    zone.abbreviation_at(t.to_i)
  end

  def self.dst?(t)
    zone = zone_of(t)
    return t.dst? if zone.nil? || zone.offset_at(t.to_i) != t.utc_offset
    zone.dst_at?(t.to_i)
  end

  # `strftime`, for a format with a `%Z` in it.
  def self.strftime_named(t, format)
    t.strftime(format.gsub("%Z", zone_abbreviation(t)))
  end

  def self.present_db(t)
    return nil if t.nil?
    present(t)
  end

  def self.in_time_zone(t, zone)
    return present(t) if zone.nil?
    present_in_zone(t, find_zone!(zone))
  end

  def self.zone_name(zone)
    zone.nil? ? nil : zone.name
  end

  # Numeric#in_time_zone: epoch seconds before the zone remapping above.
  def self.time_at_epoch(n)
    Time.at(n)
  end

  # Not `Time.local`: under `use_zone` the civil value belongs to that zone.
  def self.local_time(y, mo, d, h, mi, s, nsec)
    zone = current_zone
    return Time.at(Time.local(y, mo, d, h, mi, s).to_i, nsec, :nsec) if zone.nil?
    guess = Time.utc(y, mo, d, h, mi, s).to_i
    # Not the offset at the guess: on a day the clock changes the time may come twice or not at all. Rails takes the
    # first of two, and past a gap the one the old offset names, so the old offset is tried first.
    old = guess - zone.offset_at(guess - 86_400)
    new = guess - zone.offset_at(guess + 86_400)
    epoch = old != new && old + zone.offset_at(old) != guess && new + zone.offset_at(new) == guess ? new : old
    present_in_zone(Time.at(epoch, nsec, :nsec), zone)
  end

  # Not in `format_db_time`: a `t.time` column's text goes through that and is not read in `Time.zone`.
  def self.cast_db_time(value)
    value.is_a?(String) ? ActiveSupport.db_time_from_text(value) : ActiveSupport.format_db_time(value)
  end

  def self.db_time_from_text(text)
    # Not converted: the runtime writes a column's own text back through `[]=` (`self[:updated_at] = now`), already UTC.
    return text if ActiveSupport.stored_db_time?(text)
    begin
      ActiveSupport.format_db_time(ActiveSupport.zone_parse(text))
    rescue ArgumentError => e
      # Not nil for a form this tree cannot read: Rails may read a time there.
      raise if e.message.start_with?("unsupported time format")
      nil
    end
  end

  def self.civil_date_from_text(text)
    # Not a day without its year, which a time takes from now.
    return nil unless text.match?(/\d{4}/)
    begin
      # Not with its time, which would move the day into the app's zone.
      date = text.sub(/[ T]+\d\d?:\d\d.*/, "")
      date = text unless date.match?(/\d{4}/)
      # Not asked of the parser, which on Spinel raises for a year, or a year and a month, alone.
      return nil if date.scan(/\d+/).length < 2 || date.match?(/\A\s*\d{4}-\d\d?\s*\z/)
      day = ActiveSupport.zone_parse(date).strftime("%Y-%m-%d")
      # Not a day the text does not name: "Jan 2026" is read as its first, and "Feb 30 2026" as March 2.
      date.scan(/\d+/).any? { |n| n.to_i == day[-2, 2].to_i } ? day : nil
    rescue ArgumentError => e
      # Not nil for a form this tree cannot read: Rails may read a date there.
      raise if e.message.start_with?("unsupported time format")
      nil
    end
  end

  # Not a form a browser sends: only `db_now` and `format_db_time` write a space and six digits of fraction.
  def self.stored_db_time?(text)
    text.length == 26 && text[10, 1] == " " && text[19, 1] == "." && text.match?(/\A[-0-9 :.]+\z/)
  end

  # Not `number.to_s` with commas everywhere: only an all-digit integer part takes them, so `1.0e+20` and `Infinity` pass through.
  def self.number_delimited(number, delimiter = ",", separator = ".")
    text = number.to_s
    dot_at = text.index(".")
    int = dot_at.nil? ? text : text[0, dot_at].to_s
    rest = dot_at.nil? ? "" : text[dot_at + 1, text.length - dot_at - 1].to_s
    sign = int.start_with?("-") ? "-" : ""
    digits = sign == "" ? int : int[1, int.length - 1].to_s
    return text unless digits.match?(/\A\d+\z/)
    out = +""
    i = 0
    n = digits.length
    while i < n
      out << delimiter if i > 0 && (n - i) % 3 == 0
      out << digits[i]
      i = i + 1
    end
    frac = dot_at.nil? ? "" : separator + rest
    sign + out + frac
  end

  # bigdecimal/util's `String#to_d` (`BigDecimal.interpret_loosely`): leading whitespace skipped, a sign, then the
  # longest decimal it can read (`_` only between digits, an exponent only with digits); none reads as a signed zero.
  def self.loose_decimal_text(raw)
    # Not by character: the grammar is single-byte ASCII, and a byte string indexes in constant time.
    text = raw.b
    i = 0
    n = text.length
    i = i + 1 while i < n && " \t\n\v\f\r".include?(text[i].to_s)
    sign = ""
    signed = false
    if i < n && (text[i] == "+" || text[i] == "-")
      sign = text[i] == "-" ? "-" : ""
      signed = true
      i = i + 1
    end
    # A special value only as the whole rest (trailing whitespace allowed): `"Infinityjunk"` reads as a zero.
    rest = text[i, n].to_s.rstrip
    return sign + "Infinity" if rest == "Infinity"
    # Not a signed one: bigdecimal reads `NaN` before any sign, so `+NaN` is a zero.
    return "NaN" if !signed && rest == "NaN"
    int_part = loose_digits(text, i)
    i = loose_digits_end(text, i)
    frac_part = ""
    if i < n && text[i] == "."
      frac_part = loose_digits(text, i + 1)
      i = loose_digits_end(text, i + 1)
    end
    return sign + "0" if int_part.empty? && frac_part.empty?
    exponent = ""
    if i < n && (text[i] == "e" || text[i] == "E" || text[i] == "d" || text[i] == "D")
      j = i + 1
      exp_sign = ""
      if j < n && (text[j] == "+" || text[j] == "-")
        exp_sign = text[j].to_s
        j = j + 1
      end
      exp_digits = loose_digits(text, j)
      exponent = "e" + exp_sign + exp_digits unless exp_digits.empty?
    end
    sign + (int_part.empty? ? "0" : int_part) + (frac_part.empty? ? "" : "." + frac_part) + exponent
  end

  # The digits from `at` on, an `_` kept out between two of them.
  def self.loose_digits(text, at)
    out = +""
    j = at
    n = text.length
    while j < n
      c = text[j].to_s
      if c >= "0" && c <= "9"
        out << c
      elsif !(c == "_" && !out.empty? && j + 1 < n && text[j + 1].to_s >= "0" && text[j + 1].to_s <= "9")
        break
      end
      j = j + 1
    end
    out
  end

  def self.loose_digits_end(text, at)
    j = at
    n = text.length
    seen = false
    while j < n
      c = text[j].to_s
      if c >= "0" && c <= "9"
        seen = true
      elsif !(c == "_" && seen && j + 1 < n && text[j + 1].to_s >= "0" && text[j + 1].to_s <= "9")
        break
      end
      j = j + 1
    end
    j
  end

  # `to_d` on what a String's or nil's position holds (a request param, a nullable column): nil is zero, as
  # bigdecimal/util's `NilClass#to_d`, and a shape with no `to_d` raises.
  # A value the analysis could not type takes the Numeric reopens' `to_d` too.
  def self.loose_to_d(value)
    return BigDecimal("0") if value.nil?
    return value if value.is_a?(BigDecimal)
    return BigDecimal(value) if value.is_a?(Integer)
    return BigDecimal(float_decimal_text(value)) if value.is_a?(Float)
    raise NoMethodError, "undefined method 'to_d' for a value that is neither a String nor a number" unless value.is_a?(String)
    BigDecimal(loose_decimal_text(value))
  end

  # Not `f.to_s` as it is: `Float#to_d` keeps the shortest digits but cuts them at 16 without rounding (bigdecimal's BIGDECIMAL_DOUBLE_FIGURES).
  def self.float_decimal_text(f)
    text = f.to_s
    exp_at = text.index("e")
    mantissa = exp_at.nil? ? text : text[0, exp_at].to_s
    exp = exp_at.nil? ? 0 : text[exp_at + 1, text.length].to_s.to_i
    negative = mantissa.start_with?("-")
    mantissa = mantissa[1, mantissa.length].to_s if negative
    dot = mantissa.index(".")
    int_part = dot.nil? ? mantissa : mantissa[0, dot].to_s
    frac_part = dot.nil? ? "" : mantissa[dot + 1, mantissa.length].to_s
    digits = int_part + frac_part
    lead = 0
    while lead < digits.length && digits[lead] == "0"
      lead = lead + 1
    end
    significant = digits[lead, digits.length].to_s
    return text if significant.length <= 16
    point = int_part.length - lead + exp
    (negative ? "-" : "") + "0." + significant[0, 16].to_s + "e" + point.to_s
  end

  def self.rails_zone_names
    ZONE_NAMES.keys
  end

  # `Time#formatted_offset`: Rails spells the offset "+09:00", "+00:00" for UTC.
  def self.formatted_offset(t)
    ActiveSupport.seconds_to_utc_offset(t.utc_offset)
  end

  def self.seconds_to_utc_offset(seconds)
    sign = seconds < 0 ? "-" : "+"
    abs = seconds.abs
    hours = abs / 3600
    minutes = (abs % 3600) / 60
    sign + (hours < 10 ? "0" : "") + hours.to_s + ":" + (minutes < 10 ? "0" : "") + minutes.to_s
  end

  class TimeZone
    MAPPING = ZONE_NAMES

    attr_reader :name

    def initialize(name, data)
      @name = name
      @data = data
    end

    # Not `[]`: a class-side index reads as an operator on the strict targets; `lower::time_calendar` spells `TimeZone[x]` this way.
    def self.lookup(name)
      return nil if name.nil? || name.to_s.empty?
      begin
        TimeZone.new(name.to_s, ActiveSupport.find_zone!(name.to_s))
      rescue ArgumentError
        nil
      end
    end

    # Rails' `zones_map` (`activesupport/lib/active_support/values/time_zone.rb`)
    # builds this by calling `self[name]` per mapped name and keeping only
    # the ones that resolve; `[]` itself rescues `TZInfo::InvalidTimezoneIdentifier`
    # and returns nil for the rest. `lookup` is our spelling of that `[]`.
    # A host missing a legacy zone file (no `tzdata-legacy`) then just has
    # fewer zones, not a raise.
    def self.all
      zones = []
      ActiveSupport.rails_zone_names.each do |zone_name|
        zone = lookup(zone_name)
        zones << zone unless zone.nil?
      end
      # Not `sort { |a, b| … }`: a block's parameters do not type on every target, and 152 zones sort cheaply in place.
      i = 1
      while i < zones.length
        current = zones[i]
        j = i - 1
        while j >= 0 && zones[j].compare(current) > 0
          zones[j + 1] = zones[j]
          j = j - 1
        end
        zones[j + 1] = current
        i = i + 1
      end
      zones
    end

    def compare(other)
      by_offset = utc_offset <=> other.utc_offset
      by_offset == 0 ? (name <=> other.name) : by_offset
    end

    def utc_offset
      @data.base_offset_at(Time.now.to_i)
    end

    def formatted_offset
      ActiveSupport.seconds_to_utc_offset(utc_offset)
    end

    def to_s
      "(GMT" + formatted_offset + ") " + @name
    end

    def now
      t = Time.now
      ActiveSupport.present_in_zone(t, @data)
    end

    # Rails' `TimeZone#at(secs)`: the epoch instant presented in this zone.
    def at(secs)
      ActiveSupport.present_in_zone(Time.at(secs), @data)
    end

    # Rails' `TimeZone#iso8601(str)`: an ISO 8601 date and time read in
    # THIS zone (auction-rails' `Time.find_zone("UTC").iso8601(local)`),
    # or at the offset the string gives; a date alone is its midnight.
    # Anything else raises ArgumentError, as `Date._iso8601` finding no
    # parts makes Rails do, which a caller's `rescue ArgumentError` reads.
    def iso8601(str)
      text = str.to_s
      # An ordinal date (`2024-060`, Rails' `Date.ordinal` branch) is
      # the calendar date it names, written out before the parse below.
      ordinal = /\A(\d{4})-(\d{3})(?=T|Z|[-+]|\z)/.match(text)
      unless ordinal.nil?
        year = ordinal[1].to_i
        yday = ordinal[2].to_i
        leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
        raise ArgumentError, "invalid date" if yday < 1 || yday > (leap ? 366 : 365)
        day = Time.utc(year, 1, 1) + (yday - 1) * 86400
        text = format("%04d-%02d-%02d", day.year, day.month, day.day) + text[8, text.length].to_s
      end
      m = /\A(\d{4})-(\d\d)-(\d\d)(?:T(\d\d):(\d\d)(?::(\d\d)(?:\.(\d{1,9}))?)?)?(Z|[-+]\d\d:?\d\d)?\z/.match(text)
      raise ArgumentError, "invalid date" if m.nil?
      y = m[1].to_i
      mo = m[2].to_i
      d = m[3].to_i
      h = m[4].nil? ? 0 : m[4].to_i
      mi = m[5].nil? ? 0 : m[5].to_i
      sec = m[6].nil? ? 0 : m[6].to_i
      nsec = m[7].nil? ? 0 : (m[7].to_s + "000000000")[0, 9].to_i
      raise ArgumentError, "argument out of range" if mo < 1 || mo > 12 || d < 1 || d > 31 || h > 24 || mi > 59 || sec > 60
      zone = m[8].to_s
      epoch = 0
      if zone.empty?
        guess = Time.utc(y, mo, d, h, mi, sec).to_i
        epoch = guess - @data.offset_at(guess - @data.offset_at(guess))
        if epoch + @data.offset_at(epoch) != guess
          # A local time a DST gap skips (02:30 on a spring-forward night)
          # moves forward an hour at a time until it exists, as Rails'
          # TimeWithZone retries: 03:30, and past a longer gap too.
          later = guess
          tries = 0
          while epoch + @data.offset_at(epoch) != later && tries < 24
            later += 3600
            epoch = later - @data.offset_at(later - @data.offset_at(later))
            tries += 1
          end
        else
          # A local time a fall-back night repeats reads in the DAYLIGHT
          # period, Rails' default: the earlier instant, if it is one too.
          [3600, 1800].each do |step|
            earlier = epoch - step
            if earlier + @data.offset_at(earlier) == guess
              epoch = earlier
              break
            end
          end
        end
      else
        epoch = Time.utc(y, mo, d, h, mi, sec).to_i
        if zone != "Z"
          digits = zone.delete(":")
          offset = digits[1, 2].to_i * 3600 + digits[3, 2].to_i * 60
          epoch = digits[0] == "-" ? epoch + offset : epoch - offset
        end
      end
      ActiveSupport.present_in_zone(Time.at(epoch, nsec, :nsec), @data)
    end

    # Rails' `TimeZone#tzinfo` is the zone's TZInfo::Timezone; this
    # models only its IANA identifier (`TimeZoneInfo`).
    def tzinfo
      TimeZoneInfo.new(ZONE_NAMES[@name] || @name)
    end
  end

  # The part of a TZInfo::Timezone the runtime answers: `name` and
  # `identifier`, both the IANA identifier ("Asia/Tokyo" for Rails'
  # "Tokyo"). TZInfo's `to_s` ("Asia - Tokyo") and the period and offset
  # methods are not modeled.
  class TimeZoneInfo
    attr_reader :name

    def initialize(name)
      @name = name
    end

    def identifier
      @name
    end
  end

  # `Time.zone.tzinfo`: the configured zone's identifier. The default
  # zone is named as configured ("UTC") or by its IANA identifier, which
  # ZONE_NAMES passes through.
  def self.current_tzinfo
    zone = current_zone
    name = zone.nil? ? "UTC" : zone.name
    TimeZoneInfo.new(ZONE_NAMES[name] || name)
  end
end
