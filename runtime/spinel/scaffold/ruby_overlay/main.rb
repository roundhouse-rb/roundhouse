# frozen_string_literal: true
# Top-level entry point for the CRuby (Puma/Rack) target.
#
# Dispatch lives in `Main.dispatch_core`, which returns a response
# descriptor; two wrappers serialize it:
#   * `Main.run_rack(env)`         — a Rack `[status, headers, [body]]`
#                                    tuple; the Puma serving path
#                                    (config.ru) calls this.
#   * `Main.run(env, stdin, stdout)` — a CGI byte stream on stdout; the
#                                    one-shot script path (below) and the
#                                    view/controller tests use this.
#
# Library usage (from tests):
#   require_relative "main"
#   Main.run(env_hash, body_io, response_io)   # CGI bytes to response_io
#
# Script usage (one-shot CGI):
#   REQUEST_METHOD=GET PATH_INFO=/articles ruby main.rb
# Or behind a CGI-aware server:
#   AddHandler cgi-script .rb       (apache)
#   alias /blog /path/to/main.rb    (nginx + fcgiwrap)


# SqliteAdapter is hoisted to top-level so the spinel-AOT compile
# can statically resolve the `SqliteAdapter` constant referenced
# from `Base#save` etc. via the adapter dispatcher. Under CRuby the
# require is harmless (the gem-backed shim only opens a DB on
# `configure`); under spinel the FFI-backed shim only emits when
# `runtime/sqlite_adapter` is in the require graph.
# The whole require chain (see boot.rb). Kept in its own file so
# `test/test_helper.rb` can load the app without loading this one,
# which starts a server.
require_relative "boot"

module Main
  GEM_STACK_LOCK = Mutex.new
  EMPTY_COOKIES = {}.freeze

  # The framework class used by the nominal ParseError fallback.
  FrameworkParseError = ActionDispatch::Http::Parameters::ParseError

  # Dispatch one request to a response descriptor — the single source
  # of routing / controller / flash / redirect logic. Returns the
  # 7-tuple `[status, body, content_type, location, set_cookies,
  # extra_headers, cookie_lines]`: `set_cookies` is the session cookie's
  # name and value, `cookie_lines` the Set-Cookie lines of the action's own. Two thin wrappers sit on top:
  # `run` (CGI byte stream — tests + one-shot script mode) and
  # `run_rack` (a Rack tuple — the Puma serving path), so neither the
  # CGI string nor the Rack hash is the canonical form and the dispatch
  # body lives exactly once.
  #
  # `ActionView::ViewHelpers` and `ActionDispatch::Router` are
  # written fully-qualified (rather than the prior `include
  # ActionView`/`include ActionDispatch` + bare names) so spinel-AOT's
  # constant resolver sees the references without walking included-
  # module namespaces — a path it doesn't currently follow.

  # The composed dispatch table, built once. `RouteTable.table` is an
  # emitted def that CONSTRUCTS every Route object on each call —
  # rebuilding ~200 of them per request (~23k allocations per bench
  # iteration) is pure GC pressure for boot-time constants. At today's
  # baseline the ms/iter delta is inside run noise; this is allocation
  # hygiene, not a measured win. (Benign race under Puma threads: both
  # winners compute the same array.)
  def self.route_table
    @route_table ||= ([RouteTable.root] + RouteTable.table + ActiveStorage::Routes.table).freeze
  end

  # An error the app did not rescue (no route, RecordNotFound, a missing
  # param), answered as Rails' production exceptions app does: a JSON
  # document when the request's format is JSON
  # (ActionDispatch::MimeNegotiation.json_format?), the app's page
  # otherwise. The spinel twin is `Main.render_error`.
  def self.error_response(status, reason, format_param, path, request, env)
    json = ActionDispatch::MimeNegotiation.json_format?(format_param, path.to_s.end_with?(".json") ? "json" : "",
      request.fetch(:accept, "").to_s, env["HTTP_X_REQUESTED_WITH"].to_s, env["CONTENT_TYPE"].to_s)
    [status, ActionDispatch::PublicExceptions.body(status, reason, json), ActionDispatch::PublicExceptions.content_type(json), nil, {}, {}, {}, {}, {}]
  end

  # `endpoint` is a controller and the action an endpoint runs (`Controller.action(name)`, `Main.run_endpoint`), in
  # place of the route the path matches.
  def self.dispatch_core(env, stdin, endpoint = nil)
    # Not replaced when run_rack made it: the id a gem's middleware already saw is the one the response carries.
    env["action_dispatch.request_id"] ||= ActionDispatch::RequestId.make(env["HTTP_X_REQUEST_ID"].to_s)
    # Rails wraps every request in the AR query cache: identical
    # SELECTs within one request replay the first result; any write
    # invalidates. The CRuby Db shim implements the same discipline
    # (fiber-local, so Puma threads don't share entries).
    Db.query_cache_begin
    # A GET/HEAD reads through one SQLite snapshot (Db.read_snapshot_begin).
    # Any write still works: the shim ends the snapshot before it.
    method = env["REQUEST_METHOD"]
    snapshot = method == "GET" || method == "HEAD"
    Db.read_snapshot_begin if snapshot
    prev_pure_memo = Fiber[:__rh_pure_memo]
    Fiber[:__rh_pure_memo] = true
    begin
      dispatch_core_inner(env, stdin, endpoint)
    ensure
      Fiber[:__rh_pure_memo] = prev_pure_memo
      Db.read_snapshot_end if snapshot
      Db.query_cache_end
    end
  end

  # Decode a Rack request and dispatch its complete path through Router,
  # preserving literal suffix routes while negotiating the response format.
  def self.dispatch_core_inner(env, stdin, endpoint = nil)
    ActionView::ViewHelpers.reset_slots!
    Broadcasts.reset_log!
    # config.assume_ssl, same as the spinel dispatcher: the Rack env is
    # what `request.ssl?` and the Secure cookie flag both read.
    if AppEnvironment.serving_assume_ssl?
      env["HTTPS"] = "on"
      env["HTTP_X_FORWARDED_PROTO"] = "https"
      env["rack.url_scheme"] = "https"
    end

    # Rack::URLMap strips a mount prefix (`GET /circles` -> SCRIPT_NAME="/circles", PATH_INFO="").
    env["PATH_INFO"] = "/" if env["PATH_INFO"].to_s.empty?

    # Not parsed again for an endpoint the request reaches: the body has been read, and the endpoint's params are its.
    request = env["roundhouse.parsed_request"] ||= CgiIo.parse_request(env, stdin)
    if env["roundhouse.test_params"].is_a?(Hash)
      tp = env["roundhouse.test_params"]
      request[:params] = (request[:params] || {}).merge(tp)
      request[:body_params] = (request[:body_params] || {}).merge(tp)
    end
    # Never run route constraints on partial parameters. Until we match
    # an allowed action, Futamura must let host Rails handle the request.
    # Inline Rack endpoints own their own body/content parsing, so do not
    # return 400 from CgiIo's body parser before giving the endpoint its
    # captured body (still rejecting partial query params on guarded routes).
    rack_bypass_bad_request = false
    if request[:bad_request]
      if env["roundhouse.actions"].nil? && endpoint.nil? && RouteTable.respond_to?(:rack_endpoint)
        probe = ActionDispatch::Router.match_from(request[:method], request[:path], route_table, 0)
        if probe && probe.controller == :__rh_rack_endpoint && (probe.guard < 0 || !request[:query_bad_request])
          rack_bypass_bad_request = true
        end
      end
      unless rack_bypass_bad_request
        env["roundhouse.declined"] = true unless env["roundhouse.actions"].nil?
        # The path's extension is the routed format: a query that does not parse leaves no params to hold it.
        extension = File.extname(request[:path].to_s).delete_prefix(".")
        pinned = Mime[extension].nil? ? request[:params].to_h["format"].to_s : extension
        return error_response(400, "Bad Request", pinned, request[:path], request, env)
      end
    end

    # Not beside the controller below: a request constraint reads the session before its route is chosen.
    # Deferred lazily on CRuby when `ActionDispatch::Session._rh_lazy` is available: decrypts only if read.
    Main.restore_session(env, request[:cookies] || EMPTY_COOKIES)
    # Not the parsed request alone, whose verb parse_request may have overridden already: the controller's request reads
    # the env's, as after Rack::MethodOverride.
    if env["REQUEST_METHOD"] == "POST" && request[:method] != "POST"
      env["rack.methodoverride.original_method"] = "POST"
      env["REQUEST_METHOD"] = request[:method]
    end
    # Infer the response format while retaining the full request path.
    # Router.match owns suffix matching and the literal-path fallback;
    # stripping here would make an explicit `/feed.json` route unreachable.
    request_format = :html
    request_path = request[:path]
    # The format the URL PINS, for `negotiate_format` (see the spinel
    # dispatcher): the `Accept` sniff below only seeds `request_format`.
    explicit_format = ""
    if request_path.end_with?(".json")
      request_format = :json
      explicit_format = "json"
    end
    # Turbo Stream is negotiated by the Accept header, not by a path
    # suffix — a Turbo-driven form POST asks for
    # `text/vnd.turbo-stream.html`. Checked after the suffix so an
    # explicit `.json` still wins.
    if request_format == :html &&
       request.fetch(:accept, "").to_s.include?("text/vnd.turbo-stream.html")
      request_format = :turbo_stream
    end
    # Prepend ROOT so a GET / request matches before falling through
    # to TABLE. ROOT is kept as a separate constant in routes.rb for
    # legibility (it's the only literal-pattern entry); the dispatch
    # composes them here so Router.match stays a flat-table walk.
    matched = if endpoint.nil?
      # A route with no constraint asks nothing of the request: what a constraint reads
      # (`RouteTable.match_asking`) is built only when the first route that fits has one.
      first = ActionDispatch::Router.match_from(request[:method], request_path, route_table, 0)
      if first.nil? || first.guard < 0
        first
      else
        asked = ActionDispatch::Request.new(env.to_h, request[:params])
        # The extension of the path's last segment, "" when it has none: a path with no dot is not split to look for one.
        extension = ""
        if request_path.include?(".")
          last_segment = request_path.split("/").last.to_s
          extension = last_segment.split(".").last.to_s if last_segment.include?(".")
        end
        asked.format = ActionDispatch::MimeNegotiation.format_name(
          extension, env["HTTP_ACCEPT"].to_s, env["HTTP_X_REQUESTED_WITH"].to_s, env["CONTENT_TYPE"].to_s
        )
        cur = first
        while !cur.nil? && cur.guard >= 0 && !RouteTable.guard_allows(cur.guard, asked)
          cur = ActionDispatch::Router.match_from(request[:method], request_path, route_table, cur.index + 1)
        end
        cur
      end
    else
      ActionDispatch::Router::MatchResult.new(nil, endpoint[1], (env["roundhouse.path_params"] || {}).dup)
    end
    if matched.nil?
      if rack_bypass_bad_request
        return error_response(400, "Bad Request", request[:params].to_h["format"].to_s, request_path, request, env)
      end
      # No route: the format is the `?format=` param, a trusted Accept,
      # or the path's extension (Main.error_response).
      return error_response(404, "Not Found", request[:params]["format"].to_s, request_path, request, env)
    end
    if matched.controller == :__rh_rack_endpoint && RouteTable.respond_to?(:rack_endpoint)
      allowed_rack = env["roundhouse.actions"]
      if !allowed_rack.nil? && !allowed_rack.include?("#{matched.controller}##{matched.action}")
        env["roundhouse.declined"] = true
        return [404, "", "text/html; charset=utf-8", nil, {}, {}, {}, {}, {}]
      end
      require "stringio" unless defined?(StringIO)
      raw_body = request[:raw_body]
      rk_env = env.merge("action_dispatch.request.path_parameters" => matched.path_params.transform_keys(&:to_sym))
      if !raw_body.nil? && (!raw_body.empty? || !env["rack.input"].respond_to?(:read))
        rk_env["rack.input"] = StringIO.new(raw_body.to_s)
      end
      rk_status, rk_headers, rk_body = RouteTable.rack_endpoint(matched.action, rk_env)
      rk_text = +""
      begin
        rk_body.each { |chunk| rk_text << chunk.to_s } if rk_body.respond_to?(:each)
      ensure
        rk_body.close if rk_body.respond_to?(:close)
      end
      rk_extra = {}
      rk_ct = "text/html; charset=utf-8"
      rk_loc = nil
      (rk_headers || {}).each do |hk, hv|
        down = hk.to_s.downcase
        if down == "content-type"
          rk_ct = hv.to_s
        elsif down == "location"
          rk_loc = hv.to_s
        else
          rk_extra[hk.to_s] = hv.is_a?(Array) ? hv.map(&:to_s) : hv.to_s
        end
      end
      return [rk_status.to_i, rk_text, rk_ct, rk_loc, {}, rk_extra, {}, {}, {}, {}]
    end
    if rack_bypass_bad_request
      return error_response(400, "Bad Request", request[:params].to_h["format"].to_s, request_path, request, env)
    end
    # A `(.:format)` EXTENSION the router stripped off the path
    # (`/rooms/3/refresh.turbo_stream`). The `.json` sniff above runs
    # BEFORE matching and so never sees any other extension; the router
    # captures them all into `path_params["format"]`, and until now
    # nothing read it — every `format: :turbo_stream` URL dispatched as
    # :html and fell through to MissingTemplate.
    #
    # Compared against string literals rather than converted with
    # `to_sym`: the same reason the `req_format` block below names its
    # formats one at a time — a Symbol materialized from a runtime
    # String is a shape the strict targets do not share.
    path_format = matched.path_params.fetch("format", "")
    explicit_format = path_format unless path_format.empty?
    request_format = :json if path_format == "json"
    request_format = :turbo_stream if path_format == "turbo_stream"
    request_format = :rss if path_format == "rss"
    request_format = :atom if path_format == "atom"
    request_format = :xml if path_format == "xml"
    # `/service-worker.js`: campfire's raw service-worker template.
    request_format = :js if path_format == "js"
    # A route's default format (`get "/rss" => "home#index", :format =>
    # "rss"`, `defaults: { format: :json }`) fills in what the request
    # left out, as in Rails: it applies only when the path carried no
    # extension, and is then written to `params[:format]` too (as a
    # String, which the action reads). `/widgets/1.html` keeps html on a
    # route defaulting to json.
    if path_format.empty? && !matched.req_format.nil?
      request_format = matched.req_format
      explicit_format = matched.req_format.to_s
      matched.path_params["format"] = matched.req_format.to_s
    end

    # `--target futamura`'s whole-route bridge serves only the actions
    # the analysis cleared (src/emit/futamura/routes.rb); any other
    # match is declined here, before any app code runs, and the host
    # Rails app serves the request. Matched once, here, not again in
    # the bridge.
    allowed = env["roundhouse.actions"]
    if !allowed.nil? && !allowed.include?("#{matched.controller}##{matched.action}")
      env["roundhouse.declined"] = true
      return [404, "", "text/html; charset=utf-8", nil, {}, {}, {}, {}, {}]
    end

    # The `?format=json` QUERY parameter: Rails reads `params[:format]`,
    # route and path parameters over query ones, so it pins only when
    # nothing above did. Same literal comparisons as above. A PRESENT but
    # empty value still pins, to a format no template or arm answers
    # (Rails reads `Mime[""]` as no format at all, so a `respond_to` is a
    # 406); it is spelled "none" here since "" means unpinned.
    query_format = request[:params].fetch("format", "").to_s
    if explicit_format.empty? && request[:params].key?("format")
      explicit_format = query_format.empty? ? "none" : query_format
      request_format = :json if query_format == "json"
      request_format = :turbo_stream if query_format == "turbo_stream"
      request_format = :rss if query_format == "rss"
      request_format = :atom if query_format == "atom"
      request_format = :xml if query_format == "xml"
      request_format = :js if query_format == "js"
    end

    env["roundhouse.path_params"] ||= matched.path_params
    controller = endpoint.nil? ? Main.instantiate_controller(matched.controller) : endpoint[0]
    merged = matched.path_params.dup
    # Rails' `params.merge!(path_parameters)`: a captured segment wins over the query and body.
    request[:params].each { |k, v| merged[k] = v unless matched.path_params.key?(k) }
    RouteTable.route_defaults(matched.defaults, merged, matched.path_params)
    controller.params  = merged
    controller.path_parameters = matched.path_params

    cookies = request[:cookies] || {}
    # Cookie-carried session: restore the whole session from the session
    # cookie, Rails' encrypted JSON (runtime/cookie_store.rb; empty when
    # absent or unreadable - "logged out", never a 500). Its plain JSON is
    # kept so the persist step below can skip Set-Cookie when the action
    # left the session untouched.
    #
    # The NAME comes from `Rails.application.session_cookie_key` (see the
    # spinel main.rb twin): apps set it with `config.session_store
    # :cookie_store, key: "..."`, and app code that reads the same
    # accessor — lobsters' `remove_unknown_cookies`, which deletes every
    # cookie whose key isn't the configured one — has to agree with the
    # dispatch or the session is cleared on every request.
    # `.to_sym` on the read: CgiIo.parse_cookies keys the inbound hash by
    # Symbol (`out[name.to_sym] = val`). The write side below stays a
    # String — set_cookies keys are only ever interpolated into the
    # header, and `controller.cookies.pending` already contributes String
    # keys to the same hash.
    session_cookie = Rails.application.session_cookie_key
    restored = Main.restore_session(env, cookies)
    host_session = env["roundhouse.session"]
    session_in = env["roundhouse.session.in"].to_s
    controller.assign_http_session(restored)
    # Expose the inbound cookies to the controller as a CookieJar so
    # `cookies[:k]` reads (and `cookies[:k] = v` records writes, surfaced
    # below as Set-Cookie). CookieJar is the CRuby-only overlay class.
    controller.cookies = ActionController::CookieJar.new(cookies)
    # Load inbound flash through the constructor (NOT `flash[:k]=`) so the
    # Flash snapshots these as carried-in; `to_persisted` then sweeps the
    # ones merely displayed (show-once). See ActionDispatch::Flash.
    # The messages ride in the session, as Rails keeps them - see the
    # spinel main.rb twin.
    inbound_flash = {}
    host_flash = env["roundhouse.flash"]
    if host_flash.nil?
      unless restored.respond_to?(:_rh_empty_unloaded?) && restored._rh_empty_unloaded?
        ActionDispatch::CookieStore.inbound_flash(restored).each { |key, value| inbound_flash[key] = value }
      end
    else
      host_flash.each { |k, v| inbound_flash[k.to_s] = v }
    end
    # Not a new Flash when the request already holds one: Rails' flash is the request's, so the routes' controller and an endpoint it reaches (Devise's recall after `flash.now[:alert] =`) share it.
    flash = env["roundhouse.request.flash"] || ActionDispatch::Flash.new(inbound_flash)
    env["roundhouse.request.flash"] = flash
    controller.flash = flash

    controller.request_method = request[:method]
    controller.request_path   = request[:path]
    controller.request_format = ActionDispatch::MimeNegotiation.format_symbol(explicit_format, request_format)
    # Raw query for path-option redirects that keep it (`query_string` on
    # the controller — every target's dispatcher sets the same slot).
    qs = (env["QUERY_STRING"] || request.fetch(:query_string, "")).to_s
    controller.query_string = qs
    # Rails' "any format": a bare `*/*` Accept (see the spinel
    # dispatcher's `Main.accepts_any_format?`); a browser's list with a
    # comma is read as html.
    accept = request.fetch(:accept, "").to_s
    controller.accepts_any_format = !accept.include?(",") && accept.split(";", 2)[0].to_s.strip == "*/*"
    controller.accept_header = accept
    controller.accepted_format_names = ActionDispatch::MimeNegotiation.requested_formats(accept, env["HTTP_X_REQUESTED_WITH"].to_s, env["CONTENT_TYPE"].to_s)
    controller.explicit_format = ActionDispatch::MimeNegotiation.registered_name(explicit_format)
    controller.explicit_format_registered = explicit_format.empty? || !Mime[explicit_format].nil?
    # Rails' `Vary: Accept` on a render whose format came from the Accept
    # header (runtime/action_dispatch/mime_negotiation.rb), as the spinel
    # dispatcher decides it.
    controller.vary_on_accept = ActionDispatch::MimeNegotiation.should_apply_vary_header?(
      accept, env["HTTP_X_REQUESTED_WITH"].to_s, env["CONTENT_TYPE"].to_s,
      merged.key?("format") || !matched.req_format.nil?)
    # The full request object (CRuby overlay class) — filters read
    # `request.remote_ip` / `request.env` / `request[:format]`. `env.to_h`
    # detaches a plain mutable Hash (callers write scratch keys the real
    # ENV would reject); params delegation gets the same merged hash the
    # controller sees.
    env["RAW_POST_DATA"] = request.fetch(:raw_body, "")
    controller.request = ActionDispatch::Request.new(env.to_h, merged)
    req_ext = explicit_format.empty? && !matched.req_format.nil? ? matched.req_format.to_s : explicit_format
    controller.request.format = req_ext unless req_ext.empty?
    if explicit_format.empty? && matched.req_format.nil? &&
       controller.respond_to?(:request_format) && controller.respond_to?(:request_format=) &&
       controller.request_format == :html
      first_accepted = controller.accepted_format_names.first
      controller.request_format = ActionDispatch::MimeNegotiation.format_symbol(first_accepted.to_s, :html)
    end
    # Not read back from the controller: Devise's FailureApp delegates `flash` to the request.
    controller.request.flash = flash
    # The env's own request, which a gem's `ActionDispatch::Request.new(env)` is (`Request.for_env`).
    env["roundhouse.request"] = controller.request
    # Rails' `request.cookie_jar` is the controller's `cookies`: Warden's `cookies` (Devise's remember-me) reads and writes it.
    controller.cookies = controller.request.adopt_cookie_jar(controller.cookies)
    controller.request.path_parameters = Main.route_parameters(controller, matched)
    # The body's params alone, for ParamsWrapper (`Params.wrap`).
    controller.request.request_parameters = request[:body_params]
    # Same object, module-reachable — helpers are module functions with
    # no controller context (see ActionController::Current).
    ActionController::Current.request = controller.request
    # Park the controller too: the CSRF token generator (overlay
    # form_authenticity_token) and helper context readers (`action_name`,
    # `controller_path`, `cookies`) read the live controller through it.
    ActionController::Current.controller = controller
    controller.assign_action_name(matched.action)

    # A hosted action consumes inbound flash even when a rescue below
    # returns early. Normal completion replaces this with the next flash.
    env["roundhouse.flash.out"] = {} if host_flash && !host_flash.empty?
    # The routed format (extension, route default) is the `format`
    # param; an html one may still name `?format=`.
    error_format = request_format == :html ? merged["format"].to_s : request_format.to_s
    begin
      # Not the class name built per request: only a start_processing / process_action listener reads it.
      processing = ActiveSupport::Notifications.process_listening? ? ActiveSupport::Notifications.start_processing(controller.class.name, matched.action.to_s) : 0.0
      action_exception = nil
      begin
        if controller.method(:process_action).owner == ActionController::Base
          controller.public_send(matched.action)
        else
          controller.process_action(matched.action)
        end
      rescue Exception => ex
        action_exception = ex
        raise
      ensure
        ActiveSupport::Notifications.process_action(controller.class.name, matched.action.to_s, processing, controller, action_exception) unless processing == 0.0
      end
    rescue ActiveRecord::RecordNotFound, ActionController::RoutingError, AbstractController::ActionNotFound
      return error_response(404, "Not Found", error_format, request_path, request, env)
    rescue ActionController::ParameterMissing, ActionController::BadRequest,
           ActionDispatch::Http::Parameters::ParseError => error
      # Rails 8 `params.expect!` raises `ExpectedParameterMissing < ParameterMissing`,
      # which is intentionally excluded from the default 400 rescue_responses mapping.
      raise if Kernel.instance_method(:is_a?).bind_call(error, ActionController::ExpectedParameterMissing)
      # The app's handlers have already run. Rails' rescue_responses map
      # an unhandled ParseError to :bad_request by its exact class name;
      # an application subclass has no default mapping.
      # Bind the built-ins so application instance/class overrides cannot
      # turn a subclass into the framework's exact exception class.
      raise if Kernel.instance_method(:is_a?).bind_call(error, FrameworkParseError) &&
               !Kernel.instance_method(:instance_of?).bind_call(error, FrameworkParseError)
      return error_response(400, "Bad Request", error_format, request_path, request, env)
    rescue ActionController::UnknownFormat
      # A `respond_to` none of whose arms answers the request's format:
      # Rails' rescue_responses answer :not_acceptable, and
      # PublicExceptions renders the status page in the requested format.
      return [406, controller.unacceptable_body, controller.unacceptable_content_type, nil, {}, {}, {}, {}, {}]
    rescue ActiveRecord::StaleObjectError
      return error_response(409, "Conflict", error_format, request_path, request, env)
    rescue ActiveRecord::RecordInvalid, ActiveRecord::RecordNotSaved, ActionController::InvalidAuthenticityToken, ActionController::InvalidCrossOriginRequest
      # Not a 500: Rails' rescue_responses answer these with 422.
      return error_response(422, "Unprocessable Content", error_format, request_path, request, env)
    rescue ActionController::UnknownFormat
      # Rails' rescue_responses answer it with 406; the default app ships no public/406.html, so the body is empty.
      return [406, "", "text/html; charset=utf-8", nil, {}, {}, {}, {}, {}]
    end

    # Dispatch on status, not on @location nil-ness: redirect_to
    # produces a 3xx status (302/303/etc.) and short-circuits to a
    # "Redirecting…" body; render-with-`location:` (Rails' POST 201
    # idiom) keeps a 2xx status and ships the rendered body alongside
    # the Location header.
    # Flash owns the show-once sweep (`to_persisted` keeps only entries
    # this request set). Under the futamura bridge the host keeps the
    # flash in its own session: hand back what survives this request
    # (nothing, once displayed). Otherwise it goes into the session below.
    out_cookies = {}
    env["roundhouse.flash.out"] = controller.flash.to_persisted unless host_flash.nil?
    # Cookies the action wrote (`cookies[:k] = v` / `cookies.permanent`)
    # ride out beside the session cookie, each as its Set-Cookie line.
    cookie_lines = controller.cookies.pending.empty? ? [] : controller.cookies.cookie_lines(Main.cookie_https?(env), controller.request.host.to_s)
    # Session persistence: re-encode whatever the action (or a lazy
    # CSRF token generation during render) left in the session, and
    # Set-Cookie only on change. An emptied session (reset_session
    # logout with no token re-added) clears the cookie.
    # `request.session_options[:skip] = true` leaves it alone — see
    # the spinel main. The flash goes into the session first, as Rails'
    # `commit_flash` puts it there.
    ActionDispatch::CookieStore.commit_flash(controller.session, controller.flash) if host_flash.nil?
    # Not here under `run_rack`, and not encoded for it: Rails commits above the gems' middleware (`Main.commit_session`), which encodes the session it finds there.
    if !host_session.nil? || !env["roundhouse.session.above"]
      sess = controller.session
      if !sess.respond_to?(:_rh_mutated?) || sess._rh_mutated?
        session_in_val = (sess.respond_to?(:_rh_initial_payload) && sess._rh_initial_payload) || session_in
        session_out = ActionDispatch::CookieStore.payload(sess)
        if !host_session.nil?
          env["roundhouse.session.out"] = sess.to_hash if session_out != session_in_val && !controller.request.session_skip?
        elsif session_out != session_in_val && !controller.request.session_skip?
          out_cookies[session_cookie] =
            sess.to_hash.empty? ? nil : ActionDispatch::CookieStore.cookie_value(sess, session_cookie)
        end
      end
    end
    is_redirect = controller.status >= 300 && controller.status < 400 && !controller.head_response?
    # Compose `Cache-Control` from whatever `response.cache_control`
    # holds (`expires_in`, `replace`/`merge!`/`[]=`) onto the buffered
    # header store, right before it is copied below — a no-op unless
    # the action or one of its filters touched the store.
    controller.commit_cache_control!
    # Rails' Rack::ETag and Rack::ConditionalGet
    # (action_controller/conditional_get.rb): the body ETag, the default
    # Cache-Control, and a 304 for a matching If-None-Match, on the
    # controller's status, body and headers before they are read below.
    controller.commit_conditional_get!(env["REQUEST_METHOD"].to_s, env["HTTP_IF_NONE_MATCH"].to_s, env["HTTP_IF_MODIFIED_SINCE"].to_s)
    controller.commit_default_headers!
    # Headers the action set beyond Content-Type/Location — a
    # `Content-Disposition` on a download, the Cache-Control a blob
    # route asks for — ride as the tuple's sixth element: the store itself,
    # which hands out its pairs in the order written (`each`), not a copy.
    extra_headers = controller.headers
    # Rails' `redirect_to` sets no type: a redirect keeps the one a
    # filter assigned, and only an unset type is text/html, the
    # controller's default. The spinel dispatcher does the same.
    if is_redirect
      [controller.status,
       %(<a href="#{ActionView::ViewHelpers.html_escape(controller.location.to_s)}">Redirecting</a>),
       controller.content_type, controller.location, out_cookies, extra_headers, cookie_lines]
    else
      # The controller body IS the full page: the Ruby emit path's
      # `apply_layout_lowering` wraps each html action render in
      # `Views::Layouts.application(...)` at the render call site —
      # the only seam where the @ivars a layout reads (@user, @title)
      # are statically in scope. JSON responses ship with their own
      # Content-Type; `controller.location` (set by `render …
      # location: @article`) flows through as the Location header.
      # json and turbo_stream both carry their own Content-Type from the
      # render call site (`render …, content_type:`), so the controller's
      # value ships as-is. Turbo REQUIRES `text/vnd.turbo-stream.html`
      # here — it ignores a response typed text/html.
      # An html-format action that answered with another type
      # (`send_data … type: "image/png"` — a served avatar or logo)
      # keeps that type: the default is only the default. Same rule
      # the spinel dispatcher applies.
      # Not read back from the controller: a controller may answer `request_format` itself (Devise's FailureApp), as the spinel twin takes the dispatch's.
      res_body = controller.respond_to?(:__rh_response_body) ? controller.__rh_response_body : controller.body
      if request_format == :json ||
         request_format == :turbo_stream ||
         controller.content_type != "text/html; charset=utf-8"
        [controller.status, res_body,
         controller.content_type, controller.location, out_cookies, extra_headers, cookie_lines]
      elsif request_format == :rss
        [controller.status, res_body,
         "application/rss+xml; charset=utf-8", controller.location, out_cookies, extra_headers, cookie_lines]
      else
        [controller.status, res_body,
         "text/html; charset=utf-8", controller.location, out_cookies, extra_headers, cookie_lines]
      end
    end
  end

  # CGI entry point. Serializes the dispatch descriptor to a CGI byte
  # stream on `stdout` — the shape the one-shot script path (bottom of
  # this file) and the view/controller tests assert against. Output is
  # byte-for-byte what the prior `run` produced (same `write_response`
  # call), so those tests are unaffected by the refactor.
  def self.run(env, stdin, stdout)
    prev_executor_depth = Thread.current[:__rh_executor_depth] || 0
    prev_current_request = defined?(ActionController::Current) ? ActionController::Current.request : nil
    Thread.current[:__rh_executor_depth] = prev_executor_depth + 1
    status, body, content_type, location, set_cookies, extra_headers, cookie_lines = dispatch_core(env, stdin)
    CgiIo.write_response(stdout, status, body,
      content_type: content_type, location: location, set_cookies: set_cookies,
      extra_headers: extra_headers, cookie_lines: cookie_lines)
    nil
  ensure
    Thread.current[:__rh_executor_depth] = prev_executor_depth
    ActionController::Current.request = prev_current_request if defined?(ActionController::Current)
    ActiveSupport.reset_current_attributes! if prev_executor_depth == 0
  end

  # Rack entry point — the Puma serving path (config.ru). Returns a
  # Rack response tuple `[status, headers, [body]]` directly, with NO
  # CGI string in between: the prior path serialized a CGI byte stream
  # here and re-parsed it back into this same tuple in config.ru, pure
  # round-trip overhead (~3–5µs/request). A Rack env already carries
  # CGI-style keys (REQUEST_METHOD / PATH_INFO / …) and `rack.input`,
  # so `dispatch_core` reads it without a remap. Header names are
  # lowercased per the Rack 3 convention; Set-Cookie is an Array (one
  # entry per cookie) and reuses `CgiIo.url_encode` so values match the
  # CGI path exactly.
  # Rails' RequestId and Rack::Runtime outermost, then the middleware a
  # gem's Railtie `use`s (runtime/gem_middleware.rb), then the app: a
  # response the middleware answers itself (rack-attack's 429) carries
  # X-Request-Id and X-Runtime as in Rails.
  def self.run_rack(env)
    prev_executor_depth = Thread.current[:__rh_executor_depth] || 0
    prev_current_request = defined?(ActionController::Current) ? ActionController::Current.request : nil
    Thread.current[:__rh_executor_depth] = prev_executor_depth + 1
    started = ActionDispatch::Runtime.clock_time
    env["action_dispatch.request_id"] = ActionDispatch::RequestId.make(env["HTTP_X_REQUEST_ID"].to_s)
    # Not restored in dispatch_core alone: Rails' session middleware sits above Warden's, which reads `rack.session`.
    raw_cookie_hdr = env["HTTP_COOKIE"]
    rack_cookies = (raw_cookie_hdr.nil? || raw_cookie_hdr.empty?) ? EMPTY_COOKIES : CgiIo.parse_cookies(raw_cookie_hdr)
    Main.restore_session(env, rack_cookies)
    # Not a bare `||=`: two first requests at once would each build the stack and finalize the routes, one before the other is done.
    @gem_stack || GEM_STACK_LOCK.synchronize { @gem_stack ||= GemMiddleware.wrap(->(inner_env) { Main.run_app(inner_env) }) }
    env["roundhouse.session.above"] = true unless env.key?("roundhouse.session")
    status, headers, body = @gem_stack.call(env)
    Main.commit_session(env, headers) unless env.key?("roundhouse.session")
    headers["x-request-id"] = env["action_dispatch.request_id"].to_s
    headers["x-runtime"] = ActionDispatch::Runtime.header_value(started) unless headers.key?("x-runtime")
    [status, headers, body]
  ensure
    Thread.current[:__rh_executor_depth] = prev_executor_depth
    ActionController::Current.request = prev_current_request if defined?(ActionController::Current)
    ActiveSupport.reset_current_attributes! if prev_executor_depth == 0
  end

  # SIGNED — see the spinel main.rb twin: `roundhouse.session.in` is the
  # restored session's plain encoding, and only a changed session is
  # re-signed.
  #
  # Under the futamura bridge the host Rails app owns the session: it
  # arrives already decoded as `roundhouse.session` and leaves as
  # `roundhouse.session.out`, with no cookie signed or verified on
  # this side.
  #
  # `.to_sym` on the read: CgiIo.parse_cookies keys the inbound hash by
  # Symbol (`out[name.to_sym] = val`).
  def self.restore_session(env, cookies)
    existing = env["rack.session"]
    return existing if existing.is_a?(ActionDispatch::Session)
    session_cookie = Rails.application.session_cookie_key
    host_session = env["roundhouse.session"]
    restored = if host_session.nil?
      raw = cookies.empty? ? "" : cookies[session_cookie.to_sym].to_s
      if ActionDispatch::Session.respond_to?(:_rh_lazy)
        ActionDispatch::Session._rh_lazy(raw, session_cookie)
      else
        ActionDispatch::CookieStore.restore(raw, session_cookie)
      end
    else
      s = ActionDispatch::Session.new(host_session)
      s._rh_mark_clean if s.respond_to?(:_rh_mark_clean)
      s
    end
    # The plain JSON, not the cookie: a fresh IV makes every encryption of the same session differ.
    # For lazy CRuby sessions, `_rh_note_mutation` snapshots the initial payload only if a write happens.
    unless restored.respond_to?(:_rh_mutated?)
      env["roundhouse.session.in"] = ActionDispatch::CookieStore.payload(restored)
    end
    # Not left to the controller's request: it holds a copy of the env, and the commit above the stack reads this Hash.
    env["rack.session.options"] ||= {}
    env["rack.session"] = restored
  end

  def self.commit_session(env, headers)
    session = env["rack.session"]
    return unless session.is_a?(ActionDispatch::Session)
    return if session.respond_to?(:_rh_mutated?) && !session._rh_mutated?
    out = ActionDispatch::CookieStore.payload(session)
    initial_in = (session.respond_to?(:_rh_initial_payload) && session._rh_initial_payload) || env["roundhouse.session.in"].to_s
    return if out == initial_in || env["rack.session.options"].to_h[:skip] == true
    name = Rails.application.session_cookie_key
    https = Main.cookie_https?(env)
    line = if session.to_hash.empty?
      "#{name}=; Path=/; Max-Age=0"
    else
      "#{name}=#{CgiIo.url_encode(ActionDispatch::CookieStore.cookie_value(session, name))}; Path=/; HttpOnly; SameSite=Lax#{"; Secure" if https}"
    end
    key = Main.set_cookie_key(headers)
    existing = headers[key]
    lines = existing.is_a?(Array) ? existing : existing.to_s.split("\n")
    headers[key] = lines + [line]
  end

  def self.run_app(env)
    Main.rack_response(env, dispatch_core(env, env["rack.input"] || StringIO.new("")))
  end

  # The response's Set-Cookie header name: the first one in any case (a
  # Rack 2 middleware writes `Set-Cookie`), else Rack 3's. Each name is
  # compared where it is, not through a lowered copy; only a non-ASCII name
  # takes the copy, the one way another name could lower to the same text.
  def self.set_cookie_key(headers)
    headers.each_key do |k|
      name = k.to_s
      return k if name.casecmp("set-cookie") == 0 || (!name.ascii_only? && name.downcase == "set-cookie")
    end
    "set-cookie"
  end

  # Whether a cookie this response writes is Secure by the request's scheme:
  # HTTPS, a proxy's first X-Forwarded-Proto, or Rack's own scheme. A request with no proxy
  # header is not split and lowered to learn it is not https.
  def self.cookie_https?(env)
    return true if env["HTTPS"].to_s == "on"
    proto = env["HTTP_X_FORWARDED_PROTO"].to_s
    return proto.split(",").first.to_s.strip.downcase == "https" unless proto.empty?
    # A server that takes TLS itself (Puma's `ssl://`) names no proxy.
    env["rack.url_scheme"].to_s == "https"
  end

  # `Controller.action(name).call(env)`: the action of that controller over the request the env holds, as a Rack
  # response; one the controller was handed (Metal's `response=`, Devise's recall) is its answer.
  def self.run_endpoint(controller, action, env)
    answer = dispatch_core(env, env["rack.input"] || StringIO.new(""), [controller, action])
    held = controller.rack_response
    held.nil? ? Main.rack_response(env, answer) : held
  end

  def self.rack_response(env, answer)
    status, body, content_type, location, set_cookies, extra_headers, cookie_lines = answer
    headers = {}
    headers["content-type"] = content_type unless content_type.empty?
    headers["location"] = location unless location.nil?
    # A nil value is a header the app unset (`X-Rev` outside a deploy
    # with GIT_REVISION) — Rack 3 refuses a nil, so it is not written.
    extra_headers.each { |k, v| headers[ActionController.rack_header_name(k)] = v unless v.nil? }
    cookies = cookie_lines
    # The session cookie, HttpOnly as Rails' store writes it.
    set_cookies.each do |name, val|
      cookies << if val.nil?
        "#{name}=; Path=/; Max-Age=0"
      else
        "#{name}=#{CgiIo.url_encode(val.to_s)}; Path=/; HttpOnly; SameSite=Lax#{"; Secure" if Main.cookie_https?(env)}"
      end
    end
    headers["set-cookie"] = cookies unless cookies.empty?
    [status, headers, [body]]
  end

  # Maps the routes-table controller symbol to a literal `.new`
  # constructor call. Spinel's hash specializations don't accept class
  # references as values, so the route table stores symbols and this
  # case turns the symbol back into an instance via direct
  # constructor calls (statically resolvable; no `.send`).
  def self.instantiate_controller(sym)
    case sym
    when :articles then ArticlesController.new
    when :comments then CommentsController.new
    else ActiveStorage::Routes.instantiate_controller(sym)
    end
  end

  # Rails' `request.path_parameters`: the route's captures, with the
  # controller and action the request was dispatched to. The
  # controller's own `path_parameters` and params keep the captures alone.
  def self.route_parameters(controller, matched)
    out = {}
    matched.path_params.each { |k, v| out[k] = v }
    # The dispatched controller and action win over a capture of the same
    # name: Rails dispatches by these two, so they name what ran.
    out["controller"] = controller.controller_path
    out["action"] = matched.action.to_s
    out
  end

  # First-time setup. Idempotent: skips when already configured (so
  # tests that load main.rb don't conflict with their own test_helper
  # setup).
  #
  # When `BLOG_DB` env var names a path, configure SqliteAdapter
  # against that file. Otherwise default to the Rails-traditional
  # `storage/development.sqlite3` — persisted across requests and
  # consistent with every other target's default. The archive ships
  # `storage/.keep`, so the directory exists for first-run open.
  # Tests configure `:memory:` explicitly through their own setup, so
  # this server default never reaches them (the `adapter.nil?` guard
  # also short-circuits when a test already configured the adapter).
  def self.default_db_path
    db_path = ENV["BLOG_DB"]
    return db_path if !db_path.nil? && !db_path.empty?
    # config/database.yml for RAILS_ENV, as Rails picks it (boot.rb's
    # AppDatabase, generated from the file at transpile time).
    env = ENV["RAILS_ENV"].to_s
    configured = AppDatabase.path_for(env.empty? ? "development" : env)
    configured.nil? ? "storage/development.sqlite3" : configured
  end

  # Open the database without touching its schema (the db:migrate and
  # db:prepare rake tasks decide what to do with it).
  def self.connect_default_adapter!
    return unless ActiveRecord.adapter.nil?
    path = Main.default_db_path
    # SqliteAdapter.configure delegates to Db.configure (single shared
    # connection); both the legacy AR-adapter dispatch path and the
    # Level-3 lowerer-emitted `_adapter_*` path read through one handle.
    SqliteAdapter.configure(path)
    ActiveRecord.adapter = SqliteAdapter
  end

  # Open the database for serving: a database that was never set up gets
  # the schema and the versions it includes recorded (as db:prepare
  # loads it); a set-up one is left alone, as Rails' server does not migrate, and its
  # pending migrations are named on stderr.
  def self.configure_default_adapter!
    return unless ActiveRecord.adapter.nil?
    Main.connect_default_adapter!
    pending = ActiveRecord::Migrator.boot(Schema.statements, Migrations.schema_versions, Migrations.all, Rails.env.to_s)
    unless pending.empty?
      $stderr.puts "#{pending.length} pending migration(s): #{pending.join(", ")}; `rake db:migrate` applies them"
    end
  end
end

# Auto-run only when invoked as a script (`ruby main.rb`). When loaded
# via `require_relative "main"` from tests, the dispatch isn't
# triggered — tests call Main.run themselves with constructed I/O.
#
# The env hash is built explicitly from the CGI variables we read,
# rather than `ENV.to_h` — Spinel supports `ENV[]` indexing reliably
# but `.to_h` is on the verify list.
if __FILE__ == $PROGRAM_NAME
  Main.configure_default_adapter!
  env = {
    "REQUEST_METHOD" => ENV["REQUEST_METHOD"],
    "PATH_INFO"      => ENV["PATH_INFO"],
    "QUERY_STRING"   => ENV["QUERY_STRING"],
    "CONTENT_LENGTH" => ENV["CONTENT_LENGTH"],
    "CONTENT_TYPE"   => ENV["CONTENT_TYPE"],
    "HTTP_COOKIE"    => ENV["HTTP_COOKIE"],
    # Response-format negotiation reads this — a Turbo-driven form POST
    # asks for `text/vnd.turbo-stream.html`. The Rack path forwards the
    # whole env; this one-shot CGI path builds an allowlist, so a header
    # dispatch depends on has to be named here.
    "HTTP_ACCEPT"    => ENV["HTTP_ACCEPT"],
    "HTTP_ACCEPT_ENCODING" => ENV["HTTP_ACCEPT_ENCODING"],
    "HTTP_IF_NONE_MATCH" => ENV["HTTP_IF_NONE_MATCH"],
    "HTTP_IF_MODIFIED_SINCE" => ENV["HTTP_IF_MODIFIED_SINCE"],
    "HTTP_TURBO_FRAME" => ENV["HTTP_TURBO_FRAME"],
    # The forgery check's two headers (runtime/request_forgery_protection.rb).
    "HTTP_X_CSRF_TOKEN" => ENV["HTTP_X_CSRF_TOKEN"],
    "HTTP_ORIGIN"       => ENV["HTTP_ORIGIN"],
    "HTTP_SEC_FETCH_SITE" => ENV["HTTP_SEC_FETCH_SITE"],
    # The HTTP Token/Basic helpers' credentials (runtime/http_authentication.rb).
    "HTTP_AUTHORIZATION" => ENV["HTTP_AUTHORIZATION"],
    "HTTP_HOST"         => ENV["HTTP_HOST"],
    # What a cookie's Secure flag, and whether a `secure:` one is written, are read from.
    "HTTPS"                  => ENV["HTTPS"],
    "HTTP_X_FORWARDED_PROTO" => ENV["HTTP_X_FORWARDED_PROTO"],
  }
  Main.run(env, $stdin, $stdout)
end
