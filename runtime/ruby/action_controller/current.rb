# frozen_string_literal: true
# Per-request context reachable from module-function helpers. Rails
# helpers run in the view context, which delegates `request` to the
# controller; the emitted helpers are module functions with no such
# context, so the dispatcher parks the request/controller here (the
# ActiveSupport::CurrentAttributes pattern) and the Ruby emit path
# rewrites bare `request` reads in helper/view module bodies to
# `ActionController::Current.request`. Single-threaded dispatch —
# plain module state, reset by assignment each request.
#
# Module-ivar statics rather than `class << self` (the overlay's
# shape): explicit `def self.` accessors are the statically-resolvable
# form every ingest/AOT path handles. The controller is parked (not
# its session) because the controller's @session can be swapped
# (a test's `session=`) — a parked session reference would go stale.
module ActionController
  class Base
    attr_accessor :request

    # Keep `request.format` synchronized with the controller's `request_format`
    # whenever either `request.format = :sym` (which lowers here) or
    # `controller.request_format = :sym` runs, so Request readers such as
    # `request.format.to_sym` and consumers retaining the Request object agree.
    def request_format=(value)
      @request_format = value
      r = request
      r.format = value unless r.nil?
      value
    end

    # Seed the controller's `request_format` without rewriting the retained
    # `request.format` (used by `Main.run_endpoint`, which maps non-JSON
    # controller formats to `:html` while the request keeps its incoming format
    # such as `:xml`, `:rss`, `:js`, or `:turbo_stream`).
    def assign_request_format(value)
      @request_format = value
    end

    def request_host_for_redirect
      r = @request
      return "" if r.nil?
      # Same authority as `request.host` / `request.url`
      # (`Request#raw_host_with_port`): last `X-Forwarded-Host` from a
      # loopback or private peer, otherwise the Host header.
      r.raw_host_with_port.to_s
    end

    def request_protocol_for_url
      r = @request
      return "http://" if r.nil?
      r.protocol
    end

    def turbo_frame_request_id
      r = @request
      return nil if r.nil?
      r.headers["Turbo-Frame"]
    end

    def request_for_csrf
      @request
    end

    # The dynamic sources a controller's `content_security_policy` blocks give, by index; each such controller answers
    # its own (`ingest::controller_csp`).
    def content_security_policy_source(index)
      ""
    end

    def csrf_header_token
      req = @request
      return "" if req.nil?
      req.env.fetch("HTTP_X_CSRF_TOKEN", "").to_s
    end
  end

  module Current
    def self.request
      @request
    end

    def self.request=(value)
      @request = value
    end

    def self.controller
      @controller
    end

    def self.controller=(value)
      @controller = value
    end

    # The current request's session, or nil outside a dispatch (unit
    # tests construct view helpers without a controller; they get the
    # shared runtime's empty-token behavior).
    def self.session
      c = @controller
      return nil if c.nil?
      c.session
    end
  end
end
