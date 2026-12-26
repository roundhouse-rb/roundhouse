# frozen_string_literal: true
# Date-only ActiveSupport intrinsics for Spinel. Loaded only with the
# bounded Date package (`app_uses_date`) — Campfire and other date-free
# apps must not see `Date` / `Date?` in the always-on time-parsing seam
# (matz/spinel#7334).
#
# Calendar helpers here are the Date-preserving half of
# `active_support_ext.rb`'s Time calendar: Rails' Date receivers answer
# a Date, not a Time. Not a reopen of Date — spinel cannot host one —
# so `lower::time_calendar` grounds Date sends onto these functions.
module ActiveSupport
  # SQL DATE has no clock or zone. The empty string is the SQLite
  # adapter's nil representation for a nullable column.
  def self.parse_db_date(value)
    return nil if value.nil? || value == ""
    # Rails reads complete calendar fields even when a Date formatter adds a prefix.
    parts = Date._parse(value, false)
    return nil if parts[:year].nil? || parts[:mon].nil? || parts[:mday].nil?
    Date.new(parts[:year], parts[:mon], parts[:mday])
  rescue ArgumentError
    nil
  end

  # String#to_date, on a value that may be a Date or a Time too. A request parameter comes as whatever the request held.
  def self.value_to_date(value)
    case value
    when String
      ActiveSupport.blank?(value) ? nil : Date.parse(value.to_s, false)
    when Date
      value.instance_of?(Date) ? value : Date.new(value.year, value.month, value.day)
    when Time
      date_current(value)
    else
      raise NoMethodError, "undefined method 'to_date' for #{value.nil? ? "nil" : "an instance of #{value.class}"}"
    end
  end

  # A Time asked of a date column, which nil asks nothing of.
  def self.date_of_time(time)
    time.nil? ? nil : date_current(time)
  end

  # ActiveSupport::TimeZone#strptime (`Time.zone.strptime`): the format's fields read in the app's zone.
  def self.zone_strptime(str, format)
    parts = Date._strptime(str, format)
    raise ArgumentError, "invalid date" if parts.nil?
    return nil if parts.empty?
    seconds = parts[:seconds]
    return ActiveSupport.present(Time.at(seconds + parts.fetch(:sec_fraction, 0))) if seconds
    now = ActiveSupport.now
    year = parts.fetch(:year, now.year)
    mon = parts.fetch(:mon, now.month)
    mday = parts.fetch(:mday, parts[:year] || parts[:mon] ? 1 : now.day)
    hour = parts.fetch(:hour, 0)
    min = parts.fetch(:min, 0)
    sec = parts.fetch(:sec, 0)
    frac = parts[:sec_fraction]
    nsec = frac ? (frac * 1_000_000_000).to_i : 0
    offset = parts[:offset]
    return ActiveSupport.local_time(year, mon, mday, hour, min, sec, nsec) if offset.nil?
    ActiveSupport.present(Time.at(Time.utc(year, mon, mday, hour, min, sec).to_i - offset, nsec, :nsec))
  end

  def self.format_db_date(value)
    return nil if value.nil?
    return nil if value.is_a?(String) && value == ""
    # Cast in the input's offset before discarding the clock, as Time#to_date does.
    return date_current(value).iso8601 if value.is_a?(Time)
    # Preserve Date formatting and DateTime's existing civil-day normalization.
    if value.is_a?(Date)
      date = value.is_a?(DateTime) ? Date.new(value.year, value.month, value.day) : value
      return date.strftime("%Y-%m-%d")
    end
    return Date.iso8601(value).iso8601 if value.is_a?(String)
    raise TypeError, "expected Date, Time, String, or nil"
  end

  # Not `ActiveSupport.now` read here: the caller passes it, since this
  # file's typing sees no clock of its own (same rule as today?).
  def self.date_current(now)
    Date.new(now.year, now.month, now.day)
  end

  def self.date_at_midnight(d)
    local_time(d.year, d.month, d.day, 0, 0, 0, 0)
  end

  # What a time beside a Date is compared with; nil stays nil, for `==`.
  def self.date_in_utc(date)
    return nil if date.nil?
    # Not Time.utc(year, month, day): a Date before October 1582 counts in the Julian calendar.
    Time.at((date.jd - 2_440_588) * 86_400).utc
  end

  # The time beside it: Ruby's own Time and DateTime do not compare.
  def self.time_beside_date(time)
    time.is_a?(DateTime) ? time.to_time : time
  end

  def self.date_beginning_of_day(date)
    date_at_midnight(date)
  end

  def self.date_end_of_day(date)
    ActiveSupport.local_time(date.year, date.month, date.day, 23, 59, 59, 999_999_999)
  end

  def self.date_from_civil(days)
    t = local_on(days, 0, 0, 0, 0)
    Date.new(t.year, t.month, t.day)
  end

  def self.date_days_since(d, n = 1)
    date_from_civil(civil_days(d.year, d.month, d.day) + n)
  end

  def self.date_days_ago(d, n = 1)
    date_days_since(d, -n)
  end

  def self.date_yesterday(d)
    date_days_since(d, -1)
  end

  def self.date_tomorrow(d)
    date_days_since(d, 1)
  end

  def self.date_weeks_since(d, n = 1)
    date_days_since(d, 7 * n)
  end

  def self.date_weeks_ago(d, n = 1)
    date_days_since(d, -7 * n)
  end

  def self.date_months_since(d, n = 1)
    total = d.year * 12 + d.month - 1 + n
    y = total / 12
    m = total % 12 + 1
    # `days_in_month` from active_support_ext — not `Date.month_length`
    # (Spinel-only); this file is shared with the Ruby-family emit.
    last = days_in_month(y, m)
    Date.new(y, m, d.day > last ? last : d.day)
  end

  def self.date_months_ago(d, n = 1)
    date_months_since(d, -n)
  end

  def self.date_years_since(d, n = 1)
    date_months_since(d, 12 * n)
  end

  def self.date_years_ago(d, n = 1)
    date_months_since(d, -12 * n)
  end

  def self.date_beginning_of_week(d, start = 1)
    date_from_civil(civil_days(d.year, d.month, d.day) - (d.wday + 7 - start) % 7)
  end

  def self.date_end_of_week(d, start = 1)
    date_days_since(date_beginning_of_week(d, start), 6)
  end

  def self.date_next_week(d)
    date_beginning_of_week(date_days_since(d, 7))
  end

  def self.date_prev_week(d)
    date_beginning_of_week(date_days_since(d, -7))
  end

  def self.date_beginning_of_month(d)
    Date.new(d.year, d.month, 1)
  end

  def self.date_end_of_month(d)
    Date.new(d.year, d.month, days_in_month(d.year, d.month))
  end

  def self.date_beginning_of_year(d)
    Date.new(d.year, 1, 1)
  end

  def self.date_end_of_year(d)
    Date.new(d.year, 12, 31)
  end

  def self.date_beginning_of_quarter(d)
    Date.new(d.year, d.month - (d.month - 1) % 3, 1)
  end

  def self.date_end_of_quarter(d)
    date_end_of_month(date_months_since(date_beginning_of_quarter(d), 2))
  end

  def self.date_next_quarter(d)
    date_months_since(d, 3)
  end

  def self.date_prev_quarter(d)
    date_months_since(d, -3)
  end

  def self.date_next_weekday(d)
    date_days_since(d, d.wday == 5 ? 3 : (d.wday == 6 ? 2 : 1))
  end

  def self.date_prev_weekday(d)
    date_days_since(d, d.wday == 1 ? -3 : (d.wday == 0 ? -2 : -1))
  end

  def self.date_next_occurring(d, wday)
    date_days_since(d, (wday - d.wday + 6) % 7 + 1)
  end

  def self.date_prev_occurring(d, wday)
    date_days_since(d, -((d.wday - wday + 6) % 7 + 1))
  end

  def self.date_change(d, year, month, day)
    Date.new(year || d.year, month || d.month, day || d.day)
  end

  # Not one shift of months: Rails moves the years first, so Feb 29 + 1 year + 1 month is Mar 28.
  def self.date_advance(d, years, months, weeks, days)
    moved = d
    moved = date_months_since(moved, 12 * years) unless years.nil?
    moved = date_months_since(moved, months) unless months.nil?
    moved = date_days_since(moved, 7 * weeks) unless weeks.nil?
    moved = date_days_since(moved, days) unless days.nil?
    moved
  end

  # Rails Date#today? / yesterday? / tomorrow? / past? / future? compare
  # calendar days against Date.current — not a midnight Time against now.
  def self.date_today?(d, current)
    d.year == current.year && d.month == current.month && d.day == current.day
  end

  def self.date_yesterday?(d, current)
    date_today?(d, date_yesterday(current))
  end

  def self.date_tomorrow?(d, current)
    date_today?(d, date_tomorrow(current))
  end

  def self.date_past?(d, current)
    civil_days(d.year, d.month, d.day) < civil_days(current.year, current.month, current.day)
  end

  def self.date_future?(d, current)
    civil_days(d.year, d.month, d.day) > civil_days(current.year, current.month, current.day)
  end

  class TimeZone
    def today
      t = now
      Date.new(t.year, t.month, t.day)
    end

    def yesterday
      ActiveSupport.date_yesterday(today)
    end

    def tomorrow
      ActiveSupport.date_tomorrow(today)
    end
  end
end

# Here, not in relation.rb: a date-free Spinel app cannot name `parse_db_date`.
module ActiveRecord
  class Relation
    def cast_schema_date(value)
      ActiveSupport.parse_db_date(value)
    end
    private :cast_schema_date
  end
end
