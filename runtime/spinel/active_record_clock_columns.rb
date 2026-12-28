# frozen_string_literal: true
# Not in the shared runtime: an app with no `t.time` column would carry it and pay for its checks.
require_relative "active_support_clock_parts"

module ActiveSupport
  def self.format_db_clock(value)
    return nil if value.nil?
    return clock_from_text(value, true) if value.is_a?(String)
    return clock_stored(change_time(value, 2000, 1, 1, nil, nil, nil, nil, nil)) if value.is_a?(Time)
    if defined?(Date) && value.is_a?(Date)
      return clock_stored(local_time(2000, 1, 1, 0, 0, 0, 0)) unless defined?(DateTime) && value.is_a?(DateTime)
      return clock_stored(change_time(present(value.to_time), 2000, 1, 1, nil, nil, nil, nil, nil))
    end
    raise TypeError, "can't cast #{value.class} to a time of day"
  end

  # Not `format_db_clock`: Rails reads a condition's String in UTC whatever `Time.zone` is, and takes a Time's UTC clock.
  def self.clock_query_text(value)
    return nil if value.nil?
    return clock_from_text(value, false) if value.is_a?(String)
    return clock_stored(value) if value.is_a?(Time)
    if defined?(Date) && value.is_a?(Date)
      return clock_stored(value.to_time) if defined?(DateTime) && value.is_a?(DateTime)
      return value.strftime("%Y-%m-%d")
    end
    raise TypeError, "can't cast #{value.class} to a time of day"
  end

  # Not the text as held: PostgreSQL's `time` answers `03:04:00`, with no day.
  def self.clock_text(stored)
    return stored if stored.nil? || stored.empty?
    return stored if stored.length == 26 && stored.start_with?("2000-01-01 ")
    clock_from_text(stored, false)
  end

  def self.parse_db_clock(stored)
    return nil if stored.nil?
    return stored if stored.is_a?(Time)
    raise TypeError, "can't read #{stored.class} as a time of day" unless stored.is_a?(String)
    text = clock_text(stored)
    return nil if text.nil? || text.empty?
    t = present(Time.utc(2000, 1, 1, text[11, 2].to_i, text[14, 2].to_i, text[17, 2].to_i, text[20, 6].to_i))
    # Not `t` alone: the zone's day may be another one, which Rails sets back.
    t.day == 1 && t.year == 2000 ? t : change_time(t, 2000, 1, 1, nil, nil, nil, nil, nil)
  end

  def self.json_clock(value)
    t = parse_db_clock(value)
    t.nil? ? nil : ActiveSupport::JSON.time_json(t)
  end

  def self.clock_stored(t)
    utc = t.getutc
    format("2000-01-01 %02d:%02d:%02d.%06d", utc.hour, utc.min, utc.sec, utc.usec)
  end

  def self.clock_from_text(text, in_zone)
    parts = ActiveSupport.clock_parts(text)
    return nil if parts.empty?
    hour = parts[0]
    min = parts[1]
    sec = parts[2]
    return nil if hour > 24 || min > 59 || sec > 60 || (hour == 24 && (min > 0 || sec > 0))
    # Not the parts as read: Rails takes 24:00 and a sixtieth second on to the next day and minute.
    clock = (hour * 3600 + min * 60 + sec) % 86_400
    if parts[4] == 0 && in_zone
      return clock_stored(local_time(2000, 1, 1, clock / 3600, clock / 60 % 60, clock % 60, parts[3] * 1000))
    end
    clock_stored(Time.utc(2000, 1, 1, clock / 3600, clock / 60 % 60, clock % 60, parts[3]) - parts[5])
  end
end

module ActiveRecord
  class Base
    def self.schema_clock_columns
      []
    end

    class << self
      alias_method :_written_sql_without_clock, :_written_sql

      def _written_sql(column, value)
        if schema_clock_columns.include?(column.to_sym) && !value.nil? && !value.is_a?(Arel::Nodes::SqlLiteral)
          return ActiveRecord.adapter.escape_value(ActiveSupport.format_db_clock(value))
        end
        _written_sql_without_clock(column, value)
      end
    end

    alias_method :_direct_write_value_without_clock, :_direct_write_value

    # Not the attribute's cast: `update_columns` serializes a value as a condition does.
    def _direct_write_value(name, value)
      return _direct_write_value_without_clock(name, value) unless self.class.schema_clock_columns.include?(name.to_sym)
      ActiveSupport.parse_db_clock(ActiveSupport.clock_query_text(value))
    end
  end

  class Relation
    alias_method :value_predicate_without_clock, :value_predicate

    def value_predicate(col, qcol, val)
      own = own_column_name(col)
      return value_predicate_without_clock(col, qcol, val) if val.nil? || val.is_a?(Relation) || !clock_column?(own)
      val = set_values(val) if val.is_a?(Set)
      return clock_list_predicate(qcol, val) if val.is_a?(Array)
      return clock_range_predicate(qcol, val) if val.is_a?(Range)
      clock_value_predicate(qcol, val)
    end

    def clock_column?(name)
      !name.include?(".") && @model.schema_clock_columns.include?(name.to_sym)
    end

    # Not `IS NULL` for a value that is no time of day: Rails binds NULL, which matches no row, negated or not.
    def clock_value_predicate(qcol, val)
      text = ActiveSupport.clock_query_text(val)
      text.nil? ? "#{qcol} = NULL" : "#{qcol} = #{bind_literal(text)}"
    end

    def clock_range_predicate(qcol, range)
      clock_bounds_predicate(qcol, range.begin, range.end, range.exclude_end?)
    end

    def clock_bounds_predicate(qcol, lower, upper, exclusive)
      low = ActiveSupport.clock_query_text(lower)
      high = ActiveSupport.clock_query_text(upper)
      return "#{qcol} = NULL" if (low.nil? && !lower.nil?) || (high.nil? && !upper.nil?)
      bounds_predicate(qcol, low, high, exclusive)
    end

    def clock_list_predicate(qcol, vals)
      return "1=0" if vals.empty?
      arms = []
      texts = []
      scalars = 0
      vals.each do |x|
        next if x.nil? || x.is_a?(Range)
        scalars += 1
        text = ActiveSupport.clock_query_text(x)
        texts << text unless text.nil?
      end
      if scalars == 1
        arms << (texts.empty? ? "#{qcol} = NULL" : "#{qcol} = #{bind_literal(texts[0])}")
      elsif scalars > 1
        arms << "#{qcol} IN (#{texts.empty? ? "NULL" : escape_list(texts)})"
      end
      arms << "#{qcol} IS NULL" if vals.any? { |x| x.nil? }
      vals.each { |x| arms << clock_range_predicate(qcol, x) if x.is_a?(Range) }
      return arms[0] if arms.length == 1
      "(#{arms.join(" OR ")})"
    end
  end
end
