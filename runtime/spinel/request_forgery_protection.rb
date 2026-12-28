# frozen_string_literal: true
# Rails' request forgery check: Origin / Action Cable helpers, and the
# ruby-family reopen of `verified_request?` that adds the Origin rule
# the shared Base cannot (it has no Request). Token matching is
# `AuthenticityToken.valid?` — masked XOR tokens, not a verbatim
# session string.
#
# Required from BOTH ruby-family boots, after the controller runtime.
module ActionController
  class Base
    # Not the controller's own verb: the production dispatcher parks the Request and leaves `@request_method` unset.
    def mark_for_same_origin_verification!
      req = ActionController::Current.request
      verb = req.nil? ? @request_method.to_s : req.request_method.to_s
      @marked_for_same_origin_verification = verb == "GET"
    end

    # Rails' `verify_same_origin_request`: a GET the forgery check marked
    # that answers JavaScript to a request no XMLHttpRequest made raises,
    # so another site's `<script src>` cannot read it.
    def verify_same_origin_request
      return nil unless @marked_for_same_origin_verification
      # Not the content type alone: a `headers["Content-Type"]` the action set is what the response sends.
      set = @_headers["Content-Type"]
      media = set.nil? ? @_content_type.to_s : set.to_s
      return nil unless media.start_with?("text/javascript") || media.start_with?("application/javascript")
      req = ActionController::Current.request
      return nil if !req.nil? && req.xhr?
      raise ActionController::InvalidCrossOriginRequest
    end

    def verified_request?
      return true unless ActionController.forgery_flag
      req = ActionController::Current.request
      # No parked Request (unit-style `controller.process_action`): fall
      # back to Base's `@request_method` rule. Empty/GET/HEAD pass; a
      # mutating verb still needs a valid token. Origin cannot be
      # checked without a Request — that is not a weaken of the
      # parked-request path below.
      if req.nil?
        verb = @request_method.to_s
        return true if verb == "" || verb == "GET" || verb == "HEAD"
        expected = session[:_csrf_token].to_s
        return RequestForgeryProtection.any_token_valid?(
          [Params.str(params, "authenticity_token", ""), csrf_header_token], expected, @request_path.to_s, verb)
      end
      verb = req.request_method
      return true if verb == "GET" || verb == "HEAD"
      return false unless RequestForgeryProtection.valid_origin?(
        req.env.fetch("HTTP_ORIGIN", "").to_s, req.base_url)
      # Rails main's Fetch Metadata check, ahead of any token: the
      # browser's own `Sec-Fetch-Site` vouches for a same-origin or
      # same-site request, and a cross-site one is refused (Rails admits
      # it only from `forgery_protection_trusted_origins`, which is not
      # modeled — empty, Rails' default). What a MISSING or other value
      # means is the strategy's: `header_only` (the 8.2 default) passes
      # a missing header on plain http only, `header_or_legacy_token`
      # falls back to the token below. Not modeled: `force_ssl`'s
      # `secure_protocol`, which also refuses a missing header on http;
      # such an app redirects plain http before it gets here.
      site = req.env.fetch("HTTP_SEC_FETCH_SITE", "").to_s.downcase
      return true if site == "same-origin" || site == "same-site"
      return false if site == "cross-site"
      if Rails.application.forgery_protection_verification_strategy == "header_only"
        return site == "" && !req.ssl?
      end
      expected = session[:_csrf_token].to_s
      RequestForgeryProtection.any_token_valid?(
        [Params.str(params, "authenticity_token", ""), req.env.fetch("HTTP_X_CSRF_TOKEN", "").to_s],
        expected, req.path.to_s, routed_verb(verb))
    end

    # The strategy of `protect_from_forgery with:`. A controller with another than its parent's has a method of its own
    # (`lower::forgery_strategy`).
    def _forgery_strategy
      "exception"
    end

    # Rails' `verify_authenticity_token`. An app may call it, or end its own override in it, in a method that controllers
    # with several strategies inherit, so the one that runs says what a forged request gets.
    def verify_authenticity_token
      mark_for_same_origin_verification!
      handle_unverified_request unless verified_request?
      nil
    end

    # What a request that fails the check gets. An app's own (discourse's answers 403 after `super`) runs in its place.
    def handle_unverified_request
      strategy = _forgery_strategy
      if strategy == "null_session"
        null_the_session
      elsif strategy == "reset_session"
        reset_session
      elsif respond_to?(:_rh_rescues_invalid_authenticity_token?) && _rh_rescues_invalid_authenticity_token?
        raise ActionController::InvalidAuthenticityToken
      else
        json = request_format == :json
        refusal = ActionDispatch::PublicExceptions.body(422, "Unprocessable Content", json)
        @_forgery_refusal = refusal
        render(refusal, status: :unprocessable_content, content_type: ActionDispatch::PublicExceptions.content_type(json))
      end
      nil
    end

    # Rails' `:null_session` (`NullSession#handle_unverified_request`): the action runs against an empty session,
    # flash and cookie jar, and none of them is written back.
    def null_the_session
      empty = ActionDispatch::Session.new
      assign_http_session(empty)
      flash = ActionDispatch::Flash.new
      @flash = flash
      jar = ActionController::CookieJar.new.discard_writes
      self.cookies = jar
      req = ActionController::Current.request
      unless req.nil?
        req.session = empty
        req.session_options[:skip] = true
        req.flash = flash
        req.cookie_jar = jar
      end
      nil
    end

    # The filters of the two strategies a controller names: `_forgery_strategy` says which.
    def verify_authenticity_token_or_null_session
      verify_authenticity_token
    end

    def verify_authenticity_token_or_reset_session
      verify_authenticity_token
    end

    # The verb a `_method` override routed (`PUT` for an edit form posted as POST): the one a form's own token was
    # minted for, as Rails reads `request.request_method` after Rack::MethodOverride.
    def routed_verb(verb)
      routed = @request_method.to_s
      routed.empty? ? verb : routed
    end
  end

  module RequestForgeryProtection
    # actionpack's `valid_request_origin?`: an absent Origin passes (some
    # agents omit it); `null` — a sandboxed frame, a privacy redirect —
    # does not. Otherwise the header must BE the request's base URL,
    # scheme included: `http://chat.example.com` posting to the https
    # site is another origin, which a host-only comparison let through.
    def self.valid_origin?(origin, base_url)
      return true if origin.empty?
      return false if origin == "null"
      origin == base_url
    end

    # The base URL a request arrived on, from its Host header and the
    # same TLS evidence `ActionDispatch::Request#ssl?` reads (`HTTPS=on`
    # from the server, `X-Forwarded-Proto` from a proxy that terminated
    # TLS in front of it, else the scheme Rack itself reports in
    # `rack.url_scheme`, the one TLS key the Rack spec requires), the
    # scheme's standard port dropped as `Request#base_url` drops it.
    def self.base_url_for(host, https, forwarded_proto, url_scheme)
      forwarded = forwarded_proto.split(",").first.to_s.strip.downcase
      tls = https == "on" || (forwarded.empty? ? url_scheme.downcase == "https" : forwarded == "https")
      default = tls ? ":443" : ":80"
      bare = host.end_with?(default) ? host[0, host.length - default.length].to_s : host
      (tls ? "https://" : "http://") + bare
    end

    # The origin Action Cable compares a handshake's Origin with:
    # `"#{proto}://#{env['HTTP_HOST']}"`, the scheme from the same TLS
    # evidence `base_url_for` reads and the Host header as sent. Unlike
    # `base_url_for`, a standard port the client wrote stays: Rails
    # builds this string from the raw header, so `Host: example.com:443`
    # is not `https://example.com`.
    def self.host_origin_for(host, https, forwarded_proto, url_scheme)
      tls = base_url_for(host, https, forwarded_proto, url_scheme).start_with?("https://")
      (tls ? "https://" : "http://") + host
    end

    # Action Cable's `allow_request_origin?` (actioncable 8.1.4,
    # `ActionCable::Connection::Base`), the check a `/cable` handshake
    # passes before any connection code runs, over the app's
    # `config.action_cable` settings as `Rails.application` answers them
    # (Rails' defaults in runtime/ruby/rails.rb, the app's assignments
    # lifted at ingest):
    #
    # * `disable_request_forgery_protection` allows every handshake;
    # * with `allow_same_origin_as_host` (default true) the Origin may be
    #   `host_origin`, the request's own scheme and Host header;
    # * otherwise, or besides, it must be `===` one of
    #   `allowed_request_origins` (a String equal to it, a Regexp
    #   matching it anywhere): `action_cable_origin_listed?`, which in
    #   development defaults to any `localhost` port.
    #
    # An ABSENT Origin ("" here) is refused unless the check is disabled:
    # Rails compares `env["HTTP_ORIGIN"]`, nil, which equals no host and
    # no listed String and matches no Regexp.
    def self.cable_origin_allowed?(origin, host_origin)
      app = Rails.application
      return true if app.action_cable_disable_request_forgery_protection
      return false if origin.empty?
      return true if app.action_cable_allow_same_origin_as_host && origin == host_origin
      app.action_cable_origin_listed?(origin)
    end

    # Rails' `any_authenticity_token_valid?`: the form's token or the header's, each the page's (global or real) or the
    # token of the form that posts to this path with this method (per-form CSRF tokens).
    def self.any_token_valid?(tokens, expected, path, verb)
      tokens.any? do |given|
        ActionController::AuthenticityToken.valid?(given, expected) ||
          ActionController::AuthenticityToken.valid_for?(given, expected, path, verb)
      end
    end

    # Constant-time unmask + compare (AuthenticityToken).
    def self.token_matches?(given, expected)
      ActionController::AuthenticityToken.valid?(given, expected)
    end
  end
end
