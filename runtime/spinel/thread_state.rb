# frozen_string_literal: true
# Per-request state, per THREAD.
#
# Four modules in the shared runtime keep per-request state at module
# level: `ActionController::Current` (the request and controller the
# helpers read), `ActionView::ViewHelpers` (the `content_for` slots and
# the broadcast-render flag), `Broadcasts` (the log a test reads back),
# and `TypedStore` (a one-entry parse memo). `ActiveJob`'s queue is a
# plain Array written by requests and drained by a worker. All of that
# was correct under one cooperative fiber scheduler, where a request ran
# from start to finish before the next began, and every dispatch reset
# it. It is not correct under the threaded server: two requests served
# at once would share one `Current.controller`, one slot store, one log.
#
# This file REOPENS those modules for the Ruby-family lanes and moves
# the state into `Thread.current[...]` (fiber-local storage, which under
# spinel's green threads and under Puma's request threads alike means
# per request), or behind a Mutex where the state is meant to be shared.
# The shared definitions stay as they are for the strict targets, which
# transpile the shared runtime and have no threads. Required from boot.rb
# after every module it reopens; a later definition wins, on spinel as on
# CRuby.
#
# spinel types thread-local storage by key from its assignments, the way
# it types ivars, so each key below is written from exactly one shape.

module ActionController
  module Current
    def self.request
      Thread.current[:ac_current_request]
    end

    def self.request=(value)
      Thread.current[:ac_current_request] = value
    end

    def self.controller
      Thread.current[:ac_current_controller]
    end

    def self.controller=(value)
      Thread.current[:ac_current_controller] = value
      Thread.current[:ac_broadcast_view_state] = nil
    end

    # What holds an instance variable that a helper alone writes: the
    # controller whose view the helper runs in. A broadcast's view is its
    # own, so it has an object of its own, and so has a mail that is built
    # with no request behind it, in a job (`ActionMailer::Base#__processing`
    # clears it for the next one).
    def self.view_state
      Thread.current[:ac_broadcast_view_state] || Thread.current[:ac_current_controller] || (Thread.current[:ac_mail_view_state] ||= Object.new)
    end

    def self.session
      c = Thread.current[:ac_current_controller]
      return nil if c.nil?
      c.session
    end
  end
end

module ActionView
  module ViewHelpers
    # The request's slot store, created on first touch.
    def self.__slots
      s = Thread.current[:view_slots]
      if s.nil?
        s = {}
        Thread.current[:view_slots] = s
      end
      s
    end

    def self.reset_slots!
      Thread.current[:view_slots] = {}
      Thread.current[:view_broadcast_rendering] = false
    end

    def self.content_for_set(slot, value)
      return nil if value.nil?
      prior = get_slot(slot)
      __slots[slot] = prior + value.to_s
      nil
    end

    def self.content_for_get(slot)
      __slots.fetch(slot, nil)
    end

    def self.get_slot(slot)
      __slots[slot] || ""
    end

    def self.get_yield
      __slots[:__body__] || ""
    end

    def self.set_yield(content)
      __slots[:__body__] = content
      nil
    end

    def self.csrf_token_hidden_input
      return "" if Thread.current[:view_broadcast_rendering] == true
      return "" if ActionController.forgery_switched_off
      return "" if token_fields_omitted?
      %(<input type="hidden" name="authenticity_token" value="#{form_authenticity_token}"#{hidden_autocomplete_attr} />)
    end

    def self.csrf_token_hidden_input_for(action, method)
      return "" if Thread.current[:view_broadcast_rendering] == true
      return "" if ActionController.forgery_switched_off
      return "" if token_fields_omitted?
      %(<input type="hidden" name="authenticity_token" value="#{form_authenticity_token_for(action, method)}"#{hidden_autocomplete_attr} />)
    end

    def self.csrf_token_hidden_input_with(token)
      return "" if Thread.current[:view_broadcast_rendering] == true
      return "" if ActionController.forgery_switched_off
      return "" if token_fields_omitted?
      return "" if token.nil? || token.is_a?(FalseClass)
      return csrf_token_hidden_input if token.is_a?(TrueClass)
      %(<input type="hidden" name="authenticity_token" value="#{attr_escape(token.to_s)}"#{hidden_autocomplete_attr} />)
    end

    def self.csrf_token_hidden_input_option(token, action, method)
      return "" if Thread.current[:view_broadcast_rendering] == true
      return "" if ActionController.forgery_switched_off
      return "" if token_fields_omitted?
      return "" if token.is_a?(FalseClass)
      return csrf_token_hidden_input_for(action, method) if token.nil? || token.is_a?(TrueClass)
      %(<input type="hidden" name="authenticity_token" value="#{attr_escape(token.to_s)}"#{hidden_autocomplete_attr} />)
    end

    def self.token_fields_omitted?
      Rails.application.token_fields_omitted
    end

    # A broadcast renders as Rails' `ApplicationController.renderer`
    # does: through a controller of its own, not the request that
    # triggered it, so `controller.perform_caching` and the fragment
    # store answer for a render with no request snapshot behind it —
    # the detached controller, which caches nothing
    # (runtime/action_controller_fragment_caching.rb). The request's
    # controller is put back when the render is done. Like the flag, a
    # raise inside the render leaves the swap for the rest of that one
    # request only; the next dispatch assigns its own controller.
    def self.begin_broadcast_render
      Thread.current[:view_broadcast_rendering] = true
      Thread.current[:view_broadcast_request_controller] = ActionController::Current.controller
      ActionController::Current.controller = ActionView::ViewHelpers.broadcast_controller
      Thread.current[:ac_broadcast_view_state] = Object.new
      ""
    end

    def self.broadcast_render(_armed, html)
      Thread.current[:view_broadcast_rendering] = false
      ActionController::Current.controller = Thread.current[:view_broadcast_request_controller]
      html
    end
  end
end

module Broadcasts
  # The request's broadcast log, created on first touch.
  def self.__log
    l = Thread.current[:broadcast_log]
    if l.nil?
      l = []
      Thread.current[:broadcast_log] = l
    end
    l
  end

  def self.reset_log!
    Thread.current[:broadcast_log] = []
    nil
  end

  # A COPY LOOP, NOT `__log.dup`, and the difference is a type rather
  # than a behaviour: both answer the same entries.
  #
  # `Thread.current[:broadcast_log]` is untyped, so `__log` answers a
  # BOXED VALUE and `.dup` on a boxed receiver answers another one. A
  # boxed value is not an array: the caller in test/test_helper.rb
  # declares `capture_turbo_stream_broadcasts` returns
  # `Array[Hash[Symbol, untyped]]`, spinel gives that call an
  # `sp_PolyArray *` slot, and the boxed `sp_RbVal` coming back could
  # not be assigned to it —
  #
  #     test_helper.rb: error: assigning to 'sp_PolyArray *'
  #                            from incompatible type 'sp_RbVal'
  #
  # which took SIX controller test files off the compiled lane at 42
  # tests, the largest single wall on it. Building a fresh array here
  # gives the value a concrete array type at the one seam where the log
  # leaves the thread-local, so every reader gets it.
  #
  # The entries stay boxed, which is right — a log row really is a
  # Symbol-keyed bag of mixed values, and only the CONTAINER needed a
  # type.
  def self.log
    out = []
    __log.each { |e| out << e }
    out
  end

  # One entry onto this request's log. `ActionCable::Server#pubsub`
  # writes here too, so a reader of `log` sees what a test's channel
  # published beside what a model broadcast.
  def self.log_append(entry)
    __log << entry
    nil
  end

  def self.record(action:, stream:, target:, html:, attributes: "")
    entry = { action: action, stream: stream, target: target, html: html, attributes: attributes }
    log_append(entry)
    fragment = render_fragment(action: action, target: target, html: html, attributes: attributes)
    TRANSPORTS[0].broadcast(stream, fragment)
    nil
  end
end

module ActiveJob
  # The performed log, per thread. Every job class's `perform_later`
  # records its name here BEFORE enqueueing -- on the request thread --
  # and only the test helpers read it, as a length delta across their
  # own block, on that same thread. The shared `PERFORMED` Array was the
  # one global string array the emit pushes onto at request time with no
  # lock: two workers' pushes tore it, and the next stop-the-world mark
  # walked the torn buffer (SIGSEGV in sp_StrArray_scan under
  # sp_gc_mark_drain, 2026-09-02). A per-thread log also stops the
  # server growing that Array for as long as it lives.
  def self.__performed
    l = Thread.current[:jobs_performed]
    if l.nil?
      l = []
      Thread.current[:jobs_performed] = l
    end
    l
  end

  def self.record_performed(job_name)
    __performed << job_name
    nil
  end

  def self.performed
    __performed.dup
  end

  # Requests enqueue from their own threads and one worker drains: the
  # Array is shared on purpose, so it is written under a lock. `drain`
  # takes one job out under the lock and runs it outside, so a slow job
  # never holds the queue against the requests still enqueueing.
  QUEUE_LOCK = Mutex.new

  def self.enqueue_on(queue, work)
    QUEUE_LOCK.synchronize do
      PENDING_QUEUES << queue
      PENDING << work
    end
    nil
  end

  def self.clear_queue(queue)
    removed = 0
    QUEUE_LOCK.synchronize do
      n = PENDING.length
      i = 0
      while i < n
        work = PENDING.shift
        name = PENDING_QUEUES.shift
        if name == queue
          removed += 1
        elsif !work.nil?
          PENDING << work
          PENDING_QUEUES << name.to_s
        end
        i += 1
      end
      # A job scheduled for later on the queue is cleared too: Rails'
      # `SolidQueue::Queue#clear` discards its scheduled executions.
      i = 0
      while i < SCHEDULED.length
        if SCHEDULED_QUEUES[i] == queue
          SCHEDULED.delete_at(i)
          SCHEDULED_AT.delete_at(i)
          SCHEDULED_QUEUES.delete_at(i)
          removed += 1
        else
          i += 1
        end
      end
    end
    removed
  end

  def self.pending_count
    n = 0
    QUEUE_LOCK.synchronize do
      n = PENDING.length
    end
    n
  end

  # `ActiveSupport.now`: the clock the harness's `travel_to` moves.
  def self.clock
    ActiveSupport.now.to_f
  end

  # The scheduled list under the same lock: a request schedules while the
  # drain releases. A due entry is taken out under the lock and released
  # outside it, since the release enqueues and takes the lock itself.
  def self.schedule(at, queue, release)
    QUEUE_LOCK.synchronize do
      SCHEDULED_AT << at
      SCHEDULED_QUEUES << queue
      SCHEDULED << release
    end
    nil
  end

  def self.promote_due
    moved = 0
    while true
      release = nil
      now = clock
      QUEUE_LOCK.synchronize do
        i = 0
        while release.nil? && i < SCHEDULED.length
          if SCHEDULED_AT[i] <= now
            release = SCHEDULED[i]
            SCHEDULED.delete_at(i)
            SCHEDULED_AT.delete_at(i)
            SCHEDULED_QUEUES.delete_at(i)
          else
            i += 1
          end
        end
      end
      break if release.nil?
      # Reported and dropped, as `drain` reports a job that raises, so
      # the server's job loop goes on promoting.
      begin
        release.call
        moved += 1
      rescue StandardError => e
        warn "[job] a scheduled job could not be enqueued: " + e.message
      end
    end
    moved
  end

  def self.next_due_in
    soonest = -1.0
    QUEUE_LOCK.synchronize do
      i = 0
      while i < SCHEDULED_AT.length
        at = SCHEDULED_AT[i]
        soonest = at if soonest < 0.0 || at < soonest
        i += 1
      end
    end
    return -1.0 if soonest < 0.0
    wait = soonest - clock
    wait > 0.0 ? wait : 0.0
  end

  def self.drain
    ran = 0
    while true
      work = nil
      QUEUE_LOCK.synchronize do
        if PENDING.length > 0
          work = PENDING.shift
          PENDING_QUEUES.shift
        end
      end
      break if work.nil?
      # A job gets its own broadcast log, as `dispatch` gives a request.
      # The drain thread is never a request, so nothing else clears its
      # log: every message a job broadcast stayed on it, rendered HTML
      # and all (~9 KB a campfire POST, 3 GB over a bench's POST cells).
      Broadcasts.reset_log!
      begin
        work.call
        ran = ran + 1
      rescue StandardError => e
        warn "[job] a queued job raised: " + e.message
      end
    end
    ran
  end
end

module TypedStore
  # The one-entry parse memo, per thread: the same row's ~24 attribute
  # reads still parse once, and two requests parsing different rows no
  # longer evict each other -- or hand each other the wrong hash. The
  # parse itself is typed_store.rb's (YAML), and so are `write` and
  # `settle`, which read through this one.
  def self.parse(serialized)
    s = serialized.to_s
    cached_key = Thread.current[:typed_store_key]
    cached = Thread.current[:typed_store_val]
    return cached if !cached_key.nil? && s == cached_key && !cached.nil?
    h = s.empty? ? {} : load_yaml(s)
    h = {} unless h.is_a?(Hash)
    Thread.current[:typed_store_key] = s
    Thread.current[:typed_store_val] = h
    h
  end
end
