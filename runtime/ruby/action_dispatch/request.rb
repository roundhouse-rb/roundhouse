# frozen_string_literal: true
# ActionDispatch::Request — the request-object surface controllers,
# filters, and helpers reach (`request.remote_ip`, `request.referer`,
# `request.xhr?`, `request.env[...]`, `request.get?`). Typed fields the
# dispatcher assigns from its transport (Tep under the spinel binary),
# not an env-hash bag — per-field types keep every read concrete under
# AOT. `env` remains as the one compat bag: lobsters reads
# `env["HTTP_USER_AGENT"]` and writes scratch keys
# (`exception_notifier.exception_data`), shapes the typed fields can't
# carry.
#
# Loaded explicitly by the spinel scaffold's main.rb (not from the
# action_dispatch require chain): the CRuby tree keeps its overlay
# Request (CGI-env-backed, runtime/action_dispatch_request.rb) and must
# not blend the two shapes.
require_relative "headers"
require_relative "request_path_parameters"

module ActionDispatch
  # `request.body` — the raw body as Rails hands it back: an IO, not the
  # String. campfire's bot endpoints read it the way Rails documents
  # (`request.body.rewind; request.body.read.force_encoding("UTF-8")`),
  # and a String answers none of that. The bytes tep read are the
  # storage; this is the cursor over them, the subset of Rack's input
  # (`StringIO` under CRuby, whose overlay twin hands back exactly that)
  # a controller reaches: `rewind`, `read` (with or without a length),
  # `string`, `size`, `eof?`.
  #
  # NOT `StringIO` itself: that is a stdlib class the strict targets do
  # not carry, and one method each is what a request body needs.
  class RequestBody
    def initialize(text)
      @text = text
      @pos = 0
    end

    # The whole body as a String, whatever the cursor says — Rack's
    # `StringIO#string`, and what `raw_post` is built on.
    def string
      @text
    end

    def rewind
      @pos = 0
      0
    end

    # Rack's input (`StringIO`) answers: with no length (or nil), from
    # the cursor to the end, "" once there; with a positive length, up to
    # that many BYTES from the cursor, nil once there; with 0, "". A
    # negative length raises. A gem bounding a body reads
    # `request.body.read(max_bytes + 1)`, so the cursor counts bytes, not
    # characters: `read(n)` on a multibyte body stops where `StringIO`
    # does, inside a character if n says so. As `StringIO` does, a
    # bounded read answers binary (`.b`), since its bytes can end inside a
    # character, and an unbounded one keeps the body's encoding.
    #
    # A bounded read slices only the bytes it answers, from the body at
    # the cursor: a gem draining a large body `read(4096)` at a time copies
    # each chunk once, not the whole unread rest per chunk.
    def read(length = nil)
      total = @text.bytesize
      if length.nil?
        rest = @text.byteslice(@pos, total - @pos).to_s
        @pos = total
        return rest
      end
      raise ArgumentError, "negative length #{length} given" if length < 0
      return @text.byteslice(0, 0).to_s.b if length == 0
      return nil if @pos >= total
      out = @text.byteslice(@pos, length).to_s.b
      @pos += out.bytesize
      out
    end

    def size
      @text.bytesize
    end

    def length
      @text.bytesize
    end

    def eof?
      @pos >= @text.bytesize
    end
  end

  # `ActionDispatch::TestRequest.create(env)` — the Request a test
  # builds by hand, from a Rack env rather than from a transport.
  # campfire's opengraph-embed test names the host its own links must
  # be dropped for:
  #
  #   Current.set request: ActionDispatch::TestRequest.create("HTTP_HOST" => "once.campfire.test")
  #
  # ONE PER REQUEST SHAPE, which is why this is not in the shared test
  # harness: the two ruby-family trees run genuinely different Request
  # classes (see the header of `runtime/action_dispatch_request.rb`, the
  # CRuby overlay's env-backed twin, which carries its own `create`).
  # This one is the accessor-backed class below, so `create` maps the
  # env keys that class models and leaves the rest in `env` — where a
  # reader that wants them can still find them, exactly as Rails would.
  #
  # RAILS' OWN DEFAULTS for what the env omits, which the class's
  # `initialize` already supplies: "localhost", "/", GET. A test that
  # names only a host gets a request that is otherwise ordinary.
  module TestRequest
    # NO DEFAULT on `env`, though Rails' has one: an optional
    # parameter widens the slot on a strict target (spinel typed the
    # hash `sp_RbVal` and the `env=` below would not take it), and
    # every caller names an env — a `TestRequest` with no env is a
    # `Request.new`.
    def self.create(env)
      r = Request.new
      r.env = env
      raw_addr = "127.0.0.1"
      raw_xff = ""
      env.each do |k, value|
        if k == "HTTP_HOST" || k == "PATH_INFO" || k == "REQUEST_METHOD" ||
           k == "QUERY_STRING" || k == "SCRIPT_NAME" || k == "HTTP_REFERER" ||
           k == "REMOTE_ADDR" || k == "HTTP_X_FORWARDED_FOR"
          s = value.to_s
          if k == "HTTP_HOST"
            r.host = s
          elsif k == "PATH_INFO"
            r.path = s
          elsif k == "REQUEST_METHOD"
            r.request_method = s
          elsif k == "QUERY_STRING"
            r.query_string = s
          elsif k == "SCRIPT_NAME"
            r.script_name = s
          elsif k == "HTTP_REFERER"
            r.referer = s
          elsif k == "REMOTE_ADDR"
            raw_addr = s
          elsif k == "HTTP_X_FORWARDED_FOR"
            raw_xff = s
          end
        end
      end
      r.remote_addr = raw_addr
      r.remote_ip = Request.resolve_remote_ip(raw_addr, raw_xff)
      r
    end
  end

  class Request
    attr_accessor :remote_ip
    attr_accessor :remote_addr
    attr_accessor :path
    attr_accessor :query_string
    # Rack's SCRIPT_NAME — the prefix the app is mounted under, "" at
    # the root. Campfire's cable helper joins it with Action Cable's
    # mount path to build the socket URL, so every page that renders
    # the layout reads it.
    attr_accessor :script_name
    attr_accessor :request_method
    attr_accessor :referer
    # `host` is a method: it answers `raw_host_with_port`, while `@host`
    # stays the Host header the dispatcher stored.
    attr_accessor :env
    # Rails' `request.flash`: the flash the controller serving this request holds (Devise asks `request.respond_to?(:flash)`).
    attr_accessor :flash
    # Rails' `request_parameters`: the BODY's params alone, without the
    # query string or the path captures. ParamsWrapper copies from these
    # (`Params.wrap`); the dispatcher fills them.
    attr_accessor :request_parameters
    # Rails' `query_parameters`: the QUERY STRING's params alone, nested
    # by the dispatcher's own parser (`ParamBuilder` on the spinel lane,
    # which fills it; the CRuby overlay twin parses `query_string` on
    # read). A reader, not a re-parse here: this file is shared with
    # every target and names neither parser.
    attr_accessor :query_parameters

    def initialize
      @flash = nil
      @remote_ip = "127.0.0.1"
      @remote_addr = nil
      @path = "/"
      @query_string = +""
      @script_name = +""
      @request_method = "GET"
      @referer = +""
      @host = "localhost"
      @format = "html"
      @body = +""
      @body_io = nil
      @env = {}
      @request_parameters = {}
      @query_parameters = {}
      @path_parameters = RequestPathParameters.new({})
      # `@params` too, and for a reason `@env` shows: `Request.for`
      # COPIES into both (`params.each { |k, v| r.params[k] = v }`),
      # which READS the slot before anything writes it. Unset, that read
      # is nil on a dynamic target and a null `sp_StrPolyHash *` under
      # spinel AOT — `sp_StrPolyHash_set` then dereferences it and the
      # whole test binary segfaults with no output.
      #
      # It went unnoticed because the two trees run DIFFERENT Request
      # classes: the CRuby lane loads the overlay twin
      # (`runtime/action_dispatch_request.rb`), so `ruby_toolchain`
      # passes the same test file this one dies on. Every ivar this
      # class declares gets a value here, or only the AOT lane finds
      # out.
      @params = {}
      # Declared in the .rbs and previously left unset — the same
      # defect `@params` had, one read away from surfacing.
      @user_agent = +""
      @session_options = {}
      # Not a Session yet: a request no dispatcher restored one for (a cable handshake's) builds it on first read, as Rails' does.
      @session = nil
      # Memo for `content_security_policy`. False until the first read
      # copies the app default; a later read returns that same object so
      # a before_action and the header writer share the narrowed policy.
      @csp_ready = false
      @content_security_policy = nil
    end

    # Rack's per-request session options. The one key the corpus writes
    # is `:skip` — lobsters' `clear_session_cookie` after-action sets it
    # on an anonymous page whose session holds only defaults, so the
    # response carries no session cookie. Typed Boolean-valued: the
    # other keys rack reads (`:expire_after`, `:renew`, …) are consumed
    # by a cookie-store middleware we don't run, and a write of one
    # refuses at the type rather than being silently ignored.
    # `request.headers["Accept-Encoding"]` — see `Http::Headers`.
    def headers
      ActionDispatch::Http::Headers.new(@env)
    end

    def request_id
      value = @env["action_dispatch.request_id"]
      return nil if value.nil?
      value.to_s
    end

    def request_id=(value)
      @env["action_dispatch.request_id"] = value
      value
    end

    def uuid
      request_id
    end

    def session_options
      @session_options
    end

    # Not read from `@env["rack.session"]` as Rails does: that value is untyped, and the slot keeps it a Session.
    def session
      @session = ActionDispatch::Session.new if @session.nil?
      @session
    end

    def session=(value)
      @session = value
    end

    # Rails' `Request#reset_session` (Warden's `reset_session!` on sign-out): the session emptied in place, so what
    # holds it sees it empty too.
    def reset_session
      session.clear
    end

    # Whether the dispatcher should leave the session cookie alone this
    # response (Rails: the session middleware skips its commit).
    def session_skip?
      @session_options[:skip] == true
    end

    # Rails accepts a symbol (`request.format = :json`); store the
    # canonical string.
    def format=(value)
      @format = value.to_s
    end

    # Rails' `request.format`: the negotiated Mime::Type, which answers
    # `== :json` as well as `== "application/json"`.
    def format
      return Mime::Type.new("*/*", :all) if @format == "*/*" || @format == "all"
      type = Mime::Type.lookup_by_extension(@format)
      return type unless type.nil?
      Mime::Type.new("text/html", :html)
    end

    # Rack's `request.media_type`: the Content-Type without parameters, downcased, or nil when absent.
    def media_type
      raw = @env["CONTENT_TYPE"]
      return nil if raw.nil?
      mt = raw.to_s.split(";", 2)[0].to_s.strip.downcase
      mt.empty? ? nil : mt
    end

    # Rails' `request.content_mime_type`: `Mime::Type` for `media_type`, or nil when absent.
    def content_mime_type
      mt = media_type
      return nil if mt.nil?
      Mime::Type.lookup(mt)
    end

    # The body the transport (or the test harness) hands over is a
    # String; what a controller reads back is the IO over it. A fresh
    # write drops the old cursor, so a body assigned twice — the
    # harness re-posting through one Request — starts at 0 again.
    def body=(value)
      @body = value
      @body_io = nil
      value
    end

    def body
      @body_io = RequestBody.new(@body) if @body_io.nil?
      @body_io
    end

    # Rails' `raw_post`: the body as one String, cursor untouched.
    def raw_post
      @body
    end

    # Rails checks the ordinary Rack Authorization key, legacy server
    # spellings, and the CGI redirect fallback.
    def authorization
      ActionDispatch::Http::Headers.authorization(@env)
    end

    def path_parameters
      @path_parameters
    end

    def path_parameters=(values)
      @path_parameters = RequestPathParameters.new(values)
    end

    # Rails' `Request.new(env)`: a wrapper over the env, whose state is the request's, so the request the routes
    # serve for this env (`roundhouse.request`), or a new one where none is.
    def self.for_env(env)
      found = env["roundhouse.request"]
      return found if found.is_a?(ActionDispatch::Request)
      # Not a request of its own env: what it is asked for and writes (its cookie jar) is the env's, as Rails' is.
      request = ActionDispatch::Request.new
      request.env = env
      # The session the dispatcher restored into the env, so a reset here is the one it persists.
      restored = env["rack.session"]
      request.session = restored if restored.is_a?(ActionDispatch::Session)
      request
    end

    # Rails' HTTP_METHOD_LOOKUP: the verb as a Symbol, `M-SEARCH` as `:m_search`.
    def request_method_symbol
      @request_method.downcase.tr("-", "_").to_sym
    end

    def get?
      @request_method == "GET"
    end

    def post?
      @request_method == "POST"
    end

    def put?
      @request_method == "PUT"
    end

    def patch?
      @request_method == "PATCH"
    end

    # `head?` sits beside `get?` because Rails' "is this a safe
    # request" idiom is `request.get? || request.head?` and campfire
    # writes exactly that (`BlockBannedRequests#safe_request?`). It had
    # no caller only because the `unless:` guard naming that predicate
    # was carried and never enforced; enforcing it turned a silently
    # skipped condition into 128 `undefined method 'head?'`.
    def head?
      @request_method == "HEAD"
    end

    # Rails' `/XMLHttpRequest/i.match?`: anywhere in the header, any case.
    def xhr?
      @env.fetch("HTTP_X_REQUESTED_WITH", "").to_s.downcase.include?("xmlhttprequest")
    end

    def inertia?
      @env.fetch("HTTP_X_INERTIA", "").to_s != ""
    end

    def fullpath
      if @query_string == ""
        @path
      else
        @path + "?" + @query_string
      end
    end

    # Rack's PATH_INFO, the path below the mount point, which `path`
    # holds here (Rails' `path` is `script_name + path_info`).
    def path_info
      @path
    end

    # No middleware rewrites paths here, so original_* == current.
    def original_fullpath
      fullpath
    end

    # Rack's answer to "did the client connect over TLS?": the server
    # says so (`HTTPS=on`), or a proxy that terminated TLS in front of
    # us says so in `X-Forwarded-Proto` — Fly, a load balancer, Kamal's
    # proxy. Rack honors the header without configuration, so Rails
    # does too; answering http behind such a proxy made every absolute
    # URL (`room_refresh_url`, the direct-upload URL) mixed content on
    # an https page, and the browser blocked the fetch.
    def ssl?
      return true if @env.fetch("HTTPS", "").to_s == "on"
      forwarded = @env.fetch("HTTP_X_FORWARDED_PROTO", "").to_s.split(",").first.to_s.strip.downcase
      return forwarded == "https" unless forwarded.empty?
      # No proxy header: the scheme Rack itself reports, the one key the
      # Rack spec requires (`Rack::Request#scheme`'s last resort).
      @env.fetch("rack.url_scheme", "").to_s.downcase == "https"
    end

    # Rails' `request.optional_port`: the port, unless it is the
    # scheme's standard one (80, or 443 over TLS) — then nil, so a URL
    # built from it carries no `:port`. The authority is
    # `raw_host_with_port` (port included), which is how `base_url`
    # uses it. campfire's `default_url_options` passes it as `port:`.
    def optional_port
      authority = raw_host_with_port
      sep = authority.rindex(":")
      return nil if sep.nil? || authority.end_with?("]")
      port = authority[(sep + 1)..].to_s.to_i
      return nil if port == 0
      return nil if port == (ssl? ? 443 : 80)
      port
    end

    # Rails' `raw_host_with_port`. The last `X-Forwarded-Host` entry is
    # the client-facing authority, and only from a loopback or private
    # peer (the proxy in front of the app). A public client can set the
    # header itself, so it does not override Host. A value that is not
    # a host authority is ignored, so it cannot land in a Location or
    # an href. `config.hosts` is not applied yet.
    def raw_host_with_port
      forwarded = forwarded_authority
      return forwarded unless forwarded.empty?
      @host.to_s
    end

    def host
      raw_host_with_port
    end

    def host=(value)
      @host = value.to_s
    end

    # Rails' `domain` and `subdomains` at the default `tld_length` of 1,
    # over the host without its port; an IPv4 host has neither.
    def domain
      parts = named_host_parts
      return nil if parts.empty?
      parts.last(2).join(".")
    end

    def subdomains
      parts = named_host_parts
      return [] if parts.length < 3
      parts[0, parts.length - 2].to_a
    end

    def subdomain
      subdomains.join(".")
    end

    def named_host_parts
      name = host.sub(/:[0-9]+\z/, "")
      return [] if name.match?(/\A[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+\z/)
      name.split(".")
    end

    # The header first: most requests have none, and a page asks for its host once per absolute URL. The peer's address is
    # parsed only for a header it could vouch for, and an untrusted peer's header is not read.
    def forwarded_authority
      forwarded = @env.fetch("HTTP_X_FORWARDED_HOST", "").to_s
      return "" if forwarded.empty? || !trusted_forwarded_peer?
      forwarded = forwarded.split(",").last.to_s.strip
      return "" unless host_authority?(forwarded)
      forwarded
    end

    def self.hex_digit_value(ch, base)
      n = -1
      n = ch.ord - 48 if ch >= "0" && ch <= "9"
      if base == 16
        n = ch.ord - 87 if ch >= "a" && ch <= "f"
        n = ch.ord - 55 if ch >= "A" && ch <= "F"
      end
      return -1 if n < 0 || n >= base
      n
    end

    def self.parse_dec_octet(part)
      return -1 if part.length == 0 || part.length > 3
      value = 0
      i = 0
      while i < part.length
        d = hex_digit_value(part[i, 1].to_s, 10)
        return -1 if d < 0
        value = value * 10 + d
        i += 1
      end
      return -1 if value > 255
      value
    end

    def self.parse_v4_octets(text)
      parts = text.split(".", -1)
      return [] if parts.length != 4
      a = parse_dec_octet(parts[0].to_s)
      return [] if a < 0
      b = parse_dec_octet(parts[1].to_s)
      return [] if b < 0
      c = parse_dec_octet(parts[2].to_s)
      return [] if c < 0
      d = parse_dec_octet(parts[3].to_s)
      return [] if d < 0
      [a, b, c, d]
    end

    def self.parse_hex_group(group)
      return -1 if group.length == 0 || group.length > 4
      value = 0
      i = 0
      while i < group.length
        d = hex_digit_value(group[i, 1].to_s, 16)
        return -1 if d < 0
        value = value * 16 + d
        i += 1
      end
      value
    end

    def self.parse_v6_groups(part, allow_v4)
      out = []
      return out if part.length == 0
      groups = part.split(":", -1)
      i = 0
      while i < groups.length
        group = groups[i].to_s
        if group.include?(".")
          return [-1] if !allow_v4 || i != groups.length - 1
          v4 = parse_v4_octets(group)
          return [-1] if v4.length != 4
          out << v4[0]
          out << v4[1]
          out << v4[2]
          out << v4[3]
        else
          val = parse_hex_group(group)
          return [-1] if val < 0
          out << (val / 256)
          out << (val % 256)
        end
        i += 1
      end
      out
    end

    def self.ascii_byte_at(bytes, i)
      raise ArgumentError, "ascii_byte_at: index outside bytes" if i < 0 || i >= bytes.length
      bytes[i]
    end

    def self.ascii_strip(text)
      printable = " !\"\#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~"
      bytes = text.bytes
      start_i = 0
      while start_i < bytes.length
        b = ascii_byte_at(bytes, start_i)
        break unless b == 32 || (b >= 9 && b <= 13)
        start_i += 1
      end
      end_i = bytes.length
      while end_i > start_i
        b = ascii_byte_at(bytes, end_i - 1)
        break unless b == 32 || (b >= 9 && b <= 13)
        end_i -= 1
      end
      out = ""
      i = start_i
      while i < end_i
        b = ascii_byte_at(bytes, i)
        return "" if b < 32 || b > 126
        out = out + printable[b - 32, 1].to_s
        i += 1
      end
      out
    end

    def self.split_ascii_xff(raw)
      printable = " !\"\#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~"
      bytes = raw.bytes
      out = []
      i = 0
      n = bytes.length
      while i < n
        seg_start = i
        while i < n && ascii_byte_at(bytes, i) != 44
          i += 1
        end
        seg_end = i
        i += 1 if i < n && ascii_byte_at(bytes, i) == 44
        while seg_start < seg_end
          b = ascii_byte_at(bytes, seg_start)
          break unless b == 32 || (b >= 9 && b <= 13)
          seg_start += 1
        end
        while seg_end > seg_start
          b = ascii_byte_at(bytes, seg_end - 1)
          break unless b == 32 || (b >= 9 && b <= 13)
          seg_end -= 1
        end
        if seg_start < seg_end
          seg = ""
          valid = true
          j = seg_start
          while j < seg_end
            b = ascii_byte_at(bytes, j)
            if b < 32 || b > 126
              valid = false
              break
            end
            seg = seg + printable[b - 32, 1].to_s
            j += 1
          end
          out << seg if valid
        end
      end
      out
    end

    def self.valid_v6_zone?(zone)
      return false if zone.length == 0
      i = 0
      while i < zone.length
        ch = zone[i, 1].to_s
        ok = (ch >= "a" && ch <= "z") || (ch >= "A" && ch <= "Z") || (ch >= "0" && ch <= "9") || ch == "." || ch == "_" || ch == "-"
        return false unless ok
        i += 1
      end
      true
    end

    def self.valid_port?(port)
      return false if port.length == 0 || port.length > 5
      value = 0
      i = 0
      while i < port.length
        d = hex_digit_value(port[i, 1].to_s, 10)
        return false if d < 0
        value = value * 10 + d
        i += 1
      end
      value <= 65535
    end

    def self.parse_v6_octets(text)
      addr = text
      has_zone = false
      pct = text.index("%")
      unless pct.nil?
        pct_i = pct.to_i
        zone = text[pct_i + 1, text.length - pct_i - 1].to_s
        return [] unless valid_v6_zone?(zone)
        addr = text[0, pct_i].to_s
        has_zone = true
      end
      head = addr
      tail = ""
      elided = false
      idx = addr.index("::")
      unless idx.nil?
        idx_i = idx.to_i
        elided = true
        head = addr[0, idx_i].to_s
        tail = addr[idx_i + 2, addr.length - idx_i - 2].to_s
        return [] if tail.include?("::")
      end

      left = parse_v6_groups(head, !elided)
      return [] if left.length == 1 && left[0] < 0
      right = parse_v6_groups(tail, true)
      return [] if right.length == 1 && right[0] < 0

      fill = 16 - left.length - right.length
      if elided
        return [] if fill < 2
      else
        return [] if fill != 0
      end

      out = []
      i = 0
      while i < left.length
        out << left[i]
        i += 1
      end
      j = 0
      while j < fill
        out << 0
        j += 1
      end
      k = 0
      while k < right.length
        out << right[k]
        k += 1
      end
      if has_zone && !(out[0] == 0xfe && (out[1] & 0xc0) == 0x80)
        return []
      end
      out
    end

    def self.parse_ip_octets(text)
      return [] if text.length == 0
      return parse_v6_octets(text) if text.include?(":")
      parse_v4_octets(text)
    end

    def self.trusted_v4_octets?(a, b)
      return true if a == 127
      return true if a == 10
      return true if a == 172 && (b & 0xf0) == 16
      return true if a == 169 && b == 254
      a == 192 && b == 168
    end

    def self.cgnat_v4_octets?(a, b)
      a == 100 && (b & 0xc0) == 64
    end

    def self.ipv4_mapped_v6?(octets)
      return false if octets.length != 16
      i = 0
      while i < 10
        return false if octets[i] != 0
        i += 1
      end
      octets[10] == 0xff && octets[11] == 0xff
    end

    def self.trusted_octets?(octets)
      return false if octets.empty?
      if octets.length == 16
        if ipv4_mapped_v6?(octets)
          return trusted_v4_octets?(octets[12], octets[13])
        end
        loopback = octets[15] == 1
        if loopback
          j = 0
          while j < 15
            if octets[j] != 0
              loopback = false
              break
            end
            j += 1
          end
          return true if loopback
        end
        return true if (octets[0] & 0xfe) == 0xfc
        return octets[0] == 0xfe && (octets[1] & 0xc0) == 0x80
      end

      trusted_v4_octets?(octets[0], octets[1])
    end

    # Matches Rails 8.1.4.1's `ActionDispatch::RemoteIp::TRUSTED_PROXIES`:
    # loopback (`127.0.0.0/8`, `::1`), RFC 1918 private (`10.0.0.0/8`,
    # `172.16.0.0/12`, `192.168.0.0/16`), link-local (`169.254.0.0/16`,
    # `fe80::/10`), RFC 4193 ULA (`fc00::/7`), and IPv4-mapped IPv6 forms
    # of the IPv4 ranges (dotted-quad and hex). Excludes CGNAT
    # (`100.64.0.0/10`), matching Rails' default proxy list. Deployments
    # with untrusted private-network peers must sanitize forwarding headers
    # at the edge or block direct listener access, matching Rails' model.
    def self.trusted_proxy_ip?(value)
      ip = ascii_strip(value.to_s)
      # An empty peer is not loopback: a UNIX-socket connection on the
      # Spinel server has no address, and trusting that would honor a
      # client-supplied forwarding header on every such connection.
      return false if ip.empty?
      low = ip.downcase
      return true if low == "localhost"

      trusted_octets?(parse_ip_octets(low))
    end

    # Preserves Roundhouse's existing forwarded-host peer policy: all
    # `trusted_proxy_ip?` ranges plus RFC 6598 CGNAT (`100.64.0.0/10` and
    # its IPv4-mapped IPv6 form) used by private overlay proxies.
    def self.trusted_forwarded_host_peer?(value)
      ip = ascii_strip(value.to_s)
      return false if ip.empty?
      low = ip.downcase
      return true if low == "localhost"

      octets = parse_ip_octets(low)
      return false if octets.empty?
      return true if trusted_octets?(octets)
      return cgnat_v4_octets?(octets[12], octets[13]) if ipv4_mapped_v6?(octets)
      return cgnat_v4_octets?(octets[0], octets[1]) if octets.length == 4
      false
    end

    def self.strip_ip_port(token)
      t = ascii_strip(token.to_s)
      return "" if t.empty?
      if t.start_with?("[")
        close = t.index("]")
        return "" if close.nil?
        close_i = close.to_i
        return "" if close_i <= 1
        inner = t[1, close_i - 1].to_s
        return "" unless inner.include?(":")
        rest = t[close_i + 1, t.length - close_i - 1].to_s
        return inner if rest.empty?
        return "" unless rest.start_with?(":")
        return valid_port?(rest[1, rest.length - 1].to_s) ? inner : ""
      end
      if t.count(":") == 1
        colon = t.index(":")
        unless colon.nil?
          colon_i = colon.to_i
          return "" if colon_i == 0
          port = t[colon_i + 1, t.length - colon_i - 1].to_s
          return valid_port?(port) ? t[0, colon_i].to_s : ""
        end
      end
      t
    end

    # Rails 8.1's `ActionDispatch::RemoteIp`: when the direct socket peer is a
    # default trusted proxy (loopback / RFC 1918 / link-local / ULA), walk
    # `X-Forwarded-For` right-to-left, skipping malformed entries, and return
    # the rightmost valid untrusted IP so per-IP rate limits isolate clients
    # behind reverse proxies without allowing client-prepended entries to
    # override the proxy-appended IP.
    def self.resolve_remote_ip(remote_addr, x_forwarded_for = "")
      peer = ascii_strip(remote_addr.to_s)
      return peer if peer.empty? || !trusted_proxy_ip?(peer)
      candidates = split_ascii_xff(x_forwarded_for.to_s)
      return peer if candidates.empty?

      fallback = ""
      i = candidates.length - 1
      while i >= 0
        ip = strip_ip_port(candidates[i].to_s)
        if !ip.empty?
          octets = parse_ip_octets(ip.downcase)
          if !octets.empty?
            fallback = ip
            return ip unless trusted_octets?(octets)
          end
        end
        i -= 1
      end
      fallback.empty? ? peer : fallback
    end

    def trusted_forwarded_peer?
      peer =
        if @env.key?("REMOTE_ADDR")
          @env["REMOTE_ADDR"].to_s
        else
          addr = @remote_addr
          addr.nil? ? @remote_ip.to_s : addr
        end
      ActionDispatch::Request.trusted_forwarded_host_peer?(peer)
    end

    def host_authority?(value)
      value.match?(/\A(\[[0-9A-Fa-f:.]+\]|[A-Za-z0-9](?:[A-Za-z0-9.-]*[A-Za-z0-9])?)(:[0-9]{1,5})?\z/)
    end

    def port
      authority = forwarded_authority
      if authority.empty?
        authority = @host.to_s
        if !@env.key?("HTTP_HOST") && (@env.key?("SERVER_NAME") || !authority.include?(":"))
          authority = "#{authority}:#{@env.fetch("SERVER_PORT", "").to_s}"
        end
      end
      sep = authority.rindex(":")
      unless sep.nil?
        value = authority[(sep + 1)..].to_s
        return value.to_i if value.match?(/\A[0-9]+\z/)
      end
      ssl? ? 443 : 80
    end

    # `request.protocol` — the scheme WITH its `://`, as Rails spells it.
    def protocol
      ssl? ? "https://" : "http://"
    end

    # Scheme + host, no path — what Rails builds absolute URLs from.
    # The scheme's standard port is dropped (`host_with_port` writes no
    # `:443` over TLS or `:80` without it), so the CSRF check compares
    # it with an Origin the way a browser serializes one.
    def base_url
      default = ssl? ? ":443" : ":80"
      authority = raw_host_with_port
      host = authority.end_with?(default) ? authority[0, authority.length - default.length].to_s : authority
      protocol + host
    end

    # `request.host_with_port` — `base_url` without the scheme. Rails
    # drops the scheme's standard port, which `base_url` already did.
    def host_with_port
      b = base_url
      p = protocol
      return "" if b.length < p.length
      b[p.length..].to_s
    end

    # The app's default policy, duplicated per request. Nil when the
    # app configured none (or DISABLE_CONTENT_SECURITY_POLICY). The
    # first read memoizes so a before_action that narrows the policy
    # and the later header write see one object.
    def content_security_policy
      return @content_security_policy if @csp_ready
      @csp_ready = true
      src = Rails.application.content_security_policy
      @content_security_policy = src.nil? ? nil : src.dup
      @content_security_policy
    end

    # Rails' `content_security_policy_nonce`: nil without a generator, else generated once per request.
    def content_security_policy_nonce
      return nil unless Rails.application.content_security_policy_nonce_generator?
      @csp_nonce = Rails.application.content_security_policy_nonce_generated(self) if @csp_nonce.nil?
      @csp_nonce
    end

    # A controller's `content_security_policy` block on a request whose app has no policy: Rails starts a new one.
    def content_security_policy=(policy)
      @csp_ready = true
      @content_security_policy = policy
    end

    # Absolute URL of this request. Feed templates interpolate it as
    # the channel link (lobsters' home/rss.rbuilder), which is why the
    # spinel tree needs it and not just the CRuby overlay's twin.
    def original_url
      base_url + fullpath
    end

    # Rails' `request.url` is `original_url` — same string, and the name
    # app code reaches for (campfire's `request_authentication` stores it
    # as the post-login return path). Kept as its own method rather than
    # an alias so the strict targets see a real definition.
    def url
      original_url
    end

    def referrer
      @referer
    end

    # The User-Agent header. campfire's auth spine records it on every
    # Session row (`start_new_session_for`) and `deny_bots` filters on
    # it, so every sign-in reads it. Was a hole we opened ourselves:
    # the walk's stub ledger carried it as "ours to implement".
    def user_agent
      @user_agent
    end

    def user_agent=(value)
      @user_agent = value
    end

    # Retained so `Request.for`'s signature matches the overlay twin's.
    # No `[]` delegator here: the overlay has one because lobsters
    # writes `request[:format]`, and adding an untyped-returning reader
    # nothing calls just spends runtime-typing budget.
    def params
      @params
    end

    def params=(value)
      @params = value
    end

    # Rack::Request::Env header accessors (ActionDispatch::Request includes
    # Rack::Request::Env in Rails). Used by controllers that read or override
    # per-request Rack env entries such as `action_dispatch.parameter_filter`.
    def get_header(name)
      @env[name]
    end

    def set_header(name, value)
      @env[name] = value
      value
    end

    def delete_header(name)
      @env.delete(name)
    end

    # Rails' `filtered_parameters`: the request's parameters, path
    # parameters last (with the route's controller and action), with the
    # value of every key the app's `config.filter_parameters` (or a
    # per-request `action_dispatch.parameter_filter` env override) names
    # replaced by "[FILTERED]", for an app that logs them itself
    # (`Rails.logger` does not filter; only Rails' own request log does).
    def filtered_parameters
      all = {}
      @params.each { |k, v| all[k] = v }
      @path_parameters.to_h.each { |k, v| all[k] = v }
      override = @env["action_dispatch.parameter_filter"]
      filters = if override.is_a?(Array)
        # Copy into a fresh untyped Array so strict targets never pass a
        # narrow array (e.g. `Array[Regexp]` from `[ // ].freeze`) into
        # `ParameterFilter#initialize(?Array[untyped])`.
        copied = []
        override.each { |item| copied << item }
        copied
      else
        Rails.application.config_filter_parameters
      end
      ActiveSupport::ParameterFilter.new(filters).filter(all)
    end

    # Build a request from a CGI/Rack-shaped env hash.
    #
    # THE SHARED CONSTRUCTOR. This class and the CRuby overlay's twin
    # (`runtime/action_dispatch_request.rb`) hold their state
    # differently — this one in attributes, that one derived from a
    # retained `@env` — so they cannot share a `new`. They can share
    # this, which is what lets one caller build a request on either
    # target. The test harness is that caller; before it existed,
    # `controller.request` was simply nil in every controller test and
    # campfire's first filter died on `request.remote_ip`.
    def self.for(env, params = {})
      r = new
      # COPIED IN, not assigned. `@env` is declared
      # `Hash[String, untyped]` — callers write scratch keys of any type
      # into it — while a caller's env literal is usually
      # `Hash[String, String]`. Assigning the narrow hash into the wide
      # slot is a real type error that a dynamic target simply never
      # notices; spinel names it exactly
      # (`assignment to 'sp_StrPolyHash *' from incompatible pointer
      # type 'sp_StrStrHash *'`). Same reason `stringify_keys` exists
      # in the test harness rather than a `.dup`.
      env.each { |k, v| r.env[k] = v }
      # `params` is copied for the same reason, and additionally because
      # its own default is an empty literal: a bare `{}` is Symbol-keyed
      # on a strict target, which is not what `@params` is declared to
      # hold. `k.to_s` bridges both the default and a Symbol-keyed
      # caller.
      params.each { |k, v| r.params[k.to_s] = v }
      # `.to_s` on every read: `env` holds `untyped` BY CONTRACT (see
      # above), so a read is a dynamic value, and these attributes are
      # Strings. A dynamic target coerces on assignment and never
      # mentions it; spinel refuses the assignment outright (matz's
      # 91307939 keeps an untyped RBS parameter untyped rather than
      # narrowing it to whatever the first caller passed, which is what
      # made this visible). The `|| default` still supplies the value
      # for a missing key — `nil.to_s` is `""`, not the default.
      r.request_method = (env["REQUEST_METHOD"] || "GET").to_s
      r.path = (env["PATH_INFO"] || "/").to_s
      r.query_string = (env["QUERY_STRING"] || "").to_s
      r.script_name = (env["SCRIPT_NAME"] || "").to_s
      r.host = (env["HTTP_HOST"] || env["SERVER_NAME"] || "localhost").to_s
      raw_addr = env.key?("REMOTE_ADDR") ? env["REMOTE_ADDR"].to_s : "127.0.0.1"
      raw_xff = env.key?("HTTP_X_FORWARDED_FOR") ? env["HTTP_X_FORWARDED_FOR"].to_s : ""
      r.remote_addr = raw_addr
      r.remote_ip = ActionDispatch::Request.resolve_remote_ip(raw_addr, raw_xff)
      r.referer = (env["HTTP_REFERER"] || "").to_s
      r.user_agent = (env["HTTP_USER_AGENT"] || "").to_s
      r
    end
  end
end
