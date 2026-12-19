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
          out << " class=\"" << html_escape(v.filter_map { |ck, cv| ck.to_s if cv && !ck.to_s.empty? }.join(" ")) << "\""
        elsif v.is_a?(Hash)
          v.each do |inner_k, inner_v|
            next if inner_v.nil?
            inner_name = nested_attribute_name(k, inner_k)
            next if inner_name.empty?
            out << " " << inner_name << "=\"" << html_escape(inner_v.to_s) << "\""
          end
        elsif boolean_attr?(name)
          out << " " << name << "=\"" << name << "\"" unless v == false
        else
          out << " " << name << "=\"" << html_escape(attr_value_text(name, v)) << "\""
        end
      end
      out
    end
  end

  # Dynamic helper fallback for `Views::*` modules on CRuby when a template
  # calls `send(helper_name, ...)` (e.g. `send(:check_box_tag, ...)` or
  # `send(:radio_button_tag, ...)`). Static calls never enter `method_missing`.
  module ViewDynamicDispatch
    def method_missing(name, *args, **kwargs, &block)
      if ActionView::ViewHelpers.respond_to?(name)
        return ActionView::ViewHelpers.public_send(name, *args, **kwargs, &block)
      end
      if defined?(ActionController::Base) && ActionController::Base.respond_to?(:helpers)
        proxy = ActionController::Base.helpers
        return proxy.public_send(name, *args, **kwargs, &block) if proxy.respond_to?(name)
      end
      super
    end

    def respond_to_missing?(name, include_private = false)
      ActionView::ViewHelpers.respond_to?(name) ||
        (defined?(ActionController::Base) && ActionController::Base.respond_to?(:helpers) && ActionController::Base.helpers.respond_to?(name)) ||
        super
    end

    def self.install_on(mod)
      return unless mod.is_a?(Module)
      mod.constants(false).each do |const_name|
        child = mod.const_get(const_name, false)
        next unless child.is_a?(Module) && !child.is_a?(Class)
        child.extend(self) unless child.is_a?(self)
        install_on(child)
      end
    end
  end
end

# Rails' `ApplicationController.helpers` / `ActionController::Base.helpers`
# class-level proxy: exposes registered `app/helpers/*` module functions,
# `ActionView::ViewHelpers`, and `RouteHelpers` for callers that hold a
# reference (`helpers = ApplicationController.helpers; helpers.foo(...)`).
module ActionController
  class HelperProxy
    def initialize(modules)
      @modules = modules
    end

    def method_missing(name, *args, **kwargs, &block)
      @modules.each do |mod|
        return mod.public_send(name, *args, **kwargs, &block) if mod.respond_to?(name)
      end
      if ActionView::ViewHelpers.respond_to?(name)
        return ActionView::ViewHelpers.public_send(name, *args, **kwargs, &block)
      end
      if defined?(RouteHelpers) && RouteHelpers.respond_to?(name)
        return RouteHelpers.public_send(name, *args, **kwargs, &block)
      end
      super
    end

    def respond_to_missing?(name, include_private = false)
      @modules.any? { |mod| mod.respond_to?(name) } ||
        ActionView::ViewHelpers.respond_to?(name) ||
        (defined?(RouteHelpers) && RouteHelpers.respond_to?(name)) ||
        super
    end
  end

  class Base
    def self.rh_helper_modules
      @rh_helper_modules ||= []
    end

    def self.register_helpers(*mods)
      list = ActionController::Base.rh_helper_modules
      mods.each { |m| list << m if m && !list.include?(m) }
      ActionController::Base.instance_variable_set(:@rh_helpers_proxy, nil)
    end

    def self.helpers
      proxy = ActionController::Base.instance_variable_get(:@rh_helpers_proxy)
      if proxy.nil?
        proxy = HelperProxy.new(ActionController::Base.rh_helper_modules)
        ActionController::Base.instance_variable_set(:@rh_helpers_proxy, proxy)
      end
      proxy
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
