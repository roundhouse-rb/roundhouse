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
    # Not `Date.iso8601`, which raises for what a form may hold: Rails reads `Jan 2 2026`, and nil from `2026-02-30`.
    when String then cast_date(value)
    # `params[:day]` of `day[x]=1`.
    when Hash then nil
    else raise TypeError, "expected Date, Time or date text"
    end
    date.nil? ? nil : date.iso8601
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
  RH_EMPTY_ARRAY = [].freeze
  _rh_db_times_cap_env = ENV["ROUNDHOUSE_DB_TIMES_CAP"].to_i
  DB_TIMES_CAP = _rh_db_times_cap_env > 0 ? _rh_db_times_cap_env : 8192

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
  # Zero-Time ASCII byte formatter for canonical SQLite UTC timestamps
  # (`YYYY-MM-DD[ T]HH:MM:SS[.f+]`). Returns `nil` when `raw` is non-canonical
  # or `digits > 6` so callers fall back to `parse_db_time` + `iso8601`.
  def self._rh_format_canonical_db_utc_iso8601(raw, digits)
    return nil unless raw.is_a?(String) && raw.ascii_only?
    n = raw.bytesize
    return nil if n < 19 || (n != 19 && (n < 21 || raw.getbyte(19) != 46))
    return nil unless raw.getbyte(4) == 45 && raw.getbyte(7) == 45 &&
                      raw.getbyte(13) == 58 && raw.getbyte(16) == 58
    sep = raw.getbyte(10)
    return nil unless sep == 32 || sep == 84

    y0 = raw.getbyte(0) - 48
    y1 = raw.getbyte(1) - 48
    y2 = raw.getbyte(2) - 48
    y3 = raw.getbyte(3) - 48
    mo0 = raw.getbyte(5) - 48
    mo1 = raw.getbyte(6) - 48
    d0 = raw.getbyte(8) - 48
    d1 = raw.getbyte(9) - 48
    h0 = raw.getbyte(11) - 48
    h1 = raw.getbyte(12) - 48
    mi0 = raw.getbyte(14) - 48
    mi1 = raw.getbyte(15) - 48
    s0 = raw.getbyte(17) - 48
    s1 = raw.getbyte(18) - 48
    return nil if y0 < 0 || y0 > 9 || y1 < 0 || y1 > 9 || y2 < 0 || y2 > 9 || y3 < 0 || y3 > 9 ||
                  mo0 < 0 || mo0 > 9 || mo1 < 0 || mo1 > 9 || d0 < 0 || d0 > 9 || d1 < 0 || d1 > 9 ||
                  h0 < 0 || h0 > 9 || h1 < 0 || h1 > 9 || mi0 < 0 || mi0 > 9 || mi1 < 0 || mi1 > 9 ||
                  s0 < 0 || s0 > 9 || s1 < 0 || s1 > 9
    mo = mo0 * 10 + mo1
    day = d0 * 10 + d1
    hr = h0 * 10 + h1
    mn = mi0 * 10 + mi1
    sc = s0 * 10 + s1
    return nil if mo < 1 || mo > 12 || day < 1 || day > 31 || hr > 23 || mn > 59 || sc > 59
    if day > 28
      year = y0 * 1000 + y1 * 100 + y2 * 10 + y3
      max_day = case mo
                when 2 then ((year % 4 == 0 && year % 100 != 0) || year % 400 == 0) ? 29 : 28
                when 4, 6, 9, 11 then 30
                else 31
                end
      return nil if day > max_day
    end
    if n > 19
      i = 20
      while i < n
        dig = raw.getbyte(i) - 48
        return nil if dig < 0 || dig > 9
        i += 1
      end
    end

    if digits <= 0
      out = raw.byteslice(0, 19)
      out.setbyte(10, 84)
      out << "Z"
      return out
    end
    return nil if digits > 6
    out = raw.byteslice(0, 19)
    out.setbyte(10, 84)
    out << "."
    avail = n > 20 ? (n - 20) : 0
    if avail >= digits
      out << raw.byteslice(20, digits)
    else
      out << raw.byteslice(20, avail) if avail > 0
      out << ("0" * (digits - avail))
    end
    out << "Z"
    out
  end

  # Zero-Time UTC ISO-8601 formatter when the caller explicitly requests `.utc.iso8601(digits)`
  # (independent of `Time.zone`).
  def self._raw_db_time_utc_iso8601(raw, digits = 0)
    return nil if raw.nil? || (raw.is_a?(String) && raw.empty?)
    d = digits.to_i
    if raw.is_a?(String) && d <= 6
      fast = _rh_format_canonical_db_utc_iso8601(raw, d)
      return fast unless fast.nil?
    end
    t = raw.is_a?(Time) ? raw.getutc : parse_db_time(raw.to_s)&.getutc
    return nil if t.nil?
    d > 0 ? t.iso8601(d) : t.iso8601
  end

  # Zero-Time ISO-8601 formatter for DB timestamps in the active zone (fast path
  # when the active zone is canonical UTC and `@__rh_thread_tz_depth == 0`).
  def self._raw_db_time_to_iso8601(raw, digits = 0)
    return nil if raw.nil? || (raw.is_a?(String) && raw.empty?)
    d = digits.to_i
    if raw.is_a?(String) && d <= 6 && respond_to?(:_rh_canonical_utc_now?) && _rh_canonical_utc_now?
      fast = _rh_format_canonical_db_utc_iso8601(raw, d)
      return fast unless fast.nil?
    end
    t = raw.is_a?(Time) ? ActiveSupport.present_db(raw) : parse_db_time(raw.to_s)
    return nil if t.nil?
    d > 0 ? t.iso8601(d) : t.iso8601
  end

  # Zero-Time Rails JSON timestamp formatter (`xmlschema(3)`).
  def self._raw_db_time_to_json(raw)
    return nil if raw.nil? || (raw.is_a?(String) && raw.empty?)
    if raw.is_a?(String) && respond_to?(:_rh_canonical_utc_now?) && _rh_canonical_utc_now?
      fast = _rh_format_canonical_db_utc_iso8601(raw, 3)
      return fast unless fast.nil?
    end
    t = raw.is_a?(Time) ? ActiveSupport.present_db(raw) : parse_db_time(raw.to_s)
    return nil if t.nil?
    t.xmlschema(3)
  end

  # Zero-Enumerator scan for the first non-blank line of `text`, matching
  # `text.to_s.each_line.map(&:strip).find(&:present?)` (when `stripped == true`)
  # or `text.to_s.each_line.find { |l| l.strip.present? }` (when `stripped == false`).
  def self._rh_first_present_line(text, stripped = true)
    s = text.is_a?(String) ? text : text.to_s
    len = s.bytesize
    return nil if len == 0
    unless $/ == "\n"
      return stripped ? s.each_line.map(&:strip).find { |l| ActiveSupport.present?(l) } : s.each_line.find { |l| ActiveSupport.present?(l.strip) }
    end
    pos = 0
    while pos < len
      nl = s.byteindex("\n", pos)
      end_pos = nl.nil? ? len : (nl + 1)
      seg_len = end_pos - pos
      # Fast ASCII check: scan for any non-ASCII-whitespace byte in [pos, end_pos).
      i = pos
      has_non_ws = false
      non_ascii = false
      while i < end_pos
        b = s.getbyte(i)
        if b > 32
          if b < 128
            has_non_ws = true
            break
          else
            non_ascii = true
            break
          end
        elsif b != 32 && b != 9 && b != 10 && b != 13 && b != 11 && b != 12 && b != 0
          has_non_ws = true
          break
        end
        i += 1
      end
      if has_non_ws
        line = s.byteslice(pos, seg_len)
        return stripped ? line.strip : line
      elsif non_ascii
        line = s.byteslice(pos, seg_len)
        st = line.strip
        if ActiveSupport.present?(st)
          return stripped ? st : line
        end
      end
      pos = end_pos
    end
    nil
  end

  # Single-pass tokenizer for `text.to_s.split(sep).map { |x| x.strip.downcase }.reject(&:blank?).uniq`,
  # interning normalized ASCII tokens (and short comma-delimited tag strings)
  # per thread to avoid per-row String/loop allocations.
  _rh_tok_cap_env = ENV["ROUNDHOUSE_TOKEN_INTERN_CAP"].to_i
  RH_TOKEN_INTERN_CAP = _rh_tok_cap_env > 0 ? _rh_tok_cap_env : 4096
  _rh_split_cap_env = ENV["ROUNDHOUSE_SPLIT_LINE_CAP"].to_i
  RH_SPLIT_LINE_CAP = _rh_split_cap_env > 0 ? _rh_split_cap_env : 2048
  RH_SPLIT_LINE_MAX_BYTES = 256

  def self._rh_split_normalized_uniq(text, sep = ",")
    s = text.is_a?(String) ? text : text.to_s
    return [] if s.empty?
    return s.split(sep).map { |t| t.strip.downcase }.reject { |t| ActiveSupport.blank?(t) }.uniq unless sep.bytesize == 1 && sep != " " && s.ascii_only?
    len = s.bytesize
    use_line_cache = (sep == "," && len <= RH_SPLIT_LINE_MAX_BYTES)
    line_cache = nil
    if use_line_cache
      line_cache = Thread.current.thread_variable_get(:rh_split_lines)
      if line_cache.nil?
        line_cache = {}
        Thread.current.thread_variable_set(:rh_split_lines, line_cache)
      elsif (cached_list = line_cache[s])
        return cached_list.map(&:dup)
      end
    end
    intern = Thread.current.thread_variable_get(:rh_split_tokens)
    if intern.nil?
      intern = {}
      Thread.current.thread_variable_set(:rh_split_tokens, intern)
    end
    out = []
    seen = {}
    pos = 0
    while pos <= len
      nxt = s.byteindex(sep, pos)
      seg_end = nxt.nil? ? len : nxt
      a = pos
      b = seg_end
      while a < b
        c = s.getbyte(a)
        break unless c == 32 || c == 9 || c == 10 || c == 13 || c == 11 || c == 12 || c == 0
        a += 1
      end
      while b > a
        c = s.getbyte(b - 1)
        break unless c == 32 || c == 9 || c == 10 || c == 13 || c == 11 || c == 12 || c == 0
        b -= 1
      end
      if b > a
        raw_tok = (a == 0 && b == len) ? s : s.byteslice(a, b - a)
        hit = intern[raw_tok]
        if hit.nil?
          norm = raw_tok.downcase
          if !norm.empty?
            intern.clear if intern.size >= RH_TOKEN_INTERN_CAP
            hit = -norm
            intern[-raw_tok] = hit
          end
        end
        if !hit.nil? && !seen.key?(hit)
          seen[hit] = true
          out << hit.dup
        end
      end
      break if nxt.nil?
      pos = nxt + 1
    end
    if use_line_cache
      line_cache.clear if line_cache.size >= RH_SPLIT_LINE_CAP
      line_cache[-s] = out.map { |t| -t }.freeze
    end
    out
  end

  # Prefiltered regex scan for constant regexps with statically required
  # literal substrings. Avoids `Enumerator` allocation when `full_match` is
  # true (`to_enum(:scan, re).map { Regexp.last_match[0] }`) and skips Onigmo
  # altogether via C `String#include?` when the required substring is absent.
  def self._rh_scan_prefiltered(text, re, exact_lit, ci_re, full_match)
    s = text.is_a?(String) ? text : text.to_s
    return [] if s.empty?
    if s.ascii_only? || ::Encoding.compatible?(s, re)
      return [] if exact_lit && !s.include?(exact_lit)
      return [] if ci_re && !ci_re.match?(s)
    end
    if full_match.equal?(:match)
      return s.to_enum(:scan, re).map { ::Regexp.last_match } unless s.ascii_only?
      out = []
      s.scan(re) { out << ::Regexp.last_match }
      return out
    end
    return s.scan(re) unless full_match
    return s.to_enum(:scan, re).map { ::Regexp.last_match[0] } unless s.ascii_only?
    out = []
    s.scan(re) { out << ::Regexp.last_match[0] }
    out
  end

  RH_PURE_MEMO_MISS = ::Object.new.freeze
  _rh_pm_cap_env = ENV["ROUNDHOUSE_PURE_MEMO_CAP"].to_i
  RH_PURE_MEMO_CAP = _rh_pm_cap_env > 0 ? _rh_pm_cap_env : 512
  RH_PURE_MEMO_MAX_ARGS = 4
  RH_PURE_MEMO_MAX_ARG_BYTES = 1_024
  RH_PURE_MEMO_MAX_TOTAL_BYTES = 1_024
  RH_PURE_MEMO_EMPTY_MAX_BYTES = 128

  # Look up a pure class-method call in `Fiber[:__rh_pure_memo]`.
  # Returns `RH_PURE_MEMO_MISS` on miss, unmaterialized sentinel (`true`),
  # missing tag sub-table, or args outside the cheap memo budget — doing
  # zero Array allocations and zero SipHash work on the miss/skip paths.
  # Deep-copy supported mutable values for pure-memo isolation so callers
  # mutating returned Strings/Arrays/Hashes cannot corrupt cached entries.
  # Returns `RH_PURE_MEMO_MISS` if `val` contains an uncopyable mutable object.
  RH_PURE_MEMO_CLONE_BUDGET = 256

  def self._rh_pure_memo_clone(val, seen = nil, budget = nil)
    return val if val.nil? || val.equal?(true) || val.equal?(false) ||
                  val.instance_of?(::Integer) || val.instance_of?(::Float) || val.instance_of?(::Symbol)
    budget ||= [RH_PURE_MEMO_CLONE_BUDGET]
    if val.instance_of?(::String)
      return val if val.frozen?
      return seen[val] if seen && seen.key?(val)
      return RH_PURE_MEMO_MISS if (budget[0] -= 1) < 0
      copy = val.dup
      seen[val] = copy if seen
      return copy
    end
    if val.instance_of?(::Array)
      if seen && seen.key?(val)
        return seen[val]
      end
      n = val.length
      return RH_PURE_MEMO_MISS if (budget[0] -= (1 + n)) < 0
      seen ||= {}.compare_by_identity
      out = ::Array.new(n)
      seen[val] = out
      i = 0
      while i < n
        c = _rh_pure_memo_clone(val[i], seen, budget)
        return RH_PURE_MEMO_MISS if c.equal?(RH_PURE_MEMO_MISS)
        out[i] = c
        i += 1
      end
      return val.frozen? ? out.freeze : out
    end
    if val.instance_of?(::Hash)
      return RH_PURE_MEMO_MISS unless val.default_proc.nil?
      if seen && seen.key?(val)
        return seen[val]
      end
      return RH_PURE_MEMO_MISS if (budget[0] -= (1 + val.size)) < 0
      seen ||= {}.compare_by_identity
      out = {}
      seen[val] = out
      unless val.default.nil?
        cd = _rh_pure_memo_clone(val.default, seen, budget)
        return RH_PURE_MEMO_MISS if cd.equal?(RH_PURE_MEMO_MISS)
        out.default = cd
      end
      val.each do |k, v|
        ck = _rh_pure_memo_clone(k, seen, budget)
        cv = _rh_pure_memo_clone(v, seen, budget)
        return RH_PURE_MEMO_MISS if ck.equal?(RH_PURE_MEMO_MISS) || cv.equal?(RH_PURE_MEMO_MISS)
        out[ck] = cv
      end
      return val.frozen? ? out.freeze : out
    end
    return val if defined?(::Data) && val.is_a?(::Data) && val.frozen?
    RH_PURE_MEMO_MISS
  end

  def self._rh_pure_memo_get(memo, tag, args)
    return RH_PURE_MEMO_MISS if memo.equal?(true)
    sub = memo[tag]
    return RH_PURE_MEMO_MISS if sub.nil?
    if !args.instance_of?(::Array)
      unless args.nil? || (args.instance_of?(::String) && args.encoding.equal?(::Encoding::UTF_8) && args.bytesize <= RH_PURE_MEMO_MAX_TOTAL_BYTES)
        return RH_PURE_MEMO_MISS
      end
      hit = sub.fetch(args, RH_PURE_MEMO_MISS)
      return RH_PURE_MEMO_MISS if hit.equal?(RH_PURE_MEMO_MISS)
      return _rh_pure_memo_clone(hit)
    end
    n = args.length
    return RH_PURE_MEMO_MISS if n == 0 || n > RH_PURE_MEMO_MAX_ARGS
    total = 0
    i = 0
    while i < n
      a = args[i]
      if a.instance_of?(::String)
        return RH_PURE_MEMO_MISS unless a.encoding.equal?(::Encoding::UTF_8)
        total += a.bytesize
        return RH_PURE_MEMO_MISS if total > RH_PURE_MEMO_MAX_TOTAL_BYTES
      elsif !a.nil?
        return RH_PURE_MEMO_MISS
      end
      i += 1
    end
    hit = sub.fetch(args, RH_PURE_MEMO_MISS)
    return RH_PURE_MEMO_MISS if hit.equal?(RH_PURE_MEMO_MISS)
    _rh_pure_memo_clone(hit)
  end

  # Store a pure class-method result in `Fiber[:__rh_pure_memo]`, lazily
  # creating the Hash when `memo` is the sentinel `true`. Skips empty Array
  # results for multi-arg or large inputs (where literal prefilters already
  # reject in nanoseconds, avoiding SipHash + String dup overhead on 0%-hit
  # scans like full-board API exports).
  def self._rh_pure_memo_put(memo, tag, args, val)
    if !args.instance_of?(::Array)
      if args.instance_of?(::String)
        return val unless args.encoding.equal?(::Encoding::UTF_8)
        sz = args.bytesize
        return val if sz > RH_PURE_MEMO_MAX_TOTAL_BYTES
        return val if val.is_a?(::Array) && val.empty? && sz > RH_PURE_MEMO_EMPTY_MAX_BYTES
      elsif !args.nil?
        return val
      end
      stored = _rh_pure_memo_clone(val)
      return val if stored.equal?(RH_PURE_MEMO_MISS)
      if memo.equal?(true)
        cur = ::Fiber[:__rh_pure_memo]
        memo = cur.is_a?(::Hash) ? cur : (::Fiber[:__rh_pure_memo] = {})
      end
      sub = (memo[tag] ||= {})
      return val if sub.size >= RH_PURE_MEMO_CAP
      key = (args.instance_of?(::String) && !args.frozen?) ? args.dup.freeze : args
      sub[key] = stored
      return val
    end
    n = args.length
    return val if n == 0 || n > RH_PURE_MEMO_MAX_ARGS
    return val if n > 1 && val.is_a?(::Array) && val.empty?
    total = 0
    i = 0
    while i < n
      a = args[i]
      if a.instance_of?(::String)
        return val unless a.encoding.equal?(::Encoding::UTF_8)
        total += a.bytesize
        return val if total > RH_PURE_MEMO_MAX_TOTAL_BYTES
        return val if n == 1 && val.is_a?(::Array) && val.empty? && total > RH_PURE_MEMO_EMPTY_MAX_BYTES
      elsif !a.nil?
        return val
      end
      i += 1
    end
    stored = _rh_pure_memo_clone(val)
    return val if stored.equal?(RH_PURE_MEMO_MISS)
    if memo.equal?(true)
      cur = ::Fiber[:__rh_pure_memo]
      memo = cur.is_a?(::Hash) ? cur : (::Fiber[:__rh_pure_memo] = {})
    end
    sub = (memo[tag] ||= {})
    return val if sub.size >= RH_PURE_MEMO_CAP
    key = ::Array.new(n)
    i = 0
    while i < n
      a = args[i]
      key[i] = (a.instance_of?(::String) && !a.frozen?) ? a.dup.freeze : a
      i += 1
    end
    sub[key.freeze] = stored
    val
  end

  # Precompile a fast first-byte / union rejection filter for a frozen
  # `[Regexp, String | Proc]` rule table used in `.reduce(str) { |cur, (pat, rep)| cur.sub(...) }`.
  # If no rule matches `s`, no `.sub` modifies `s`, so `s` is returned unchanged
  # with zero allocations; if any rule matches, the exact full reduce loop runs.
  def self._rh_sub_rules_compile(rules)
    by_b1 = ::Array.new(256)
    all_slash_anchored = true
    patterns = []
    i = 0
    n = rules.length
    while i < n
      entry = rules[i]
      return false unless entry.is_a?(::Array) && entry.length == 2 && entry[0].is_a?(::Regexp)
      re = entry[0]
      patterns << re
      if all_slash_anchored
        src = re.source
        if re.options == 0
          rest = if src.start_with?("\\A\\/")
            src.byteslice(4, src.bytesize - 4)
          elsif src.start_with?("\\A/")
            src.byteslice(3, src.bytesize - 3)
          end
          # Reject any top-level `|` alternation outside `(?:...)` groups so
          # `/\A\/foo|bar/` is never bucketed under `f`.
          has_top_alt = false
          if rest && !rest.empty?
            depth = 0
            in_cls = false
            k = 0
            rn = rest.bytesize
            while k < rn
              ch = rest.getbyte(k)
              if ch == 92
                k += 2
                next
              elsif in_cls
                in_cls = false if ch == 93
              elsif ch == 91
                in_cls = true
              elsif ch == 40
                depth += 1
              elsif ch == 41
                depth -= 1 if depth > 0
              elsif ch == 124 && depth == 0
                has_top_alt = true
                break
              end
              k += 1
            end
          end
          if rest && !rest.empty? && !has_top_alt
            b = rest.getbyte(0)
            if b < 128 && !"\\.^$[](){}?*+|".include?(b.chr) &&
               !(rest.bytesize >= 2 && (rest.getbyte(1) == 63 || rest.getbyte(1) == 42 || (rest.getbyte(1) == 123 && (rest.getbyte(2) == 48 || rest.getbyte(2) == 44))))
              (by_b1[b] ||= []) << re
            elsif rest.start_with?("(?:") && (close = rest.index(")")) && !rest[3...close].include?("(")
              after = rest.getbyte(close + 1)
              if after == 63 || after == 42 || (after == 123 && (rest.getbyte(close + 2) == 48 || rest.getbyte(close + 2) == 44))
                all_slash_anchored = false
              else
                alts = rest[3...close].split("|", -1)
                ok = !alts.empty?
                alts.each do |alt|
                  if alt.empty? || alt.getbyte(0) >= 128 || "\\.^$[](){}?*+|".include?(alt[0]) ||
                     (alt.bytesize >= 2 && (alt.getbyte(1) == 63 || alt.getbyte(1) == 42 || (alt.getbyte(1) == 123 && (alt.getbyte(2) == 48 || alt.getbyte(2) == 44))))
                    ok = false
                    break
                  end
                end
                if ok
                  alts.each { |alt| (by_b1[alt.getbyte(0)] ||= []) << re }
                else
                  all_slash_anchored = false
                end
              end
            else
              all_slash_anchored = false
            end
          else
            all_slash_anchored = false
          end
        else
          all_slash_anchored = false
        end
      end
      i += 1
    end
    has_backref = patterns.any? { |p| /\\(?:[1-9]|[gk]<[^>]+>)/.match?(p.source) }
    if all_slash_anchored
      j = 0
      while j < 256
        bucket = by_b1[j]
        if bucket
          return nil if bucket.length > 1 && bucket.any? { |p| /\\(?:[1-9]|[gk]<[^>]+>)/.match?(p.source) }
          by_b1[j] = (bucket.length == 1 ? bucket[0] : ::Regexp.union(*bucket))
        end
        j += 1
      end
      [:slash_b1, by_b1]
    elsif has_backref
      nil
    else
      [:union, ::Regexp.union(*patterns)]
    end
  end

  def self._rh_sub_rules_reduce(input, rules)
    s = input.to_s
    if rules.is_a?(::Array) && rules.frozen? && !rules.empty?
      cache = (@__rh_sub_rules_cache ||= {}.compare_by_identity)
      compiled = cache[rules]
      if compiled.nil?
        if rules.all? { |entry| entry.is_a?(::Array) && entry.frozen? && entry[0].is_a?(::Regexp) }
          compiled = _rh_sub_rules_compile(rules)
          cache[rules] = compiled if cache.size < 64
        end
      end
      if compiled
        if compiled[0].equal?(:slash_b1)
          return s.dup unless s.getbyte(0) == 47
          b1 = s.getbyte(1)
          return s.dup if b1.nil?
          re = compiled[1][b1]
          return s.dup if re.nil? || !re.match?(s)
        else
          return s.dup unless compiled[1].match?(s)
        end
      end
    end
    current = s
    i = 0
    n = rules.length
    while i < n
      pattern, replacement = rules[i]
      current = if replacement.respond_to?(:call)
        current.sub(pattern) { replacement.call(::Regexp.last_match) }
      else
        current.sub(pattern, replacement)
      end
      i += 1
    end
    current
  end

  def self.json_time(str)
    _raw_db_time_to_json(str)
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
    off = TRAVEL_OFFSET[0]
    off == 0 ? Time.now : Time.now + off
  end

  # Zero-Regexp ASCII byte parser for standard ISO-8601 / xmlschema timestamps:
  # `YYYY-MM-DD[Tt]HH:MM:SS(.1..6 digits)?(Z|z|[+-]HH:?MM)`.
  # Returns an unfrozen `Time` matching Ruby stdlib `Time.iso8601` exactly, or
  # `nil` on any non-standard, out-of-range, >6-fractional-digit, or malformed
  # input so `Time.iso8601` / `Time.xmlschema` falls back to `super`.
  def self._rh_parse_iso8601(str)
    return nil unless str.is_a?(::String) && str.ascii_only?
    n = str.bytesize
    return nil if n < 20
    sep = str.getbyte(10)
    return nil unless (sep == 84 || sep == 116) &&
                      str.getbyte(4) == 45 && str.getbyte(7) == 45 &&
                      str.getbyte(13) == 58 && str.getbyte(16) == 58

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
    mo = mo0 * 10 + mo1
    day = d0 * 10 + d1
    hr = h0 * 10 + h1
    mn = mi0 * 10 + mi1
    sc = s0 * 10 + s1
    return nil if mo < 1 || mo > 12 || day < 1 || day > 31 || hr > 23 || mn > 59 || sc > 59
    if day > 28
      max_day = case mo
                when 2 then ((year % 4 == 0 && year % 100 != 0) || year % 400 == 0) ? 29 : 28
                when 4, 6, 9, 11 then 30
                else 31
                end
      return nil if day > max_day
    end

    pos = 19
    usec = 0
    if pos < n && str.getbyte(pos) == 46
      pos += 1
      frac_start = pos
      scale = 100_000
      while pos < n
        dig = str.getbyte(pos) - 48
        break if dig < 0 || dig > 9
        return nil if scale == 0
        usec += dig * scale
        scale /= 10
        pos += 1
      end
      return nil if pos == frac_start
    end

    return nil if pos >= n
    zbyte = str.getbyte(pos)
    if zbyte == 90 || zbyte == 122
      return nil unless pos + 1 == n
      return ::Time.utc(year, mo, day, hr, mn, sc, usec)
    end
    return nil unless zbyte == 43 || zbyte == 45
    rem = n - pos - 1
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
    if zbyte == 45 && oh == 0 && om == 0
      return ::Time.utc(year, mo, day, hr, mn, sc, usec)
    end
    off_sec = (oh * 3600 + om * 60) * (zbyte == 45 ? -1 : 1)
    if usec == 0
      ::Time.new(year, mo, day, hr, mn, sc, off_sec)
    elsif off_sec == 0
      ::Time.utc(year, mo, day, hr, mn, sc, usec).localtime(0)
    else
      (::Time.utc(year, mo, day, hr, mn, sc, usec) - off_sec).localtime(off_sec)
    end
  end

  def self.now
    if respond_to?(:_rh_canonical_utc_now?) && _rh_canonical_utc_now?
      frozen = FROZEN_AT[0]
      return Time.at(frozen).utc if frozen != 0
      off = TRAVEL_OFFSET[0]
      return off == 0 ? Time.now.utc : (Time.now + off).utc
    end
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
    t = ActiveSupport.now
    t = t.getutc unless t.utc?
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
    # A Date is midnight in the app's zone, as Rails' `Date#in_time_zone`.
    if value.is_a?(Date)
      value = value.is_a?(DateTime) ? value.to_time : ActiveSupport.local_time(value.year, value.month, value.day, 0, 0, 0, 0)
    end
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
      z = if ActiveSupport.const_defined?(:RH_TIME_ZONES) &&
             (!utc? || ActiveSupport.instance_variable_get(:@__rh_utc_alias_tz_count).to_i > 0)
        ActiveSupport::RH_TIME_ZONES[self]
      end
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
    if ActiveSupport.const_defined?(:RH_TIME_ZONES) &&
       (!orig.utc? || ActiveSupport.instance_variable_get(:@__rh_utc_alias_tz_count).to_i > 0) &&
       !(zone = ActiveSupport::RH_TIME_ZONES[orig]).nil?
      if ActiveSupport.respond_to?(:_rh_tag_time_zone)
        ActiveSupport._rh_tag_time_zone(self, zone)
      else
        ActiveSupport::RH_TIME_ZONES[self] = zone
      end
    end
  end

  private

  def _dump(limit = -1)
    dumped = super
    return dumped unless ActiveSupport.const_defined?(:RH_TIME_ZONES)
    return dumped if utc? && ActiveSupport.instance_variable_get(:@__rh_utc_alias_tz_count).to_i == 0
    zone = ActiveSupport::RH_TIME_ZONES[self]
    return dumped if zone.nil?
    tagged = dumped.dup
    tagged.instance_variable_set(:@__rh_z, zone.is_a?(String) ? zone : zone.name)
    tagged
  end
end

module RoundhouseTimeZoneLoad
  def iso8601(str)
    return super unless equal?(::Time)
    ::ActiveSupport._rh_parse_iso8601(str) || super
  end

  def xmlschema(str)
    return super unless equal?(::Time)
    ::ActiveSupport._rh_parse_iso8601(str) || super
  end

  def _load(str)
    if str.instance_variable_defined?(:@__rh_z)
      zname = str.instance_variable_get(:@__rh_z)
      base = str.dup
      base.remove_instance_variable(:@__rh_z)
      t = super(base)
      if ActiveSupport.const_defined?(:RH_TIME_ZONES)
        retained = ActiveSupport.respond_to?(:retain_time_zone_name) ? ActiveSupport.retain_time_zone_name(zname) : zname
        if ActiveSupport.respond_to?(:_rh_tag_time_zone)
          ActiveSupport._rh_tag_time_zone(t, retained)
        else
          ActiveSupport::RH_TIME_ZONES[t] = retained
        end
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
