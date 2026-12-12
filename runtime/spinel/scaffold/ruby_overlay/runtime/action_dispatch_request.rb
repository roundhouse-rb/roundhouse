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
    # `ActionDispatch::Http::Headers` over this request's env.
    def headers
      ActionDispatch::Http::Headers.new(env)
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
      ActiveSupport::ParameterFilter.new(Rails.application.config_filter_parameters).filter(all)
    end

    def authorization
      ActionDispatch::Http::Headers.authorization(@env)
    end

    def path_parameters=(values)
      @path_parameters = RequestPathParameters.new(values)
    end

    def request_method
      (@env["REQUEST_METHOD"] || "GET").upcase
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

    def path
      @env["PATH_INFO"] || "/"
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

    # Rack's PATH_INFO, which `path` reads here.
    def path_info
      path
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
    end

    def format
      Mime::Type.lookup_by_extension(@format.to_s) || Mime::Type.new("text/html", :html)
    end

    def raw_host_with_port
      forwarded = forwarded_authority
      return forwarded unless forwarded.empty?
      @env["HTTP_HOST"] || @env["SERVER_NAME"] || "localhost"
    end

    def forwarded_authority
      return "" unless trusted_forwarded_peer?
      forwarded = @env.fetch("HTTP_X_FORWARDED_HOST", "").to_s.split(",").last.to_s.strip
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

    def self.parse_v6_octets(text)
      head = text
      tail = ""
      elided = false
      idx = text.index("::")
      unless idx.nil?
        elided = true
        head = text[0, idx].to_s
        tail = text[idx + 2, text.length - idx - 2].to_s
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
      a == 192 && b == 168
    end

    # Matches Rails 8.1's `ActionDispatch::RemoteIp::TRUSTED_PROXIES`:
    # loopback (`127.0.0.0/8`, `::1`), RFC 1918 private (`10.0.0.0/8`,
    # `172.16.0.0/12`, `192.168.0.0/16`), RFC 4193 ULA (`fc00::/7`), and
    # IPv4-mapped IPv6 forms of the IPv4 ranges (dotted-quad and hex).
    # Excludes CGNAT (`100.64.0.0/10`) and link-local (`169.254.0.0/16`,
    # `fe80::/10`), matching Rails' default proxy list.
    def self.trusted_proxy_ip?(value)
      ip = value.to_s.strip
      # Empty is not loopback. A missing address must not count as the
      # proxy in front of the app.
      return false if ip.empty?
      low = ip.downcase
      return true if low == "localhost"

      octets = parse_ip_octets(low)
      return false if octets.empty?

      if octets.length == 16
        mapped = true
        i = 0
        while i < 10
          if octets[i] != 0
            mapped = false
            break
          end
          i += 1
        end
        if mapped && octets[10] == 0xff && octets[11] == 0xff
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
        return (octets[0] & 0xfe) == 0xfc
      end

      trusted_v4_octets?(octets[0], octets[1])
    end

    def self.strip_ip_port(token)
      t = token.to_s.strip
      return "" if t.empty?
      if t.start_with?("[")
        close = t.index("]")
        return t[1, close - 1].to_s unless close.nil? || close <= 1
        return t
      end
      if t.count(":") == 1
        colon = t.index(":")
        return t[0, colon].to_s unless colon.nil?
      end
      t
    end

    def self.resolve_remote_ip(remote_addr, x_forwarded_for = "")
      peer = remote_addr.to_s.strip
      return peer if peer.empty? || !trusted_proxy_ip?(peer)
      xff = x_forwarded_for.to_s.strip
      return peer if xff.empty?

      candidates = xff.split(",")
      fallback = ""
      i = candidates.length - 1
      while i >= 0
        ip = strip_ip_port(candidates[i].to_s)
        if !ip.empty?
          fallback = ip
          return ip unless trusted_proxy_ip?(ip)
        end
        i -= 1
      end
      fallback.empty? ? peer : fallback
    end

    def trusted_forwarded_peer?
      peer = @env.key?("REMOTE_ADDR") ? @env["REMOTE_ADDR"].to_s : "127.0.0.1"
      ActionDispatch::Request.trusted_proxy_ip?(peer)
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
      @body ||= StringIO.new(@env["RAW_POST_DATA"].to_s)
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
      out = {}
      CgiIo.parse_form_into(query_string, out) unless query_string.empty?
      out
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
end
