# frozen_string_literal: true
# The storage boundary for schema-less ActiveRecord json/jsonb columns
# and `serialize …, coder: JSON`. SQLite hands the generated model
# serialized text; Rails exposes the decoded Array/Hash/scalar.
# Hydration writes stored text directly to the backing slot (never
# through dump); application assignment always JSON-encodes, including
# String values, so `"true"` round-trips as a string rather than bool.
#
# Named `RoundhouseJsonColumn`, not `JsonColumn`: that is a common name for
# an app's own `serialize` coder class, and a runtime module of the same
# name made the app's `class JsonColumn` fail to load ("is not a class").
require "json"
require "yaml"

module RoundhouseJsonColumn
  def self.load(serialized)
    return nil if serialized.nil?
    return serialized unless serialized.is_a?(String)
    return nil if serialized.empty?
    JSON.parse(serialized)
  end

  # Not `JSON.generate`: Rails 8.1's JSON coder and json column encode through ActiveSupport's as_json (a Time as ISO 8601), unescaped.
  def self.dump(value)
    return nil if value.nil?
    ActiveSupport::JSON.encode_without_escape(value)
  end

  # `store :col, coder: JSON`: Rails' `IndifferentCoder`, whose Hash reads by a Symbol too and stands in for nil.
  def self.load_store(serialized)
    decoded =
      if serialized.nil? || (serialized.is_a?(String) && serialized.empty?)
        nil
      elsif serialized.is_a?(String)
        JSON.parse(serialized)
      else
        serialized
      end
    ActiveSupport::HashWithIndifferentAccess.new(decoded.is_a?(Hash) ? decoded : {})
  end

  def self.dump_store(value)
    hash = value.respond_to?(:to_hash) ? ActiveSupport::HashWithIndifferentAccess.new(value.to_hash) : ActiveSupport::HashWithIndifferentAccess.new
    ActiveSupport::JSON.encode_without_escape(hash)
  end

  # The value a record's reads answer, as Rails keeps one per attribute: the same object until the stored text is
  # replaced, so a change made in place on it is the attribute's value. `from` is the text it was decoded from.
  class Held
    attr_reader :value
    attr_accessor :from

    def initialize(from, value)
      @from = from
      @value = value
    end
  end

  # A record's `dup`: Rails copies each attribute's value (`Attribute#initialize_dup`), so a change made in place on the
  # copy's is not the source's. The same `from`, by which either is known as its record's.
  def self.dup_held(held)
    return nil if held.nil?
    Held.new(held.from, held.value.dup)
  end

  # Not `==` on the text: a write or a reload of the same text replaces the value a change in place was made to.
  def self.hold(serialized, held)
    return held if held && held.from.equal?(serialized)
    Held.new(serialized, load(serialized))
  end

  def self.hold_store(serialized, held)
    return held if held && held.from.equal?(serialized)
    Held.new(serialized, load_store(serialized))
  end

  # The stored text a save writes. Each is the type's `changed_in_place?`: a json column compares the decoded value
  # (a row's own spelling of the same JSON is no change), `serialize` and `store` compare the dump.
  def self.settle(serialized, held)
    return serialized unless held && held.from.equal?(serialized)
    return serialized if load(serialized) == held.value
    held.from = dump(held.value)
  end

  def self.settle_serialized(serialized, held)
    return serialized unless held && held.from.equal?(serialized)
    return serialized if held.value.nil? || dump(held.value) == serialized
    held.from = dump(held.value)
  end

  # Not Rails' NULL for an empty Hash: the store's writer here writes `{}`, and an empty store over NULL is no change.
  def self.settle_store(serialized, held)
    return serialized unless held && held.from.equal?(serialized)
    value = held.value
    return serialized if serialized.nil? && value.empty?
    dumped = dump_store(value)
    return serialized if dumped == serialized
    held.from = dumped
  end

  # `serialize :col, coder: Coder`: Rails' ColumnSerializer over the app's coder. A NULL reads `Coder.load(nil)` (a new
  # record's, the declaration's `default:`), and a value the coder reads NULL as is written NULL, so `[]` over an
  # Array coder is NULL as in Rails.
  def self.load_coded(coder, serialized)
    coder.load(serialized)
  end

  def self.dump_coded(coder, value)
    return nil if value.nil? || value == coder.load(nil)
    coder.dump(value)
  end

  # A new record's NULL holds the declaration's default cast as Rails casts it, through the coder's dump and load.
  def self.hold_coded(coder, serialized, held, fresh, default, has_default, default_proc)
    return held if held && held.from.equal?(serialized)
    return Held.new(serialized, coder.load(serialized)) unless fresh && has_default && serialized.nil?
    Held.new(serialized, coder.load(dump_coded(coder, default_proc ? default.call : default)))
  end

  # Not only a held value's: a new record saved before a read writes its default, as Rails writes the attribute's.
  def self.settle_coded(coder, serialized, held, fresh, default, has_default, default_proc)
    unless held && held.from.equal?(serialized)
      return dump_coded(coder, default_proc ? default.call : default) if held.nil? && fresh && has_default && serialized.nil?
      return serialized
    end
    dumped = dump_coded(coder, held.value)
    return serialized if dumped == serialized
    held.from = dumped
  end

  # `serialize :col, coder: YAML`: Rails' `YAMLColumn` (activerecord 8.1.4), through `load_coded`/`dump_coded` as an
  # app's coder is. Stored text loads and values dump safely (its `SafeCoder` over Psych >= 5.1), Symbols permitted
  # (`ActiveRecord.yaml_column_permitted_classes`' default), aliases allowed: text without a `---` marker is still YAML
  # (`- a` an Array, `not yaml` a String), and a value of another class (a Time) raises rather than writes what the load
  # would refuse.
  module YamlCoder
    def self.load(yaml)
      return yaml unless yaml.is_a?(String)
      YAML.safe_load(yaml, permitted_classes: [Symbol], aliases: true)
    end

    def self.dump(value)
      return nil if value.nil?
      YAML.safe_dump(value, permitted_classes: [Symbol], aliases: true)
    end

    # Rails' `force_equality?`: a `where` value of the coder's `object_class` (Object here) is one serialized value.
    def self.forces_equality?(_value)
      true
    end
  end

  # `type: Array`/`type: Hash`: Rails' `ColumnSerializer` over the coder. NULL reads a new Array or Hash (which
  # `dump_coded` writes NULL again), and a value of another class raises, loaded or dumped. Rails' message names the
  # attribute; these do not know it.
  module YamlArrayCoder
    def self.load(yaml)
      return [] if yaml.nil?
      RoundhouseJsonColumn.checked_array(YamlCoder.load(yaml), "load") || []
    end

    def self.dump(value)
      YamlCoder.dump(RoundhouseJsonColumn.checked_array(value, "dump"))
    end

    def self.forces_equality?(value)
      value.is_a?(Array)
    end
  end

  module YamlHashCoder
    def self.load(yaml)
      return {} if yaml.nil?
      RoundhouseJsonColumn.checked_hash(YamlCoder.load(yaml), "load") || {}
    end

    def self.dump(value)
      YamlCoder.dump(RoundhouseJsonColumn.checked_hash(value, "dump"))
    end

    def self.forces_equality?(value)
      value.is_a?(Hash)
    end
  end

  # (Rails' JSON coder reads blank text as nil)
  module JsonArrayCoder
    def self.load(json)
      return [] if json.nil? || json.strip.empty?
      RoundhouseJsonColumn.checked_array(RoundhouseJsonColumn.load(json), "load") || []
    end

    def self.dump(value)
      RoundhouseJsonColumn.dump(RoundhouseJsonColumn.checked_array(value, "dump"))
    end

    def self.forces_equality?(value)
      value.is_a?(Array)
    end
  end

  module JsonHashCoder
    def self.load(json)
      return {} if json.nil? || json.strip.empty?
      RoundhouseJsonColumn.checked_hash(RoundhouseJsonColumn.load(json), "load") || {}
    end

    def self.dump(value)
      RoundhouseJsonColumn.dump(RoundhouseJsonColumn.checked_hash(value, "dump"))
    end

    def self.forces_equality?(value)
      value.is_a?(Hash)
    end
  end

  def self.checked_array(value, action)
    return value if value.nil? || value.is_a?(Array)
    raise ActiveRecord::SerializationTypeMismatch, "can't #{action}: was supposed to be a Array, but was a #{value.class}. -- #{value.inspect}"
  end

  def self.checked_hash(value, action)
    return value if value.nil? || value.is_a?(Hash)
    raise ActiveRecord::SerializationTypeMismatch, "can't #{action}: was supposed to be a Hash, but was a #{value.class}. -- #{value.inspect}"
  end
end
