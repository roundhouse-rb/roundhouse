# frozen_string_literal: true
# Default ActiveRecord JSON entrypoint for the Spinel runtime.
# Always loaded: date-free apps still need `as_json` → `_as_json_only`
# (time-aware via shared connection.rb). Date-column rewrite lives in
# the omit-when-unused sibling `active_record_date_serialization.rb`.
module ActiveRecord
  class Base
    def as_json(options = {})
      only = options && options[:only]
      unless only
        only = self.class.schema_columns + self.class.schema_attribute_api_names
        unserialized = self.class._unserialized_columns
        only = only.reject { |name| unserialized.include?(name) } unless unserialized.empty?
      end
      _as_json_only(only)
    end
  end
end
