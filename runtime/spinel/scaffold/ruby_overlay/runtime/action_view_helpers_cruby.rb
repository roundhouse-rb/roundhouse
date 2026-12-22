# frozen_string_literal: true
# CRuby-only spellings of five shared ViewHelpers hot paths.
#
# The shared bodies are written in the one shape every target emitter
# lowers (see the comments on `boolean_attr?` and `needs_url_escape?`
# in action_view/view_helpers.rb): `||` chains of `==` / `include?`, and
# `out = out + ...` concatenation. Under CRuby those are 45 comparisons
# per attribute, 32 scans per URL value, and a new String per attribute
# appended; every sidebar room link goes through them all. Same output.
module ActionView
  module ViewHelpers
    # Rails' BOOLEAN_ATTRIBUTES — the shared `boolean_attr?` chain, as a set.
    BOOLEAN_ATTRIBUTE_SET = %w[
      allowfullscreen allowpaymentrequest async autofocus autoplay checked
      compact controls declare default defaultchecked defaultmuted
      defaultselected defer disabled enabled formnovalidate hidden
      indeterminate inert ismap itemscope loop multiple muted nohref
      nomodule noresize noshade novalidate nowrap open pauseonexit
      playsinline pubdate readonly required reversed scoped seamless
      selected sortable truespeed typemustmatch visible
    ].to_h { |name| [name, true] }.freeze

    def self.boolean_attr?(name)
      BOOLEAN_ATTRIBUTE_SET.key?(name)
    end

    # One scan with the pattern the gsub that follows uses.
    def self.needs_url_escape?(s)
      s.match?(URL_ESCAPE_PATTERN)
    end

    # The shared `xml_name_escape`'s rule, with anchored regexps the
    # shared body cannot use (its patterns are the shared constants): a
    # valid name answers after one `match?` and no new String.
    XML_NAME_SAFE = /\A[@:A-Z_a-z][@:A-Z_a-z.0-9-]*\z/
    XML_NAME_BLANK = /\A[\t\n\x0b\f\r ]*\z/

    def self.xml_name_escape(name)
      return name if name.match?(XML_NAME_SAFE)
      return "" if name.match?(XML_NAME_BLANK)
      name[0].gsub(XML_NAME_INVALID_START, "_") + name[1..].gsub(XML_NAME_INVALID_CHAR, "_")
    end

    # The shared `escape_segment`'s bytes: the unreserved ones, the
    # sub-delims, `:` and `@` as they are, every other byte as `%XX`.
    # A segment with nothing to escape (an id, a signed id) is one copy;
    # the rest is one `gsub` over the bytes, where the shared body adds two
    # new Strings per byte.
    SEGMENT_PLAIN = /\A[0-9A-Za-z\-._~!$&'()*+,;=:@]*\z/
    SEGMENT_ESCAPED_BYTE = /[^0-9A-Za-z\-._~!$&'()*+,;=:@]/n
    SEGMENT_PERCENT = (0..255).map { |b| format("%%%02X", b).freeze }.freeze

    def self.escape_segment(s)
      return "" if s.empty?
      # A plain String copy, as the shared body answers, even for a subclass in (an html_safe buffer stays unsafe).
      return String.new(s).force_encoding(Encoding::UTF_8) if s.ascii_only? && s.match?(SEGMENT_PLAIN)
      s.b.gsub(SEGMENT_ESCAPED_BYTE) { |byte| SEGMENT_PERCENT[byte.ord] }.force_encoding(Encoding::UTF_8)
    end

    # An attribute's escaped name depends on its key alone, and an app writes
    # the same few names on every row: each is kept, per key, in a frozen Hash
    # that a miss replaces whole (a lost race only recomputes), up to
    # ATTRIBUTE_NAMES_CAP keys. Only Symbols and UTF-8 or ASCII Strings are
    # kept; a String key is copied frozen, so a caller changing its own
    # String afterwards meets a miss, not the old name. Only such a key is
    # looked up: a String subclass equal to a kept key is a Hash hit by
    # content, and its own `to_s` names it.
    ATTRIBUTE_NAMES_CAP = 512

    def self.attribute_name_key?(k)
      k.instance_of?(Symbol) || (k.instance_of?(String) && (k.encoding == Encoding::UTF_8 || k.ascii_only?))
    end

    def self.attribute_name(k)
      kept = attribute_name_key?(k)
      names = @rh_attribute_names
      if kept
        name = names && names[k]
        return name unless name.nil?
      end
      name = xml_name_escape(k.to_s)
      if kept && (names.nil? || names.size < ATTRIBUTE_NAMES_CAP)
        name = name.frozen? ? name : name.dup.freeze
        @rh_attribute_names = (names || {}).merge((k.is_a?(String) ? k.dup.freeze : k) => name).freeze
      end
      name
    end

    # A nested `data:` / `aria:` name, kept the same way per outer and inner key.
    def self.nested_attribute_name(k, inner_k)
      kept = attribute_name_key?(k) && attribute_name_key?(inner_k)
      names = @rh_nested_attribute_names
      if kept
        inner = names && names[k]
        name = inner && inner[inner_k]
        return name unless name.nil?
      end
      name = xml_name_escape(k.to_s + "-" + inner_k.to_s.tr("_", "-"))
      if kept &&
         (names.nil? || names.size < ATTRIBUTE_NAMES_CAP) && (inner.nil? || inner.size < ATTRIBUTE_NAMES_CAP)
        name = name.frozen? ? name : name.dup.freeze
        kept_inner = (inner || {}).merge((inner_k.is_a?(String) ? inner_k.dup.freeze : inner_k) => name).freeze
        @rh_nested_attribute_names = (names || {}).merge((k.is_a?(String) ? k.dup.freeze : k) => kept_inner).freeze
      end
      name
    end

    def self.render_attrs(attrs)
      return "" if attrs.empty?
      out = +""
      attrs.each do |k, v|
        next if v.nil?
        name = attribute_name(k)
        # A blank name is no attribute, as in the shared body.
        next if name.empty?
        if v.is_a?(Hash) && name == "class"
          out << " class=\"" << attr_escape(v.filter_map { |ck, cv| ck.to_s if cv && !ck.to_s.empty? }.join(" ")) << "\""
        elsif v.is_a?(Hash)
          v.each do |inner_k, inner_v|
            next if inner_v.nil?
            inner_name = nested_attribute_name(k, inner_k)
            next if inner_name.empty?
            out << " " << inner_name << "=\"" << attr_escape(inner_v.to_s) << "\""
          end
        elsif boolean_attr?(name)
          out << " " << name << "=\"" << name << "\"" unless v == false
        else
          out << " " << name << "=\"" << attr_escape(attr_value_text(name, v)) << "\""
        end
      end
      out
    end

    # Rails' `tag_options` for a single dynamic attribute: expand nested Hash
    # values (`data: { fact: "save" }`, `aria: { label: "x" }`, `class: { a: true }`)
    # through `render_attrs`, honor boolean attributes (`disabled: true/false`),
    # and coerce array/token values with `attr_value_text`.
    def self.tag_attr(key, value)
      return "" if value.nil?
      return render_attrs({ key => value }) if value.is_a?(Hash)
      name = attribute_name(key)
      return "" if name.empty?
      if boolean_attr?(name)
        value == false ? "" : " #{name}=\"#{name}\""
      else
        " #{name}=\"#{html_escape(attr_value_text(name, value))}\""
      end
    end

    # Rails' `text_area_tag`: omit default `:name`/`:id` when `opts` supplies
    # an explicit override so rendered `<textarea>` elements never carry
    # duplicate `id=` or `name=` attributes.
    def self.text_area_tag(name, content = nil, opts = {})
      name_s = name.to_s
      head = {}
      unless opts.is_a?(Hash) && (opts.key?(:name) || opts.key?("name"))
        head[:name] = name_s
      end
      unless opts.is_a?(Hash) && (opts.key?(:id) || opts.key?("id"))
        head[:id] = sanitize_to_id(name_s)
      end
      "<textarea#{render_attrs(head)}#{render_attrs(opts)}>\n#{html_escape(content.to_s)}</textarea>"
    end

    # Rails' `ActionView::Helpers::TextHelper#highlight`: highlight matching
    # phrases inside `text` (sanitized by default unless `sanitize: false`).
    def self.highlight(text, phrases, options = {}, &block)
      raw_text = text.to_s
      do_sanitize = options.is_a?(Hash) && options.key?(:sanitize) ? options[:sanitize] : true
      highlighter = (options.is_a?(Hash) && options[:highlighter]) || '<mark>\1</mark>'
      source = do_sanitize ? sanitize(raw_text).to_s : raw_text
      list = Array(phrases).compact.reject { |p| p.respond_to?(:empty?) && p.empty? }
      return SafeString.new(source) if source.empty? || list.empty?
      union = Regexp.union(list.map { |p| p.is_a?(Regexp) ? p : /#{Regexp.escape(p.to_s)}/i })
      re = /(#{union})/
      # Walk HTML tags vs text segments so plain `>` in text is never mistaken
      # for a tag boundary while markup tags remain untouched.
      highlighted = source.gsub(/(<[^>]*>)|([^<]+)/) do |seg|
        if Regexp.last_match(1)
          seg
        elsif block
          seg.gsub(re) { |match| block.call(match).to_s }
        else
          seg.gsub(re, highlighter.to_s)
        end
      end
      SafeString.new(highlighted)
    end

    def self.form_input_tag(ty, name, id, value_attr, opts)
      out = {}
      if opts.is_a?(Hash)
        opts.each do |k, v|
          out[k.to_s] = v
        end
      end
      if out.key?("type") && (out["type"].nil? || out["type"] == false)
        out.delete("type")
      end
      maxlength = out["maxlength"]
      size_attr = (!out.key?("size") && !maxlength.nil? && !maxlength.to_s.empty?) ? %( size="#{html_escape(maxlength.to_s)}") : ""
      type_attr = out.key?("type") ? "" : %( type="#{html_escape(ty)}")
      val_part = out.key?("value") ? "" : value_attr
      name_attr = (out.key?("name") || name.empty?) ? "" : %( name="#{html_escape(name)}")
      id_attr = (out.key?("id") || id.empty?) ? "" : %( id="#{html_escape(id)}")
      "<input#{render_attrs(out)}#{size_attr}#{type_attr}#{val_part}#{name_attr}#{id_attr} />"
    end

    def self.form_text_area_tag(name, id, escaped_body, opts)
      out = {}
      if opts.is_a?(Hash)
        opts.each do |k, v|
          out[k.to_s] = v
        end
      end
      body = if out.key?("value")
        raw_val = out.delete("value")
        raw_val.nil? ? "" : html_escape(raw_val.to_s)
      else
        escaped_body
      end
      if out.key?("size")
        size = out.delete("size")
        unless size.nil?
          parts = size.to_s.split("x", 2)
          out["cols"] = parts[0] unless out.key?("cols")
          out["rows"] = parts[1] if parts.length > 1 && !out.key?("rows")
        end
      end
      name_attr = (out.key?("name") || name.empty?) ? "" : %( name="#{html_escape(name)}")
      id_attr = (out.key?("id") || id.empty?) ? "" : %( id="#{html_escape(id)}")
      "<textarea#{render_attrs(out)}#{name_attr}#{id_attr}>\n#{body}</textarea>"
    end

    # Block-form `link_to(url, html_options = {}) { ... }` parity on CRuby:
    # when a block is passed, the first argument is the href and the second
    # is the html_options hash; the block's result becomes the link body.
    class << self
      alias_method :_rh_shared_link_to, :link_to
    end

    def self.link_to(text_or_href = nil, href_or_opts = nil, opts = EMPTY_HTML_OPTS, &block)
      if block_given?
        href = url_for(text_or_href).to_s
        given = href_or_opts.is_a?(Hash) ? href_or_opts : EMPTY_HTML_OPTS
        attrs = render_attrs(given)
        attrs = "#{attrs} href=\"#{attr_escape(href)}\"" unless given.key?(:href) || given.key?("href")
        body = yield.to_s
        "<a#{attrs}>#{html_escape(body)}</a>".html_safe
      else
        _rh_shared_link_to(text_or_href, href_or_opts, opts)
      end
    end
  end
end

module ActiveSupport
  if respond_to?(:present_in_zone)
    class << self
      alias_method :_rh_shared_present_in_zone, :present_in_zone

      def present_in_zone(t, zone)
        out = _rh_shared_present_in_zone(t, zone)
        out.instance_variable_set(:@__rh_time_zone_name, zone.name) unless out.frozen?
        out
      end
    end
  end

  if const_defined?(:TimeZone)
    module TimeZoneLocalNameTag
      def local(*args)
        out = super
        out.instance_variable_set(:@__rh_time_zone_name, @name) if out.is_a?(Time) && !out.frozen? && @name
        out
      end
    end

    class TimeZone
      # Rails' `ActiveSupport::TimeZone#local(year, month = 1, day = 1, hour = 0, min = 0, sec = 0, usec = 0)`:
      # resolves a civil wall-clock tuple in this zone and tags the resulting
      # `Time` with `@__rh_time_zone_name` so `t.time_zone` round-trips.
      def local(year, month = 1, day = 1, hour = 0, min = 0, sec = 0, usec = 0)
        whole_sec = sec.to_i
        nsec = (((sec - whole_sec) * 1_000_000_000) + (usec.to_f * 1_000)).round
        out = ActiveSupport.use_zone(@name) do
          ActiveSupport.local_time(year, month, day, hour, min, whole_sec, nsec)
        end
        out.instance_variable_set(:@__rh_time_zone_name, @name) unless out.frozen?
        out
      end unless method_defined?(:local)
    end

    TimeZone.prepend(TimeZoneLocalNameTag)
  end

  if const_defined?(:Inflector) && Inflector.respond_to?(:transliterate)
    module Inflector
      class << self
        alias_method :_rh_shared_transliterate, :transliterate

        # Normalize NFD combining marks (e.g. "c\u0327") to NFC ("ç") before
        # ASCII transliteration so decomposed diacritics map cleanly instead of
        # leaving "?" placeholders.
        def transliterate(string, replacement = "?")
          normalized = string.to_s
          normalized = normalized.unicode_normalize(:nfc) if normalized.encoding == Encoding::UTF_8 && normalized.valid_encoding?
          _rh_shared_transliterate(normalized, replacement)
        end
      end
    end
  end
end

module I18n
  def self.localize(object, format: :default, locale: nil)
    ActionView::ViewHelpers.localize(object, format: format, locale: locale)
  end unless respond_to?(:localize)

  def self.l(object, format: :default, locale: nil)
    ActionView::ViewHelpers.localize(object, format: format, locale: locale)
  end unless respond_to?(:l)
end
