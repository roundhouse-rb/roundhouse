# frozen_string_literal: true
# CRuby-only ActiveSupport::Duration.
#
# Rails adds duration builders to Integer/Numeric (`70.days`, `1.week`) plus
# `Duration#ago` / `#from_now`. Reopening `Integer` in the shared, transpiled
# runtime is off-limits (no built-in subclassing — every strict target would
# have to model it, and `Time` arithmetic doesn't transpile uniformly), so
# the value type lives here and ships only to the CRuby/JRuby trees. The
# Ruby emit path rewrites `<int>.days` → `ActiveSupport::Duration.days(<int>)`
# so no `Integer` method is needed. When lobsters comes up on another target,
# that target gets its own Duration.
#
# Rails' two views of one duration: `value`, its seconds (a month is 1/12
# of a 365.2425-day year), which comparisons and `to_i` read, and its
# parts in the order they were added, which a Time moves by.
module ActiveSupport
  class Duration
    SECONDS_PER_MINUTE = 60
    SECONDS_PER_HOUR = 3600
    SECONDS_PER_DAY = 86400
    SECONDS_PER_WEEK = 604800
    SECONDS_PER_MONTH = 2629746
    SECONDS_PER_YEAR = 31556952

    PARTS = %i[years months weeks days hours minutes seconds].freeze
    UNIT_SECONDS = {
      years: SECONDS_PER_YEAR, months: SECONDS_PER_MONTH, weeks: SECONDS_PER_WEEK, days: SECONDS_PER_DAY,
      hours: SECONDS_PER_HOUR, minutes: SECONDS_PER_MINUTE, seconds: 1
    }.freeze

    def initialize(seconds, parts = { seconds: seconds })
      @seconds = seconds
      @parts = parts
    end

    def parts = @parts.dup

    # Rails' `Duration.build`: a length in seconds, told as the largest units it holds.
    def self.build(value)
      rest = value
      parts = UNIT_SECONDS.each_with_object({}) do |(unit, seconds), held|
        count, rest = unit == :seconds ? [rest, 0] : rest.divmod(seconds)
        held[unit] = count unless count.zero?
      end
      new(value, parts)
    end

    def self.time_plus(time, other) = other.is_a?(Duration) ? other.moved(time, 1) : time + other
    def self.time_minus(time, other) = other.is_a?(Duration) ? other.moved(time, -1) : time - other
    def self.after_time(time, duration) = duration.moved(time, 1)
    def self.before_time(time, duration) = duration.moved(time, -1)

    # Not `Date` bare: a tree with no date in it does not load the library.
    def self.calendar?(value) = value.is_a?(Time) || (defined?(::Date) && value.is_a?(::Date))

    def self.add(receiver, duration)
      calendar?(receiver) ? duration.moved(receiver, 1) : receiver + duration
    end

    def self.sub(receiver, duration)
      calendar?(receiver) ? duration.moved(receiver, -1) : receiver - duration
    end

    UNIT_SECONDS.each do |unit, seconds|
      build = ->(n) { new(n * seconds, { unit => n }) }
      define_singleton_method(unit, &build)
      define_singleton_method(unit.name.chop, &build)
    end
    def self.fortnights(n) = weeks(n * 2)
    def self.fortnight(n) = weeks(n * 2)

    # Not `time + seconds`: Rails moves by the calendar, so Jan 31 + 1.month is the last day of February.
    def moved(time, sign)
      @parts.reduce(time) { |moved, (unit, count)| Duration.move(moved, unit, count * sign) }
    end

    def self.move(time, unit, count)
      return move_date(time, unit, count) unless time.is_a?(Time)

      case unit
      when :years then ActiveSupport.months_since(time, (count * 12).to_i)
      when :months then ActiveSupport.months_since(time, count.to_i)
      when :weeks then move_days(time, count * 7)
      when :days then move_days(time, count)
      else ActiveSupport.elapsed(time, count * UNIT_SECONDS[unit])
      end
    end

    # A Date stays one for the calendar parts, and becomes a Time at midnight for the rest. A DateTime stays one.
    def self.move_date(date, unit, count)
      case unit
      when :years then date >> (count * 12).to_i
      when :months then date >> count.to_i
      when :weeks then date + count * 7
      when :days then date + count
      else
        seconds = count * UNIT_SECONDS[unit]
        date.is_a?(DateTime) ? date + seconds.to_r / SECONDS_PER_DAY : ActiveSupport.local_time(date.year, date.month, date.day, 0, 0, 0, 0) + seconds
      end
    end

    def self.move_days(time, count)
      whole = count.floor
      moved = ActiveSupport.days_since(time, whole)
      whole == count ? moved : ActiveSupport.elapsed(moved, (count - whole) * SECONDS_PER_DAY)
    end

    # `ActiveSupport.now`, not `Time.now` — the runtime's one clock, so
    # `travel_to` in a test moves what `70.days.ago` means. See the
    # TEST CLOCK block in active_support_time_parsing.rb.
    def ago(time = ActiveSupport.now)
      moved(time || ActiveSupport.now, -1)
    end
    alias_method :until, :ago
    alias_method :before, :ago

    def from_now(time = ActiveSupport.now)
      moved(time || ActiveSupport.now, 1)
    end
    alias_method :since, :from_now
    alias_method :after, :from_now

    def to_i = @seconds.to_i
    def to_f = @seconds.to_f
    # Rails' Duration hands Numeric's rounding to its value (Doorkeeper's `Duration.seconds(expires).round(0)`).
    def round(*args, **kwargs) = @seconds.round(*args, **kwargs)
    def floor(*args, **kwargs) = @seconds.floor(*args, **kwargs)
    def ceil(*args, **kwargs) = @seconds.ceil(*args, **kwargs)
    # Numeric predicates (Rails delegates them to the value; net/http
    # asks `zero?` of a timeout).
    def zero? = @seconds.zero?
    def positive? = @seconds.positive?
    def negative? = @seconds.negative?
    # Rails parity: Duration#to_s is the seconds value's to_s
    # (`30.minutes.to_s == "1800"`) — also what interpolation calls
    # (lobsters embeds durations in cache keys).
    def to_s = @seconds.to_s
    def seconds = @seconds
    def value = @seconds

    def in_milliseconds = @seconds * 1000
    def in_seconds = @seconds
    def in_minutes = @seconds / SECONDS_PER_MINUTE.to_f
    def in_hours = @seconds / SECONDS_PER_HOUR.to_f
    def in_days = @seconds / SECONDS_PER_DAY.to_f
    def in_weeks = @seconds / SECONDS_PER_WEEK.to_f
    def in_months = @seconds / SECONDS_PER_MONTH.to_f
    def in_years = @seconds / SECONDS_PER_YEAR.to_f

    # Rails parity: a Duration IS its seconds count for equality, so
    # `1.year == 31556952` is true and `assert_equal 1.year, n` passes
    # against a plain Integer. `coerce` below covers `<`/`<=`; equality
    # does not route through it (Ruby's `==` has no coercion protocol),
    # which is why this is its own method and not a consequence of that.
    def ==(other)
      other.is_a?(Duration) ? @seconds == other.seconds : @seconds == other
    end

    # Not `==`: Rails tells `1.minute` from 60 as a Hash's key, and takes two Durations of one length for the same.
    def eql?(other) = other.is_a?(Duration) && self == other
    def hash = @seconds.hash

    # Rails hands these to the value too.
    def abs = @seconds.abs
    def as_json(*) = to_i
    def to_json(*args) = to_i.to_json(*args)

    # Numeric comparison protocol: `Time.current - created_at <=
    # 14.days` has a Float receiver, and Ruby's numeric `<=>` resolves
    # an unknown operand through its `coerce` — pair the duration up as
    # its seconds value (AS Duration is coercible the same way).
    def coerce(other)
      [other, @seconds]
    end

    # Arithmetic with a number or another duration is a duration, as in
    # Rails (`7.seconds - 0.5 == 6.5.seconds`), and `divmod`, below, is
    # how Ruby's C side converts an interval. `TCPSocket.new` uses that
    # conversion for `connect_timeout:`; `Net::HTTP.start` subtracts
    # elapsed time from `open_timeout: TIMEOUT` (TIMEOUT = 7.seconds).
    # Without this arithmetic, campfire's fetch failed on
    # `undefined method '-'`.
    def +(other)
      more = other.is_a?(Duration) ? other.parts : { seconds: other }
      parts = @parts.merge(more) { |_unit, count, added| count + added }
      Duration.new(@seconds + Duration.value_of(other), parts.reject { |_unit, count| count.zero? })
    end

    def -(other) = self + -other
    def *(other) = Duration.new(@seconds * Duration.value_of(other), @parts.transform_values { |count| count * Duration.value_of(other) })
    def /(other) = other.is_a?(Duration) ? @seconds / other.seconds : Duration.new(@seconds / other, @parts.transform_values { |count| count / other })
    def %(other) = Duration.build(@seconds % Duration.value_of(other))
    def -@ = Duration.new(-@seconds, @parts.transform_values(&:-@))

    def inspect
      return "#{@seconds} seconds" if @parts.empty?

      shown = PARTS.filter_map { |unit| @parts[unit] && "#{@parts[unit]} #{@parts[unit] == 1 ? unit.name.chop : unit}" }
      ActiveSupport.to_sentence(shown, ", ", " and ", ", and ")
    end
    def to_r = @seconds.to_r
    # What Ruby's C side converts a non-numeric interval with (`IO.select`,
    # `TCPSocket.new(connect_timeout:)`): `divmod(1)` into whole and part.
    def divmod(other) = @seconds.divmod(Duration.value_of(other))
    def <=>(other) = @seconds <=> Duration.value_of(other)
    include Comparable

    def self.value_of(other) = other.is_a?(Duration) ? other.seconds : other
  end
end

# ActiveSupport patches `Time#<=>` (compare_with_coercion) so a non-Time
# operand routes through `to_datetime <=> other`; for a bare Duration that
# resolves to comparing the astronomical julian day NUMBER against the
# duration's bare seconds VALUE (pinned empirically against activesupport
# 8.1: `Time.at(0) <= 2440587.seconds` → false, `<= 2440589.seconds` →
# true — flip exactly at ajd == seconds). Dimensionally meaningless, but
# lobsters ships `created_at <= 1.hour` (story.rb `send_referrer?`, a
# dormant `.ago`-less bug) and on Rails it evaluates — always false for
# realistic timestamps — instead of raising. Mirror the arithmetic so the
# benchmark sees identical behavior. 210_866_760_000 = 2440587.5 * 86400
# (unix epoch's ajd, in seconds).
class Time
  # `Time.current` — AS's zone-aware now. The bench runs zoneless
  # (config.time_zone default UTC, TZ-naive comparisons throughout), so
  # plain `now` is the same instant.
  def self.current
    now
  end

  alias_method :roundhouse_compare_without_duration, :<=>
  def <=>(other)
    if other.is_a?(ActiveSupport::Duration)
      ajd = (to_r + 210_866_760_000r) / 86_400r
      ajd <=> other.seconds
    else
      roundhouse_compare_without_duration(other)
    end
  end

  # Time ± Duration → Time (AS arithmetic; the commentbox preview
  # window does `Time.current - 90.seconds`).
  alias_method :roundhouse_minus_without_duration, :-
  def -(other)
    return other.moved(self, -1) if other.is_a?(ActiveSupport::Duration)
    roundhouse_minus_without_duration(other)
  end

  alias_method :roundhouse_plus_without_duration, :+
  def +(other)
    return other.moved(self, 1) if other.is_a?(ActiveSupport::Duration)
    roundhouse_plus_without_duration(other)
  end

  # AS's readable comparators (`story.created_at.after?(cutoff)`).
  def after?(other)
    self > other
  end

  def before?(other)
    self < other
  end
end

# `date + duration` where the lowering could not type the duration: Ruby's own takes a number of days.
class Date
  module DurationArithmetic
    def +(other) = other.is_a?(ActiveSupport::Duration) ? other.moved(self, 1) : super
    def -(other) = other.is_a?(ActiveSupport::Duration) ? other.moved(self, -1) : super
  end
  prepend DurationArithmetic
end
