# frozen_string_literal: true
# `redirect_back_or_to(fallback)` — back to the Referer when it names
# this site, else to `fallback`. Rails' default refuses another host
# (`allow_other_host` follows raise_on_open_redirects, on for new apps):
# `_url_host_allowed?` compares the referer's host alone, see below.
#
# NOT in the shared `runtime/ruby/action_controller/base.rb`: it reads
# the parked request (`ActionController::Current.request`), which only
# the ruby family carries, and a method there is transpiled to every
# target — rust/kotlin/go/csharp/elixir/swift all failed to compile it
# (5aac5d8d). Required from BOTH ruby-family boots (spinel's and the
# CRuby overlay's), after the controller runtime it reopens; the strict
# targets never see it, and no app they build calls it.
#
# lobsters' comments/stories controllers answer a vote this way.
module ActionController
  class Base
    def redirect_back_or_to(fallback, notice: nil, alert: nil, status: :found, flash: nil, allow_other_host: false)
      target = fallback
      req = ActionController::Current.request
      unless req.nil?
        # Not the bare reader: the CRuby overlay's referer is nil when no Referer header came, whatever the RBS says.
        ref = req.referer.to_s
        target = ref if !ref.empty? && (allow_other_host || url_host_allowed?(ref, req.host))
      end
      redirect_to(target, notice: notice, alert: alert, status: status, flash: flash, allow_other_host: allow_other_host)
    end

    # Rails' `redirect_back(fallback_location:, ...)` — handles calls that
    # bypass the static lowerer (e.g. forwarded `**flash` kwargs or
    # `allow_other_host:`).
    def redirect_back(fallback_location:, notice: nil, alert: nil, status: :found, flash: nil, allow_other_host: false)
      redirect_back_or_to(fallback_location, notice: notice, alert: alert, status: status, flash: flash, allow_other_host: allow_other_host)
    end

    # Rails' `_compute_redirect_to_location` for a String, then its two checks.
    def redirect_location(target, allow_other_host)
      raise ActionController::ActionControllerError, "Cannot redirect to nil!" if target.nil?
      text = target.to_s
      unless text.start_with?("//") || uri_scheme_prefix?(text)
        # Not joined to the host as Rails does before 8.1's defaults: `evil.com` would name the host `blog.testevil.com`.
        raise ActionController::Redirecting::PathRelativeRedirectError, "Path relative URL redirect detected: #{text.inspect}" unless text.empty? || text.start_with?("/") || text.start_with?("?")
        text = request_origin_for_redirect + text
      end
      # Not `sanitize_location`, which reads a backslash as a slash: `/\evil.com` became `//evil.com`, another site.
      text = text.delete("\0\r\n")
      if text.match?(ILLEGAL_LOCATION)
        raise ActionController::Redirecting::UnsafeRedirectError, "The redirect URL #{text} contains one or more illegal HTTP header field character. Set of legal characters defined in https://datatracker.ietf.org/doc/html/rfc7230#section-3.2.6"
      end
      allow_other_host ? text : same_host_location(text)
    end

    # `url_for`'s `host:`, `protocol:` and `port:` over the controller's defaults, and those over the request's.
    def url_at_site(path, site)
      given = default_url_options.merge(site)
      raise ArgumentError, "Missing host to link to! Please provide the :host parameter, set default_url_options[:host], or set :only_path to true" if given.key?(:host) && given[:host].to_s.empty?
      asked = request_host_for_redirect
      protocol = request_protocol_for_url
      port = ActionController.url_port_of(asked)
      # Not kept for another protocol: a request's port 80 is no part of its own URL.
      port = "" if port == (protocol == "https://" ? "443" : "80")
      host = given.key?(:host) ? given[:host].to_s : ActionController.url_host_without_port(asked)
      protocol = given[:protocol].to_s unless given[:protocol].nil?
      port = given[:port].to_s if given.key?(:port)
      ActionController.build_host_url(protocol, host, port, path)
    end

    # A method of its own: the routes' `redirect(…)` controller overrides it, as Rails' routing redirects go to any host.
    def same_host_location(text)
      refuse_redirect("Unsafe redirect to #{text.inspect}, pass allow_other_host: true to redirect anyway.") unless url_host_allowed?(text, request_host_for_redirect)
      text
    end

    # Not `url_from_path`, whose `default_url_options` Rails leaves out of a String's redirect.
    def request_origin_for_redirect
      req_host = request_host_for_redirect
      return "" if req_host.empty?
      protocol = request_protocol_for_url
      port = ActionController.url_port_of(req_host)
      port = "" if port == (protocol == "https://" ? "443" : "80")
      ActionController.build_host_url(protocol, ActionController.url_host_without_port(req_host), port, "")
    end

    def uri_scheme_prefix?(text)
      colon = text.index(":")
      return false if colon.nil?
      scheme = text[0, colon].to_s
      # Not left to `uri_scheme?`: its reads by index go quadratic on a long text that is not ASCII.
      scheme.ascii_only? && uri_scheme?(scheme)
    end

    # Rails' `url_from(location)`: the location where it stays on this host, else nil.
    def url_from(location)
      text = location.to_s
      return nil if text.strip.empty?
      url_host_allowed?(text, request_host_for_redirect) ? text : nil
    end

    # Not a prefix match on `base_url`: Rails' `_url_host_allowed?` compares the HOST alone, scheme and port aside,
    # and allows a path with no host (`/x`); a URL `URI()` cannot parse is refused, part by part as RFC 3986 has them:
    # after the `?` it takes any ASCII, so `/cards?ids[]=1` is a path of this host.
    def url_host_allowed?(url, host)
      return false unless url.ascii_only?
      hash = url.index("#")
      return false unless hash.nil? || uri_part?(url[hash + 1, url.length - hash - 1].to_s, ":@/?")
      rest = hash.nil? ? url : url[0, hash].to_s
      question = rest.index("?")
      rest = rest[0, question].to_s unless question.nil?
      unless rest.start_with?("/")
        colon = rest.index("://")
        return false if colon.nil? || !uri_scheme?(rest[0, colon].to_s)
        rest = rest[colon + 1, rest.length - colon - 1].to_s
      end
      return uri_part?(rest, ":@/") unless rest.start_with?("//")
      slash = rest.index("/", 2)
      authority = slash.nil? ? rest[2, rest.length - 2].to_s : rest[2, slash - 2].to_s
      return false unless slash.nil? || uri_part?(rest[slash, rest.length - slash].to_s, ":@/")
      at_sign = authority.index("@")
      unless at_sign.nil?
        return false unless uri_part?(authority[0, at_sign].to_s, ":")
        authority = authority[at_sign + 1, authority.length - at_sign - 1].to_s
      end
      name = host_without_port(authority)
      port = authority[name.length, authority.length - name.length].to_s
      return false unless port.empty? || (port.start_with?(":") && made_of?(port[1, port.length - 1].to_s, "0123456789"))
      !name.empty? && name == host_without_port(host.to_s)
    end

    # The characters RFC 3986 takes in every part, those `more` adds, and `%` before two hex digits.
    def uri_part?(text, more)
      allowed = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~!$&'()*+,;=" + more
      hex = "0123456789ABCDEFabcdef"
      i = 0
      while i < text.length
        c = text[i, 1].to_s
        if c == "%"
          return false unless i + 2 < text.length && hex.include?(text[i + 1, 1].to_s) && hex.include?(text[i + 2, 1].to_s)
        elsif !allowed.include?(c)
          return false
        end
        i += 1
      end
      true
    end

    def uri_scheme?(text)
      letters = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"
      return false unless !text.empty? && letters.include?(text[0, 1].to_s)
      made_of?(text, letters + "0123456789+.-")
    end

    def made_of?(text, characters)
      i = 0
      while i < text.length
        return false unless characters.include?(text[i, 1].to_s)
        i += 1
      end
      true
    end

    # The request's host here carries its port, unlike Rails' `request.host`, so both sides drop it; a bracketed IPv6
    # host keeps its colons.
    def host_without_port(authority)
      if authority.start_with?("[")
        close = authority.index("]")
        return close.nil? ? authority : authority[0, close + 1].to_s
      end
      colon = authority.index(":")
      colon.nil? ? authority : authority[0, colon].to_s
    end
  end
end
