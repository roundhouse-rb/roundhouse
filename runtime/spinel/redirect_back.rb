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
    def redirect_back_or_to(fallback, notice: nil, alert: nil, status: :found, allow_other_host: false)
      target = fallback
      req = ActionController::Current.request
      unless req.nil?
        # Not the bare reader: the CRuby overlay's referer is nil when no Referer header came, whatever the RBS says.
        ref = req.referer.to_s
        target = ref if !ref.empty? && (allow_other_host || referer_host_allowed?(ref, req.host))
      end
      redirect_to(target, notice: notice, alert: alert, status: status, allow_other_host: allow_other_host)
    end

    # Rails' `redirect_back(fallback_location:, ...)` — handles calls that
    # bypass the static lowerer (e.g. forwarded `**flash` kwargs or
    # `allow_other_host:`).
    def redirect_back(fallback_location:, notice: nil, alert: nil, status: :found, allow_other_host: false)
      redirect_back_or_to(fallback_location, notice: notice, alert: alert, status: status, allow_other_host: allow_other_host)
    end

    # Not a prefix match on `base_url`: Rails' `_url_host_allowed?` compares the HOST alone, scheme and port aside,
    # and allows a path with no host (`/x`); a referer `URI()` cannot parse (a character outside RFC 3986, a bad
    # escape, a port not in digits) is refused.
    def referer_host_allowed?(ref, host)
      return false unless uri_text?(ref)
      if ref.start_with?("//")
        rest = ref[2, ref.length - 2].to_s
      elsif ref.start_with?("/")
        return true
      else
        scheme_end = ref.index("://")
        return false if scheme_end.nil? || !uri_scheme?(ref[0, scheme_end].to_s)
        rest = ref[scheme_end + 3, ref.length - scheme_end - 3].to_s
      end
      stop = rest.length
      ["/", "?", "#"].each do |mark|
        at = rest.index(mark)
        stop = at if !at.nil? && at < stop
      end
      authority = rest[0, stop].to_s
      at_sign = authority.rindex("@")
      authority = authority[at_sign + 1, authority.length - at_sign - 1].to_s unless at_sign.nil?
      referer_host = host_without_port(authority)
      return false if referer_host.empty?
      port = authority[referer_host.length, authority.length - referer_host.length].to_s
      return false unless port.empty? || (port.start_with?(":") && port.each_char.drop(1).all? { |c| c >= "0" && c <= "9" })
      referer_host == host_without_port(host.to_s)
    end

    # Not a reject list: `URI()` refuses every character RFC 3986 leaves out (`<`, `|`, a tab, any non-ASCII), and a
    # `%` not followed by two hex digits; brackets pass only where an IPv6 host can stand, before any path.
    def uri_text?(text)
      allowed = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~:/?#@!$&'()*+,;="
      hex = "0123456789ABCDEFabcdef"
      path_from = text.start_with?("/") ? 0 : (text.index("/", (text.index("://") || -3) + 3) || text.length)
      i = 0
      while i < text.length
        c = text[i, 1].to_s
        if c == "%"
          return false unless i + 2 < text.length && hex.include?(text[i + 1, 1].to_s) && hex.include?(text[i + 2, 1].to_s)
        elsif c == "[" || c == "]"
          return false if i >= path_from
        elsif !allowed.include?(c)
          return false
        end
        i += 1
      end
      true
    end

    def uri_scheme?(text)
      return false if text.empty?
      first = text[0, 1].to_s
      return false unless (first >= "a" && first <= "z") || (first >= "A" && first <= "Z")
      text.each_char.all? { |c| (c >= "a" && c <= "z") || (c >= "A" && c <= "Z") || (c >= "0" && c <= "9") || c == "+" || c == "." || c == "-" }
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
