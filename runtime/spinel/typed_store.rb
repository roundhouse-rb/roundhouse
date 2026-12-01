# frozen_string_literal: true
# typed_store gem subset (spinel twin of the CRuby overlay's
# runtime/typed_store.rb), over Spinel's yaml package, whose dump and
# load answer what Psych's do: the column holds the gem's TypedHash as
# YAML, the declared defaults first (declaration order) and then any
# other stored key, written on every save (`settle`) and by each
# attribute writer (`write`).
#
# Not here: the overlay's `Accessor` (the store column read as a Hash).
require "yaml"

module TypedStore
  @cache_key = nil
  @cache_val = {}

  def self.parse(serialized)
    s = serialized.to_s
    return @cache_val if s == @cache_key
    h = s.empty? ? {} : YAML.safe_load(s)
    h = {} unless h.is_a?(Hash)
    @cache_key = s
    @cache_val = h
    h
  end

  # The stored value for `key`, or `default` when the hash carries no
  # entry (matching typed_store: an explicit stored nil stays nil).
  # (an Array or Hash copied: the parse memo is shared by every record holding the same text, and the gem's TypedHash
  # is each record's own)
  def self.read(serialized, key, default)
    h = parse(serialized)
    return default unless h.key?(key)
    value = h[key]
    value.is_a?(Array) || value.is_a?(Hash) ? value.dup : value
  end

  # ActiveModel's Integer cast, as an `s.integer` writer takes a value: blank is nil, true and false 1 and 0.
  def self.cast_integer(value)
    return nil if value.nil?
    return 1 if value == true
    return 0 if value == false
    return nil if value.is_a?(String) && value.strip.empty?
    value.respond_to?(:to_i) ? value.to_i : nil
  rescue StandardError
    nil
  end

  # The gem's TypedHash over the stored text: the declared defaults in
  # declaration order, then what is stored (a stored key keeps a
  # default's place, another follows in stored order).
  def self.normalized(serialized, defaults, integers = [])
    h = {}
    defaults.each { |k, v| h[k] = v }
    parse(serialized).each do |k, v|
      h[k] = if integers.include?(k)
        cast_integer(v)
      elsif v.is_a?(Array) || v.is_a?(Hash)
        v.dup
      else
        v
      end
    end
    h
  end

  # Returns the re-serialized store with `key` set — the caller
  # assigns it back to the column ivar.
  def self.write(serialized, key, value, defaults = {}, integers = [])
    h = normalized(serialized, defaults, integers)
    h[key] = value
    @cache_key = nil
    YAML.dump(h)
  end

  # What the record saves: the TypedHash dumped, as the gem's attribute
  # type serializes it on every save. An empty one over no text stays NULL (the gem's empty default), and over text
  # (`--- {}`) is dumped as that text is.
  def self.settle(serialized, defaults, integers = [])
    h = normalized(serialized, defaults, integers)
    return nil if h.empty? && serialized.to_s.strip.empty?
    YAML.dump(h)
  end
end
