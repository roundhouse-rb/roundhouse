# frozen_string_literal: true
# Not a Rack middleware stack: the Spinel server has none, so a gem package whose Railtie inserts a middleware registers a Hook here.
module RequestHooks
  # A snapshot of the wire request before the body drain. Keep no reference
  # to the request and return copies, even to the next hook on the same view.
  class View
    def initialize(req)
      @admission_method = req.verb.dup
      @admission_path = req.path.dup
      @admission_listener = req.listener_transport.dup
      @admission_headers = Tep.str_hash
      req.req_headers.each { |name, value| @admission_headers[name.dup] = value.dup }
      @admission_id = ActionDispatch::RequestId.make(@admission_headers.fetch("x-request-id", ""))
    end

    def request_method
      @admission_method.dup
    end

    def path
      @admission_path.dup
    end

    def listener_transport
      @admission_listener.dup
    end

    def header(name)
      @admission_headers.fetch(name.downcase, "").dup
    end

    def request_id
      @admission_id.dup
    end
  end

  class Hook
    def admit(view)
      0
    end

    def request_begin(req, res)
      false
    end

    def request_end(req, res)
      nil
    end
  end

  # Not `[]`: spinel types the Array from its first element, and an empty literal cannot hold a subclass later.
  HOOKS = [Hook.new]
  HOOKS.pop
  ADMISSION_HOOKS = [Hook.new]
  ADMISSION_HOOKS.pop

  def self.register(hook, admission: false)
    HOOKS.push(hook)
    ADMISSION_HOOKS.push(hook) if admission
    nil
  end

  def self.admit(view)
    i = 0
    while i < ADMISSION_HOOKS.length
      status = ADMISSION_HOOKS[i].admit(view)
      unless status.is_a?(Integer) && (status == 0 || (status >= 400 && status <= 599))
        raise ArgumentError, "admit must return 0 or a status from 400 to 599"
      end
      return status if status != 0
      i += 1
    end
    0
  end

  def self.request_begin(req, res)
    i = 0
    answered = false
    while i < HOOKS.length && !answered
      answered = HOOKS[i].request_begin(req, res)
      i += 1
    end
    # Not a local count handed back: request_end runs from Main.dispatch, which only knows whether the request was answered.
    Thread.current[:request_hooks_begun] = i
    answered
  end

  def self.request_end(req, res)
    begun = Thread.current[:request_hooks_begun]
    i = begun.nil? ? 0 : begun
    while i > 0
      i -= 1
      HOOKS[i].request_end(req, res)
    end
    nil
  end
end

module Tep
  def self.admission_status(req)
    return 0 if RequestHooks::ADMISSION_HOOKS.empty?
    view = RequestHooks::View.new(req)
    req.admission_view = view
    RequestHooks.admit(view)
  rescue StandardError, ScriptError => e
    Tep.log_dispatch_error(req.verb, req.path, e)
    500
  end
end
