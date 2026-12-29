# frozen_string_literal: true
# jbuilder 2.15.1's builder, for the templates whose JSON cannot be written from top to bottom: a key a later statement
# adds to, keys formatted by the template's own `key_format!`, a value that ends as `null` or as an error. Every other
# template is lowered to the text itself and never makes one (`lower::jbuilder_to_library::tree`).
#
# The template's `json.title x` arrives as `json.pair!("title", x)`: Spinel has no `method_missing`, and one method that
# takes a value, a list or a block would hold them all in one type.
class Jbuilder
  class NullError < ::NoMethodError
  end

  class ArrayError < ::StandardError
  end

  class MergeError < ::StandardError
  end

  # What a scope holds until something is set: neither nil (`null!`) nor an empty object.
  class Blank
  end

  BLANK = Blank.new

  # The procs of a `key_format!`, each key formatted once however often it is set.
  class KeyFormatter
    def initialize(formats)
      @formats = formats
      @formatted = {}
    end

    def format(key)
      return @formatted[key] if @formatted.key?(key)
      name = key
      @formats.each { |step| name = step.call(name) }
      @formatted[key] = name
      name
    end
  end

  def initialize
    # Not BLANK, as a scope starts: the root is an object, which `merge! 1` cannot be merged into.
    @attributes = {}
    @formatter = nil
    @ignore_nil = false
    @deep = false
  end

  def build!
    yield self
    self
  end

  def attributes!
    blank?(@attributes) ? {} : @attributes
  end

  def target!
    unique_keys(@attributes)
    ActiveSupport::JSON.encode(attributes!)
  end

  # Each a proc from the key to the key.
  def key_format!(formats)
    @formatter = KeyFormatter.new(formats)
    nil
  end

  def ignore_nil!(value = true)
    @ignore_nil = value
    nil
  end

  def deep_format_keys!(value = true)
    @deep = value
    nil
  end

  def null!
    @attributes = nil
    nil
  end

  def pair!(key, value)
    put(key, formatted(value.is_a?(Jbuilder) ? value.attributes! : value))
  end

  def block!(key)
    current = held(key)
    raise NullError, "Failed to add #{key.inspect} property to null object" if current.nil?
    inner = scope { yield }
    put(key, merged(current, inner))
  end

  def list!(key, collection)
    items = collection.nil? ? [] : collection.map { |element| scope { yield element } }
    put(key, items.reject { |item| blank?(item) })
  end

  def array!(collection)
    items = collection.nil? ? [] : collection.map { |element| scope { yield element } }
    @attributes = merged(@attributes, items.reject { |item| blank?(item) })
  end

  def concat!(collection)
    @attributes = merged(@attributes, collection.nil? ? [] : formatted(collection.to_a))
  end

  def child!
    items = @attributes.is_a?(Array) ? @attributes : []
    item = scope { yield }
    # Not dropped where the block sets nothing, as an element of a list is: jbuilder keeps its blank, written `{}`.
    items << (blank?(item) ? {} : item)
    @attributes = items
  end

  def merge!(object)
    @attributes = merged(@attributes, formatted(object.is_a?(Jbuilder) ? object.attributes! : object))
  end

  # The JSON a partial wrote: its pairs are set, and its objects added to, as they are by a partial that shares the builder.
  def merge_json!(text)
    value = JSON.parse(text)
    unless value.is_a?(Hash)
      @attributes = merged(@attributes, value)
      return @attributes
    end
    value.each do |key, item|
      current = item.is_a?(Hash) ? held(key) : BLANK
      put(key, current.is_a?(Hash) ? deep_merged(current, item) : item)
    end
    @attributes
  end

  def self.collection?(value)
    value.respond_to?(:map) && value.respond_to?(:count) && !value.is_a?(Struct)
  end

  private

  # A merged Hash keeps its Symbol keys beside the String ones the template sets, and the JSON generator refuses the two.
  def unique_keys(value)
    if value.is_a?(Array)
      value.each { |item| unique_keys(item) }
    elsif value.is_a?(Hash)
      seen = {}
      value.each do |key, item|
        name = key.to_s
        raise "detected duplicate key #{name.inspect}" if seen.key?(name)
        seen[name] = true
        unique_keys(item)
      end
    end
    nil
  end

  def blank?(value)
    value.is_a?(Blank)
  end

  def held(key)
    return BLANK if blank?(@attributes)
    raise NullError, "Failed to add #{key.inspect} property to null object" if @attributes.nil?
    raise ArrayError, "Failed to add #{key.inspect} property to an array" if @attributes.is_a?(Array)
    name = format_key(key)
    @attributes.key?(name) ? @attributes[name] : BLANK
  end

  def put(key, value)
    raise NullError, "Failed to add #{key.inspect} property to null object" if @attributes.nil?
    raise ArrayError, "Failed to add #{key.inspect} property to an array" if @attributes.is_a?(Array)
    return nil if blank?(value) || (@ignore_nil && value.nil?)
    @attributes = {} if blank?(@attributes)
    @attributes[format_key(key)] = value
    value
  end

  def scope
    outer = @attributes
    formatter = @formatter
    deep = @deep
    @attributes = BLANK
    begin
      yield
      inner = @attributes
    ensure
      @attributes = outer
      @formatter = formatter
      @deep = deep
    end
    inner
  end

  def format_key(key)
    @formatter.nil? ? key : @formatter.format(key)
  end

  def formatted(value)
    return value unless @deep
    if value.is_a?(Array)
      value.map { |item| formatted(item) }
    elsif value.is_a?(Hash)
      out = {}
      value.each { |key, item| out[format_key(key.to_s)] = formatted(item) }
      out
    else
      value
    end
  end

  def merged(current, updates)
    return current if blank?(updates)
    return updates if updates.nil?
    # Not the Hash itself: a later pair would be written into the template's own.
    return updates.is_a?(Hash) ? deep_merged({}, updates) : updates if blank?(current)
    raise NoMethodError, "undefined method 'empty?' for nil" if current.nil?
    if updates.is_a?(Array)
      return updates if current.is_a?(Hash) && current.empty?
      return current + updates if current.is_a?(Array)
    elsif current.is_a?(Hash) && updates.is_a?(Hash)
      return deep_merged(current, updates)
    end
    raise MergeError, "Can't merge #{updates.inspect} into #{current.inspect}"
  end

  def deep_merged(current, updates)
    out = {}
    current.each { |key, value| out[key] = value }
    updates.each do |key, value|
      was = out[key]
      out[key] = was.is_a?(Hash) && value.is_a?(Hash) ? deep_merged(was, value) : value
    end
    out
  end
end
