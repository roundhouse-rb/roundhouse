# frozen_string_literal: true
# Default ActiveRecord JSON entrypoint for the Spinel runtime.
# Always loaded: date-free apps still need `as_json` → `_as_json_only`
# (time-aware via shared connection.rb). Date-column rewrite lives in
# the omit-when-unused sibling `active_record_date_serialization.rb`.
module ActiveRecord
  class Base
    def as_json(options = {})
      opts = options.nil? ? {} : options
      # Not passed over: each names a method to call, which Spinel cannot do by a name it reads at run time.
      raise NotImplementedError, "as_json(methods:) of a record" if opts.key?(:methods)
      raise NotImplementedError, "as_json(include:) of a record" if opts.key?(:include)
      # Not both: Rails does not look at `except:` beside an `only:`.
      narrowed = opts.key?(:only) && !opts[:only].nil?
      names = if narrowed
        ActiveRecord::Base._json_names(opts[:only])
      else
        columns = self.class.schema_columns + self.class.schema_attribute_api_names
        unserialized = self.class._unserialized_columns
        unserialized.empty? ? columns : columns.reject { |name| unserialized.include?(name) }
      end
      if !narrowed && opts.key?(:except) && !opts[:except].nil?
        hidden = ActiveRecord::Base._json_names(opts[:except])
        names = names.reject { |name| hidden.include?(name) }
      end
      _as_json_only(names)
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
end
