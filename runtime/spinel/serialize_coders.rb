# frozen_string_literal: true
# Not in json_column: only an app whose model declares `serialize :col, coder: YAML`, or a `type: Array`/`type: Hash`
# over YAML or JSON, ships these coders (and Psych). The CRuby overlay carries them in its json_column.
require "json"
require "yaml"

module RoundhouseJsonColumn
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
