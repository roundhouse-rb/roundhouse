# frozen_string_literal: true

require "bigdecimal"
require "cgi/escape"
require "singleton"

module ActiveSupport
  # A Rational or BigDecimal compared as itself, where the shared function answers the nearest Float, and a Complex, as
  # Rails does. A Float, or one a text is read as, by its 15 digits, but for a column's scale by that alone.
  module ExactNumericality
    def numericality_number(raw, value, digits = Float::DIG)
      given = raw.nil? || raw == false ? value : raw
      return given if given.is_a?(Rational) || given.is_a?(Complex) || given.is_a?(BigDecimal) && given.finite?
      number = super(raw, value)
      # Greater or less than nothing, where the check asks the reverse.
      return nil if number.is_a?(Float) && number.nan?
      digits && number.is_a?(Float) && number.finite? ? BigDecimal(number, digits) : number
    end

    def numericality_at_scale(raw, value, scale)
      number = numericality_number(raw, value, nil)
      number.is_a?(BigDecimal) || number.is_a?(Float) && number.finite? ? number.round(scale) : number
    end
  end
  singleton_class.prepend(ExactNumericality)
end

# For a receiver the analysis did not type: the lowering hands a typed one to the same functions.
module ActiveSupport
  module CoreExtFallbacks
    # Not defined over a method the class has: Ruby's own, or ActiveSupport's where a framework test loads it.
    # An Array's `including` is its own even where Enumerable has just been given one, so the class alone is asked there.
    def self.define(owner, over_ancestors: false, &body)
      wanted = Module.new(&body)
      wanted.instance_methods(false).each do |name|
        owner.define_method(name, wanted.instance_method(name)) unless owner.method_defined?(name, !over_ancestors)
      end
    end

    define(Object) do
      def presence_in(another_object) = in?(another_object) ? self : nil
      def instance_values = instance_variables.to_h { |ivar| [ivar[1..], instance_variable_get(ivar)] }
      def instance_variable_names = instance_variables.map(&:name)
      def acts_like?(duck) = respond_to?(:"acts_like_#{duck}?")
      def duplicable? = true

      def with(**attributes)
        old_values = {}
        begin
          attributes.each do |key, value|
            old_values[key] = public_send(key)
            public_send("#{key}=", value)
          end
          yield self
        ensure
          old_values.each { |key, old_value| public_send("#{key}=", old_value) }
        end
      end
    end

    define(Enumerable) do
      def index_by(&block) = block ? ActiveSupport.index_by(self, &block) : to_enum(:index_by) { size if respond_to?(:size) }
      def minimum(key) = map(&key).min
      def maximum(key) = map(&key).max
      def pluck(*keys) = keys.many? ? map { |element| keys.map { |key| element[key] } } : map { |element| element[keys.first] }
      def pick(*keys) = none? ? nil : (keys.many? ? keys.map { |key| first[key] } : first[keys.first])
      def without(*elements) = excluding(*elements)

      def excluding(*elements)
        excluded = elements.flatten(1)
        reject { |element| excluded.include?(element) }
      end

      # Not `first(2)` alone: an each that yields several values keeps them all.
      def sole
        result, found = nil
        each_entry do |element|
          raise ::Enumerable::SoleItemExpectedError, "multiple items found" if found
          result, found = element, true
        end
        found ? result : raise(::Enumerable::SoleItemExpectedError, "no item found")
      end
      def including(*elements) = to_a.including(*elements)

      def in_order_of(key, series, filter: true)
        ActiveSupport.in_order_of(self, series, filter) { |element| element.public_send(key) }
      end
    end

    define(Array, over_ancestors: true) do
      def from(position) = ActiveSupport.array_from(self, position)
      def to(position) = ActiveSupport.array_to(self, position)
      def forty_two = self[41]
      def third_to_last = self[-3]
      def second_to_last = self[-2]
      def compact_blank! = delete_if(&:blank?)
      def including(*elements) = self + elements.flatten(1)
      def in_groups(number, fill_with = nil, &block) = ActiveSupport.in_groups(self, number, fill_with, &block)
      def in_groups_of(number, fill_with = nil, &block) = ActiveSupport.in_groups_of(self, number, fill_with, &block)
      def split(value = nil, &block) = block ? ActiveSupport.array_split_by(self, &block) : ActiveSupport.array_split(self, value)
      def extract!(&block) = block ? ActiveSupport.array_extract!(self, &block) : to_enum(:extract!) { size }

      def to_query(key)
        prefix = "#{key}[]"
        empty? ? nil.to_query(prefix) : collect { |value| value.to_query(prefix) }.join("&")
      end
    end

    define(Hash) do
      def symbolize_keys! = transform_keys! { |key| key.respond_to?(:to_sym) ? key.to_sym : key }
      def stringify_keys! = transform_keys!(&:to_s)
      def to_options = symbolize_keys
      def to_options! = symbolize_keys!
      def without(*keys) = except(*keys)
      def slice!(*keys) = ActiveSupport.hash_slice!(self, keys)
      def extract!(*keys) = keys.each_with_object(self.class.new) { |key, taken| taken[key] = delete(key) if has_key?(key) }
      def compact_blank! = delete_if { |_key, value| value.blank? }
      def assert_valid_keys(*keys) = ActiveSupport.assert_valid_keys(self, keys)
      def deep_transform_keys(&block) = ActiveSupport.deep_transform_keys(self, &block)
      def deep_transform_keys!(&block) = ActiveSupport.deep_transform_keys!(self, &block)
      def deep_transform_values(&block) = ActiveSupport.deep_transform_values(self, &block)
      def deep_transform_values!(&block) = ActiveSupport.deep_transform_values!(self, &block)
      def deep_stringify_keys = deep_transform_keys(&:to_s)
      def deep_stringify_keys! = deep_transform_keys!(&:to_s)
      def deep_symbolize_keys = deep_transform_keys { |key| key.respond_to?(:to_sym) ? key.to_sym : key }
      def deep_symbolize_keys! = deep_transform_keys! { |key| key.respond_to?(:to_sym) ? key.to_sym : key }
    end

    define(Integer) do
      def multiple_of?(number) = ActiveSupport.multiple_of?(self, number)
      def ordinal = ActiveSupport.ordinal(self)
      def ordinalize = ActiveSupport::Inflector.ordinalize(self)
    end

    define(Range) do
      def overlaps?(other) = overlap?(other)
    end

    define(String) do
      def to_date
        # Not at the top: an app that reads no date would load it for nothing.
        require "date"
        ::Date.parse(self, false) unless blank?
      end

      def acts_like_string? = true
      def at(position) = self[position]
      def indent(amount, indent_string = nil, indent_empty_lines = false) = ActiveSupport.indent(self, amount, indent_string, indent_empty_lines)
      def strip_heredoc = ActiveSupport.strip_heredoc(self)
    end
  end
end

module Enumerable
  class SoleItemExpectedError < StandardError; end unless const_defined?(:SoleItemExpectedError)
end

class ActiveSupport::HashWithIndifferentAccess
  # Its keys go back to Strings, so Rails takes these away from it.
  undef_method :symbolize_keys!, :deep_symbolize_keys!
  def to_options! = self
end

class Time
  def acts_like_time? = true
end

class Date
  def acts_like_date? = true
end

class DateTime
  def acts_like_time? = true
end

module Singleton
  def duplicable? = false
end

# Rails gives these their own: the generic `to_param` is `to_s`.
class NilClass
  def to_param = self
  def to_query(key) = CGI.escape(key.to_param)
end

class TrueClass
  def to_param = self
end

class FalseClass
  def to_param = self
end

class Array
  def to_param = collect(&:to_param).join("/")
end

class Object
  def to_query(key) = "#{CGI.escape(key.to_param)}=#{CGI.escape(to_param.to_s)}"
end

class Hash
  # Not the shared serializer: it writes a record as its `to_s`, where Rails writes `to_param`.
  remove_method :to_query
  def to_query(namespace = nil)
    query = filter_map do |key, value|
      next if (value.is_a?(Hash) || value.is_a?(Array)) && value.empty?
      value.to_query(namespace ? "#{namespace}[#{key}]" : key)
    end
    query.sort! unless namespace.to_s.include?("[]")
    query.join("&")
  end
  alias to_param to_query
end

class Array
  def deep_dup = map(&:deep_dup)
end

class Hash
  def deep_dup
    hash = dup
    each_pair do |key, value|
      if key.is_a?(String) || key.is_a?(Symbol)
        hash[key] = value.deep_dup
      else
        hash.delete(key)
        hash[key.deep_dup] = value.deep_dup
      end
    end
    hash
  end
end

class Module
  # Not a copy of a named one: `is_a?` and `==` against the original would then fail.
  def deep_dup = name.nil? ? super : self
end

[NilClass, TrueClass, FalseClass, Integer, Float, Symbol].each { |owner| owner.undef_method(:with) if owner.method_defined?(:with) }

module ActiveSupport
  # Not the shared one, which the strict targets compile: it loses a Hash's class and default, and copies a named class.
  singleton_class.send(:remove_method, :deep_dup)
  def self.deep_dup(value) = value.deep_dup

  # Fast-path non-empty ASCII-compatible Strings whose first byte is printable
  # ASCII (33..126), bypassing the regexp engine on the common non-blank case.
  singleton_class.send(:remove_method, :blank?) if respond_to?(:blank?)
  def self.blank?(value)
    case value
    when NilClass, FalseClass then true
    when TrueClass, Numeric, Time then false
    when String
      return true if value.empty?
      enc = value.encoding
      if enc == Encoding::UTF_8 || enc == Encoding::US_ASCII || enc == Encoding::ASCII_8BIT
        b = value.getbyte(0)
        return false if b >= 33 && b <= 126 && value.valid_encoding?
      end
      begin
        /\A[[:space:]]*\z/.match?(value)
      rescue Encoding::CompatibilityError
        Regexp.new("\\A[[:space:]]*\\z".encode(enc), Regexp::FIXEDENCODING).match?(value)
      end
    else
      # A record answers for itself, as it does in the shared predicate
      # this one replaces: `ActiveRecord::Core` declares `blank?` and
      # `present?`, so in Rails a record never reaches `Object#blank?`
      # and its `empty?` is never asked, whatever it would say.
      if defined?(::ActiveRecord::Base) && value.is_a?(::ActiveRecord::Base)
        false
      else
        value.respond_to?(:empty?) ? !!value.empty? : false
      end
    end
  end

  # Delegate lowered `ActiveSupport.squish` / `squish!` to the CRuby pure-C
  # `String#squish` / `squish!` fast path instead of the shared runtime's
  # per-character `text.chars` + regex loop.
  singleton_class.send(:remove_method, :squish) if respond_to?(:squish)
  def self.squish(text)
    text.squish
  end

  singleton_class.send(:remove_method, :squish!) if respond_to?(:squish!)
  def self.squish!(text)
    text.squish!
  end

  # Lock-free RCU cache for `ActiveSupport.find_zone!` when `ENV["TZDIR"]` is
  # unset (production default). Avoids repeated `File.file?` + `2x File.binread`
  # + TZif binary parsing on every zone lookup while honoring custom `TZDIR`
  # overrides in tests without staleness.
  ZONE_CACHE_CAP = 128

  if respond_to?(:find_zone!)
    class << self
      alias_method :_rh_shared_find_zone!, :find_zone! unless method_defined?(:_rh_shared_find_zone!)

      def find_zone!(zone)
        if ENV["TZDIR"].nil?
          raw = zone.to_s
          cache = @_rh_zone_cache
          if cache
            hit = cache[raw]
            return hit unless hit.nil?
          end
          resolved = _rh_shared_find_zone!(raw)
          next_cache = (cache && cache.size < ZONE_CACHE_CAP) ? cache.dup : {}
          next_cache[-raw] = resolved
          @_rh_zone_cache = next_cache.freeze
          return resolved
        end
        _rh_shared_find_zone!(zone)
      end
    end
  end
end

class LoadError
  def is_missing?(location) = location.delete_suffix(".rb") == path.to_s.delete_suffix(".rb")
end

class Pathname
  def blank? = to_s.empty?
end

class Module
  RH_THREAD_MATTR_NIL = Object.new.freeze unless const_defined?(:RH_THREAD_MATTR_NIL, false)

  unless method_defined?(:thread_mattr_reader)
    def thread_mattr_reader(*syms, instance_reader: true, instance_accessor: true, default: nil)
      expose_instance = instance_reader && instance_accessor
      frozen_default = default.frozen? ? default : default.freeze
      owner = self
      is_cls = owner.is_a?(Class)
      syms.each do |sym|
        define_singleton_method(sym) do
          holder = is_cls ? self : owner
          key = :"__rh_thread_mattr_#{holder.object_id}_#{sym}"
          val = Thread.current.thread_variable_get(key)
          if val.nil?
            frozen_default
          elsif val.equal?(Module::RH_THREAD_MATTR_NIL)
            nil
          else
            val
          end
        end
        if expose_instance
          if is_cls
            define_method(sym) { self.class.public_send(sym) }
          else
            define_method(sym) { owner.public_send(sym) }
          end
        end
      end
    end
  end

  unless method_defined?(:thread_mattr_writer)
    def thread_mattr_writer(*syms, instance_writer: true, instance_accessor: true)
      expose_instance = instance_writer && instance_accessor
      owner = self
      is_cls = owner.is_a?(Class)
      syms.each do |sym|
        define_singleton_method(:"#{sym}=") do |v|
          holder = is_cls ? self : owner
          key = :"__rh_thread_mattr_#{holder.object_id}_#{sym}"
          Thread.current.thread_variable_set(key, v.nil? ? Module::RH_THREAD_MATTR_NIL : v)
          v
        end
        if expose_instance
          if is_cls
            define_method(:"#{sym}=") { |v| self.class.public_send(:"#{sym}=", v) }
          else
            define_method(:"#{sym}=") { |v| owner.public_send(:"#{sym}=", v) }
          end
        end
      end
    end
  end

  unless method_defined?(:thread_mattr_accessor)
    def thread_mattr_accessor(*syms, instance_reader: true, instance_writer: true, instance_accessor: true, default: nil)
      thread_mattr_reader(*syms, instance_reader: instance_reader, instance_accessor: instance_accessor, default: default)
      thread_mattr_writer(*syms, instance_writer: instance_writer, instance_accessor: instance_accessor)
    end
  end

  alias_method :thread_cattr_reader, :thread_mattr_reader unless method_defined?(:thread_cattr_reader)
  alias_method :thread_cattr_writer, :thread_mattr_writer unless method_defined?(:thread_cattr_writer)
  alias_method :thread_cattr_accessor, :thread_mattr_accessor unless method_defined?(:thread_cattr_accessor)

  unless method_defined?(:mattr_reader)
    def mattr_reader(*syms, instance_reader: true, instance_accessor: true, default: nil, &default_block)
      expose_instance = instance_reader && instance_accessor
      owner = self
      syms.each do |sym|
        cvar = :"@@#{sym}"
        if default_block
          class_variable_set(cvar, default_block.call)
        elsif !default.nil?
          class_variable_set(cvar, default)
        elsif !class_variable_defined?(cvar)
          class_variable_set(cvar, nil)
        end
        define_singleton_method(sym) { class_variable_get(cvar) }
        define_method(sym) { owner.public_send(sym) } if expose_instance
      end
    end
  end

  unless method_defined?(:mattr_writer)
    def mattr_writer(*syms, instance_writer: true, instance_accessor: true, default: nil, &default_block)
      expose_instance = instance_writer && instance_accessor
      owner = self
      syms.each do |sym|
        cvar = :"@@#{sym}"
        if default_block
          class_variable_set(cvar, default_block.call)
        elsif !default.nil?
          class_variable_set(cvar, default)
        end
        define_singleton_method(:"#{sym}=") { |v| class_variable_set(cvar, v) }
        define_method(:"#{sym}=") { |v| owner.public_send(:"#{sym}=", v) } if expose_instance
      end
    end
  end

  unless method_defined?(:mattr_accessor)
    def mattr_accessor(*syms, instance_reader: true, instance_writer: true, instance_accessor: true, default: nil, &default_block)
      mattr_reader(*syms, instance_reader: instance_reader, instance_accessor: instance_accessor, default: default, &default_block)
      mattr_writer(*syms, instance_writer: instance_writer, instance_accessor: instance_accessor)
    end
  end

  alias_method :cattr_reader, :mattr_reader unless method_defined?(:cattr_reader)
  alias_method :cattr_writer, :mattr_writer unless method_defined?(:cattr_writer)
  alias_method :cattr_accessor, :mattr_accessor unless method_defined?(:cattr_accessor)

  unless method_defined?(:class_attribute)
    def class_attribute(*attrs, instance_reader: true, instance_writer: true, instance_accessor: true, instance_predicate: true, default: nil)
      expose_reader = instance_reader && instance_accessor
      expose_writer = instance_writer && instance_accessor
      attrs.each do |attr|
        define_singleton_method(attr) { default }
        define_singleton_method(:"#{attr}=") do |val|
          define_singleton_method(attr) { val }
          define_method(attr) { val } if expose_reader
          val
        end
        if instance_predicate
          define_singleton_method(:"#{attr}?") { !public_send(attr).nil? && public_send(attr) != false }
        end
        if expose_reader
          define_method(attr) { default }
          define_method(:"#{attr}?") { !public_send(attr).nil? && public_send(attr) != false } if instance_predicate
        end
        if expose_writer
          define_method(:"#{attr}=") do |val|
            singleton_class.define_method(attr) { val }
            val
          end
        end
      end
    end
  end
end

module ActiveSupport
  unless respond_to?(:on_load)
    @__rh_load_hooks = Hash.new { |h, k| h[k] = [] }
    @__rh_loaded_hooks = {}

    def self.on_load(name, options = {}, &block)
      return unless block

      key = name.to_sym
      entry = [block, options]
      ((@__rh_load_hooks ||= Hash.new { |h, k| h[k] = [] })[key]) << entry
      loaded = (@__rh_loaded_hooks ||= {})[key]
      loaded&.each { |base| _rh_run_load_hook(block, base, options) }
    end

    def self.run_load_hooks(name, base = Object)
      key = name.to_sym
      ((@__rh_loaded_hooks ||= {})[key] ||= []) << base
      hooks = (@__rh_load_hooks ||= {})[key]
      hooks&.each { |block, options| _rh_run_load_hook(block, base, options) }
    end

    def self._rh_run_load_hook(block, base, options)
      if options[:run_once]
        ran = (@__rh_load_hooks_ran ||= {})
        return if ran[block.object_id]
        ran[block.object_id] = true
      end
      if options[:yield]
        block.call(base)
      elsif base.is_a?(Module)
        base.class_eval(&block)
      else
        base.instance_eval(&block)
      end
    end
  end

  module CoreExt
    module ERBUtil
      include ::ERB::Util if defined?(::ERB::Util)

      def self.included(base)
        base.include(::ERB::Util) if defined?(::ERB::Util)
      end
    end unless const_defined?(:ERBUtil, false)
  end
end

if defined?(ActiveSupport::Duration)
  class Numeric
    def seconds; ActiveSupport::Duration.seconds(self); end unless method_defined?(:seconds)
    alias_method :second, :seconds unless method_defined?(:second)
    def minutes; ActiveSupport::Duration.minutes(self); end unless method_defined?(:minutes)
    alias_method :minute, :minutes unless method_defined?(:minute)
    def hours; ActiveSupport::Duration.hours(self); end unless method_defined?(:hours)
    alias_method :hour, :hours unless method_defined?(:hour)
    def days; ActiveSupport::Duration.days(self); end unless method_defined?(:days)
    alias_method :day, :days unless method_defined?(:day)
    def weeks; ActiveSupport::Duration.weeks(self); end unless method_defined?(:weeks)
    alias_method :week, :weeks unless method_defined?(:week)
    def months; ActiveSupport::Duration.months(self); end unless method_defined?(:months)
    alias_method :month, :months unless method_defined?(:month)
    def years; ActiveSupport::Duration.years(self); end unless method_defined?(:years)
    alias_method :year, :years unless method_defined?(:year)
  end
end

# Rails' `Kernel#suppress` (active_support/core_ext/kernel/reporting.rb).
module Kernel
  unless method_defined?(:suppress)
    def suppress(*exception_classes)
      yield
    rescue *exception_classes
      nil
    end
  end
end

# Rails' `ActiveModel::Type::Decimal#cast` returns `BigDecimal` on CRuby so
# decimal columns preserve exact base-10 precision and answer `to_s("F")`.
if defined?(BigDecimal)
  module ActiveSupport
    class << self
      def cast_decimal(value)
        return nil if value.nil?
        return value if value.is_a?(BigDecimal)
        return BigDecimal(value) if value.is_a?(Integer)
        return BigDecimal(value.to_s) if value.is_a?(Float)
        return BigDecimal(1) if value.equal?(true)
        return BigDecimal(0) if value.equal?(false)
        if value.is_a?(String)
          return nil if value.strip.empty?
          begin
            return BigDecimal(value)
          rescue ArgumentError
            f = ActiveSupport.float_from_string(value)
            return f.nil? ? nil : BigDecimal(f.to_s)
          end
        end
        return nil if ActiveSupport.numeric_blank?(value)
        return BigDecimal(value.to_f.to_s) if value.is_a?(ActiveSupport::Duration)
        return BigDecimal(value.to_s) if value.is_a?(Numeric)
        f = ActiveSupport.float_from_string(value.to_s)
        f.nil? ? nil : BigDecimal(f.to_s)
      end
    end
  end
end

# Rails' `Time.find_zone!` / `Time.find_zone` (active_support/core_ext/time/zones.rb).
class Time
  def self.find_zone!(time_zone)
    return time_zone if defined?(ActiveSupport::TimeZone) && time_zone.is_a?(ActiveSupport::TimeZone)
    return nil if time_zone.nil? || time_zone == ""
    data = ActiveSupport.find_zone!(time_zone.to_s)
    defined?(ActiveSupport::TimeZone) ? ActiveSupport::TimeZone.new(data.name, data) : data
  end

  def self.find_zone(time_zone)
    find_zone!(time_zone)
  rescue ArgumentError
    nil
  end

  # For a call left on `Time`; `lower::time_calendar` moves the ones it reads.
  def self.use_zone(time_zone, &block)
    ActiveSupport.use_zone(time_zone, &block)
  end
end

# Lightweight `I18n.backend` surface (`eager_load!`, `translations`) backed by
# Roundhouse's compiled `I18n.runtime_leaves` table so inspection helpers/tests
# (e.g. `I18n.backend.translations.fetch(:"pt-BR")`) work identically to Rails.
if defined?(::I18n) && !::I18n.respond_to?(:backend)
  module I18n
    class RoundhouseBackend
      def eager_load!
        translations
        nil
      end

      def translations
        return @translations if @translations
        tree = {}
        leaves = ::I18n.respond_to?(:runtime_leaves) ? ::I18n.runtime_leaves : {}
        leaves.each do |compound, value|
          parts = compound.to_s.split(".")
          next if parts.empty?
          cursor = tree
          i = 0
          last = parts.length - 1
          while i < last
            key = parts[i].to_sym
            nxt = cursor[key]
            unless nxt.is_a?(Hash)
              nxt = {}
              cursor[key] = nxt
            end
            cursor = nxt
            i += 1
          end
          cursor[parts[last].to_sym] = value
        end
        @translations = tree
      end
    end

    def self.backend
      @__rh_backend ||= RoundhouseBackend.new
    end
  end
end

# ActiveSupport `Object#acts_like?` duck-typing protocol.
unless Object.method_defined?(:acts_like?)
  class Object
    def acts_like?(duck)
      respond_to?(:"acts_like_#{duck}?")
    end
  end
end

class String
  def acts_like_string?
    true
  end unless method_defined?(:acts_like_string?)
end

class Time
  def acts_like_time?
    true
  end unless method_defined?(:acts_like_time?)
end

if defined?(Date)
  class Date
    def acts_like_date?
      true
    end unless method_defined?(:acts_like_date?)
  end
end

if defined?(DateTime)
  class DateTime
    def acts_like_time?
      true
    end unless method_defined?(:acts_like_time?)
  end
end

if defined?(ActiveSupport::TimeWithZone)
  class ActiveSupport::TimeWithZone
    def acts_like_time?
      true
    end unless method_defined?(:acts_like_time?)
  end
end
