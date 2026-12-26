# frozen_string_literal: true
# CRuby-only ActionDispatch::Request over the CGI env.
#
# The request-object surface controllers and filters reach
# (`request.remote_ip`, `request.referer`, `request.xhr?`,
# `request.env[...]=`, `request[:format]`). Built straight from the
# CGI/1.1 env hash the dispatcher already receives — no Rack. Lives on
# the CRuby overlay next to CookieJar: 8 targets don't exercise a
# request object yet, and per the CRuby-first strategy each target
# grows its own when its lobsters turn comes.
#
# `[]` delegates to the request params (Rails: `request[:format]` ==
# `params[:format]`), so the dispatcher hands the merged params in
# alongside the env. `env` is a plain mutable Hash copy — callers
# write scratch keys into it (`exception_notifier.exception_data`),
# which the real ENV object would reject for non-String values.
require "stringio"
require "uri"
require_relative "action_dispatch/headers"
require_relative "action_dispatch/request_path_parameters"

module ActionDispatch
  # `ActionDispatch::TestRequest.create(env)` — see the twin in
  # `runtime/ruby/action_dispatch/request.rb` for what it is for. This
  # lane's Request IS env-backed, so `create` is the constructor and
  # every key the env carries is readable, not just the ones a mapping
  # thought to name.
  module TestRequest
    def self.create(env)
      Request.new(env.each_with_object({}) { |(k, v), h| h[k.to_s] = v })
    end
  end

  class Request
    attr_reader :env
    attr_accessor :params
    # The body's params alone - see the twin in
    # runtime/ruby/action_dispatch/request.rb.
    attr_accessor :request_parameters
    attr_reader :path_parameters
    # Rails' `request.flash`, the flash of the controller serving this request — see the twin in
    # runtime/ruby/action_dispatch/request.rb.
    attr_accessor :flash

    # Rails' `Request.new(env)`, a wrapper over the env whose state is the request's: the one the routes serve for
    # this env (Warden's `request`, which Devise's strategies read the params of), else one over the env's params.
    def self.for_env(env)
      found = env["roundhouse.request"]
      return found if found.is_a?(ActionDispatch::Request)
      parsed = env["roundhouse.parsed_request"]
      new(env, parsed.nil? ? {} : parsed[:params])
    end

    def initialize(env, params = {})
      @env = env
      @params = params
      @request_parameters = {}
      @path_parameters = RequestPathParameters.new({})
    end

    # Rack's per-request session options — see the twin in
    # runtime/ruby/action_dispatch/request.rb. `:skip` is the one key
    # read: the dispatcher writes no session cookie when it is set.
    # Not an ivar: the session commit above the gems' middleware reads Rails' `rack.session.options` from the env.
    def session_options
      @env["rack.session.options"] ||= {}
    end

    def session_skip?
      session_options[:skip] == true
    end

    # Not a slot as in the twin: Rails reads the Rack env's, the one Warden's proxy holds too.
    def session
      @env["rack.session"] ||= ActionDispatch::Session.new
    end

    def session=(value)
      @env["rack.session"] = value
    end

    # Rails' `Request#reset_session`, as the twin's.
    def reset_session
      session.clear
    end

    # `request.headers["Accept-Encoding"]` — the shared
    # `ActionDispatch::Http::Headers` over this request's env. One per request,
    # as Rails keeps it (`@headers ||=`): it holds the env itself, so every
    # read and write through it is the env's (Campfire asks five times a page).
    def headers
      @headers ||= ActionDispatch::Http::Headers.new(env)
    end

    # Rack::Request::Env header accessors — see the twin in
    # runtime/ruby/action_dispatch/request.rb.
    def get_header(name)
      @env[name]
    end

    def set_header(name, value)
      @env[name] = value
    end

    def delete_header(name)
      @env.delete(name)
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

    def [](key)
      @params[key.to_s]
    end

    # `request.filtered_parameters` - see the twin in
    # runtime/ruby/action_dispatch/request.rb.
    def filtered_parameters
      all = {}
      @params.each { |k, v| all[k] = v }
      @path_parameters.to_h.each { |k, v| all[k] = v }
      override = @env["action_dispatch.parameter_filter"]
      filters = override.is_a?(Array) ? override : Rails.application.config_filter_parameters
      ActiveSupport::ParameterFilter.new(filters).filter(all)
    end

    def authorization
      ActionDispatch::Http::Headers.authorization(@env)
    end

    def path_parameters=(values)
      @path_parameters = RequestPathParameters.new(values)
    end

    # A verb already upper case is the env's own String, as Rack answers it: `get?` and `head?` ask several times a
    # request, and `upcase` copies.
    def request_method
      method = @env["REQUEST_METHOD"] || "GET"
      case method
      when "GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS" then method
      else method.upcase
      end
    end

    def get? = request_method == "GET"
    def post? = request_method == "POST"
    # Do not route `put?` through `request_method` — that helper upcases,
    # while Rack/Rails compare the raw env value to literal `"PUT"` (so
    # `"put"` must stay false). Shared `runtime/ruby` `put?` is likewise
    # case-sensitive on `@request_method` (no upcase on assign).
    def put? = @env["REQUEST_METHOD"] == "PUT"
    def patch? = @env["REQUEST_METHOD"] == "PATCH"
    # Rails' "is this a safe request" idiom is `request.get? ||
    # request.head?`, and campfire writes exactly that in
    # `BlockBannedRequests#safe_request?`. This overlay is the Request
    # the ruby-family SERVER actually loads — the `runtime/ruby` copy
    # beside it answers the same questions for the analyzer and the
    # strict targets, so a predicate has to land in both or the one
    # that runs is the one still missing it.
    def head? = request_method == "HEAD"

    def path_info
      p = @env["PATH_INFO"].to_s
      p.empty? ? "/" : p
    end

    def path
      sn = script_name
      pi = path_info
      sn.empty? ? pi : "#{sn.chomp("/")}#{pi}"
    end

    def query_string
      @env["QUERY_STRING"] || ""
    end

    # Rack's SCRIPT_NAME — the prefix the app is mounted under, "" at
    # the root. Campfire's cable helper joins it with Action Cable's
    # mount path to build the socket URL, so every page that renders
    # the layout reads it.
    def script_name
      @env["SCRIPT_NAME"] || ""
    end

    def fullpath
      query_string.empty? ? path : "#{path}?#{query_string}"
    end

    # No middleware rewrites paths here, so original_* == current.
    def original_fullpath = fullpath

    def original_url = "#{base_url}#{fullpath}"
    # Rails' own name for the same string; app code reaches for `url`
    # (campfire stores it as the post-login return path).
    def url = original_url

    # Host (with port when the client sent one), as Rails reports it.
    # The shared `ActionDispatch::Request` has always carried this; the
    # overlay twin did not, and `Rails.application.request_url_host` — the
    # framework default every `_url` helper grounds against — reads it.
    # So an app with no `domain` of its own raised NoMethodError on its
    # first absolute URL: campfire's message row, which links each
    # message by `room_at_message_url`.
    # Rails' `raw_host_with_port`, and what `host` answers here: the Host
    # header already included its port. The last `X-Forwarded-Host`
    # wins only from a loopback or private peer, and only when it is a
    # host authority. `config.hosts` is not applied yet.
    def host
      raw_host_with_port
    end

    # The twins of runtime/ruby/action_dispatch/request.rb's: Rails'
    # `domain`/`subdomains` at `tld_length` 1, and the negotiated format.
    def domain
      parts = named_host_parts
      parts.empty? ? nil : parts.last(2).join(".")
    end

    def subdomains
      parts = named_host_parts
      parts.length < 3 ? [] : parts[0, parts.length - 2]
    end

    def subdomain
      subdomains.join(".")
    end

    def named_host_parts
      name = host.sub(/:[0-9]+\z/, "")
      name.match?(/\A[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+\z/) ? [] : name.split(".")
    end

    def format=(value)
      @format = value.to_s
      @format_mime = nil
    end

    def format
      return @format_mime unless @format_mime.nil?
      if @format.nil?
        @format = ActionDispatch::MimeNegotiation.format_name(
          @params["format"].to_s,
          @env["HTTP_ACCEPT"].to_s,
          @env["HTTP_X_REQUESTED_WITH"].to_s,
          @env["CONTENT_TYPE"].to_s
        )
      end
      if @format.to_s == "*/*"
        return @format_mime = (defined?(Mime::Type::RH_ALL) ? Mime::Type::RH_ALL : Mime::Type.new("*/*", :all))
      end
      @format_mime = Mime::Type.lookup_by_extension(@format.to_s) ||
                     (defined?(Mime::Type::RH_HTML) ? Mime::Type::RH_HTML : Mime::Type.new("text/html", :html))
    end

    # Rack::Request#media_type & ActionDispatch::Request#content_mime_type.
    def media_type
      raw = @env["CONTENT_TYPE"]
      return nil if raw.nil?
      mt = raw.to_s.split(";", 2).first.to_s.strip.downcase
      mt.empty? ? nil : mt
    end

    def content_mime_type
      mt = media_type
      return nil if mt.nil?
      Mime::Type.lookup(mt)
    end

    FORM_DATA_MEDIA_TYPES = [
      "application/x-www-form-urlencoded",
      "multipart/form-data"
    ].freeze

    def form_data?
      type = media_type
      (request_method == "POST" && type.nil?) || FORM_DATA_MEDIA_TYPES.include?(type)
    end

    def content_type
      raw = @env["CONTENT_TYPE"]
      raw.nil? || raw.to_s.empty? ? nil : raw.to_s
    end

    def raw_host_with_port
      forwarded = forwarded_authority
      return forwarded unless forwarded.empty?
      @env["HTTP_HOST"] || @env["SERVER_NAME"] || "localhost"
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
    # (`100.64.0.0/10`), matching Rails' default proxy list.
    def self.trusted_proxy_ip?(value)
      ip = ascii_strip(value.to_s)
      # Empty is not loopback. A missing address must not count as the
      # proxy in front of the app.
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
      peer = @env.key?("REMOTE_ADDR") ? @env["REMOTE_ADDR"].to_s : "127.0.0.1"
      ActionDispatch::Request.trusted_forwarded_host_peer?(peer)
    end

    def host_authority?(value)
      value.match?(/\A(\[[0-9A-Fa-f:.]+\]|[A-Za-z0-9](?:[A-Za-z0-9.-]*[A-Za-z0-9])?)(:[0-9]{1,5})?\z/)
    end

    # See the shared twin: HTTPS=on, or a TLS-terminating proxy's
    # X-Forwarded-Proto, which Rack honors unconfigured.
    # A request with no proxy header and a plain scheme, the common one,
    # is answered from the env's own Strings.
    def ssl?
      return true if @env["HTTPS"] == "on"
      forwarded = @env["HTTP_X_FORWARDED_PROTO"].to_s
      unless forwarded.empty?
        forwarded = forwarded.split(",").first.to_s.strip.downcase
        return forwarded == "https" unless forwarded.empty?
      end
      scheme = @env["rack.url_scheme"].to_s
      return true if scheme == "https"
      return false if scheme == "http"
      scheme.downcase == "https"
    end

    # Memoized, as Rails' `ActionDispatch::Request#protocol` is: the env
    # does not change under a request, and a page asks for the scheme
    # once per absolute URL.
    def protocol
      @protocol ||= ssl? ? "https://" : "http://"
    end

    # Twin of the shared class's: the port from the Host header, nil at
    # the scheme's standard one (campfire's default_url_options).
    def optional_port
      h = host
      sep = h.rindex(":")
      return nil if sep.nil? || h.end_with?("]")
      port = h[(sep + 1)..].to_i
      return nil if port == 0 || port == (ssl? ? 443 : 80)
      port
    end

    def port
      authority = forwarded_authority
      if authority.empty?
        authority = @env["HTTP_HOST"] || @env["SERVER_NAME"] || "localhost"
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

    # Without the scheme's standard port, as the shared twin's: Rails'
    # `host_with_port` writes no `:443`/`:80`, and the CSRF check
    # compares this with an Origin a browser serializes the same way.
    #
    # Memoized like `protocol`: campfire's fragment keys name the base URL,
    # once per message on a page, and each answer re-read the scheme and
    # re-split X-Forwarded-Host from the env.
    def base_url
      @base_url ||= begin
        h = host
        default = ssl? ? ":443" : ":80"
        h = h[0, h.length - default.length] if h.end_with?(default)
        "#{protocol}#{h}"
      end
    end

    # Twin of the shared Request: scheme stripped, standard port already
    # dropped by `base_url`.
    def host_with_port
      b = base_url
      p = protocol
      return "" if b.length < p.length
      b[p.length..].to_s
    end

    # Same memo as the shared class. This overlay replaces that class on
    # the CRuby lane, so the method has to live here too.
    def content_security_policy
      return @content_security_policy if defined?(@csp_ready) && @csp_ready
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

    def remote_ip
      raw_addr = @env.key?("REMOTE_ADDR") ? @env["REMOTE_ADDR"].to_s : "127.0.0.1"
      raw_xff = @env.key?("HTTP_X_FORWARDED_FOR") ? @env["HTTP_X_FORWARDED_FOR"].to_s : ""
      ActionDispatch::Request.resolve_remote_ip(raw_addr, raw_xff)
    end

    def referer
      @env["HTTP_REFERER"]
    end
    alias referrer referer

    # The User-Agent header. campfire's auth spine records it on every
    # Session row and `deny_bots` filters on it — a hole we opened
    # ourselves (the walk's stub ledger carried it as "ours to
    # implement"). Twin of the shared class's, which stores it.
    def user_agent
      @env["HTTP_USER_AGENT"] || ""
    end

    # Shared constructor — see the twin in
    # `runtime/ruby/action_dispatch/request.rb`. The two classes hold
    # their state differently and so cannot share a `new`; this is the
    # seam one caller uses to build a request on either target.
    def self.for(env, params = {})
      new(env, params)
    end

    # `request.body` — the raw body, as an IO, because that is what
    # Rails hands back and what app code does with it: campfire's bot
    # endpoint reads `reading(request.body) { |b| … }`, which calls
    # `rewind` / `read` / `force_encoding`. A String would answer none
    # of those.
    #
    # The WRITER takes a String (the CGI dispatcher's body, or the test
    # harness's `post url, params: "raw text"`) and wraps it here, so
    # the caller stays target-neutral — the harness is transpiled for
    # spinel too, where `StringIO` is a CRuby thing that does not
    # exist. Wrapping at the overlay boundary keeps that knowledge on
    # the CRuby side, where the rest of this file already lives.
    def body=(value)
      @body = value.is_a?(String) ? StringIO.new(value) : value
    end

    def body
      @body ||= begin
        if @env.key?("RAW_POST_DATA")
          StringIO.new(@env["RAW_POST_DATA"].to_s)
        elsif (rack_in = @env["rack.input"]).respond_to?(:read)
          rack_in
        else
          StringIO.new("")
        end
      end
    end

    # Rails' `request.raw_post`: the raw request body as a String, without
    # disturbing the read cursor of `request.body`.
    def raw_post
      io = @body
      if io.nil?
        return @env["RAW_POST_DATA"].to_s if @env.key?("RAW_POST_DATA")
        io = @env["rack.input"]
        return "" if io.nil?
      end
      if io.is_a?(StringIO)
        io.string.dup
      elsif io.respond_to?(:read)
        seekable = false
        pos = nil
        if io.respond_to?(:pos) && io.respond_to?(:pos=) && io.respond_to?(:rewind)
          begin
            pos = io.pos
            io.rewind
            seekable = true
          rescue Errno::ESPIPE, IOError
            seekable = false
          end
        end
        if seekable
          begin
            io.read.to_s
          ensure
            io.pos = pos
          end
        else
          data = io.read.to_s
          @body = StringIO.new(data)
          data.dup
        end
      else
        io.to_s
      end
    end

    # Rails' `ActionDispatch::Request#content_length`: integer byte length from
    # the `CONTENT_LENGTH` header when present, falling back to raw body bytes.
    def content_length
      val = @env["CONTENT_LENGTH"] || @env["HTTP_CONTENT_LENGTH"]
      return val.to_i if val && !val.to_s.empty?
      raw = @env["RAW_POST_DATA"]
      return raw.bytesize if raw
      @body && @body.respond_to?(:size) ? @body.size.to_i : 0
    end

    # Rails' `/XMLHttpRequest/i.match?`: anywhere in the header, any case.
    def xhr?
      @env["HTTP_X_REQUESTED_WITH"].to_s.downcase.include?("xmlhttprequest")
    end

    def inertia?
      !@env["HTTP_X_INERTIA"].to_s.empty?
    end

    # Rails' `parameters`: every param the request carries, by a String or a Symbol, the same Hash `params` answers
    # from then on, so a write through either is seen by both.
    def parameters
      @params = @params.with_indifferent_access unless @params.is_a?(ActiveSupport::HashWithIndifferentAccess)
      @params
    end

    # Query-string params only (Rails' GET-vs-POST split); lobsters'
    # search/time-series pages rebuild URLs from these.
    def query_parameters
      # Validate raw query string (matching Rails' ActionController::BadRequest
      # on invalid %-escapes, non-UTF-8 bytes, or scalar/nested key conflicts).
      if defined?(Params) && Params.respond_to?(:_rh_validate_query_string!)
        Params._rh_validate_query_string!(query_string)
      end
      # Use the dispatch grammar without including body or route parameters.
      ParamBuilder.from_query_string(query_string) || {}
    end

    # Rails' `ActionDispatch::Http::Cache::Request#if_none_match_etags`:
    # comma-separated ETags from `If-None-Match`, stripped and non-empty.
    def if_none_match_etags
      header = @env["HTTP_IF_NONE_MATCH"].to_s
      return [] if header.empty?
      etags = []
      current = +""
      in_quotes = false
      header.each_char do |ch|
        if ch == "\""
          in_quotes = !in_quotes
          current << ch
        elsif ch == "," && !in_quotes
          token = current.strip
          etags << token unless token.empty?
          current = +""
        else
          current << ch
        end
      end
      token = current.strip
      etags << token unless token.empty?
      etags
    end
  end
end

# `request` accessor on the controller — same overlay-reopen shape as
# `cookies` (runtime/action_controller_cookies.rb).
module ActionController
  class Base
    # In `@_request`, as Rails keeps it: an app's controller may use
    # `@request` for itself.
    def request
      @_request
    end

    def request=(value)
      @_request = value
    end

    # Rails 7+ `ActionController::Redirecting#url_from(location)`:
    # returns `location` when it is a safe internal URL (relative path or
    # same-origin http/https URL matching this request's host and port),
    # and `nil` for foreign hosts, non-HTTP(S) schemes, or malformed URIs.
    def url_from(location)
      return nil if location.nil?
      str = location.to_s
      return nil if str.strip.empty?
      # Reject protocol-relative ("//host") and backslash-prefixed ("/\host")
      # bypass forms before URI parsing.
      return nil if str.start_with?("//", "/\\", "\\")
      uri = URI.parse(str)
      return nil if uri.userinfo || uri.opaque
      if uri.scheme.nil? && uri.host.nil?
        return str
      end
      return nil unless uri.scheme == "http" || uri.scheme == "https"
      return nil if uri.host.nil? || uri.host.empty?

      req = request
      req_hostport = if req && req.respond_to?(:host) && !req.host.to_s.empty?
        req.host.to_s
      else
        request_host_for_redirect.to_s
      end
      req_host = ActionController.url_host_without_port(req_hostport)
      req_port = ActionController.url_port_of(req_hostport)
      req_proto = if req && req.respond_to?(:protocol) && !req.protocol.to_s.empty?
        req.protocol.to_s.delete_suffix("://")
      else
        request_protocol_for_url.delete_suffix("://")
      end
      return nil if req_host.empty?
      return nil unless uri.host.casecmp?(req_host)
      return nil unless uri.scheme.casecmp?(req_proto)

      uri_port = uri.port
      expected_port = req_port.empty? ? (req_proto == "https" ? 443 : 80) : req_port.to_i
      return nil unless uri_port == expected_port

      str
    rescue URI::InvalidURIError
      nil
    end
  end

  # Per-request context reachable from module-function helpers. Rails
  # helpers run in the view context, which delegates `request` to the
  # controller; the emitted helpers are module functions with no such
  # context, so the dispatcher parks the request here (the
  # ActiveSupport::CurrentAttributes pattern) and the Ruby emit path
  # rewrites bare `request` reads in helper/view module bodies to
  # `ActionController::Current.request`. Single-threaded CGI dispatch —
  # plain module state, reset by assignment each request.
  module Current
    class << self
      attr_accessor :request
      # The dispatching controller, parked so module-function helpers
      # can reach per-request session state. Held as the controller
      # (not the session object) because the controller's @session can be
      # swapped for another instance (a test's `session=`) — a
      # parked session reference would go stale, and a CSRF token
      # generated during the post-logout render would land in the
      # discarded session instead of the one the dispatch persists.
      attr_accessor :controller
    end

    # The current request's session, or nil outside a dispatch (unit
    # tests construct view helpers without a controller; they get the
    # shared runtime's empty-token behavior).
    def self.session
      c = Current.controller
      c.nil? ? nil : c.session
    end
  end

  unless defined?(ExpectedParameterMissing)
    class ExpectedParameterMissing < ActionController::ParameterMissing
    end
  end
end

# Rails 8 strong-parameters `params.expect(...)` / `params.expect!(...)` /
# `params.permit(...)` on CRuby controller param hashes (`@params` is a
# `HashWithIndifferentAccess` subclass of `Hash`). Covers dynamic or complex
# filter trees that `controller_to_library::params` leaves for runtime
# evaluation (arbitrary hashes `credentials: {}`, scalar arrays `ids: []`,
# arrays of hashes `steps: [[:a, :b]]`, computed key lists, bare scalars).
class Hash
  unless method_defined?(:permit)
    def permit(*filters)
      rh_permit_filters(self, filters, strict: false)
    end
  end

  unless method_defined?(:expect)
    def expect(*filters)
      permitted = rh_permit_filters(self, filters, strict: true)
      keys = filters.flatten.flat_map { |f| f.is_a?(Hash) ? f.keys : f }
      values = keys.map do |key|
        k = key.to_s
        raise ActionController::ParameterMissing.new(key) unless permitted.key?(k)
        val = permitted[k]
        if val != false && ActiveSupport.blank?(val)
          raise ActionController::ParameterMissing.new(key)
        end
        val
      end
      values.size == 1 ? values.first : values
    end

    def expect!(*filters)
      expect(*filters)
    rescue ActionController::ParameterMissing => e
      raise ActionController::ExpectedParameterMissing.new(e.param)
    end
  end

  private

  def rh_param_has_key?(source, key_str)
    source.key?(key_str) || source.key?(key_str.to_sym)
  end

  def rh_param_fetch(source, key_str)
    return source[key_str] if source.key?(key_str)
    source[key_str.to_sym]
  end

  def rh_permitted_scalar?(value)
    !value.is_a?(Hash) && !value.is_a?(Array)
  end

  def rh_permit_arbitrary_hash(source)
    out = ActiveSupport::HashWithIndifferentAccess.new
    source.each do |k, v|
      if rh_permitted_scalar?(v)
        out[k.to_s] = v
      elsif v.is_a?(Array)
        out[k.to_s] = v.map { |el| el.is_a?(Hash) ? rh_permit_arbitrary_hash(el) : el }
      elsif v.is_a?(Hash)
        out[k.to_s] = rh_permit_arbitrary_hash(v)
      end
    end
    out
  end

  def rh_permit_filters(source, filters, strict: false)
    out = ActiveSupport::HashWithIndifferentAccess.new
    filters.flatten.each do |filter|
      case filter
      when Symbol, String
        key = filter.to_s
        if rh_param_has_key?(source, key)
          val = rh_param_fetch(source, key)
          out[key] = val if rh_permitted_scalar?(val)
        end
        prefix = "#{key}("
        source.each do |sk, sv|
          sk_s = sk.to_s
          if sk_s.start_with?(prefix) && sk_s.end_with?(")") && rh_permitted_scalar?(sv)
            out[sk_s] = sv
          end
        end
      when Hash
        filter.each do |k, spec|
          key = k.to_s
          next unless rh_param_has_key?(source, key)
          val = rh_param_fetch(source, key)
          if spec == []
            if val.is_a?(Array) && val.all? { |el| rh_permitted_scalar?(el) }
              out[key] = val
            end
          elsif spec == {}
            if val.is_a?(Hash)
              out[key] = rh_permit_arbitrary_hash(val)
            end
          elsif spec.is_a?(Array) && spec.length == 1 && spec[0].is_a?(Array)
            if val.is_a?(Array)
              out[key] = val.select { |el| el.is_a?(Hash) }.map { |el| rh_permit_filters(el, spec[0], strict: strict) }
            elsif val.is_a?(Hash) && !val.empty? && val.keys.all? { |rk| rk.to_s.match?(/\A\d+\z/) }
              # Rails 8 `params.expect(steps: [[...]])` preserves numeric-keyed
              # form hashes (`{"0" => {...}, "1" => {...}}`) as a keyed Hash
              # rather than flattening them into an Array.
              nested = ActiveSupport::HashWithIndifferentAccess.new
              val.each do |rk, el|
                nested[rk.to_s] = rh_permit_filters(el, spec[0], strict: strict) if el.is_a?(Hash)
              end
              out[key] = nested
            end
          elsif spec.is_a?(Array)
            if val.is_a?(Hash)
              out[key] = rh_permit_filters(val, spec, strict: strict)
            elsif !strict && val.is_a?(Array)
              out[key] = val.select { |el| el.is_a?(Hash) }.map { |el| rh_permit_filters(el, spec, strict: strict) }
            end
          elsif spec.is_a?(Hash)
            if val.is_a?(Hash)
              out[key] = rh_permit_filters(val, [spec], strict: strict)
            end
          elsif spec.is_a?(Symbol) || spec.is_a?(String)
            if val.is_a?(Hash)
              out[key] = rh_permit_filters(val, [spec], strict: strict)
            end
          end
        end
      end
    end
    out
  end
end

if defined?(Mime::Type) && Mime::Type.const_defined?(:CANONICAL, false) && Mime::Type.const_defined?(:EXTENSIONS, false)
  module Mime
    class Type
      RH_BY_CANONICAL = begin
        map = {}
        SYMBOLS.each do |canonical, sym|
          map[canonical] = new(canonical, sym).freeze
        end
        map.freeze
      end

      RH_BY_EXTENSION = begin
        map = {}
        EXTENSIONS.each do |ext, canonical|
          t = RH_BY_CANONICAL[canonical]
          map[ext] = t unless t.nil?
        end
        map.freeze
      end

      RH_HTML = RH_BY_CANONICAL["text/html"] || new("text/html", :html).freeze
      RH_ALL = new("*/*", :all).freeze

      def self.lookup(string)
        canonical = CANONICAL[string]
        if canonical.nil?
          head = string.split(";", 2)[0]
          base = head.nil? ? "" : head.rstrip
          canonical = CANONICAL[base]
          unless canonical.nil?
            return RH_BY_CANONICAL[canonical] || new(canonical, SYMBOLS[canonical])
          end
          raise InvalidMimeType, "#{string.inspect} is not a valid MIME type" unless valid?(base)
          return new(base, nil)
        end
        RH_BY_CANONICAL[canonical] || new(canonical, SYMBOLS[canonical])
      end

      def self.lookup_by_extension(extension)
        RH_BY_EXTENSION[extension.to_s]
      end
    end
  end
end

module ActionDispatch
  module Http
    # Rails' `ActionDispatch::Http::UploadedFile.new(tempfile:, filename:, type:, head:)`
    # alongside Roundhouse's internal 3-argument `(data, original_filename, content_type)`
    # constructor, plus IO-compatible `read(length = nil, outbuf = nil)` / `rewind` / `eof?`.
    class UploadedFile
      attr_accessor :original_filename, :content_type, :headers

      def initialize(data_or_hash, original_filename = nil, content_type = nil)
        @read_pos = 0
        if data_or_hash.is_a?(Hash) && original_filename.nil? && content_type.nil?
          tf = data_or_hash[:tempfile] || data_or_hash["tempfile"]
          raise ArgumentError, ":tempfile is required" if tf.nil?
          @tempfile = tf
          @original_filename = data_or_hash[:filename] || data_or_hash["filename"]
          @original_filename = @original_filename.dup.force_encoding(Encoding::UTF_8) if @original_filename.is_a?(String)
          @content_type = data_or_hash[:type] || data_or_hash["type"]
          @headers = data_or_hash[:head] || data_or_hash["head"]
          @data = nil
        else
          @data = data_or_hash.nil? ? "".b : data_or_hash.to_s
          @original_filename = original_filename
          @content_type = content_type
          @headers = nil
          @tempfile = nil
        end
      end

      def tempfile
        @tempfile ||= UploadedTempfile.new(@data, @original_filename)
      end

      def to_io
        tempfile
      end

      def path
        tempfile.path
      end
      alias to_path path

      def read(length = nil, outbuf = nil)
        if !@tempfile.nil? && @data.nil?
          if outbuf.nil?
            length.nil? ? @tempfile.read : @tempfile.read(length)
          else
            @tempfile.read(length, outbuf)
          end
        else
          bytes = @data.to_s
          if length.nil?
            chunk = @read_pos >= bytes.bytesize ? "".b : bytes.byteslice(@read_pos, bytes.bytesize - @read_pos)
            @read_pos = bytes.bytesize
          else
            return (outbuf ? outbuf.clear : nil) if @read_pos >= bytes.bytesize && length > 0
            chunk = bytes.byteslice(@read_pos, length) || "".b
            @read_pos += chunk.bytesize
          end
          if outbuf.nil?
            chunk
          else
            outbuf.replace(chunk)
          end
        end
      end

      def rewind
        @read_pos = 0
        @tempfile.rewind if !@tempfile.nil? && @tempfile.respond_to?(:rewind)
        0
      end

      def eof?
        if !@tempfile.nil? && @data.nil?
          @tempfile.respond_to?(:eof?) ? @tempfile.eof? : false
        else
          @read_pos >= @data.to_s.bytesize
        end
      end

      def close(unlink_now = false)
        if !@tempfile.nil? && @tempfile.respond_to?(:close)
          @tempfile.respond_to?(:close!) && unlink_now ? @tempfile.close! : @tempfile.close
        end
      end

      def size
        if !@tempfile.nil? && @data.nil?
          @tempfile.respond_to?(:size) ? @tempfile.size : File.size(@tempfile.path)
        else
          @data.to_s.bytesize
        end
      end
    end
  end
end
