# frozen_string_literal: true
# Emitted trees place this file beside `active_support_interval.rb`.
# The source tree keeps that one parser under `runtime/spinel/`.
begin
  require_relative "active_support_interval"
rescue LoadError
  # Source-tree fallback: the parser lives under runtime/spinel/, three
  # directories up from this overlay. Emitted trees place the sibling
  # beside this file, so the fallback never runs there. A computed path
  # stays out of the static require graph, which only resolves literals.
  rel = File.join("..", "..", "..", "active_support_interval")
  require_relative rel
end
# Native date-only parsing plus UTC-safe timestamp parsing/stamping.
#
# Dates store as YYYY-MM-DD, with no time or zone. Separately,
# Rails' sqlite3 adapter stores DateTime/Time columns as bare
# `YYYY-MM-DD HH:MM:SS[.ffffff]` TEXT with no zone marker — always
# implicitly UTC. Ruby's stdlib `Time.parse`, when a string carries no
# zone marker, defaults to the *system's local zone* instead (a
# well-known gotcha) — silently shifting every such value by the host's
# UTC offset. `apply_datetime_lowering`'s synthesized column reader
# calls `parse_db_time` instead of bare `Time.parse` so parsing is
# correct regardless of the machine's `TZ`. A string that already
# carries an explicit zone (an API-supplied value, or a timestamp
# written by a pre-`db_now` roundhouse build, which appended "Z") is
# left alone — that marker is authoritative and must not be overridden.
#
# Nil-safe: a NULL / unset column hydrates as `nil` or `""` (the
# adapter's `column_text` maps SQL NULL to `""`), and the synthesized
# reader calls this unguarded — absent storage must yield `nil`, not an
# ArgumentError out of `Time.parse("")`.
# Stdlib `time` for `Time.parse`. Safe to require here: this file is
# CRuby/JRuby-overlay-only (never part of the spinel AOT require walk),
# and requiring it locally keeps every bootstrap that chains this file
# (main.rb, or test_helper via runtime/db.rb) self-sufficient.
require "time"
require "date"

module ActiveSupport
  # Date-only storage has no clock or zone. Native Date is the authority
  # for parsing and calendar arithmetic (including >>'s one-shot clamp).
  def self.parse_db_date(str)
    return nil if str.nil? || str.empty?
    Date.iso8601(str)
  end

  def self.format_db_date(value)
    return nil if value.nil?
    return nil if value.is_a?(String) && value.empty?
    date = case value
    when Date, Time then value.to_date
    when String then Date.iso8601(value)
    else raise TypeError, "expected Date, Time or ISO date text"
    end
    date.iso8601
  end

  # Date calendar helpers (`date_*`) live only in
  # `active_support_date_parsing.rb` (date-gated package). Do not
  # redefine them here — CRuby boot re-injects that file after overlay.

  # A hydrated timestamp is parsed again each time its record is built, and
  # a record rebuilt from a cache snapshot on every request reads the same
  # TEXT every time. The UTC instant of a storage-form string is kept per
  # thread (a Hash per thread variable, cleared past DB_TIMES_CAP strings);
  # the presentation in the app's zone (`present`) runs on every call, and
  # it answers a new Time, so no caller ever holds the kept one.
  DB_TIMES_CAP = 8192

  # Zero-Regexp ASCII byte parser for canonical SQLite UTC storage timestamps:
  # `YYYY-MM-DD[ T]HH:MM:SS[.f+]`. Returns a frozen UTC `Time` or `nil` when
  # the input is non-canonical or an invalid calendar date (falling back to
  # `Time.parse`).
  def self._rh_parse_canonical_db_utc(str)
    return nil unless str.is_a?(String) && str.ascii_only?
    n = str.bytesize
    return nil if n < 19 || (n != 19 && (n < 21 || str.getbyte(19) != 46))
    return nil unless str.getbyte(4) == 45 && str.getbyte(7) == 45 &&
                      str.getbyte(13) == 58 && str.getbyte(16) == 58
    sep = str.getbyte(10)
    return nil unless sep == 32 || sep == 84

    y0 = str.getbyte(0) - 48
    y1 = str.getbyte(1) - 48
    y2 = str.getbyte(2) - 48
    y3 = str.getbyte(3) - 48
    mo0 = str.getbyte(5) - 48
    mo1 = str.getbyte(6) - 48
    d0 = str.getbyte(8) - 48
    d1 = str.getbyte(9) - 48
    h0 = str.getbyte(11) - 48
    h1 = str.getbyte(12) - 48
    mi0 = str.getbyte(14) - 48
    mi1 = str.getbyte(15) - 48
    s0 = str.getbyte(17) - 48
    s1 = str.getbyte(18) - 48
    return nil if y0 < 0 || y0 > 9 || y1 < 0 || y1 > 9 || y2 < 0 || y2 > 9 || y3 < 0 || y3 > 9 ||
                  mo0 < 0 || mo0 > 9 || mo1 < 0 || mo1 > 9 || d0 < 0 || d0 > 9 || d1 < 0 || d1 > 9 ||
                  h0 < 0 || h0 > 9 || h1 < 0 || h1 > 9 || mi0 < 0 || mi0 > 9 || mi1 < 0 || mi1 > 9 ||
                  s0 < 0 || s0 > 9 || s1 < 0 || s1 > 9

    usec = 0
    if n > 19
      scale = 100_000
      i = 20
      while i < n
        dig = str.getbyte(i) - 48
        return nil if dig < 0 || dig > 9
        if scale > 0
          usec += dig * scale
          scale /= 10
        end
        i += 1
      end
    end

    Time.utc(
      y0 * 1000 + y1 * 100 + y2 * 10 + y3,
      mo0 * 10 + mo1,
      d0 * 10 + d1,
      h0 * 10 + h1,
      mi0 * 10 + mi1,
      s0 * 10 + s1,
      usec
    ).freeze
  rescue ArgumentError
    nil
  end

  def self.parse_db_time(str)
    return nil if str.nil? || str.empty?
    times = Thread.current.thread_variable_get(:rh_db_times)
    if times.nil?
      times = {}
      Thread.current.thread_variable_set(:rh_db_times, times)
    end
    kept = times[str]
    return ActiveSupport.present(kept) unless kept.nil?
    # Fast path for the sqlite3 adapter's own storage form — bare
    # "YYYY-MM-DD HH:MM:SS[.ffffff]", no zone marker, implicitly UTC —
    # parsed directly from ASCII bytes without Regexp/MatchData allocations.
    if (utc = _rh_parse_canonical_db_utc(str))
      times.clear if times.size >= DB_TIMES_CAP
      times[-str] = utc
      return ActiveSupport.present(utc)
    end
    t = str =~ /(Z|[+-]\d\d:?\d\d)\z/ ? Time.parse(str) : Time.parse("#{str} UTC")
    # Present in the app's zone, exactly as ActiveRecord returns
    # TimeWithZone values in Time.zone: the boot sets the app's
    # config.time_zone (default UTC - Rails' default) as the runtime's
    # default zone, so rendered offsets never follow the HOST's zone,
    # while `Time.now` still does, as in Rails. Instants are
    # unchanged; only strftime/iso8601 presentation moves.
    ActiveSupport.present(t)
  end

  # A temporal column as JSON. Rails serializes an AR temporal value
  # through `TimeWithZone#as_json`, which is `xmlschema(3)` — ISO8601
  # with exactly three fractional digits and the app zone's offset
  # (`2023-05-08T05:28:49.595-05:00`). The stored TEXT is neither
  # (`2023-05-08 10:28:49.595725`, UTC, six digits), so serializing the
  # raw column value is a different document; /hottest's JSON is a
  # parity route and locks these bytes.
  #
  # `parse_db_time` above already lands the instant in the app's zone,
  # so `xmlschema(3)` is the whole formatting rule.
  def self.json_time(str)
    t = parse_db_time(str)
    return nil if t.nil?
    t.xmlschema(3)
  end

  # ---- THE TEST CLOCK ------------------------------------------------
  #
  # `ActiveSupport.now` is the ONE time read in this runtime. Every
  # other one calls it — `db_now` below, `Duration#ago`/`#from_now`
  # beside it — so `travel_to` in the test harness can move the clock
  # for the whole app with a single write, and a model does not have to
  # know it is under test.
  #
  # ActiveSupport's own `TimeHelpers` do this by stubbing `Time.now`,
  # which needs a reopened built-in; the shared runtime cannot reopen
  # one, and spinel AOT cannot stub at all. A module function every
  # caller already routes through is the same seam without either.
  #
  # An ARRAY, not a module ivar: `TRANSPORTS` in broadcasts.rb holds
  # mutable module state the same way, and the literal `[0]` is what
  # pins the element type for spinel.
  #
  # PRODUCTION IS ZERO. Nothing outside the harness ever calls
  # `travel`, so `now` is `Time.now` plus a constant-folded 0.
  TRAVEL_OFFSET = [0]

  def self.travel_offset
    TRAVEL_OFFSET[0]
  end

  # `freeze_time`'s instant, whole seconds since the epoch; 0 = the
  # clock runs. Rails' `freeze_time` stubs `Time.now` to one value, so
  # two reads inside the block are EQUAL — an offset alone keeps
  # ticking between them.
  FROZEN_AT = [0]

  # Whole seconds relative to the real clock. `travel(0)` is Rails'
  # `travel_back`, which the harness runs after every test; it thaws a
  # frozen clock too.
  def self.travel(seconds)
    TRAVEL_OFFSET.clear
    TRAVEL_OFFSET << seconds
    FROZEN_AT.clear
    FROZEN_AT << 0
  end

  # Stop the clock at `seconds` (the harness's `freeze_time`). Not `freeze`: that is Module#freeze, which a gem calls on any class value.
  def self.freeze_clock(seconds)
    FROZEN_AT.clear
    FROZEN_AT << seconds
  end

  def self.clock
    frozen = FROZEN_AT[0]
    return Time.at(frozen) if frozen != 0
    Time.now + TRAVEL_OFFSET[0]
  end

  def self.now
    ActiveSupport.present(clock)
  end

  # Write-side sibling of `parse_db_time`: current UTC time in Rails'
  # exact storage form — "YYYY-MM-DD HH:MM:SS.ffffff", space separator,
  # zero-padded 6-digit fractional seconds, no zone marker (implicitly
  # UTC, matching what Rails' sqlite3 adapter writes byte-for-byte).
  # `fill_timestamps` stamps with this so a column's TEXT values stay
  # homogeneous — and lexicographically ordered — when a
  # roundhouse-emitted app shares a database with a real Rails app.
  # `getutc` (non-mutating); sprintf over strftime's `%6N` because
  # plain integer fields are the most portable surface across
  # CRuby/JRuby.
  def self.db_now
    t = ActiveSupport.now.getutc
    format(
      "%04d-%02d-%02d %02d:%02d:%02d.%06d",
      t.year, t.month, t.day, t.hour, t.min, t.sec, t.usec
    )
  end

  # Normalize a temporal-writer value into the canonical storage form
  # above. Time → stamped; nil → nil (a nullable column being cleared:
  # `self.banned_at = nil`); String passes through untouched (already
  # canonical, or carries its own zone marker — same trust the readers
  # give the column). The synthesized model writers (`banned_at=`)
  # route every store through this so column TEXT stays homogeneous
  # and lexicographically ordered.
  def self.format_db_time(value)
    return nil if value.nil?
    if value.is_a?(Time)
      t = value.getutc
      return format(
        "%04d-%02d-%02d %02d:%02d:%02d.%06d",
        t.year, t.month, t.day, t.hour, t.min, t.sec, t.usec
      )
    end
    value
  end

  def self.parse_time(str)
    Time.parse(str, clock)
  end

  # Not `Time.parse`: ActiveSupport's `TimeZone#parse` answers nil for no date and lands an offset in the app's zone.
  # ActiveSupport's `String#in_time_zone`, `Time.zone.parse(self)`: a nil
  # receiver has no such method, as in Rails.
  def self.string_in_time_zone(str)
    raise NoMethodError, "undefined method 'in_time_zone' for nil" if str.nil?
    zone_parse(str)
  end

  def self.zone_parse(str)
    parts = Date._parse(str, false)
    return nil if parts.empty?
    return ActiveSupport.present(Time.at(parts[:seconds] + parts.fetch(:sec_fraction, 0))) if parts[:seconds]
    now = ActiveSupport.now
    year = parts.fetch(:year, now.year)
    mon = parts.fetch(:mon, now.month)
    mday = parts.fetch(:mday, parts[:year] || parts[:mon] ? 1 : now.day)
    sec = parts.fetch(:sec, 0) + parts.fetch(:sec_fraction, 0)
    unless parts[:offset]
      return ActiveSupport.local_time(year, mon, mday, parts.fetch(:hour, 0), parts.fetch(:min, 0), sec.to_i, ((sec - sec.to_i) * 1_000_000_000).to_i)
    end
    ActiveSupport.present(Time.new(year, mon, mday, parts.fetch(:hour, 0), parts.fetch(:min, 0), sec, parts[:offset]))
  end

  # ActiveModel::Type::DateTime#cast (Rails 8.1), for an `attribute :x, :datetime` writer: the strict
  # `Time.new` read first, then `Date._parse`. `is_utc?` is `Time.zone_default.name == "UTC"`, so only
  # config.time_zone `"UTC"` is UTC. `GMT` and `Etc/UTC` are other names and take `Time.local`, the host
  # process zone. Boot does not pin `ENV["TZ"]`.
  def self.cast_datetime(value)
    return nil if value.nil?
    return value unless value.is_a?(String)
    return nil if value.empty?
    utc = Rails.application.config_time_zone == "UTC"
    if value.include?("-")
      begin
        return utc ? Time.new(value, in: "UTC") : Time.new(value)
      rescue ArgumentError
      end
    end
    parts = begin
      Date._parse(value)
    rescue ArgumentError
      nil
    end
    return nil if parts.nil?
    year, mon, mday, hour, min, sec, offset = parts.values_at(:year, :mon, :mday, :hour, :min, :sec, :offset)
    usec = parts[:sec_fraction] ? (parts[:sec_fraction] * 1_000_000).to_i : 0
    return nil if year.nil? || (year == 0 && mon == 0 && mday == 0)
    if offset
      t = Time.utc(year, mon, mday, hour, min, sec, usec) rescue nil
      return nil if t.nil?
      t -= offset unless offset == 0
      utc ? t : t.getlocal
    elsif utc
      Time.utc(year, mon, mday, hour, min, sec, usec) rescue nil
    else
      Time.local(year, mon, mday, hour, min, sec, usec) rescue nil
    end
  end

  # ActiveModel::Type::Date#cast (Rails 8.1), for an `attribute :x, :date` writer.
  def self.cast_date(value)
    return nil if value.nil?
    if value.is_a?(::String)
      return nil if value.empty?
      if /\A(\d{4})-(\d\d)-(\d\d)\z/.match(value)
        # In parentheses: a `rescue` after `return` takes the return with it, and the method goes on.
        return (::Date.new($1.to_i, $2.to_i, $3.to_i) rescue nil)
      end
      parts = begin
        ::Date._parse(value, false)
      rescue ArgumentError
        nil
      end
      return nil if parts.nil?
      year, mon, mday = parts.values_at(:year, :mon, :mday)
      return nil if year.nil? || mon.nil? || mday.nil? || (year == 0 && mon == 0 && mday == 0)
      return (::Date.new(year, mon, mday) rescue nil)
    end
    return value.to_date if value.respond_to?(:to_date)
    value
  end

  def self.resolve_zone_local(data, y, mo, d, h, mi, s, nsec)
    guess = Time.utc(y, mo, d, h, mi, s).to_i
    fast_off = data.respond_to?(:_rh_offset_at)
    o_guess = fast_off ? data._rh_offset_at(guess) : data.offset_at(guess)
    epoch = guess - (fast_off ? data._rh_offset_at(guess - o_guess) : data.offset_at(guess - o_guess))
    o_epoch = fast_off ? data._rh_offset_at(epoch) : data.offset_at(epoch)
    if epoch + o_epoch != guess
      # Spring-forward DST gap (e.g. 02:30 in America/New_York): advance by
      # an hour until the wall time exists, matching Rails' TimeWithZone.
      later = guess
      tries = 0
      while epoch + o_epoch != later && tries < 24
        later += 3600
        ol = fast_off ? data._rh_offset_at(later) : data.offset_at(later)
        epoch = later - (fast_off ? data._rh_offset_at(later - ol) : data.offset_at(later - ol))
        o_epoch = fast_off ? data._rh_offset_at(epoch) : data.offset_at(epoch)
        tries += 1
      end
    else
      # Fall-back repeated wall time: prefer the earlier (daylight) instant.
      [3600, 1800].each do |step|
        earlier = epoch - step
        oe = fast_off ? data._rh_offset_at(earlier) : data.offset_at(earlier)
        if earlier + oe == guess
          epoch = earlier
          break
        end
      end
    end
    ActiveSupport.present_in_zone(Time.at(epoch, nsec, :nsec), data)
  end

  # Zero-Regexp ASCII parser for canonical ISO-8601 / SQL timestamps in
  # `TimeZone#parse`: `YYYY-MM-DD[ T]HH:MM:SS[.f+][Z|z|[+-]HH:?MM]?`.
  # Returns nil for any non-canonical input so the caller falls back to `Date._parse`.
  def self._rh_parse_zone_canonical(str, data)
    return nil unless str.is_a?(String) && str.ascii_only?
    n = str.bytesize
    return nil if n < 19
    return nil unless str.getbyte(4) == 45 && str.getbyte(7) == 45 &&
                      str.getbyte(13) == 58 && str.getbyte(16) == 58
    sep = str.getbyte(10)
    return nil unless sep == 32 || sep == 84

    y0 = str.getbyte(0) - 48
    y1 = str.getbyte(1) - 48
    y2 = str.getbyte(2) - 48
    y3 = str.getbyte(3) - 48
    mo0 = str.getbyte(5) - 48
    mo1 = str.getbyte(6) - 48
    d0 = str.getbyte(8) - 48
    d1 = str.getbyte(9) - 48
    h0 = str.getbyte(11) - 48
    h1 = str.getbyte(12) - 48
    mi0 = str.getbyte(14) - 48
    mi1 = str.getbyte(15) - 48
    s0 = str.getbyte(17) - 48
    s1 = str.getbyte(18) - 48
    return nil if y0 < 0 || y0 > 9 || y1 < 0 || y1 > 9 || y2 < 0 || y2 > 9 || y3 < 0 || y3 > 9 ||
                  mo0 < 0 || mo0 > 9 || mo1 < 0 || mo1 > 9 || d0 < 0 || d0 > 9 || d1 < 0 || d1 > 9 ||
                  h0 < 0 || h0 > 9 || h1 < 0 || h1 > 9 || mi0 < 0 || mi0 > 9 || mi1 < 0 || mi1 > 9 ||
                  s0 < 0 || s0 > 9 || s1 < 0 || s1 > 9

    year = y0 * 1000 + y1 * 100 + y2 * 10 + y3
    mon = mo0 * 10 + mo1
    mday = d0 * 10 + d1
    hour = h0 * 10 + h1
    min = mi0 * 10 + mi1
    sec = s0 * 10 + s1
    return nil if mon < 1 || mon > 12 || mday < 1 || mday > 31 || hour > 23 || min > 59 || sec > 59

    pos = 19
    nsec = 0
    if pos < n && str.getbyte(pos) == 46
      pos += 1
      frac_start = pos
      scale = 100_000_000
      while pos < n
        dig = str.getbyte(pos) - 48
        break if dig < 0 || dig > 9
        return nil if scale == 0
        nsec += dig * scale
        scale /= 10
        pos += 1
      end
      return nil if pos == frac_start
    end

    if pos == n
      if data.respond_to?(:_rh_canonical_utc?) && data._rh_canonical_utc?
        return nsec == 0 ? Time.utc(year, mon, mday, hour, min, sec) :
               (nsec % 1000 == 0 ? Time.utc(year, mon, mday, hour, min, sec, nsec / 1000) :
                                   Time.utc(year, mon, mday, hour, min, sec, Rational(nsec, 1000)))
      end
      return ActiveSupport.resolve_zone_local(data, year, mon, mday, hour, min, sec, nsec)
    end

    zb = str.getbyte(pos)
    if (zb == 90 || zb == 122) && pos + 1 == n
      t = nsec == 0 ? Time.utc(year, mon, mday, hour, min, sec) :
          (nsec % 1000 == 0 ? Time.utc(year, mon, mday, hour, min, sec, nsec / 1000) :
                              Time.utc(year, mon, mday, hour, min, sec, Rational(nsec, 1000)))
      return ActiveSupport.present_in_zone(t, data)
    end

    if zb == 43 || zb == 45
      sign = zb == 43 ? 1 : -1
      rem = n - (pos + 1)
      if rem == 5 && str.getbyte(pos + 3) == 58
        oh0 = str.getbyte(pos + 1) - 48
        oh1 = str.getbyte(pos + 2) - 48
        om0 = str.getbyte(pos + 4) - 48
        om1 = str.getbyte(pos + 5) - 48
      elsif rem == 4
        oh0 = str.getbyte(pos + 1) - 48
        oh1 = str.getbyte(pos + 2) - 48
        om0 = str.getbyte(pos + 3) - 48
        om1 = str.getbyte(pos + 4) - 48
      else
        return nil
      end
      return nil if oh0 < 0 || oh0 > 9 || oh1 < 0 || oh1 > 9 || om0 < 0 || om0 > 9 || om1 < 0 || om1 > 9
      oh = oh0 * 10 + oh1
      om = om0 * 10 + om1
      return nil if oh > 23 || om > 59
      off = sign * (oh * 3600 + om * 60)
      sec_arg = nsec == 0 ? sec : sec + Rational(nsec, 1_000_000_000)
      return ActiveSupport.present_in_zone(Time.new(year, mon, mday, hour, min, sec_arg, off), data)
    end

    nil
  rescue ArgumentError
    nil
  end

  class TimeZone
    unless respond_to?(:[])
      def self.[](name)
        lookup(name)
      end
    end

    unless method_defined?(:local)
      def local(*args)
        t = Time.utc(*args)
        ActiveSupport.resolve_zone_local(@data, t.year, t.month, t.day, t.hour, t.min, t.sec, t.nsec)
      end
    end

    def parse(str, now = self.now)
      fast = ActiveSupport._rh_parse_zone_canonical(str, @data)
      return fast unless fast.nil?
      parts = Date._parse(str.to_s, false)
      return nil if parts.empty?
      return ActiveSupport.present_in_zone(Time.at(parts[:seconds] + parts.fetch(:sec_fraction, 0)), @data) if parts[:seconds]
      year = parts.fetch(:year, now.year)
      mon = parts.fetch(:mon, now.month)
      mday = parts.fetch(:mday, parts[:year] || parts[:mon] ? 1 : now.day)
      sec = parts.fetch(:sec, 0) + parts.fetch(:sec_fraction, 0)
      unless parts[:offset]
        nsec = ((sec - sec.to_i) * 1_000_000_000).to_i
        return ActiveSupport.resolve_zone_local(@data, year, mon, mday, parts.fetch(:hour, 0), parts.fetch(:min, 0), sec.to_i, nsec)
      end
      ActiveSupport.present_in_zone(Time.new(year, mon, mday, parts.fetch(:hour, 0), parts.fetch(:min, 0), sec, parts[:offset]), @data)
    end
  end
end

class Time
  unless respond_to?(:zone)
    def self.zone
      data = ActiveSupport.current_zone
      return nil if data.nil?
      pair = Thread.current[:rh_time_zone_name]
      name = if pair && pair[0].equal?(data)
        pair[1]
      elsif data.equal?(ActiveSupport::DEFAULT_ZONE[0])
        Rails.application.config_time_zone
      else
        # As `use_zone` was given it.
        Thread.current[:rh_time_zone_label] || data.name
      end
      ActiveSupport::TimeZone.new(name, data)
    end

    def self.zone=(value)
      prev = Thread.current[:rh_time_zone]
      if value.nil?
        ActiveSupport._rh_note_thread_tz_change(prev, nil) if ActiveSupport.respond_to?(:_rh_note_thread_tz_change)
        Thread.current[:rh_time_zone] = nil
        Thread.current[:rh_time_zone_name] = nil
      else
        display = value.is_a?(ActiveSupport::TimeZone) ? value.name : value.to_s
        data = ActiveSupport.find_zone!(display)
        ActiveSupport._rh_note_thread_tz_change(prev, data) if ActiveSupport.respond_to?(:_rh_note_thread_tz_change)
        Thread.current[:rh_time_zone] = data
        Thread.current[:rh_time_zone_name] = [data, display]
      end
    end
  end
end

# Rails' `Time#in_time_zone(zone = Time.zone)` and `Time#time_zone` for
# dynamic/untyped Time values (e.g. Data/Struct fields or plucked timestamps).
class Time
  unless method_defined?(:in_time_zone)
    def in_time_zone(zone = :__rh_current_zone)
      # Rails' explicit nil keeps the Time as it is; only an omitted zone is the current one. Not `ActiveSupport.zone`,
      # which the runtime does not define: a nil zone name is `ActiveSupport.in_time_zone`'s own current zone.
      return self if zone.nil?
      zone_name = if zone == :__rh_current_zone
        nil
      elsif zone.respond_to?(:name)
        zone.name
      else
        zone.to_s
      end
      ActiveSupport.in_time_zone(self, zone_name)
    end
  end

  unless method_defined?(:time_zone)
    def time_zone
      z = ActiveSupport.const_defined?(:RH_TIME_ZONES) ? ActiveSupport::RH_TIME_ZONES[self] : nil
      zname = z.nil? ? nil : (z.is_a?(String) ? z : z.name)
      zname = nil if !zname.nil? && utc? && !ActiveSupport::JSON.utc_zone_name?(zname)
      name = if !zname.nil?
        zname
      elsif utc?
        "UTC"
      elsif ActiveSupport.respond_to?(:current_zone) && (cur = ActiveSupport.current_zone)
        cur.name
      else
        "UTC"
      end
      zone_name = name || "UTC"
      tz = ActiveSupport::TimeZone.lookup(zone_name)
      if tz.nil? && ActiveSupport.respond_to?(:resolve_stored_zone)
        data = (ActiveSupport.resolve_stored_zone(zone_name) rescue nil)
        tz = ActiveSupport::TimeZone.new(zone_name, data) unless data.nil?
      end
      tz || ActiveSupport::TimeZone.lookup("UTC")
    end
  end
end

# Preserve explicit non-UTC zones stored in `ActiveSupport::RH_TIME_ZONES`
# across `Time#dup`, `Time#clone`, and `Marshal.dump`/`Marshal.load` without
# attaching `FL_EXIVAR` instance variables to `Time` instances.
module RoundhouseTimeZoneLifecycle
  def initialize_copy(orig)
    super
    if ActiveSupport.const_defined?(:RH_TIME_ZONES) && !(zone = ActiveSupport::RH_TIME_ZONES[orig]).nil?
      ActiveSupport::RH_TIME_ZONES[self] = zone
    end
  end

  private

  def _dump(limit = -1)
    dumped = super
    return dumped unless ActiveSupport.const_defined?(:RH_TIME_ZONES)
    zone = ActiveSupport::RH_TIME_ZONES[self]
    return dumped if zone.nil?
    tagged = dumped.dup
    tagged.instance_variable_set(:@__rh_z, zone.is_a?(String) ? zone : zone.name)
    tagged
  end
end

module RoundhouseTimeZoneLoad
  def _load(str)
    if str.instance_variable_defined?(:@__rh_z)
      zname = str.instance_variable_get(:@__rh_z)
      base = str.dup
      base.remove_instance_variable(:@__rh_z)
      t = super(base)
      if ActiveSupport.const_defined?(:RH_TIME_ZONES)
        ActiveSupport::RH_TIME_ZONES[t] = ActiveSupport.respond_to?(:retain_time_zone_name) ? ActiveSupport.retain_time_zone_name(zname) : zname
      end
      t
    else
      super
    end
  end
end

::Time.prepend(RoundhouseTimeZoneLifecycle)
::Time.singleton_class.prepend(RoundhouseTimeZoneLoad)

class Date
  class << self
    unless method_defined?(:current)
      def current
        if defined?(Time) && Time.respond_to?(:zone) && (z = Time.zone)
          t = z.now
          Date.new(t.year, t.month, t.day)
        else
          today
        end
      end
    end

    unless method_defined?(:tomorrow)
      def tomorrow
        current + 1
      end
    end

    unless method_defined?(:yesterday)
      def yesterday
        current - 1
      end
    end
  end
end
