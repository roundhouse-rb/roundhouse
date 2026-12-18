# frozen_string_literal: true
# ActiveJob under the transpiled runtime: the adapter is `:inline` —
# there is no queue daemon in-process, so the class-side entries
# (`perform_later`, `set(...).perform_later`) are synthesized by
# `lower::job_class_side` to run `new.perform(...)` synchronously.
# Under test it is `:test` instead, which enqueues without running;
# see `ENQUEUE_ONLY` below for why that difference is load-bearing.
# This base class exists so `class ApplicationJob < ActiveJob::Base`
# resolves and the class-body DSL is inert.

module ActiveJob
  # Jobs that have RUN, by class name, in call order.
  #
  # The adapter is inline, so there is no queue to inspect — which is
  # also true of Rails' own `:inline` adapter, and why Rails' test
  # helpers require the `:test` one. This log is the equivalent seam:
  # `perform_later` appends here before dispatching, so
  # "jobs enqueued during this block" and "jobs run during this block"
  # are the same set. The divergence is a job enqueued and never run,
  # which inline semantics cannot produce.
  #
  # Same shape as `Broadcasts::LOG` and for the same reasons — a
  # module-level constant Array rather than a class ivar, because that
  # is the form every target carries. Entries are class NAMES, not
  # classes: a class is not a first-class value on the strict targets,
  # and the test call sites that name one are rewritten to the string
  # at compile time (`lower::job_test_only`).
  PERFORMED = []

  def self.record_performed(job_name)
    PERFORMED << job_name
    nil
  end

  # No reset: every helper reads a LENGTH DELTA across its block, the
  # same way `capture_turbo_stream_broadcasts` reads `Broadcasts::LOG`,
  # so the log growing across a file's tests is not a problem — and a
  # clear would hide what an earlier block in the same test did.
  def self.performed
    PERFORMED.dup
  end

  # ---- The `:test` adapter -------------------------------------------
  #
  # Rails' test environment does NOT use the inline adapter: it uses
  # `:test`, which ENQUEUES and does not run. That distinction is
  # load-bearing, not cosmetic. campfire's `Message` has
  # `after_create_commit -> { room.receive(self) }`, whose tail is
  # `Room::PushMessageJob.perform_later` — under inline dispatch EVERY
  # message a fixture loads would run `Room::MessagePusher`, and the
  # whole suite dies in its unresolvable nested join. Rails' own suite
  # never reaches that code because its adapter enqueues.
  #
  # A SUSPENSION STACK, not a boolean: `perform_enqueued_jobs { … }`
  # nests, and a depth counter is what makes an inner block restore the
  # outer state rather than clobber it. Spelled as a module-level
  # constant Array read through `length` — the same form `PERFORMED`
  # and `Broadcasts::LOG` take, and for the same reason: an Array
  # constant is the only mutable module state every target carries (a
  # `[0] =` index assignment is a shape several emitters do not).
  #
  # Empty is the default, so nothing changes for an app: `main.rb`
  # never touches this and its jobs still run at the call site. The
  # emitted test harness pushes once at boot.
  ENQUEUE_ONLY = []

  # Named without a `?`: predicate mangling for a MODULE function is
  # not uniform across targets (rust2 makes `<name>_pred`, the TS
  # Module mode emits a bare `?` and fails to parse). The same reason
  # `Params.provided` carries the name it does.
  def self.enqueue_only
    ENQUEUE_ONLY.length > 0
  end

  # Switch to the `:test` adapter — `perform_later` records and returns
  # without dispatching.
  def self.enqueue_without_running
    ENQUEUE_ONLY << "1"
    nil
  end

  # Back to inline dispatch. `perform_enqueued_jobs { … }` brackets its
  # block with this and `enqueue_without_running`, which is the honest
  # reading of Rails' "drain the queue now": we hold no arguments to
  # replay, so the jobs the block enqueues run as it enqueues them.
  def self.run_enqueued
    ENQUEUE_ONLY.pop
    nil
  end

  # ---- A real queue -------------------------------------------------
  #
  # `perform_later` PUTS THE WORK DOWN AND RETURNS, which is what Rails
  # means by it. Everything above this describes the two postures that
  # came before: run at the call site, or skip. Neither is what Rails
  # does, and the difference showed up the moment a real app was driven
  # rather than tested — campfire's `Message` has `after_create_commit
  # -> { room.receive(self) }` whose tail is a `perform_later`, so
  # posting a message ran web-push delivery INSIDE the POST. On the
  # spinel binary, where an unhandled error ends the process rather
  # than the request, that is a 500 at best.
  #
  # A ZERO-ARGUMENT PROC IS THE ENTRY, and that is what makes this
  # expressible on a strict target at all. A queue of jobs is
  # heterogeneous by nature — `Room::PushMessageJob` takes (room,
  # message), another takes an Integer — and there is nowhere to put
  # that on a target with one element type per container. A Proc
  # closing over its own arguments erases the difference: every entry
  # is `() -> nil`, whatever it closed over. Probed on spinel before
  # this was written, with two job classes of different arities and
  # argument types, and the output is byte-identical to CRuby's.
  #
  # ONE QUEUE, NOT ONE PER QUEUE NAME. A payload records its job's
  # `queue_as` name, as Rails' does, but a single in-process drain has
  # no scheduling decision to make: there is no worker pool to allocate
  # and no priority to honour, so every entry runs in arrival order.
  PENDING = []

  # Not a field of the entry: an entry stays a bare `() -> nil` so every target can hold it.
  PENDING_QUEUES = []

  # Whether a drain exists to pick the work up. Empty means no — and
  # then `perform_later` runs inline, exactly as before, because a job
  # put on a queue nobody drains is a job silently dropped, which is
  # the failure mode this whole file is trying not to have.
  #
  # `main.rb` opts in by spawning the drain; the emitted test harness
  # does not, so the suite keeps the inline semantics its assertions
  # were written against.
  DRAINED = []

  def self.drain_registered
    DRAINED.length > 0
  end

  def self.register_drain
    DRAINED << "1"
    nil
  end

  # THE PROC ARRIVES AS AN ARGUMENT, NOT A BLOCK, and the reason is the
  # runtime's own invariant rather than taste: RBS has no way to name a
  # block parameter, so `&work` cannot be given a type and
  # `tests/runtime_src_integration.rs` fails the file for an untyped
  # sub-expression.
  #
  # It is declared `untyped` rather than `^() -> nil` only because the
  # RBS reader does not support ProcType yet ("unsupported RBS type
  # node: ProcType"). The precise spelling is the one this wants, and a
  # Proc is opaque to the analyzer either way -- `work.call` answers
  # gradually under both.
  def self.enqueue(work)
    enqueue_on("default", work)
  end

  def self.enqueue_on(queue, work)
    PENDING_QUEUES << queue
    PENDING << work
    nil
  end

  # ---- Scheduled jobs ------------------------------------------------
  #
  # `set(wait:/wait_until:).perform_later` puts the job down for later,
  # which is what Rails' queue adapters do with `enqueue_at`. An entry
  # that is due goes on the queue at once; one that is not waits here
  # until a drain's pass finds it due (`promote_due`), then goes on the
  # queue it would have gone on.
  #
  # THE ENTRY IS A RELEASE, a zero-argument Proc that does the enqueue
  # itself, so a closure job and a payload job wait the same way and are
  # released onto whichever queue their own path writes (the in-process
  # list, or solid_queue's tables under its SQL runner). Like the queue,
  # it lives in process: a scheduled job does not survive a restart (the
  # ledgered limit, docs/pipeline/runtime.md).
  SCHEDULED = []
  SCHEDULED_AT = []
  # The queue each waits for, so clearing a queue clears its later jobs.
  SCHEDULED_QUEUES = []

  # The clock a scheduled job is due by, in epoch seconds. The
  # Ruby-family lanes read `ActiveSupport.now` instead (thread_state.rb),
  # the one clock the test harness's `travel_to` moves.
  def self.clock
    Time.now.to_f
  end

  def self.enqueue_at_on(at, queue, work)
    if at > clock
      schedule(at, queue, -> { enqueue_on(queue, work)
      nil })
    else
      enqueue_on(queue, work)
    end
    nil
  end

  def self.schedule(at, queue, release)
    SCHEDULED_AT << at
    SCHEDULED_QUEUES << queue
    SCHEDULED << release
    nil
  end

  # A recurring task (config/recurring.yml, synthesized into
  # `Rails::Application#start_recurring_tasks`): `work` enqueues its job
  # at each multiple of `every` seconds past `offset` from the epoch, as
  # Solid Queue's cron line fires, the first one after now. It waits
  # with the scheduled jobs, on no queue, so no queue's `clear` drops it.
  #
  # Each firing schedules the next before it enqueues, so a job that
  # raises (run inline, say) doesn't end the task; and from the later of
  # its own time and the clock, so a drain that comes late fires once
  # and skips the times it missed, as Solid Queue's scheduler does.
  def self.recur(every, offset, work)
    recur_after(clock, every, offset, work)
  end

  def self.recur_after(now, every, offset, work)
    at = ((now - offset) / every).floor * every + every + offset
    schedule(at, "", -> { fired = ActiveJob.clock
    fired = at if at > fired
    ActiveJob.recur_after(fired, every, offset, work)
    work.call
    nil })
    nil
  end

  # Release every scheduled job that is due, earliest-written first, and
  # answer how many.
  def self.promote_due
    moved = 0
    i = due_index
    while i >= 0
      release = SCHEDULED.delete_at(i)
      SCHEDULED_AT.delete_at(i)
      SCHEDULED_QUEUES.delete_at(i)
      # A release that raises (a payload's row write, say) is reported
      # and dropped, as `drain` reports a job that raises: the loop that
      # promotes goes on to the next.
      begin
        release.call
        moved = moved + 1
      rescue StandardError => e
        warn "[job] a scheduled job could not be enqueued: " + e.message
      end
      i = due_index
    end
    moved
  end

  # Where the first scheduled job that is due sits, or -1.
  def self.due_index
    now = clock
    found = -1
    SCHEDULED_AT.each_with_index do |at, i|
      found = i if found < 0 && at.to_f <= now
    end
    found
  end

  # Seconds until the next scheduled job is due (0.0 when one is), or
  # -1.0 when none waits: how long a drain that sleeps may sleep.
  def self.next_due_in
    soonest = -1.0
    SCHEDULED_AT.each do |at|
      due = at.to_f
      soonest = due if soonest < 0.0 || due < soonest
    end
    return -1.0 if soonest < 0.0
    wait = soonest - clock
    wait > 0.0 ? wait : 0.0
  end

  # ---- Serialized payloads --------------------------------------------
  #
  # An ActiveJob-format JSON payload (the `job.serialize` hash Rails
  # hands to Sidekiq), built by `ActiveJob::Payload.build` on the
  # Ruby-family lanes. A job whose arguments all serialize goes this
  # way, and the drain looks its records up again when it runs, as
  # Rails does. Every other job keeps a Proc over its live arguments.
  #
  # THE PAYLOAD RIDES THE SAME QUEUE, wrapped in a Proc. A strict target
  # has one element type per Array, so `PENDING` cannot hold a String
  # beside its Procs; a Proc that closes over the JSON and runs it
  # through `perform_payload` is the same `() -> nil` as every other
  # entry, so the one FIFO and its locking stay as they are. What the
  # Proc closes over is the serialized text, not the job's objects.
  def self.enqueue_payload(json)
    enqueue_payload_on("default", json)
  end

  def self.enqueue_payload_on(queue, json)
    enqueue_on(queue, -> { perform_payload(json)
    nil })
  end

  # A payload for later: released through `enqueue_payload_on`, so an
  # adapter that redefines that one (solid_queue's SQL runner) takes it
  # when it is due.
  def self.enqueue_payload_at_on(at, queue, json)
    if at > clock
      schedule(at, queue, -> { enqueue_payload_on(queue, json)
      nil })
    else
      enqueue_payload_on(queue, json)
    end
    nil
  end

  # A payload whose job asks to be enqueued after commit. This default
  # holds nothing; the Ruby-family job registry redefines it to hold the
  # payload while `Model.transaction` is open.
  def self.enqueue_payload_after_commit(json)
    enqueue_payload_after_commit_on("default", json)
  end

  def self.enqueue_payload_after_commit_on(queue, json)
    enqueue_payload_on(queue, json)
  end

  def self.enqueue_payload_after_commit_at_on(at, queue, json)
    enqueue_payload_at_on(at, queue, json)
  end

  def self.queue_or(queue, own)
    queue == "" ? own : queue
  end

  def self.pending_count
    PENDING.length
  end

  # Run one payload and answer whether a job class took it. The default
  # knows no job classes: only the Ruby-family lanes build payloads, and
  # their job registry redefines this (a later definition wins, as in
  # `thread_state`). A payload reaching this one is reported, not run.
  def self.perform_payload(json)
    warn "[job] no job registry for a queued payload"
    false
  end

  # Raised when a payload names a record that is gone, as Rails' is.
  # `discard_on ActiveJob::DeserializationError` drops the job quietly.
  class DeserializationError < StandardError
  end

  # Raised by `Arguments.serialize` for an argument it cannot write.
  class SerializationError < ArgumentError
  end

  # `raise ActiveJob::EnqueueError, message` — the job was not queued.
  class EnqueueError < StandardError
  end

  # `include ActiveJob::Continuable` and `step :name { ... }`. Each step
  # runs once on this instance. The cursor is in memory: there is no
  # queue checkpoint to resume from after the process stops.
  module Continuable
    def step(name)
      @completed_steps = [] if @completed_steps.nil?
      key = name.to_s
      return nil if @completed_steps.include?(key)
      result = yield
      @completed_steps << key
      result
    end
  end

  # Run every job queued so far, FIFO, and answer how many ran.
  #
  # A RAISE IS ONE LOST JOB, NEVER A LOST DRAIN, and on the spinel lane
  # never a lost process: there is no per-request rescue under tep, so
  # an unhandled error in a job would take every other connection with
  # it. The job's own failure is reported where an operator can see it
  # — Rails logs the same event — and the queue moves on.
  #
  # A job that enqueues another is handled by the `while`: the new
  # entry is behind the current one and this pass reaches it. That is
  # Rails' behaviour for an inline drain too.
  def self.drain
    ran = 0
    while PENDING.length > 0
      work = PENDING.shift
      begin
        work.call
        ran = ran + 1
      rescue StandardError => e
        warn "[job] a queued job raised: " + e.message
      end
    end
    ran
  end

  # ---- Held by the `:test` adapter ------------------------------------
  #
  # Rails' `:test` adapter keeps what was enqueued, and a test can run it
  # afterwards with a blockless `perform_enqueued_jobs`: campfire's
  # "the unread fanout skips a member who has opened the room since"
  # (basecamp/once-campfire#296) posts, changes the member's state, and
  # only then performs the job. So `perform_later` under `enqueue_only`
  # holds its work, the same zero-argument Proc a drain would take, with
  # the job's name beside it for `only:`.
  HELD_NAMES = []
  HELD = []
  # When each held job was scheduled for, in epoch seconds; 0.0 for one
  # enqueued without `wait:`/`wait_until:`. Rails' test adapter keeps a
  # scheduled job's `at` for `assert_enqueued_with(at:)` to read.
  HELD_AT = []

  def self.hold(job_name, work)
    hold_at(job_name, 0.0, work)
  end

  def self.hold_at(job_name, at, work)
    HELD_NAMES << job_name
    HELD_AT << at
    HELD << work
    HOLD_LOG_NAMES << job_name
    HOLD_LOG_AT << at
    nil
  end

  # Every hold since the test began, in order, never shortened by a
  # job's running: `assert_enqueued_with(at:)` reads the holds its block
  # made here, where `perform_held` removing an entry cannot shift them.
  HOLD_LOG_NAMES = []
  HOLD_LOG_AT = []

  # The log starts over with each test, and only then: `clear_held`
  # (Rails' `clear_enqueued_jobs`, which a block may call) leaves it, so
  # an assertion's place in it stays put.
  def self.reset_hold_log
    HOLD_LOG_NAMES.clear
    HOLD_LOG_AT.clear
    nil
  end

  # Run the held jobs `only` names (all of them when it is empty), in
  # the order they were enqueued, and answer how many ran. Only the jobs
  # held when the call starts run: Rails' `flush_enqueued_jobs` walks a
  # snapshot (`jobs.dup`), so a job one of them enqueues stays held
  # behind it for a later call. That is what ends a job that re-enqueues
  # itself (an interrupted job-iteration job continues from its cursor
  # as a new enqueue). Jobs `only` leaves out stay held.
  def self.perform_held(only)
    ran = 0
    i = 0
    limit = HELD.length
    while i < limit && i < HELD.length
      if only.empty? || only.include?(HELD_NAMES[i])
        work = HELD[i]
        HELD.delete_at(i)
        HELD_NAMES.delete_at(i)
        HELD_AT.delete_at(i)
        limit = limit - 1
        work.call
        ran = ran + 1
      else
        i = i + 1
      end
    end
    ran
  end

  # Rails' test adapter starts every test with nothing enqueued.
  def self.clear_held
    HELD.clear
    HELD_NAMES.clear
    HELD_AT.clear
    nil
  end

  # Rails' adapter classes, for the extensions an engine mixes into them at boot (`engine_config::carry_boot_mixin`).
  module QueueAdapters
    class AsyncAdapter
      def initialize(options = nil)
        nil
      end
    end
  end

  class Base
    # `queue_as :default` — nothing to do at class load. A job queued as
    # a payload carries the name as its `queue_name`, read off the
    # literal at compile time (`lower::job_payload`); the drain still
    # runs one FIFO.
    def self.queue_as(name = nil)
      nil
    end

    def self.queue_adapter_name
      Rails.application.active_job_queue_adapter
    end

    def self.queue_adapter=(value)
      nil
    end

    def self.log_arguments=(value)
      nil
    end

    # `self.enqueue_after_transaction_commit = true` — inline jobs run
    # at the call site; transaction-commit deferral is a queue concern.
    def self.enqueue_after_transaction_commit=(value)
      nil
    end

    # `retry_on` / `discard_on` — error-handling policy for queued
    # execution. Inert here; `discard_on ActiveJob::DeserializationError`
    # on a payload job is read at compile time into the job registry's
    # discard table, so the drain drops a job whose record is gone.
    # `retry_on` has no queue to retry on yet.
    def self.retry_on(error, opts = nil)
      nil
    end

    def self.discard_on(error)
      nil
    end
  end
end
