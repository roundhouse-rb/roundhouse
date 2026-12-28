# frozen_string_literal: true
# ActionController::ParameterMissing — raised by `Params.require_key`
# when a required parameter is absent or blank, and RESCUED by app code
# as a normal path (a controller turns it into a 400 rather than letting
# a nil surface somewhere later). campfire's
# `unfurl_links_controller_test` asserts the raise by class, so the class
# has to be real rather than a message string.
#
# Ruby-family home (off the strict-target tables), same reasoning as
# `ActionView::MissingTemplate` beside it: exception classes as control
# flow ride the BeginRescue lowering, which the ruby-family targets and
# spinel AOT share.
module ActionController
  class ParameterMissing < StandardError
    def initialize(param)
      @param = param
      super("param is missing or the value is empty or invalid: #{param}")
    end

    def param
      @param
    end
  end

  # Raised by Rails 8 `params.expect!`: inherits `ParameterMissing` so an
  # app's `rescue_from ActionController::ParameterMissing` handles it, while
  # default dispatch excludes it from the 400 Bad Request mapping.
  class ExpectedParameterMissing < ParameterMissing
  end

  # Named by `rescue_from` clauses (lobsters answers both with a 400 or a
  # 404). No runtime path raises either yet: strong-params filtering
  # does not reject unpermitted keys, and a format an action does not
  # answer is resolved by the lowering. They exist because a rescue
  # clause evaluates its class list whenever an exception passes
  # through it — an undefined name there turns every other error the
  # action raises into a NameError that hides the real one.
  class UnpermittedParameters < StandardError
  end

  # Raised where the app turns params no `permit` answered into a Hash (`params[:post].to_h`), as Rails does.
  class UnfilteredParameters < ArgumentError
    def initialize
      super("unable to convert unpermitted parameters to hash")
    end

    # Not an empty Hash, which may be the app's own (`params[:post] || {}`), nor an Array, whose `to_h` is Ruby's.
    def self.refuse(value)
      if value.is_a?(Hash) && !value.empty? && !Rails.application.action_controller_permit_all_parameters
        raise UnfilteredParameters.new
      end
      value
    end
  end

  # Raised by app code to answer 400; the dispatchers rescue it beside `ParameterMissing`, as Rails' rescue_responses do.
  class BadRequest < StandardError
    def initialize(msg = "ActionController::BadRequest")
      super(msg)
    end
  end

  # Raised by app code to answer 422; the dispatchers map it the way Rails' rescue_responses do.
  class InvalidAuthenticityToken < StandardError
    def initialize(msg = "ActionController::InvalidAuthenticityToken")
      super(msg)
    end
  end

  # Rails' `verify_same_origin_request` raises it for a GET's cross-origin JavaScript response; rescue_responses answer 422.
  class InvalidCrossOriginRequest < StandardError
    def initialize(msg = "Security warning: an embedded <script> tag on another site requested protected JavaScript. If you know what you're doing, go ahead and disable forgery protection on this action to permit cross-origin JavaScript embedding.")
      super(msg)
    end
  end

  class UnknownFormat < StandardError
  end

  # responders' `ActionController::Responder` raises it for a format no renderer answers.
  class MissingRenderer < LoadError
    def initialize(format)
      super("No renderer defined for format: #{format}")
    end
  end

  # The renderers Rails registers itself (`add :json`, `add :js`, `add :xml`); a gem's `Renderers.add`
  # (turbo-rails' `:turbo_stream`) is not modeled.
  module Renderers
    RENDERERS = Set.new([:json, :js, :xml])
  end

  # Raised by app code to answer 404 for a path that a route matches
  # but the app rejects (for example, a page number out of bounds).
  # Rails maps it to 404 in `ActionDispatch::ExceptionWrapper`, and the
  # ruby-family and spinel dispatchers rescue it beside
  # `ActiveRecord::RecordNotFound`. The constructor has the signature
  # of the Rails constructor: the message is required, and `failures`
  # is optional. Rails fills `failures` from its router. App code
  # passes an empty Array, so the RBS declares `Array[String]`.
  class RoutingError < StandardError
    def initialize(message, failures = [])
      @failures = failures
      super(message)
    end

    def failures
      @failures
    end
  end

  # Raised by a generated path helper when a required segment is nil or
  # empty, where Rails' router raises it (roundhouse#1475). The message is
  # Rails': every key the route has, sorted, a given value as its
  # `to_param`, then the missing keys. The helper passes each value as a
  # String, or nil.
  class UrlGenerationError < StandardError
    def self.missing_segments(controller, action, names, values)
      pairs = [["action", action.inspect], ["controller", controller.inspect]]
      missing = []
      names.each_with_index do |name, i|
        value = values[i]
        missing << ":#{name}" if value.to_s.empty?
        pairs << [name, value.nil? ? "nil" : value.inspect]
      end
      shown = pairs.sort_by { |pair| pair[0] }.map { |pair| "#{pair[0]}: #{pair[1]}" }.join(", ")
      error = new("No route matches {#{shown}}, missing required keys: [#{missing.sort.join(", ")}]")
      error
    end

    # Not nil for an option the call omitted: an entry left "" keeps the arrays Strings alone.
    def self.unmatched_constraints(controller, action, names, entries, unmatched)
      pairs = [["action", "action: #{action.inspect}"], ["controller", "controller: #{controller.inspect}"]]
      names.each_with_index do |name, i|
        entry = entries[i].to_s
        pairs << [name, entry] unless entry.empty?
      end
      shown = pairs.sort_by { |pair| pair[0] }.map { |pair| pair[1] }.join(", ")
      failed = unmatched.reject { |key| key.empty? }.sort.join(", ")
      error = new("No route matches {#{shown}}, possible unmatched constraints: [#{failed}]")
      error
    end
  end
end

# Raised by the emitted `process_action` when a route names an action
# the controller does not define (no method here or on an ancestor, and
# no template). Rails raises it from `AbstractController::Base#process`
# before the callback chain and outside `rescue_from`, and
# `ActionDispatch::ExceptionWrapper` maps it to 404; the ruby-family and
# spinel dispatchers rescue it beside `ActionController::RoutingError`.
module AbstractController
  class ActionNotFound < StandardError
  end
end
