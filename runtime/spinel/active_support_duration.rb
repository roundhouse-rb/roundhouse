# frozen_string_literal: true
# ActiveSupport::Duration for the spinel (AOT) tree.
#
# The value class HALF of the CRuby overlay's
# `ruby_overlay/runtime/active_support_duration.rb` — same constants,
# same builders, same seconds-based arithmetic. What it deliberately
# omits is that file's `class Time` reopen (Duration-aware `<=>`/`-`/`+`
# via `alias_method` and Rational math): reopening a built-in's
# operators is CRuby-only forever, and spinel's subset rejects the
# Rational literals it leans on. Sites that need Time±Duration under
# AOT get grounded at emit instead (`.ago`/`.from_now` live here and
# cover the corpus's dominant shape).
#
# On the CRuby/JRuby trees the overlay file replaces this one wholesale
# (same emitted path, dedupe-last-wins), so the two never coexist.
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

    # Not one Hash of parts: a Hash with Integer or Float values is boxed here, and the order is what `since` needs.
    def initialize(seconds, units = nil, counts = nil)
      @seconds = seconds
      @units = units || [:seconds]
      @counts = counts || [seconds]
    end

    def units
      @units
    end

    def counts
      @counts
    end

    def self.time_plus(time, other)
      other.is_a?(Duration) ? other.moved(time, 1) : time + other
    end

    def self.time_minus(time, other)
      other.is_a?(Duration) ? other.moved(time, -1) : time - other
    end

    def self.after_time(time, duration)
      duration.moved(time, 1)
    end

    def self.before_time(time, duration)
      duration.moved(time, -1)
    end

    # Not `time + seconds`: Rails moves by the calendar, so Jan 31 + 1.month is the last day of February.
    def moved(time, sign)
      i = 0
      while i < @units.length
        time = Duration.move(time, @units[i], @counts[i] * sign)
        i = i + 1
      end
      time
    end

    def self.move(time, unit, count)
      case unit
      when :years then ActiveSupport.months_since(time, (count * 12).to_i)
      when :months then ActiveSupport.months_since(time, count.to_i)
      when :weeks then Duration.move_days(time, count * 7)
      when :days then Duration.move_days(time, count)
      when :hours then ActiveSupport.elapsed(time, count * SECONDS_PER_HOUR)
      when :minutes then ActiveSupport.elapsed(time, count * SECONDS_PER_MINUTE)
      else ActiveSupport.elapsed(time, count)
      end
    end

    def self.move_days(time, count)
      whole = count.floor
      moved = ActiveSupport.days_since(time, whole)
      whole == count ? moved : ActiveSupport.elapsed(moved, (count - whole) * SECONDS_PER_DAY)
    end

    def self.add(receiver, duration)
      return duration.moved(receiver, 1) if receiver.is_a?(Time)
      return receiver + duration.value if receiver.is_a?(Integer) || receiver.is_a?(Float)

      receiver + duration
    end

    def self.sub(receiver, duration)
      if receiver.is_a?(Time)
        duration.moved(receiver, -1)
      elsif receiver.is_a?(Integer) || receiver.is_a?(Float)
        receiver - duration.value
      elsif receiver.is_a?(ActiveSupport::Duration)
        merged(receiver.seconds - duration.seconds, receiver.units, receiver.counts, duration.units, duration.counts, -1)
      else
        raise TypeError, "cannot subtract ActiveSupport::Duration from #{receiver.class}"
      end
    end

    def self.seconds(n)
      new(n, [:seconds], [n])
    end

    def self.second(n)
      new(n, [:seconds], [n])
    end

    def self.minutes(n)
      new(n * SECONDS_PER_MINUTE, [:minutes], [n])
    end

    def self.minute(n)
      new(n * SECONDS_PER_MINUTE, [:minutes], [n])
    end

    def self.hours(n)
      new(n * SECONDS_PER_HOUR, [:hours], [n])
    end

    def self.hour(n)
      new(n * SECONDS_PER_HOUR, [:hours], [n])
    end

    def self.days(n)
      new(n * SECONDS_PER_DAY, [:days], [n])
    end

    def self.day(n)
      new(n * SECONDS_PER_DAY, [:days], [n])
    end

    def self.weeks(n)
      new(n * SECONDS_PER_WEEK, [:weeks], [n])
    end

    def self.week(n)
      new(n * SECONDS_PER_WEEK, [:weeks], [n])
    end

    def self.fortnights(n)
      new(n * SECONDS_PER_WEEK * 2, [:weeks], [n * 2])
    end

    def self.fortnight(n)
      new(n * SECONDS_PER_WEEK * 2, [:weeks], [n * 2])
    end

    def self.months(n)
      new(n * SECONDS_PER_MONTH, [:months], [n])
    end

    def self.month(n)
      new(n * SECONDS_PER_MONTH, [:months], [n])
    end

    def self.years(n)
      new(n * SECONDS_PER_YEAR, [:years], [n])
    end

    def self.year(n)
      new(n * SECONDS_PER_YEAR, [:years], [n])
    end

    # `ActiveSupport.now`, not `Time.now` — the runtime's one clock, so
    # `travel_to` in a test moves what `70.days.ago` means. See the
    # TEST CLOCK block in active_support_time_parsing.rb.
    def ago
      moved(ActiveSupport.now, -1).utc
    end

    def until
      moved(ActiveSupport.now, -1).utc
    end

    def before
      moved(ActiveSupport.now, -1).utc
    end

    def from_now
      moved(ActiveSupport.now, 1).utc
    end

    def since
      moved(ActiveSupport.now, 1).utc
    end

    def after
      moved(ActiveSupport.now, 1).utc
    end

    def to_i
      @seconds.to_i
    end

    def to_f
      @seconds.to_f
    end

    # Numeric predicates Rails' Duration answers by delegating to its
    # value — net/http asks `zero?` of a timeout, and campfire passes
    # `7.seconds` as one (Opengraph::Fetch).
    def zero?
      @seconds == 0
    end

    def positive?
      @seconds > 0
    end

    def negative?
      @seconds < 0
    end

    # Rails parity: Duration#to_s is the seconds VALUE's to_s
    # (`30.minutes.to_s == "1800"`). Also what string interpolation
    # calls — lobsters' cache keys embed durations
    # (`"aggregates_#{interval}_#{cache_time}"`), and matching Rails
    # here keeps those keys byte-identical.
    def to_s
      @seconds.to_s
    end

    def seconds
      @seconds
    end

    def value
      @seconds
    end

    # Unit conversions matching ActiveSupport::Duration#in_*.
    def in_milliseconds
      @seconds * 1000
    end

    def in_seconds
      @seconds
    end

    def in_minutes
      @seconds / SECONDS_PER_MINUTE.to_f
    end

    def in_hours
      @seconds / SECONDS_PER_HOUR.to_f
    end

    def in_days
      @seconds / SECONDS_PER_DAY.to_f
    end

    def in_weeks
      @seconds / SECONDS_PER_WEEK.to_f
    end

    def in_months
      @seconds / SECONDS_PER_MONTH.to_f
    end

    def in_years
      @seconds / SECONDS_PER_YEAR.to_f
    end

    def self.value_of(other)
      if other.is_a?(Duration)
        other.seconds
      elsif other.is_a?(Integer) || other.is_a?(Float)
        other
      else
        raise TypeError, "#{other.class} can't be coerced into ActiveSupport::Duration"
      end
    end

    # Arithmetic with a number or another duration, mirroring the Ruby overlay
    # (`1.hour + 15`, `7.seconds - 0.5`, `1.hour / 30.minutes`).
    def +(other)
      value = Duration.value_of(other)
      return Duration.merged(@seconds + value, @units, @counts, other.units, other.counts, 1) if other.is_a?(Duration)

      Duration.merged(@seconds + value, @units, @counts, [:seconds], [value], 1)
    end

    def -(other)
      value = Duration.value_of(other)
      return Duration.merged(@seconds - value, @units, @counts, other.units, other.counts, -1) if other.is_a?(Duration)

      Duration.merged(@seconds - value, @units, @counts, [:seconds], [value], -1)
    end

    # Rails' merge: a unit both have keeps its place, and one that comes to zero is dropped.
    def self.merged(value, units, counts, more_units, more_counts, sign)
      units = units.dup
      counts = counts.dup
      more_units.each_with_index do |unit, i|
        at = units.index(unit)
        if at.nil?
          units << unit
          counts << more_counts[i] * sign
        else
          counts[at] = counts[at] + more_counts[i] * sign
        end
      end
      kept_units = []
      kept_counts = []
      units.each_with_index do |unit, i|
        next if counts[i] == 0

        kept_units << unit
        kept_counts << counts[i]
      end
      new(value, kept_units, kept_counts)
    end

    def *(other)
      factor = Duration.value_of(other)
      Duration.new(@seconds * factor, @units, @counts.map { |count| count * factor })
    end

    def /(other)
      return @seconds / other.seconds if other.is_a?(Duration)

      divisor = Duration.value_of(other)
      Duration.new(@seconds / divisor, @units, @counts.map { |count| count / divisor })
    end

    def -@
      Duration.new(-@seconds, @units, @counts.map { |count| -count })
    end

    PARTS = [:years, :months, :weeks, :days, :hours, :minutes, :seconds].freeze

    def inspect
      shown = []
      PARTS.each do |unit|
        at = @units.index(unit)
        next if at.nil?

        shown << (@counts[at] == 1 ? "1 #{unit.to_s.chop}" : "#{@counts[at]} #{unit}")
      end
      return "#{@seconds} seconds" if shown.empty?
      return shown[0] if shown.length == 1
      return "#{shown[0]} and #{shown[1]}" if shown.length == 2

      "#{shown[0, shown.length - 1].join(", ")}, and #{shown[shown.length - 1]}"
    end

    # Rails parity, the overlay's rule: a Duration IS its seconds count
    # for equality, so `assert_equal 1.year, response.cache_control
    # [:max_age].to_i` (campfire's QR code test) holds against an
    # Integer. Ruby's `!=` is the negation of this.
    def ==(other)
      other.is_a?(Duration) ? @seconds == other.seconds : @seconds == other
    end

    # Ordering, the same rule: Rails' Duration compares as its seconds
    # against a Numeric or another Duration. spinel's net/http reads a
    # campfire webhook's `open_timeout = 7.seconds` as `limit <= 0`
    # before it connects, which raised "comparison of Duration with 0
    # failed" the moment #4492 let that path be reached. Spelled out
    # rather than through `Comparable` so every operator is a plain
    # method on this lane.
    def <=>(other)
      @seconds <=> (other.is_a?(Duration) ? other.seconds : other)
    end

    def coerce(other)
      [other, @seconds]
    end

    def <(other)
      (self <=> other) < 0
    end

    def <=(other)
      (self <=> other) <= 0
    end

    def >(other)
      (self <=> other) > 0
    end

    def >=(other)
      (self <=> other) >= 0
    end
  end
end
