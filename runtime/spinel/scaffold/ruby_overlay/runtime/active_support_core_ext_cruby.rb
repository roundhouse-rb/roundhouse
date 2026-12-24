# frozen_string_literal: true

require "cgi/escape"
require "singleton"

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
end

class LoadError
  def is_missing?(location) = location.delete_suffix(".rb") == path.to_s.delete_suffix(".rb")
end

class Pathname
  def blank? = to_s.empty?
end
