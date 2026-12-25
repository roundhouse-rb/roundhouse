# frozen_string_literal: true
# Date-column JSON rewrite for Spinel. Omit-when-unused with the Date
# package. Default `as_json` lives in the always-on
# `active_record_serialization.rb`; this reopen wraps `_as_json_only`
# after the shared time-aware seam so date columns become ISO
# `YYYY-MM-DD` (or nil) without taxing shared `connection.rb`.
module ActiveRecord
  class Base
    alias_method :_as_json_only_without_dates, :_as_json_only
    private :_as_json_only_without_dates

    def _as_json_only(only)
      h = _as_json_only_without_dates(only)
      date_columns = self.class.schema_date_columns
      only.each do |k|
        name = k.to_s
        next unless h.key?(name) && date_columns.include?(k)
        h[name] = ActiveSupport.format_db_date(self[k])
      end
      h
    end
  end
end

# ActiveSupport's Date#as_json (core_ext/object/json), which Spinel's
# `date` package does not carry.
class Date
  def as_json(_options = nil)
    strftime("%Y-%m-%d")
  end
end

module ActiveSupport
  # ActiveModel::Type::Date#cast, for an `attribute :x, :date` writer. A value that is no date raises: Rails keeps it as it
  # was given, which this attribute's type has no room for. Not in active_support_date_parsing.rb: the Ruby tree loads that
  # one too, over a `cast_date` of its own that keeps such a value.
  def self.cast_date(value)
    return nil if value.nil?
    return value if value.instance_of?(Date)
    return Date.new(value.year, value.month, value.day) if value.is_a?(Date) || value.is_a?(Time)
    raise TypeError, "can't cast #{value.class} to a date" unless value.is_a?(String)
    parse_db_date(value)
  end
end
