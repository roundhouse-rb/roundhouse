# frozen_string_literal: true
# rails_pulse remote mode (contract v1) for the Spinel tree, which cannot load
# the Rails engine gem. Collects HTTP requests, controller/SQL/view operations
# and periodic writer heartbeats, and posts gzipped JSON batches to the central
# configured by RAILS_PULSE_REMOTE_URL and RAILS_PULSE_REMOTE_TOKEN.
#
# When either environment variable is unset or blank, this package stays idle
# (no subscribers registered, no background thread started).
require "net/http"
require "openssl"
require "securerandom"
require "time"
require "uri"
require "zlib"

module RailsPulse
  VERSION = "0.5.1.pre.3"

  class RemoteConfig
    URL_ENV = "RAILS_PULSE_REMOTE_URL"
    TOKEN_ENV = "RAILS_PULSE_REMOTE_TOKEN"

    def initialize
      @url = ""
      @url_set = false
      @token = ""
      @token_set = false
    end

    def url=(value)
      @url = value.nil? ? "" : value.to_s.strip
      @url_set = true
    end

    def token=(value)
      @token = value.nil? ? "" : value.to_s.strip
      @token_set = true
    end

    def url
      return @url if @url_set
      raw = ENV[URL_ENV]
      raw.nil? ? "" : raw.to_s.strip
    end

    def token
      return @token if @token_set
      raw = ENV[TOKEN_ENV]
      raw.nil? ? "" : raw.to_s.strip
    end

    def enabled?
      !url.empty? && !token.empty? && valid_url?(url)
    end

    def valid_url?(value = url)
      return false if value.empty?
      uri = URI.parse(value)
      scheme = uri.scheme.to_s.downcase
      host = uri.host.to_s
      return false if host.empty?
      return true if scheme == "https"
      return true if scheme == "http" && RemoteConfig.loopback_host?(host)
      false
    rescue StandardError
      false
    end

    def self.loopback_host?(host)
      h = host.to_s.strip.downcase
      h = h[1, h.length - 2].to_s if h.start_with?("[") && h.end_with?("]")
      return true if h == "localhost" || h == "::1" || h == "0:0:0:0:0:0:0:1" || h == "127.0.0.1"
      if h.start_with?("127.")
        parts = h.split(".", -1)
        if parts.length == 4
          i = 0
          while i < 4
            p = parts[i]
            return false if p.empty? || p.length > 3 || !p.match?(/\A[0-9]+\z/) || p.to_i > 255
            i += 1
          end
          return true
        end
      end
      false
    end
  end

  class Configuration
    attr_accessor :mount_dashboard, :track_jobs, :track_exceptions, :async, :mount_path
    attr_reader :remote, :ignored_routes

    def initialize
      @remote = RemoteConfig.new
      @enabled = false
      @enabled_set = false
      @mount_dashboard = false
      @track_jobs = true
      @track_exceptions = true
      @async = true
      @mount_path = "/rails_pulse"
      @ignored_routes = [""]
      @ignored_routes.pop
    end

    def enabled=(value)
      @enabled = value == true
      @enabled_set = true
    end

    def enabled
      @enabled_set ? @enabled : @remote.enabled?
    end

    def enabled?
      enabled && @remote.enabled?
    end

    def ignored_routes=(routes)
      list = [""]
      list.pop
      unless routes.nil?
        routes.each { |r| list.push(r.to_s) }
      end
      @ignored_routes = list
    end
  end

  CONFIG = Configuration.new

  def self.configuration
    CONFIG
  end

  def self.configure
    yield CONFIG if block_given?
    CONFIG
  end

  def self.enabled?
    CONFIG.enabled?
  end

  # Minimal Spinel-safe JSON encoder (avoids heterogeneous Hashes whose mixed
  # value types Spinel's monomorphizer cannot hold in one Hash slot).
  module Json
    HEX = "0123456789abcdef"

    def self.str(s)
      raw = s.dup
      raw.force_encoding("ASCII-8BIT")
      out = +"\""
      out.force_encoding("UTF-8")
      i = 0
      n = raw.bytesize
      while i < n
        b = raw.getbyte(i)
        if b == 0x22
          out << "\\\""
          i += 1
        elsif b == 0x5C
          out << "\\\\"
          i += 1
        elsif b == 0x0A
          out << "\\n"
          i += 1
        elsif b == 0x0D
          out << "\\r"
          i += 1
        elsif b == 0x09
          out << "\\t"
          i += 1
        elsif b == 0x08
          out << "\\b"
          i += 1
        elsif b == 0x0C
          out << "\\f"
          i += 1
        elsif b < 0x20
          out << "\\u00" + HEX[b / 16] + HEX[b % 16]
          i += 1
        elsif b < 0x80
          ch = raw.byteslice(i, 1)
          ch.force_encoding("UTF-8")
          out << ch
          i += 1
        elsif b >= 0xC2 && b <= 0xDF && i + 1 < n && (raw.getbyte(i + 1) & 0xC0) == 0x80
          ch = raw.byteslice(i, 2)
          ch.force_encoding("UTF-8")
          out << ch
          i += 2
        elsif b >= 0xE0 && b <= 0xEF && i + 2 < n &&
              (raw.getbyte(i + 2) & 0xC0) == 0x80 &&
              ((b == 0xE0 && raw.getbyte(i + 1) >= 0xA0 && raw.getbyte(i + 1) <= 0xBF) ||
               (b == 0xED && raw.getbyte(i + 1) >= 0x80 && raw.getbyte(i + 1) <= 0x9F) ||
               (b != 0xE0 && b != 0xED && (raw.getbyte(i + 1) & 0xC0) == 0x80))
          ch = raw.byteslice(i, 3)
          ch.force_encoding("UTF-8")
          out << ch
          i += 3
        elsif b >= 0xF0 && b <= 0xF4 && i + 3 < n &&
              (raw.getbyte(i + 2) & 0xC0) == 0x80 &&
              (raw.getbyte(i + 3) & 0xC0) == 0x80 &&
              ((b == 0xF0 && raw.getbyte(i + 1) >= 0x90 && raw.getbyte(i + 1) <= 0xBF) ||
               (b == 0xF4 && raw.getbyte(i + 1) >= 0x80 && raw.getbyte(i + 1) <= 0x8F) ||
               (b >= 0xF1 && b <= 0xF3 && (raw.getbyte(i + 1) & 0xC0) == 0x80))
          ch = raw.byteslice(i, 4)
          ch.force_encoding("UTF-8")
          out << ch
          i += 4
        else
          out << "\uFFFD"
          i += 1
        end
      end
      out << "\""
      out
    end

    def self.nullable_str(s)
      s.empty? ? "null" : str(s)
    end

    def self.non_neg_float(value)
      v = value.to_f
      v = 0.0 if v < 0.0 || v.nan? || v.infinite?
      ((v * 100.0).round / 100.0).to_s
    end

    def self.iso8601_utc(epoch)
      Time.at(epoch).utc.iso8601(6)
    end
  end

  module PathNormalizer
    # Converts `"Api::SitesController"` + `"update"` -> `"api/sites#update"`.
    def self.controller_action(controller_class, action)
      return "" if controller_class.empty? || action.empty?
      base = controller_class.end_with?("Controller") ?
        controller_class[0, controller_class.length - "Controller".length].to_s :
        controller_class
      parts = base.split("::")
      snaked = [""]
      snaked.pop
      i = 0
      while i < parts.length
        snaked.push(underscore(parts[i]))
        i += 1
      end
      snaked.join("/") + "#" + action
    end

    def self.underscore(word)
      out = +""
      i = 0
      n = word.length
      while i < n
        b = word.getbyte(i)
        if b >= 65 && b <= 90
          if i > 0
            prev = word.getbyte(i - 1)
            nxt = (i + 1 < n) ? word.getbyte(i + 1) : 0
            if (prev >= 97 && prev <= 122) || (prev >= 48 && prev <= 57) ||
               (prev >= 65 && prev <= 90 && nxt >= 97 && nxt <= 122)
              out << "_"
            end
          end
          out << (b + 32).chr
        else
          out << word.byteslice(i, 1)
        end
        i += 1
      end
      out
    end

    def self.normalize(req_path, route_pattern)
      return route_pattern unless route_pattern.empty?
      return req_path if req_path.empty?
      bucket_unrecognized_path(req_path)
    end

    # Buckets dynamic-looking segments on unmatched paths (404s, scanners)
    # exactly like RailsPulse::RoutePathNormalizer#bucket_unrecognized_path.
    def self.bucket_unrecognized_path(path)
      parts = path.split("/", -1)
      out = [""]
      out.pop
      i = 0
      while i < parts.length
        seg = parts[i]
        if uuid_segment?(seg)
          out.push(":uuid")
        elsif sha_segment?(seg)
          out.push(":sha")
        elsif digits_segment?(seg)
          out.push(":id")
        else
          out.push(seg)
        end
        i += 1
      end
      out.join("/")
    end

    def self.digits_segment?(s)
      return false if s.empty?
      i = 0
      while i < s.bytesize
        b = s.getbyte(i)
        return false if b < 48 || b > 57
        i += 1
      end
      true
    end

    def self.hex_byte?(b)
      (b >= 48 && b <= 57) || (b >= 65 && b <= 70) || (b >= 97 && b <= 102)
    end

    def self.sha_segment?(s)
      return false unless s.bytesize == 40
      i = 0
      while i < 40
        return false unless hex_byte?(s.getbyte(i))
        i += 1
      end
      true
    end

    def self.uuid_segment?(s)
      return false unless s.bytesize == 36
      i = 0
      while i < 36
        b = s.getbyte(i)
        if i == 8 || i == 13 || i == 18 || i == 23
          return false unless b == 45
        else
          return false unless hex_byte?(b)
        end
        i += 1
      end
      true
    end
  end

  # Redacts literal values (quoted strings, hex/blob/dollar-quoted literals,
  # numbers, and SQL comments) before remote export so inlined column values
  # are never sent to central. Double-quoted tokens are preserved only when
  # both shaped like a simple SQL identifier and placed in an unambiguous
  # identifier position (dot-qualified, table/alias/column keyword context,
  # INSERT column list, or LHS of a comparison/assignment), so SQLite's
  # default double-quoted-string (DQS) fallback cannot leak values such as
  # `WHERE email = "secret"` to central. Returns "" (serialized as
  # `actual_sql: null`) if a literal or comment is unterminated and cannot
  # be reliably separated.
  module SqlRedactor
    def self.ident_byte?(b)
      (b >= 65 && b <= 90) || (b >= 97 && b <= 122) || (b >= 48 && b <= 57) || b == 95 || b == 36
    end

    def self.ident_start_byte?(b)
      (b >= 65 && b <= 90) || (b >= 97 && b <= 122) || b == 95
    end

    def self.ws_byte?(b)
      b == 0x20 || b == 0x09 || b == 0x0A || b == 0x0D
    end

    def self.digit_byte?(b)
      b >= 48 && b <= 57
    end

    def self.hex_byte?(b)
      (b >= 48 && b <= 57) || (b >= 65 && b <= 70) || (b >= 97 && b <= 102)
    end

    def self.simple_ident_bytes?(raw, start_i, end_i)
      inner_start = start_i + 1
      inner_len = end_i - start_i - 2
      return false if inner_len < 1 || inner_len > 64
      return false unless ident_start_byte?(raw.getbyte(inner_start))
      k = inner_start + 1
      limit = end_i - 1
      while k < limit
        return false unless ident_byte?(raw.getbyte(k))
        k += 1
      end
      true
    end

    def self.prev_non_ws_byte(out)
      k = out.bytesize - 1
      k -= 1 while k >= 0 && ws_byte?(out.getbyte(k))
      k >= 0 ? out.getbyte(k) : 0
    end

    def self.prev_word_upper(out)
      k = out.bytesize - 1
      k -= 1 while k >= 0 && ws_byte?(out.getbyte(k))
      return "" if k < 0 || !ident_byte?(out.getbyte(k))
      end_k = k + 1
      k -= 1 while k >= 0 && ident_byte?(out.getbyte(k))
      out.byteslice(k + 1, end_k - (k + 1)).to_s.upcase
    end

    def self.next_non_ws_byte(raw, pos, n)
      k = pos
      k += 1 while k < n && ws_byte?(raw.getbyte(k))
      k < n ? raw.getbyte(k) : 0
    end

    def self.next_word_upper(raw, pos, n)
      k = pos
      k += 1 while k < n && ws_byte?(raw.getbyte(k))
      return "" if k >= n || !ident_start_byte?(raw.getbyte(k))
      start_k = k
      k += 1 while k < n && ident_byte?(raw.getbyte(k))
      raw.byteslice(start_k, k - start_k).to_s.upcase
    end

    def self.preserve_double_quoted_ident?(raw, start_i, end_i, n, out, in_insert_cols)
      return false unless simple_ident_bytes?(raw, start_i, end_i)
      pb = prev_non_ws_byte(out)
      nb = next_non_ws_byte(raw, end_i, n)
      # Dot-qualified (`"table"."col"`, `"schema"."table"`) is never a SQLite DQS literal.
      return true if pb == 0x2E || nb == 0x2E
      return true if in_insert_cols
      pw = prev_word_upper(out)
      if pw == "FROM" || pw == "JOIN" || pw == "INTO" || pw == "UPDATE" ||
         pw == "TABLE" || pw == "INDEX" || pw == "VIEW" || pw == "TRIGGER" ||
         pw == "AS" || pw == "BY" || pw == "SET" || pw == "PRAGMA" || pw == "DESCRIBE"
        return true
      end
      # Value-operator or value-keyword immediately before means RHS value position: redact.
      return false if pb == 0x3D || pb == 0x21 || pb == 0x3C || pb == 0x3E ||
                      pb == 0x2B || pb == 0x2D || pb == 0x2A || pb == 0x2F || pb == 0x7C
      return false if pw == "LIKE" || pw == "ILIKE" || pw == "GLOB" || pw == "MATCH" ||
                      pw == "REGEXP" || pw == "IS" || pw == "IN" || pw == "VALUES" ||
                      pw == "THEN" || pw == "ELSE" || pw == "DEFAULT" || pw == "BETWEEN"
      # LHS of a comparison/assignment or ORDER BY direction (`WHERE "email" = ?`, `SET "a" = ?`).
      return true if nb == 0x3D || nb == 0x21 || nb == 0x3C || nb == 0x3E
      nw = next_word_upper(raw, end_i, n)
      nw == "IS" || nw == "IN" || nw == "NOT" || nw == "LIKE" || nw == "ILIKE" ||
        nw == "GLOB" || nw == "MATCH" || nw == "REGEXP" || nw == "BETWEEN" ||
        nw == "ASC" || nw == "DESC"
    end

    def self.redact(sql)
      return "" if sql.empty?
      raw = sql.dup
      raw.force_encoding("ASCII-8BIT")
      out = +""
      out.force_encoding("ASCII-8BIT")
      i = 0
      n = raw.bytesize
      # Track `INSERT INTO <table_name> (<col1>, <col2>)` so double-quoted
      # column names inside the target column list stay preserved while
      # double-quoted values inside `VALUES (...)` are redacted.
      after_into = 0
      in_insert_cols = false
      insert_cols_depth = 0
      while i < n
        b = raw.getbyte(i)
        # Line comment: -- ... \n
        if b == 0x2D && i + 1 < n && raw.getbyte(i + 1) == 0x2D
          i += 2
          i += 1 while i < n && raw.getbyte(i) != 0x0A
          out << " "
          next
        end
        # Block comment: /* ... */
        if b == 0x2F && i + 1 < n && raw.getbyte(i + 1) == 0x2A
          i += 2
          closed = false
          while i + 1 < n
            if raw.getbyte(i) == 0x2A && raw.getbyte(i + 1) == 0x2F
              i += 2
              closed = true
              break
            end
            i += 1
          end
          return "" unless closed
          out << " "
          next
        end
        # Prefixed literal: X'...', x'...', B'...', b'...', E'...', e'...'
        if (b == 0x58 || b == 0x78 || b == 0x42 || b == 0x62 || b == 0x45 || b == 0x65) &&
           i + 1 < n && raw.getbyte(i + 1) == 0x27 &&
           (i == 0 || !ident_byte?(raw.getbyte(i - 1)))
          backslash_escape = (b == 0x45 || b == 0x65)
          i += 2
          closed = false
          while i < n
            c = raw.getbyte(i)
            if backslash_escape && c == 0x5C && i + 1 < n
              i += 2
              next
            end
            if c == 0x27
              if i + 1 < n && raw.getbyte(i + 1) == 0x27
                i += 2
                next
              end
              i += 1
              closed = true
              break
            end
            i += 1
          end
          return "" unless closed
          out << "?"
          next
        end
        # Single-quoted string literal: '...' (with '' escape)
        if b == 0x27
          i += 1
          closed = false
          while i < n
            if raw.getbyte(i) == 0x27
              if i + 1 < n && raw.getbyte(i + 1) == 0x27
                i += 2
                next
              end
              i += 1
              closed = true
              break
            end
            i += 1
          end
          return "" unless closed
          out << "?"
          next
        end
        # PostgreSQL dollar-quoted literal: $$...$$ or $tag$...$tag$
        if b == 0x24 && (i == 0 || !ident_byte?(raw.getbyte(i - 1)))
          j = i + 1
          valid_tag = false
          if j < n && raw.getbyte(j) == 0x24
            j += 1
            valid_tag = true
          elsif j < n && ((raw.getbyte(j) >= 65 && raw.getbyte(j) <= 90) || (raw.getbyte(j) >= 97 && raw.getbyte(j) <= 122) || raw.getbyte(j) == 95)
            j += 1
            while j < n && ((raw.getbyte(j) >= 65 && raw.getbyte(j) <= 90) || (raw.getbyte(j) >= 97 && raw.getbyte(j) <= 122) || (raw.getbyte(j) >= 48 && raw.getbyte(j) <= 57) || raw.getbyte(j) == 95)
              j += 1
            end
            if j < n && raw.getbyte(j) == 0x24
              j += 1
              valid_tag = true
            end
          end
          if valid_tag
            tag_len = j - i
            tag = raw.byteslice(i, tag_len)
            k = j
            close_pos = -1
            while k + tag_len <= n
              if raw.getbyte(k) == 0x24 && raw.byteslice(k, tag_len) == tag
                close_pos = k
                break
              end
              k += 1
            end
            return "" if close_pos < 0
            i = close_pos + tag_len
            out << "?"
            next
          end
        end
        # Double-quoted token: "..." — preserve only unambiguous simple
        # SQL identifiers so SQLite's DQS fallback cannot leak string values.
        if b == 0x22
          start_i = i
          i += 1
          closed = false
          while i < n
            if raw.getbyte(i) == 0x22
              if i + 1 < n && raw.getbyte(i + 1) == 0x22
                i += 2
                next
              end
              i += 1
              closed = true
              break
            end
            i += 1
          end
          return "" unless closed
          if preserve_double_quoted_ident?(raw, start_i, i, n, out, in_insert_cols)
            out << raw.byteslice(start_i, i - start_i)
          else
            out << "?"
          end
          if after_into == 1
            after_into = next_non_ws_byte(raw, i, n) == 0x2E ? 1 : 2
          elsif after_into == 2
            after_into = 0
          end
          next
        end
        # Backtick-quoted identifier: `...` — preserve identifier name
        if b == 0x60
          start_i = i
          i += 1
          closed = false
          while i < n
            if raw.getbyte(i) == 0x60
              if i + 1 < n && raw.getbyte(i + 1) == 0x60
                i += 2
                next
              end
              i += 1
              closed = true
              break
            end
            i += 1
          end
          return "" unless closed
          out << raw.byteslice(start_i, i - start_i)
          next
        end
        # Numeric literal (integer, float, scientific, 0x hex; allows SQLite `_`
        # digit separators between digits) outside an identifier.
        if (digit_byte?(b) || (b == 0x2E && i + 1 < n && digit_byte?(raw.getbyte(i + 1)))) &&
           (i == 0 || !ident_byte?(raw.getbyte(i - 1)))
          if b == 0x30 && i + 2 < n && (raw.getbyte(i + 1) == 0x78 || raw.getbyte(i + 1) == 0x58) && hex_byte?(raw.getbyte(i + 2))
            i += 3
            while i < n
              cb = raw.getbyte(i)
              if hex_byte?(cb)
                i += 1
              elsif cb == 0x5F && i + 1 < n && hex_byte?(raw.getbyte(i + 1))
                i += 2
              else
                break
              end
            end
          else
            if digit_byte?(b)
              i += 1
              while i < n
                cb = raw.getbyte(i)
                if digit_byte?(cb)
                  i += 1
                elsif cb == 0x5F && i + 1 < n && digit_byte?(raw.getbyte(i + 1))
                  i += 2
                else
                  break
                end
              end
            end
            if i < n && raw.getbyte(i) == 0x2E
              i += 1
              if i < n && digit_byte?(raw.getbyte(i))
                i += 1
                while i < n
                  cb = raw.getbyte(i)
                  if digit_byte?(cb)
                    i += 1
                  elsif cb == 0x5F && i + 1 < n && digit_byte?(raw.getbyte(i + 1))
                    i += 2
                  else
                    break
                  end
                end
              end
            end
            if i < n && (raw.getbyte(i) == 0x65 || raw.getbyte(i) == 0x45)
              k = i + 1
              k += 1 if k < n && (raw.getbyte(k) == 0x2B || raw.getbyte(k) == 0x2D)
              if k < n && digit_byte?(raw.getbyte(k))
                i = k + 1
                while i < n
                  cb = raw.getbyte(i)
                  if digit_byte?(cb)
                    i += 1
                  elsif cb == 0x5F && i + 1 < n && digit_byte?(raw.getbyte(i + 1))
                    i += 2
                  else
                    break
                  end
                end
              end
            end
          end
          out << "?"
          next
        end
        if ident_start_byte?(b)
          start_i = i
          i += 1
          i += 1 while i < n && ident_byte?(raw.getbyte(i))
          word = raw.byteslice(start_i, i - start_i)
          out << word
          up = word.upcase
          if up == "INTO"
            after_into = 1
          elsif after_into == 1
            after_into = next_non_ws_byte(raw, i, n) == 0x2E ? 1 : 2
          elsif after_into == 2
            after_into = 0
          end
          next
        end
        if b == 0x28
          if in_insert_cols
            insert_cols_depth += 1
          elsif after_into == 2
            in_insert_cols = true
            insert_cols_depth = 1
            after_into = 0
          end
        elsif b == 0x29
          if in_insert_cols
            insert_cols_depth -= 1
            in_insert_cols = false if insert_cols_depth <= 0
          end
        elsif !ws_byte?(b) && b != 0x2E && after_into == 2
          after_into = 0
        end
        out << raw.byteslice(i, 1)
        i += 1
      end
      out.force_encoding("UTF-8")
      out
    end
  end

  class Operation
    attr_reader :operation_type, :label, :actual_sql, :duration, :start_time, :occurred_at, :cached

    def initialize(operation_type, label, actual_sql, duration, start_time, occurred_at, cached)
      @operation_type = operation_type
      @label = label
      @actual_sql = actual_sql
      @duration = duration
      @start_time = start_time
      @occurred_at = occurred_at
      @cached = cached
    end

    def to_json_item
      out = +"{\"operation_type\":"
      out << Json.str(@operation_type)
      if @operation_type == "sql"
        out << ",\"label\":null,\"actual_sql\":"
        out << Json.nullable_str(@actual_sql)
        out << ",\"cache_hit\":true" if @cached
      else
        out << ",\"label\":"
        out << Json.str(@label)
      end
      out << ",\"duration\":"
      out << Json.non_neg_float(@duration)
      out << ",\"start_time\":"
      out << Json.non_neg_float(@start_time)
      out << ",\"occurred_at\":"
      out << Json.str(@occurred_at)
      out << "}"
      out
    end
  end

  class RequestContext
    attr_reader :start_mono, :wall_offset, :occurred_at, :request_uuid, :operations
    attr_accessor :controller_action, :route_pattern, :active

    def initialize(start_mono, wall_now)
      @start_mono = start_mono
      @wall_offset = wall_now - start_mono
      @occurred_at = Json.iso8601_utc(wall_now)
      @request_uuid = SecureRandom.uuid
      @controller_action = ""
      @route_pattern = ""
      @operations = [Operation.new("", "", "", 0.0, 0.0, "", false)]
      @operations.pop
      @active = true
    end

    def add_operation(op)
      @operations.push(op) if @active && @operations.length < 2000
      nil
    end
  end

  module Remote
    CONTRACT = 1
    RAILS_VERSION = "8.1.4"
    BATCHES_PATH = "/rails_pulse/v1/batches"
    CONTENT_TYPE = "application/vnd.rails-pulse.batch+json"
    CONTRACT_HEADER = "Rails-Pulse-Remote-Contract"
    OPEN_TIMEOUT = 2
    READ_TIMEOUT = 5

    QUEUE_SIZE = 1000
    BATCH_SIZE = 50
    FLUSH_INTERVAL = 1.0
    HEARTBEAT_INTERVAL = 60.0

    MAX_PENDING_BATCHES = 100
    MAX_PENDING_BYTES = 10 * 1024 * 1024
    # Contract-v1 collector rejects inflated request bodies over 8 MiB (HTTP 413).
    MAX_INFLATED_BATCH_BYTES = 8 * 1024 * 1024
    MAX_ATTEMPTS = 10
    MAX_SENDS_PER_CALL = 50
    BACKOFF_START = 5.0
    BACKOFF_MAX = 300.0
    REFUSED_PAUSE = 300.0
    DEFAULT_RETRY_AFTER = 30.0
    LOG_INTERVAL = 60.0

    def self.enabled?
      RailsPulse.configuration.remote.enabled?
    end

    def self.track(_kind, _attrs = {})
      nil
    end

    def self.hostname
      raw = ENV["HOSTNAME"]
      return raw.strip if !raw.nil? && !raw.strip.empty?
      if File.exist?("/etc/hostname")
        host = File.read("/etc/hostname").strip
        return host unless host.empty?
      end
      "localhost"
    rescue StandardError
      "localhost"
    end

    def self.host_label
      raw = ENV["RAILS_PULSE_HOST_LABEL"]
      raw.nil? ? "" : raw.strip
    end

    def self.user_agent
      "rails_pulse/" + RailsPulse::VERSION + " (remote; ruby " + RUBY_VERSION + "; rails " + RAILS_VERSION + ")"
    end

    def self.build_envelope(batch_id, items_json)
      out = +"{\"version\":"
      out << CONTRACT.to_s
      out << ",\"batch_id\":"
      out << Json.str(batch_id)
      out << ",\"created_at\":"
      out << Json.str(Json.iso8601_utc(Time.now.to_f))
      out << ",\"hostname\":"
      out << Json.str(hostname)
      out << ",\"pid\":"
      out << Process.pid.to_s
      out << ",\"environment\":"
      out << Json.str(Rails.env.to_s)
      out << ",\"gem_version\":"
      out << Json.str(RailsPulse::VERSION)
      out << ",\"rails_version\":"
      out << Json.str(RAILS_VERSION)
      out << ",\"ruby_version\":"
      out << Json.str(RUBY_VERSION)
      out << ",\"items\":["
      out << items_json.join(",")
      out << "]}"
      out
    end

    class PendingBatch
      attr_reader :batch_id, :body, :item_count
      attr_accessor :attempts

      def initialize(batch_id, body, item_count)
        @batch_id = batch_id
        @body = body
        @item_count = item_count
        @attempts = 0
      end
    end

    class PostResult
      attr_reader :status, :body, :retry_after, :error

      def initialize(status, body, retry_after, error)
        @status = status
        @body = body
        @retry_after = retry_after
        @error = error
      end
    end

    class Client
      def self.parse_retry_after(raw, now = Time.now)
        return 0.0 if raw.nil?
        s = raw.to_s.strip
        return 0.0 if s.empty?
        if s.match?(/\A[0-9]+(?:\.[0-9]+)?\z/)
          v = s.to_f
          return v > 0.0 ? v : 0.0
        end
        parsed = begin
          Time.httpdate(s)
        rescue StandardError
          begin
            Time.rfc2822(s)
          rescue StandardError
            nil
          end
        end
        return 0.0 if parsed.nil?
        delta = parsed.to_f - now.to_f
        delta > 0.0 ? delta : 0.0
      end

      def post(body)
        base_url = RailsPulse.configuration.remote.url
        token = RailsPulse.configuration.remote.token
        return PostResult.new(0, "", 0.0, "remote url or token missing") if base_url.empty? || token.empty?

        uri = URI.parse(base_url)
        scheme = uri.scheme.to_s.downcase
        host = uri.host.to_s
        return PostResult.new(0, "", 0.0, "invalid remote url") if host.empty?
        if scheme == "https"
          use_ssl = true
        elsif scheme == "http" && RemoteConfig.loopback_host?(host)
          use_ssl = false
        else
          return PostResult.new(0, "", 0.0, "remote url must use https (http allowed only for loopback)")
        end
        port = uri.port.nil? ? (use_ssl ? 443 : 80) : uri.port
        prefix = uri.path.to_s
        prefix = prefix[0, prefix.length - 1].to_s while prefix.end_with?("/")
        endpoint = prefix + BATCHES_PATH

        req = Net::HTTP::Post.new(endpoint)
        req["Authorization"] = "Bearer " + token
        req["Content-Type"] = CONTENT_TYPE
        req["Content-Encoding"] = "gzip"
        req[CONTRACT_HEADER] = CONTRACT.to_s
        req["User-Agent"] = Remote.user_agent
        req.body = body

        connect_host = host
        if connect_host.start_with?("[") && connect_host.end_with?("]")
          connect_host = connect_host[1, connect_host.length - 2].to_s
        end

        http = Net::HTTP.new(connect_host, port)
        http.use_ssl = use_ssl
        http.open_timeout = OPEN_TIMEOUT
        http.read_timeout = READ_TIMEOUT
        res = http.start { |h| h.request(req) }
        retry_after = Client.parse_retry_after(res["retry-after"])
        PostResult.new(res.code.to_i, res.body.to_s, retry_after, "")
      rescue StandardError => e
        PostResult.new(0, "", 0.0, e.class.to_s + ": " + e.message.to_s)
      end
    end

    class Sender
      def initialize(max_inflated_bytes = MAX_INFLATED_BATCH_BYTES)
        @client = Client.new
        @max_inflated_bytes = max_inflated_bytes
        @lock = Mutex.new
        @pid = Process.pid
        @pending = [PendingBatch.new("", "", 0)]
        @pending.pop
        @pending_bytes = 0
        @retry_at = 0.0
        @backoff = 0.0
        @failing = false
        @dropped_total = 0
        @dropped_at_last_take = 0
        @drop_notice_count = 0
        @drop_noticed_at = 0.0
      end

      def deliver(items_json)
        @lock.synchronize do
          reset_if_forked
          enqueue_batches(items_json) unless items_json.empty?
          return 0 unless RailsPulse.enabled?
          send_due
        end
      rescue StandardError => e
        warn "[rails_pulse] remote delivery failed: " + e.class.to_s + " - " + e.message.to_s
        0
      end

      # Returns [drops since the previous call, current total], read under one lock.
      def take_dropped_sample
        @lock.synchronize do
          reset_if_forked
          since = @dropped_total - @dropped_at_last_take
          @dropped_at_last_take = @dropped_total
          [since, @dropped_total]
        end
      end

      private

      def reset_if_forked
        return if @pid == Process.pid
        @pid = Process.pid
        @pending = [PendingBatch.new("", "", 0)]
        @pending.pop
        @pending_bytes = 0
        @retry_at = 0.0
        @backoff = 0.0
        @failing = false
        @dropped_total = 0
        @dropped_at_last_take = 0
        @drop_notice_count = 0
        @drop_noticed_at = 0.0
        nil
      end

      def enqueue_batches(items_json)
        empty_items = [""]
        empty_items.pop
        overhead = Remote.build_envelope(SecureRandom.uuid, empty_items).bytesize
        chunk = [""]
        chunk.pop
        chunk_bytes = overhead
        items_json.each do |item|
          item_bytes = item.bytesize
          if overhead + item_bytes > @max_inflated_bytes
            drop(1, "item exceeds collector body limit")
            next
          end
          if !chunk.empty? && chunk_bytes + 1 + item_bytes > @max_inflated_bytes
            enqueue_chunk(chunk)
            chunk = [""]
            chunk.pop
            chunk_bytes = overhead
          end
          chunk.push(item)
          chunk_bytes += (chunk.length == 1 ? item_bytes : 1 + item_bytes)
        end
        enqueue_chunk(chunk) unless chunk.empty?
        nil
      end

      def enqueue_chunk(chunk)
        batch_id = SecureRandom.uuid
        raw = Remote.build_envelope(batch_id, chunk)
        if raw.bytesize > @max_inflated_bytes
          if chunk.length == 1
            drop(1, "item exceeds collector body limit")
            return nil
          end
          mid = chunk.length / 2
          enqueue_chunk(chunk[0, mid])
          enqueue_chunk(chunk[mid, chunk.length - mid])
          return nil
        end
        gz = Zlib.gzip(raw)
        hold(PendingBatch.new(batch_id, gz, chunk.length))
        nil
      end

      def hold(batch)
        @pending.push(batch)
        @pending_bytes += batch.body.bytesize
        while @pending.length > MAX_PENDING_BATCHES || @pending_bytes > MAX_PENDING_BYTES
          oldest = @pending.shift
          break if oldest.nil?
          @pending_bytes -= oldest.body.bytesize
          drop(oldest.item_count, "held batches reached limit")
        end
        nil
      end

      def send_due
        accepted = 0
        sent = 0
        while sent < MAX_SENDS_PER_CALL && !@pending.empty?
          break unless RailsPulse.enabled?
          now = Process.clock_gettime(Process::CLOCK_MONOTONIC)
          break if @retry_at > 0.0 && now < @retry_at
          pending = @pending[0]
          outcome = attempt(pending)
          accepted += 1 if outcome == 1
          break if outcome == 0
          sent += 1
        end
        accepted
      end

      # Returns: 1 = accepted, 2 = dropped/continue, 0 = stop/paused.
      def attempt(pending)
        prev = Thread.current[:rails_pulse_skip]
        Thread.current[:rails_pulse_skip] = true
        result = nil
        begin
          result = @client.post(pending.body)
        ensure
          Thread.current[:rails_pulse_skip] = prev
        end

        status = result.status
        if status >= 200 && status <= 299
          removed = @pending.shift
          @pending_bytes -= removed.body.bytesize unless removed.nil?
          recovered
          return 1
        elsif status == 429
          delay = result.retry_after > 0.0 ? result.retry_after : DEFAULT_RETRY_AFTER
          pause(delay, "HTTP 429")
          return 0
        elsif status == 400 || status == 413 || status == 422
          removed = @pending.shift
          @pending_bytes -= removed.body.bytesize unless removed.nil?
          drop(pending.item_count, "central refused batch (HTTP " + status.to_s + ")")
          return 2
        elsif status == 401 || status == 403 || status == 404
          retry_later(pending, "central refused token or URL (HTTP " + status.to_s + ")", REFUSED_PAUSE)
          return 0
        else
          reason = result.error.empty? ? ("HTTP " + status.to_s) : result.error
          retry_later(pending, reason, 0.0)
          return 0
        end
      end

      def retry_later(pending, reason, fixed_delay)
        pending.attempts += 1
        if pending.attempts >= MAX_ATTEMPTS
          removed = @pending.shift
          @pending_bytes -= removed.body.bytesize unless removed.nil?
          drop(pending.item_count, "gave up after " + MAX_ATTEMPTS.to_s + " attempts (" + reason + ")")
        end
        delay = fixed_delay > 0.0 ? fixed_delay : next_backoff
        pause(delay, reason)
        nil
      end

      def pause(seconds, reason)
        @retry_at = Process.clock_gettime(Process::CLOCK_MONOTONIC) + seconds
        unless @failing
          @failing = true
          warn "[rails_pulse] could not deliver to central (" + reason + "); holding " +
               @pending.length.to_s + " batch(es), retrying in " + seconds.round.to_s + "s"
        end
        nil
      end

      def recovered
        @retry_at = 0.0
        @backoff = 0.0
        if @failing
          @failing = false
          warn "[rails_pulse] delivering to central again"
        end
        nil
      end

      def next_backoff
        base = @backoff > 0.0 ? @backoff * 2.0 : BACKOFF_START
        base = BACKOFF_MAX if base > BACKOFF_MAX
        @backoff = base
        base * (0.5 + (rand / 2.0))
      end

      def drop(count, reason)
        return if count <= 0
        @dropped_total += count
        @drop_notice_count += count
        now = Process.clock_gettime(Process::CLOCK_MONOTONIC)
        return if @drop_noticed_at > 0.0 && (now - @drop_noticed_at) < LOG_INTERVAL
        warn "[rails_pulse] dropped " + @drop_notice_count.to_s + " item(s): " + reason
        @drop_noticed_at = now
        @drop_notice_count = 0
        nil
      end
    end

    class Writer
      def initialize
        @lock = Mutex.new
        @sender = Sender.new
        @queue = [""]
        @queue.pop
        @pid = Process.pid
        @running = false
        @dropped = 0
        @dropped_at_last_heartbeat = 0
        @last_heartbeat_at = 0.0
      end

      def enqueue(item_json)
        return false unless RailsPulse.enabled?
        unless RailsPulse.configuration.async
          @sender.deliver([item_json])
          return true
        end
        start_thread = false
        accepted = false
        @lock.synchronize do
          reset_if_forked
          if @queue.length >= QUEUE_SIZE
            @dropped += 1
            accepted = false
          else
            @queue.push(item_json)
            accepted = true
          end
          unless @running
            @running = true
            start_thread = true
          end
        end
        if start_thread
          begin
            Thread.new { run_loop }
          rescue StandardError
            @lock.synchronize { @running = false }
            raise
          end
        end
        accepted
      rescue StandardError
        false
      end

      def flush!
        return 0 unless RailsPulse.enabled?
        batch = drain_batch(QUEUE_SIZE, true)
        @sender.deliver(batch)
        batch.length
      end

      def run_loop
        while true
          begin
            unless RailsPulse.enabled?
              sleep(FLUSH_INTERVAL)
              next
            end
            batch = drain_batch(BATCH_SIZE, false)
            if batch.empty?
              @sender.deliver(batch)
              sleep(FLUSH_INTERVAL)
            else
              @sender.deliver(batch)
            end
          rescue StandardError => e
            warn "[rails_pulse] writer error: " + e.class.to_s + " - " + e.message.to_s
            sleep(FLUSH_INTERVAL)
          end
        end
      end

      private

      def reset_if_forked
        return if @pid == Process.pid
        @pid = Process.pid
        @queue = [""]
        @queue.pop
        @running = false
        @dropped = 0
        @dropped_at_last_heartbeat = 0
        @last_heartbeat_at = 0.0
        nil
      end

      def drain_batch(limit, force_only_queued)
        batch = [""]
        batch.pop
        include_hb = false
        hb_queue_depth = 0
        hb_dropped = 0
        hb_dropped_total = 0

        @lock.synchronize do
          reset_if_forked
          while batch.length < limit && !@queue.empty?
            item = @queue.shift
            batch.push(item) unless item.nil?
          end
          unless force_only_queued
            now = Process.clock_gettime(Process::CLOCK_MONOTONIC)
            if @last_heartbeat_at == 0.0 || (now - @last_heartbeat_at) >= HEARTBEAT_INTERVAL
              @last_heartbeat_at = now
              include_hb = true
              hb_queue_depth = @queue.length
              hb_dropped = @dropped - @dropped_at_last_heartbeat
              @dropped_at_last_heartbeat = @dropped
              hb_dropped_total = @dropped
            end
          end
        end

        if include_hb
          sample = @sender.take_dropped_sample
          sender_dropped = sample[0]
          sender_dropped_total = sample[1]
          batch.push(build_heartbeat(hb_queue_depth, hb_dropped + sender_dropped, hb_dropped_total + sender_dropped_total))
        end
        batch
      end

      def build_heartbeat(queue_depth, dropped, dropped_total)
        label = Remote.host_label
        out = +"{\"type\":\"writer_heartbeat\",\"hostname\":"
        out << Json.str(Remote.hostname)
        out << ",\"pid\":"
        out << Process.pid.to_s
        out << ",\"host_label\":"
        out << Json.nullable_str(label)
        out << ",\"queue_size\":"
        out << QUEUE_SIZE.to_s
        out << ",\"queue_depth\":"
        out << queue_depth.to_s
        out << ",\"dropped\":"
        out << dropped.to_s
        out << ",\"dropped_total\":"
        out << dropped_total.to_s
        out << ",\"sampled_at\":"
        out << Json.str(Json.iso8601_utc(Time.now.to_f))
        out << "}"
        out
      end
    end

    WRITER = Writer.new

    def self.writer
      WRITER
    end
  end

  def self.flush!
    Remote.writer.flush!
  end

  module Subscribers
    LOCK = Mutex.new
    @subscribed = false

    def self.ensure_subscribed!
      return nil if @subscribed
      LOCK.synchronize do
        return nil if @subscribed
        subs = []
        begin
          subs << ActiveSupport::Notifications.monotonic_subscribe("start_processing.action_controller") do |_name, _start, _finish, _id, payload|
            ctx = Thread.current[:rails_pulse_ctx]
            unless ctx.nil?
              ctrl = payload[:controller].to_s
              act = payload[:action].to_s
              ctx.controller_action = PathNormalizer.controller_action(ctrl, act)
              rp = payload[:route_pattern]
              ctx.route_pattern = rp.to_s unless rp.nil?
            end
          end
          subs << ActiveSupport::Notifications.monotonic_subscribe("process_action.action_controller") do |_name, start, finish, _id, payload|
            ctx = Thread.current[:rails_pulse_ctx]
            unless ctx.nil?
              label = PathNormalizer.controller_action(payload[:controller].to_s, payload[:action].to_s)
              unless label.empty?
                epoch = ctx.wall_offset + start
                epoch = 0.0 if epoch < 0.0
                ctx.add_operation(Operation.new("controller", label, "", (finish - start) * 1000.0, epoch, Json.iso8601_utc(epoch), false))
              end
            end
          end
          subs << ActiveSupport::Notifications.monotonic_subscribe("sql.active_record") do |_name, start, finish, _id, payload|
            ctx = Thread.current[:rails_pulse_ctx]
            unless ctx.nil?
              sql = payload[:sql].to_s
              unless sql.empty? || sql.include?("rails_pulse_")
                redacted = SqlRedactor.redact(sql)
                epoch = ctx.wall_offset + start
                epoch = 0.0 if epoch < 0.0
                ctx.add_operation(Operation.new("sql", "", redacted, (finish - start) * 1000.0, epoch, Json.iso8601_utc(epoch), payload[:cached] == true))
              end
            end
          end
          subs << ActiveSupport::Notifications.monotonic_subscribe("render_template.action_view") do |_name, start, finish, _id, payload|
            ctx = Thread.current[:rails_pulse_ctx]
            unless ctx.nil?
              ident = payload[:identifier].to_s
              unless ident.empty?
                epoch = ctx.wall_offset + start
                epoch = 0.0 if epoch < 0.0
                ctx.add_operation(Operation.new("template", ident, "", (finish - start) * 1000.0, epoch, Json.iso8601_utc(epoch), false))
              end
            end
          end
          subs << ActiveSupport::Notifications.monotonic_subscribe("render_partial.action_view") do |_name, start, finish, _id, payload|
            ctx = Thread.current[:rails_pulse_ctx]
            unless ctx.nil?
              ident = payload[:identifier].to_s
              unless ident.empty?
                epoch = ctx.wall_offset + start
                epoch = 0.0 if epoch < 0.0
                ctx.add_operation(Operation.new("partial", ident, "", (finish - start) * 1000.0, epoch, Json.iso8601_utc(epoch), false))
              end
            end
          end
          subs << ActiveSupport::Notifications.monotonic_subscribe("render_collection.action_view") do |_name, start, finish, _id, payload|
            ctx = Thread.current[:rails_pulse_ctx]
            unless ctx.nil?
              ident = payload[:identifier].to_s
              unless ident.empty?
                epoch = ctx.wall_offset + start
                epoch = 0.0 if epoch < 0.0
                ctx.add_operation(Operation.new("collection", ident, "", (finish - start) * 1000.0, epoch, Json.iso8601_utc(epoch), false))
              end
            end
          end
        rescue StandardError
          subs.each { |sub| ActiveSupport::Notifications.unsubscribe(sub) }
          raise
        end
        @subscribed = true
      end
      nil
    end
  end

  if defined?(::RequestHooks::Hook)
    class RequestHook < ::RequestHooks::Hook
    def request_begin(req, _res)
      Thread.current[:rails_pulse_ctx] = nil
      Thread.current[:roundhouse_route_pattern] = ""
      return false unless RailsPulse.enabled?
      return false if Thread.current[:rails_pulse_skip] == true
      return false if ignored?(req)

      Subscribers.ensure_subscribed!
      Thread.current[:rails_pulse_ctx] = RequestContext.new(
        Process.clock_gettime(Process::CLOCK_MONOTONIC),
        Time.now.to_f
      )
      false
    rescue StandardError
      Thread.current[:rails_pulse_ctx] = nil
      false
    end

    def request_end(req, res)
      ctx = Thread.current[:rails_pulse_ctx]
      Thread.current[:rails_pulse_ctx] = nil
      matched_pattern = Thread.current[:roundhouse_route_pattern]
      Thread.current[:roundhouse_route_pattern] = ""
      return nil if ctx.nil?
      return nil if res.upgrading_ws
      # Static assets served directly from static/ or public/ bypass controllers
      # (ActionDispatch::Static sits outside RailsPulse::Middleware in Rails).
      return nil if ctx.controller_action.empty? && !res.file_path.empty?

      ctx.active = false
      duration = (Process.clock_gettime(Process::CLOCK_MONOTONIC) - ctx.start_mono) * 1000.0
      status = res.status.to_i
      status = 200 if status <= 0
      req_id = ctx.request_uuid
      size = response_size(res)
      route_pattern = ctx.route_pattern
      if route_pattern.empty? && !matched_pattern.nil?
        route_pattern = matched_pattern.to_s
      end
      path = PathNormalizer.normalize(req.path, route_pattern)

      item = build_request_json(req.verb, path, duration, status, ctx.controller_action, ctx.occurred_at, req_id, size, ctx.operations)
      Remote.writer.enqueue(item)
      nil
    rescue StandardError
      nil
    end

    private

    def ignored?(req)
      path = req.path
      mount_path = RailsPulse.configuration.mount_path
      return true if !mount_path.empty? && path.start_with?(mount_path)
      method_path = req.verb + " " + path
      list = RailsPulse.configuration.ignored_routes
      i = 0
      while i < list.length
        pat = list[i]
        return true if pat == path || pat == method_path
        i += 1
      end
      false
    end

    def response_size(res)
      unless res.file_path.empty?
        return File.exist?(res.file_path) ? File.size(res.file_path) : 0
      end
      res.body.bytesize
    rescue StandardError
      0
    end

    def build_request_json(verb, path, duration, status, controller_action, occurred_at, request_uuid, size, ops)
      out = +"{\"type\":\"request\",\"method\":"
      out << Json.str(verb)
      out << ",\"path\":"
      out << Json.str(path)
      out << ",\"duration\":"
      out << Json.non_neg_float(duration)
      out << ",\"status\":"
      out << status.to_s
      out << ",\"controller_action\":"
      out << Json.nullable_str(controller_action)
      out << ",\"occurred_at\":"
      out << Json.str(occurred_at)
      out << ",\"is_error\":"
      out << (status >= 500 ? "true" : "false")
      out << ",\"request_uuid\":"
      out << Json.str(request_uuid)
      out << ",\"response_size_bytes\":"
      out << size.to_s
      out << ",\"operations\":["
      i = 0
      while i < ops.length
        out << "," if i > 0
        out << ops[i].to_json_item
        i += 1
      end
      out << "]}"
      out
    end
    end
  end
end

RequestHooks.register(RailsPulse::RequestHook.new) if defined?(::RequestHooks) && defined?(RailsPulse::RequestHook)
