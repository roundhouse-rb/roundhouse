# frozen_string_literal: true
require "date"

module ActiveSupport
  def self.clock_parts(text)
    return [] if ActiveSupport.blank?(text)
    # Not the text alone: Rails puts the day in front, which decides how `5` or `030405` reads.
    parts = begin
      Date._parse("2000-01-01 #{text.sub(/\A\d{4}-\d\d-\d\d(?:T|\s)/, "")}")
    rescue ArgumentError
      return []
    end
    return [] if parts[:hour].nil?
    offset = parts[:offset]
    [parts[:hour], parts.fetch(:min, 0), parts.fetch(:sec, 0), (parts.fetch(:sec_fraction, 0) * 1_000_000).to_i, offset.nil? ? 0 : 1, offset || 0]
  end
end

module ActiveRecord
  module Type
    class Value
      alias_method :_deserialize_without_clock, :deserialize

      def deserialize(value)
        return _deserialize_without_clock(value) unless @type == :time && !json_encoded?
        ActiveSupport.parse_db_clock(ActiveSupport.clock_query_text(value))
      end

      def cast(value)
        return _deserialize_without_clock(value) unless @type == :time && !json_encoded?
        ActiveSupport.parse_db_clock(ActiveSupport.format_db_clock(value))
      end
    end
  end
end
