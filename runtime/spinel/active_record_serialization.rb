# frozen_string_literal: true
# Default ActiveRecord JSON entrypoint for the Spinel runtime.
# Always loaded: date-free apps still need `as_json` → `_as_json_only`
# (time-aware via shared connection.rb). Date-column rewrite lives in
# the omit-when-unused sibling `active_record_date_serialization.rb`.
module ActiveRecord
  class Base
    # Rails' `serializable_hash`: a model's own calls super here (`ingest::own_serializable_hash`).
    def serializable_hash(options = nil)
      columns = _serializable_columns
      unserialized = self.class._json_left_out
      return columns if (options.nil? || options.empty?) && unserialized.empty?
      return columns.reject { |name, _value| unserialized.include?(name.to_sym) } if options.nil? || options.empty?
      kept = {}
      _json_columns(options).each { |name| kept[name.to_s] = columns[name.to_s] if columns.key?(name.to_s) }
      kept
    end

    # A model whose rows name their class adds that column (`ingest::own_serializable_hash`).
    def self._json_left_out
      _unserialized_columns
    end

    # Each model overrides it with its columns' readers.
    def _serializable_columns
      {}
    end

    def as_json(options = {})
      own = _own_serializable_json(options)
      return own unless own.nil?
      _as_json_only(_json_columns(options.nil? ? {} : options))
    end

    # A model with its own `serializable_hash` overrides it (`ingest::own_serializable_hash`).
    def _own_serializable_json(_options)
      nil
    end

    def _json_of(hash)
      out = {}
      # Not `jsonable` for a Date, which answers its own `as_json` here where an app has one.
      hash.each { |name, value| out[name.to_s] = value.respond_to?(:as_json) ? value.as_json : ActiveSupport::JSON.jsonable(value) }
      out
    end

    def _json_columns(opts)
      # Not passed over: each names a method to call, which Spinel cannot do by a name it reads at run time.
      raise NotImplementedError, "as_json(methods:) of a record" if opts.key?(:methods)
      raise NotImplementedError, "as_json(include:) of a record" if opts.key?(:include)
      # Not both: Rails does not look at `except:` beside an `only:`.
      return ActiveRecord::Base._json_names(opts[:only]) if opts.key?(:only) && !opts[:only].nil?
      columns = self.class.schema_columns + self.class.schema_attribute_api_names
      unserialized = self.class._json_left_out
      names = unserialized.empty? ? columns : columns.reject { |name| unserialized.include?(name) }
      return names unless opts.key?(:except) && !opts[:except].nil?
      hidden = ActiveRecord::Base._json_names(opts[:except])
      names.reject { |name| hidden.include?(name) }
    end

    # Not left to Object: its `to_json` is the record's `to_s` in quotes.
    def to_json(options = {})
      # Not always options: inside another document `JSON.generate` hands its state.
      ActiveSupport::JSON.encode(as_json(options.is_a?(Hash) ? options : {}))
    end

    # `only: :name` as well as `only: [:name, "title"]`.
    def self._json_names(given)
      list = given.is_a?(Array) ? given : [given]
      list.map { |name| name.to_s.to_sym }
    end
  end

  class Relation
    def as_json(options = nil)
      records = to_a
      options.nil? ? records.map { |record| record.as_json } : records.map { |record| record.as_json(options) }
    end
  end
end
