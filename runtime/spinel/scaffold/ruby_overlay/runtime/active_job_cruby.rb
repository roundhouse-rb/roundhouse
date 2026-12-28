# frozen_string_literal: true
# CRuby serving: `perform_later` puts the work down and returns.
#
# The shared runtime has the queue (`ActiveJob.enqueue` / `drain`) but
# only uses it once something registers a drain; until then a job runs
# inline, because a job queued where nothing drains it is a job dropped.
# The spinel server registers one (`Main.job_loop`); the Puma server did
# not, so campfire's POST ran web-push delivery (`Room::PushMessageJob`)
# inside the request: 13% of it on rubix3. Rails hands that job to its
# queue adapter and answers the POST.
#
# `config.ru` calls `drain_in_background!`. Each process that then
# enqueues starts its own drain thread on first use (Puma forks workers
# after config.ru, and threads do not survive a fork), keyed by pid like
# the WAL checkpointer. The thread blocks on a Thread::Queue rather than
# polling, and takes its own Db lease per pass, as `Main.job_loop` does.
# The queue itself is thread_state's: a shared Array of Procs under a
# lock. A serialized ActiveJob payload rides it inside a Proc
# (`ActiveJob.enqueue_payload`), so it takes this same wakeup.
# Nothing is retried and nothing survives a restart: the ledgered limit
# of the in-process queue (docs/pipeline/runtime.md).
module ActiveJob
  # Seconds the drain waits after a pass that raised before it tries again.
  DRAIN_RETRY_PAUSE = 1.0
  # Solid Queue's own default for its dispatcher.
  SOLID_QUEUE_POLL = 1.0
  @drain_pid = nil
  @drain_mutex = Mutex.new
  @wake = nil
  @serving = false
  @recurring_pid = nil

  def self.drain_in_background!
    register_drain
    # Not as boot.rb loads the runner: the app's models come after it.
    SolidQueue::Job.singleton_class.prepend(SolidQueueWake) if defined?(SolidQueueRunner)
    @serving = true
    nil
  end

  # PERFORMED is the test harness's log of what ran; a server never
  # reads it, and appending a name per job would grow it for as long as
  # the process lives.
  class << self
    alias_method :record_performed_for_tests, :record_performed
    alias_method :enqueue_locked, :enqueue_on
    alias_method :schedule_locked, :schedule
    alias_method :recur_in_any_process, :recur
  end

  # Solid Queue's recurring tasks (config/recurring.yml), started by
  # config.ru. A clustered Puma or a Falcon loads config.ru in the parent
  # and forks the workers from it, each with a copy of the schedule; a
  # task's job is enqueued only in the process that started it, so it
  # runs once per firing as under Solid Queue's one scheduler.
  def self.start_recurring_tasks
    # Not left to the first enqueue: solid_queue's rows outlive the process that wrote them.
    wake_drainer if defined?(SolidQueueRunner)
    @recurring_pid = Process.pid
    Rails.application.start_recurring_tasks
  end

  # Several workers, one owner (config/puma.rb, falcon.rb): the worker
  # that takes `lock_path` starts the recurring tasks. The others keep
  # trying in the background, every RECURRING_RETRY seconds, without
  # holding up their boot, so when the owner goes (a restart that starts
  # its replacement first, a worker count turned down) a serving worker
  # takes over. `runner` runs the retry, as `start_drainer`'s does.
  RECURRING_RETRY = 5.0

  def self.claim_recurring_tasks(lock_path, &runner)
    return if own_recurring_tasks(lock_path)
    work = -> { loop { sleep(RECURRING_RETRY); break if own_recurring_tasks(lock_path) } }
    runner ? runner.call(work) : Thread.new(&work)
    nil
  end

  def self.own_recurring_tasks(lock_path)
    lock = File.open(lock_path, File::RDWR | File::CREAT, 0o600)
    unless lock.flock(File::LOCK_EX | File::LOCK_NB)
      lock.close
      return false
    end
    # Held open for as long as this process lives: closing it frees it.
    @recurring_lock = lock
    start_recurring_tasks
    true
  end

  def self.recur(every, offset, work)
    pid = @recurring_pid
    recur_in_any_process(every, offset, -> { work.call if pid.nil? || Process.pid == pid
    nil })
  end

  def self.record_performed(job_name)
    return nil if @serving
    record_performed_for_tests(job_name)
  end

  def self.enqueue_on(queue, work)
    start_drainer if @drain_pid != Process.pid
    enqueue_locked(queue, work)
    @wake << true
    nil
  end

  # A job for later wakes the drain too, so it sleeps only until the
  # soonest one is due.
  def self.schedule(at, queue, release)
    start_drainer if @drain_pid != Process.pid
    schedule_locked(at, queue, release)
    @wake << true
    nil
  end

  def self.wake_drainer
    return nil unless @serving
    start_drainer if @drain_pid != Process.pid
    @wake << true
    nil
  end

  # Prepended onto solid_queue's own `Job`, which writes a row where `enqueue_on` would wake the drain.
  module SolidQueueWake
    def enqueue(...)
      super.tap { ActiveJob.wake_drainer }
    end

    def enqueue_all(...)
      super.tap { ActiveJob.wake_drainer }
    end
  end

  # The drain is a thread unless the server says otherwise. Under Falcon
  # (falcon.rb) each worker starts it at boot with a `runner` that makes
  # it a task on the worker's own event loop: a drain THREAD there held
  # the GVL for its 100 ms slice while the loop, with every request of
  # the process on it, waited — campfire's POST p99 was 360-716 ms
  # against Puma's 48-67 (bench box, 2026-10-15). As a task a job delays
  # the other requests by its own few milliseconds instead (p99 58-121).
  # The queue's `pop` waits on the fiber, not the thread.
  def self.start_drainer(&runner)
    @drain_mutex.synchronize do
      return if @drain_pid == Process.pid
      wake = Thread::Queue.new
      @wake = wake
      @drain_pid = Process.pid
      work = -> { drain_loop(wake) }
      runner ? runner.call(work) : Thread.new(&work)
    end
  end

  def self.drain_loop(wake)
    records = defined?(SolidQueueRunner)
    loop do
      # Until something is enqueued, or the soonest scheduled job is due.
      due_in = next_due_in
      # Not until this process enqueues: a row of solid_queue's comes due, or is written by another process, without a wakeup.
      due_in = SOLID_QUEUE_POLL if records && (due_in < 0.0 || due_in > SOLID_QUEUE_POLL)
      due_in < 0.0 ? wake.pop : wake.pop(timeout: due_in)
      wake.clear
      begin
        Db.with_connection { promote_due } if next_due_in == 0.0
        # Not while any is pending: a paused queue's rows stay ready, and none of them runs.
        nil while (records || pending_count > 0) && Db.with_connection { pending_count > 0 && drain > 0 }
      rescue StandardError => e
        warn "[job] drain failed: " + e.message
        # Not again at once: a job left due (its release could not get a
        # connection, say) would have the loop retry without a pause.
        sleep(DRAIN_RETRY_PAUSE)
      end
    end
  end

  # Track enqueued/held execution so ActiveRecord arguments are reloaded from
  # the database when a previously enqueued job runs (raising
  # `ActiveJob::DeserializationError` if the record was deleted in the meantime,
  # matching Rails' GlobalID serialization/deserialization on enqueue).
  # Wrapping at enqueue time (`hold_at` / `enqueue_on`) ensures the flag holds
  # regardless of which runner executes the proc (including test harnesses that
  # replace `ActiveJob.perform_held`).
  HELD_SERIALIZED = {}

  class << self
    alias_method :perform_held_without_deserialization_flag, :perform_held
    alias_method :hold_at_without_deserialization_flag, :hold_at
    alias_method :enqueue_on_without_deserialization_flag, :enqueue_on
    alias_method :clear_held_without_serialized, :clear_held
  end

  def self.clear_held
    HELD_SERIALIZED.clear
    clear_held_without_serialized
  end

  def self.with_enqueued_job_context
    prev = Fiber[:rh_performing_enqueued_job]
    Fiber[:rh_performing_enqueued_job] = true
    yield
  ensure
    Fiber[:rh_performing_enqueued_job] = prev
  end

  def self.hold_at(job_name, at, work)
    wrapped = -> { with_enqueued_job_context { work.call } }
    if HELD_SERIALIZED.key?(work.object_id)
      HELD_SERIALIZED[wrapped.object_id] = HELD_SERIALIZED.delete(work.object_id)
    end
    hold_at_without_deserialization_flag(job_name, at, wrapped)
  end

  def self.enqueue_on(queue, work)
    wrapped = -> { with_enqueued_job_context { work.call } }
    enqueue_on_without_deserialization_flag(queue, wrapped)
  end

  def self.perform_held(only)
    with_enqueued_job_context { perform_held_without_deserialization_flag(only) }
  end

  def self.rh_deserialize_enqueued_arg(val)
    if defined?(ActiveRecord::Base) && val.is_a?(ActiveRecord::Base)
      id = val.id
      return val if id.nil?
      found = if val.class.respond_to?(:_adapter_find_by_id)
        val.class._adapter_find_by_id(id)
      else
        val.class.find_by(id: id)
      end
      if found.nil?
        raise ActiveJob::DeserializationError,
          "Error while trying to deserialize arguments: Couldn't find #{val.class.name} with 'id'=#{id}"
      end
      found
    elsif val.is_a?(Array)
      val.map { |e| rh_deserialize_enqueued_arg(e) }
    elsif val.is_a?(Hash)
      val.transform_values { |v| rh_deserialize_enqueued_arg(v) }
    else
      val
    end
  end

  # Prepended onto every ActiveJob::Base subclass on CRuby so `discard_on`,
  # `retry_on`, `before_perform`/`around_perform`/`after_perform`, and
  # enqueued-argument deserialization run around `perform` for both
  # `perform_now` and `perform_later`.
  module ErrorHandling
    def perform(*args, **kwargs)
      return super if @_rh_in_perform
      @_rh_in_perform = true
      enqueued = Fiber[:rh_performing_enqueued_job]
      Fiber[:rh_performing_enqueued_job] = false
      exec_data = Fiber[:rh_executing_job_data]
      Fiber[:rh_executing_job_data] = nil if exec_data
      @_rh_claimed_job_data = exec_data if exec_data.is_a?(Hash)
      deser_from_payload = Fiber[:rh_deserialize_raw_serialized_args]
      Fiber[:rh_deserialize_raw_serialized_args] = nil if deser_from_payload
      retry_state = Fiber[:rh_job_retry_state]
      if retry_state
        Fiber[:rh_job_retry_state] = nil
        if @executions.nil? || @executions == 0 || exec_data
          @executions = retry_state[:executions] unless retry_state[:executions].nil?
          @exception_executions = retry_state[:exception_executions].dup if retry_state[:exception_executions].is_a?(Hash)
        end
      end
      @arguments = kwargs.empty? ? args : (args + [kwargs])
      @_rh_arguments_hydrated_from = :explicit
      @executions = 1 if @executions.nil? || @executions == 0
      @exception_executions = {} if @exception_executions.nil?
      deser_payload_pending = false
      if exec_data.is_a?(Hash)
        # Not left to `deserialize` below: a record that is gone raises before it, and its handler asks the job who it is.
        @job_id = exec_data["job_id"] if exec_data["job_id"]
        @queue_name = exec_data["queue_name"] if exec_data["queue_name"]
        @priority = exec_data["priority"] if exec_data.key?("priority")
      end
      begin
        if deser_from_payload && exec_data.is_a?(Hash) && exec_data["arguments"].is_a?(Array)
          deser_payload_pending = true
          deser = ActiveJob::Arguments.deserialize(exec_data["arguments"])
          deser_payload_pending = false
          last = deser.last
          is_kw = !deser.empty? && last.is_a?(Hash) && (
            (Hash.respond_to?(:ruby2_keywords_hash?) && Hash.ruby2_keywords_hash?(last)) ||
            (defined?(ActiveJob::Arguments) && ActiveJob::Arguments.respond_to?(:ruby2_keywords_hash?) && ActiveJob::Arguments.ruby2_keywords_hash?(last))
          )
          if is_kw
            args = deser[0...-1]
            kwargs = last
          else
            args = deser
            kwargs = {}
          end
          @arguments = kwargs.empty? ? args : (args + [kwargs])
          @_rh_arguments_hydrated_from = :explicit
        elsif enqueued
          args = args.map { |a| ActiveJob.rh_deserialize_enqueued_arg(a) }
          kwargs = kwargs.transform_values { |v| ActiveJob.rh_deserialize_enqueued_arg(v) } unless kwargs.empty?
          @arguments = kwargs.empty? ? args : (args + [kwargs])
          @_rh_arguments_hydrated_from = :explicit
        end
        if exec_data.is_a?(Hash)
          # Rebuild `"arguments"` from the already-validated `@arguments` before
          # handing metadata to `deserialize` so custom hooks can still validate
          # or inspect serialized arguments without ever seeing unchecked extra
          # payload entries, while preserving any `self.arguments = ...` update.
          sanitized_meta = exec_data.reject { |k, _| k == "arguments" }
          sanitized_meta["arguments"] = if defined?(ActiveJob::Arguments) && ActiveJob::Arguments.respond_to?(:serialize)
            begin
              ActiveJob::Arguments.serialize(@arguments || [])
            rescue StandardError
              (@arguments || []).dup
            end
          else
            (@arguments || []).dup
          end
          prev_flag = Fiber[:rh_deserializing_claimed_job]
          before_deser_args = @arguments.is_a?(Array) ? @arguments.dup : @arguments
          Fiber[:rh_deserializing_claimed_job] = true
          begin
            deserialize(sanitized_meta) if respond_to?(:deserialize)
          ensure
            Fiber[:rh_deserializing_claimed_job] = prev_flag
          end
          # Not the payload's JSON kept: `serialize` in `perform` writes the arguments as they are by then.
          @arguments_json = nil
          if @arguments != before_deser_args
            cur = @arguments.is_a?(Array) ? @arguments : []
            last = cur.last
            is_kw = !cur.empty? && last.is_a?(Hash) && (
              (Hash.respond_to?(:ruby2_keywords_hash?) && Hash.ruby2_keywords_hash?(last)) ||
              (defined?(ActiveJob::Arguments) && ActiveJob::Arguments.respond_to?(:ruby2_keywords_hash?) && ActiveJob::Arguments.ruby2_keywords_hash?(last))
            )
            if is_kw
              args = cur[0...-1]
              kwargs = last
            else
              args = cur
              kwargs = {}
            end
          end
          self.provider_job_id = exec_data["provider_job_id"] if exec_data.key?("provider_job_id") && respond_to?(:provider_job_id=)
          if retry_state
            @executions = retry_state[:executions] unless retry_state[:executions].nil?
            @exception_executions = retry_state[:exception_executions].dup if retry_state[:exception_executions].is_a?(Hash)
          end
          @executions = 1 if @executions.nil? || @executions == 0
        end
        if respond_to?(:_rh_run_job_callbacks, true)
          _rh_run_job_callbacks(:perform) do
            if kwargs.empty?
              super(*args)
            else
              super(*args, **kwargs)
            end
          end
        else
          if kwargs.empty?
            super(*args)
          else
            super(*args, **kwargs)
          end
        end
      rescue Exception => e
        self.class.rh_handle_job_error(self, e, args, kwargs, deser_payload_failed: deser_payload_pending)
      ensure
        Fiber[:rh_performing_enqueued_job] = enqueued
        @_rh_in_perform = false
      end
    end
  end

  # Prepended onto `ActiveJob::Base.singleton_class` after `solid_queue_runner`
  # loads so serialized retry counters (`executions`, `exception_executions`)
  # and job metadata (`provider_job_id`, `job_id`, custom `deserialize` hooks)
  # flow from the claimed Solid Queue payload into the instantiated job while
  # preserving `JobRegistry.perform`'s closed-world class admission and
  # per-argument GlobalID model enforcement.
  module SolidQueueRetryState
    def execute(job_data)
      prev_retry = Fiber[:rh_job_retry_state]
      prev_job_data = Fiber[:rh_executing_job_data]
      if job_data.is_a?(Hash)
        Fiber[:rh_executing_job_data] = job_data
        if job_data.key?("executions") || job_data.key?("exception_executions")
          execs = job_data["executions"]
          exc_execs = job_data["exception_executions"]
          Fiber[:rh_job_retry_state] = {
            executions: execs.nil? ? nil : execs.to_i,
            exception_executions: exc_execs.is_a?(Hash) ? exc_execs : nil
          }
        end
      end
      super
    ensure
      Fiber[:rh_job_retry_state] = prev_retry
      Fiber[:rh_executing_job_data] = prev_job_data
    end
  end

  module ClassErrorHandling
    DEFAULT_CONCURRENCY_GROUP = ->(*) { self.class.name }
    CONCURRENCY_ON_CONFLICT_BEHAVIOUR = %i[block discard].freeze

    def limits_concurrency(key:, to: 1, group: DEFAULT_CONCURRENCY_GROUP, duration: nil, on_conflict: :block)
      @rh_concurrency_key = key
      @rh_concurrency_limit = to
      @rh_concurrency_group = group
      @rh_concurrency_duration = if duration.nil?
        if defined?(SolidQueue) && SolidQueue.respond_to?(:default_concurrency_control_period)
          SolidQueue.default_concurrency_control_period
        elsif defined?(ActiveSupport::Duration) && ActiveSupport::Duration.respond_to?(:seconds)
          ActiveSupport::Duration.seconds(180)
        else
          180
        end
      else
        duration
      end
      sym = on_conflict.respond_to?(:to_sym) ? on_conflict.to_sym : nil
      @rh_concurrency_on_conflict = CONCURRENCY_ON_CONFLICT_BEHAVIOUR.include?(sym) ? sym : :block
      nil
    end

    def concurrency_key
      return @rh_concurrency_key if instance_variable_defined?(:@rh_concurrency_key)
      superclass.respond_to?(:concurrency_key) ? superclass.concurrency_key : nil
    end

    def concurrency_limit
      return @rh_concurrency_limit if instance_variable_defined?(:@rh_concurrency_limit)
      superclass.respond_to?(:concurrency_limit) ? superclass.concurrency_limit : nil
    end

    def concurrency_group
      return @rh_concurrency_group if instance_variable_defined?(:@rh_concurrency_group)
      superclass.respond_to?(:concurrency_group) ? superclass.concurrency_group : DEFAULT_CONCURRENCY_GROUP
    end

    def concurrency_duration
      return @rh_concurrency_duration if instance_variable_defined?(:@rh_concurrency_duration)
      return superclass.concurrency_duration if superclass.respond_to?(:concurrency_duration)
      if defined?(SolidQueue) && SolidQueue.respond_to?(:default_concurrency_control_period)
        SolidQueue.default_concurrency_control_period
      elsif defined?(ActiveSupport::Duration) && ActiveSupport::Duration.respond_to?(:seconds)
        ActiveSupport::Duration.seconds(180)
      else
        180
      end
    end

    def concurrency_on_conflict
      return @rh_concurrency_on_conflict if instance_variable_defined?(:@rh_concurrency_on_conflict)
      superclass.respond_to?(:concurrency_on_conflict) ? superclass.concurrency_on_conflict : :block
    end

    %i[before_enqueue after_enqueue around_enqueue before_perform after_perform around_perform].each do |cb_kind|
      define_method(cb_kind) do |*filters, **opts, &block|
        @rh_job_callbacks ||= Hash.new { |h, k| h[k] = [] }
        (block ? filters + [block] : filters).each do |f|
          @rh_job_callbacks[cb_kind] << { filter: f, opts: opts, at: @rh_job_callbacks.sum { |_, list| list.length } }
        end
        nil
      end
    end

    def queue_as(name = nil, &block)
      @rh_declared_queue = name.to_s unless name.nil?
      nil
    end

    def rh_declared_queue
      klass = self
      while klass.respond_to?(:rh_declared_queue)
        own = klass.instance_variable_get(:@rh_declared_queue)
        return own unless own.nil?
        klass = klass.superclass
      end
      "default"
    end

    def rh_all_callbacks(cb_kind)
      chain = []
      klass = self
      while klass && klass.respond_to?(:rh_all_callbacks)
        chain << klass
        klass = klass.superclass
      end
      list = []
      chain.reverse_each do |k|
        own = k.instance_variable_get(:@rh_job_callbacks)
        list.concat(own[cb_kind]) if own && own[cb_kind]
      end
      list
    end

    def rh_callbacks_as_written(stage)
      depth = Hash.new { |h, k| h[k] = k.ancestors.length }
      klass = self
      written = []
      while klass && klass.respond_to?(:rh_all_callbacks)
        own = klass.instance_variable_get(:@rh_job_callbacks)
        %i[before around after].each do |kind|
          (own && own.key?(:"#{kind}_#{stage}") ? own[:"#{kind}_#{stage}"] : []).each do |cb|
            place = cb[:opts][:prepend] ? [0, -depth[klass], -cb[:at]] : [1, depth[klass], cb[:at]]
            written << [place, kind, cb, [depth[klass], cb[:at]]]
          end
        end
        klass = klass.superclass
      end
      # Not twice: ActiveSupport drops the earlier of two that name one method, a superclass's included.
      named, rest = written.partition { |_, _, cb, _| cb[:filter].is_a?(Symbol) }
      written = rest + named.group_by { |_, kind, cb, _| [kind, cb[:filter]] }.map { |_, same| same.max_by(&:last) }
      written.sort_by(&:first).map { |_, kind, cb| [kind, cb] }
    end

    def rh_has_lifecycle_hooks?
      %i[before_enqueue after_enqueue around_enqueue before_perform after_perform around_perform].any? do |k|
        !rh_all_callbacks(k).empty?
      end
    end

    def discard_on(*exceptions, report: false, &block)
      @rh_job_handlers ||= []
      @rh_job_handlers << { kind: :discard, exceptions: exceptions, report: report, block: block }
      nil
    end

    def retry_on(*exceptions, wait: 3, attempts: 5, queue: nil, priority: nil, jitter: nil, report: false, &block)
      @rh_job_handlers ||= []
      key = "[#{exceptions.map(&:to_s).join(',')}]"
      @rh_job_handlers << {
        kind: :retry,
        key: key,
        exceptions: exceptions,
        wait: wait,
        attempts: attempts,
        queue: queue,
        priority: priority,
        jitter: jitter,
        report: report,
        block: block
      }
      nil
    end

    def rh_all_handlers
      list = []
      klass = self
      while klass && klass.respond_to?(:rh_all_handlers)
        own = klass.instance_variable_get(:@rh_job_handlers)
        list.concat(own.reverse) if own
        klass = klass.superclass
      end
      list
    end

    def rh_exception_matches?(spec, error)
      case spec
      when Module
        error.is_a?(spec)
      when String
        error.class.ancestors.any? { |a| a.name == spec }
      else
        false
      end
    end

    def rh_invoke_handler_block(block, job, error)
      return nil if block.nil?
      if block.arity == 0
        block.call
      elsif block.arity == 1
        block.call(job)
      else
        block.call(job, error)
      end
    end

    def rh_retry_delay(wait, executions)
      case wait
      when :polynomially_longer
        (executions**4).to_f + 2.0
      when Proc
        wait.call(executions).to_f
      when nil
        3.0
      else
        wait.respond_to?(:call) ? wait.call(executions).to_f : wait.to_f
      end
    end

    def rh_payload_method_name
      :"payload_#{name.to_s.gsub('::', '__').gsub(/([A-Z]+)([A-Z][a-z])/, '\1_\2').gsub(/([a-z\d])([A-Z])/, '\1_\2').downcase}"
    end

    def rh_enqueue_solid_queue_retry(queue_name, at, next_exec, next_exc_execs, args, kwargs, serialized_retry = nil, deser_payload_failed: false)
      return false unless defined?(SolidQueue::Job) && defined?(JobRegistry) && ActiveJob.respond_to?(:enqueue_payload_on)
      return false unless kwargs.empty?
      data = if deser_payload_failed && serialized_retry.is_a?(Hash) && serialized_retry["arguments"].is_a?(Array)
        serialized_retry.dup.merge("job_class" => name.to_s)
      else
        meth = rh_payload_method_name
        return false unless JobRegistry.respond_to?(meth)
        raw = JobRegistry.public_send(meth, *args)
        parsed = JSON.parse(raw)
        if serialized_retry.is_a?(Hash)
          serialized_retry.each do |k, v|
            next if k == "job_class" || k == "arguments"
            parsed[k] = v unless v.nil? && parsed.key?(k)
          end
        end
        parsed
      end
      data["executions"] = next_exec
      data["exception_executions"] = next_exc_execs
      data["queue_name"] = queue_name
      data["scheduled_at"] = Time.at(at).utc.iso8601(9)
      ActiveJob.enqueue_payload_on(queue_name, JSON.generate(data))
      true
    end

    def rh_handle_job_error(job, error, args, kwargs, deser_payload_failed: false)
      handler = rh_all_handlers.find do |h|
        h[:exceptions].any? { |spec| rh_exception_matches?(spec, error) }
      end
      raise error unless handler

      if handler[:kind] == :discard
        rh_invoke_handler_block(handler[:block], job, error)
        return nil
      end

      attempts = handler[:attempts]
      max_attempts = (attempts == :unlimited) ? Float::INFINITY : (attempts || 5).to_i
      counts = job.exception_executions || {}
      handler_key = handler[:key].to_s
      handler_tries = counts[handler_key].to_i + 1
      if handler_tries < max_attempts
        delay = rh_retry_delay(handler[:wait], handler_tries)
        next_exec = job.executions + 1
        next_counts = counts.merge(handler_key => handler_tries)
        serialized_retry = begin
          job.serialize
        rescue StandardError
          nil
        end
        claimed_meta = job.instance_variable_get(:@_rh_claimed_job_data)
        if claimed_meta.is_a?(Hash)
          merged = claimed_meta.merge(serialized_retry.is_a?(Hash) ? serialized_retry : {})
          if deser_payload_failed && claimed_meta["arguments"].is_a?(Array)
            merged["arguments"] = claimed_meta["arguments"]
          end
          serialized_retry = merged
        end
        retry_proc = -> {
          retried = new
          prev_exec_data = Fiber[:rh_executing_job_data]
          prev_retry_state = Fiber[:rh_job_retry_state]
          prev_deser_raw = Fiber[:rh_deserialize_raw_serialized_args]
          Fiber[:rh_executing_job_data] = serialized_retry if serialized_retry.is_a?(Hash)
          Fiber[:rh_deserialize_raw_serialized_args] = true if deser_payload_failed
          Fiber[:rh_job_retry_state] = {
            executions: next_exec,
            exception_executions: next_counts.dup
          }
          begin
            if deser_payload_failed
              retried.perform
            elsif kwargs.empty?
              retried.perform(*args)
            else
              retried.perform(*args, **kwargs)
            end
          ensure
            Fiber[:rh_executing_job_data] = prev_exec_data
            Fiber[:rh_job_retry_state] = prev_retry_state
            Fiber[:rh_deserialize_raw_serialized_args] = prev_deser_raw
          end
          nil
        }
        # Not for a retry a queue takes: only the held ones are cleared, and a long-running worker would keep the rest.
        if serialized_retry.is_a?(Hash) && _rh_hold_for_test_adapter?
          held_meta = serialized_retry.merge(
            "executions" => next_exec,
            "exception_executions" => next_counts.dup
          )
          unless deser_payload_failed
            held_meta["_rh_raw_args"] = args
            held_meta["_rh_raw_kwargs"] = kwargs
          end
          ActiveJob::HELD_SERIALIZED[retry_proc.object_id] = held_meta
        end
        at = ActiveJob.clock + delay
        queue_name = (handler[:queue] || "default").to_s
        if _rh_hold_for_test_adapter?
          ActiveJob.record_performed(name.to_s)
          ActiveJob.hold_at(name.to_s, at, retry_proc)
        elsif ActiveJob.drain_registered
          ActiveJob.record_performed(name.to_s)
          unless rh_enqueue_solid_queue_retry(queue_name, at, next_exec, next_counts, args, kwargs, serialized_retry, deser_payload_failed: deser_payload_failed)
            ActiveJob.enqueue_at_on(at, queue_name, retry_proc)
          end
        else
          retry_proc.call
        end
        return nil
      end

      if handler[:block]
        rh_invoke_handler_block(handler[:block], job, error)
        nil
      else
        raise error
      end
    end
  end

  # Prepended onto `ActiveJob::Base` so `concurrency_key` stays active even
  # when `runtime/solid_queue_runner.rb` later defines a fallback stub on
  # `ActiveJob::Base`.
  module ConcurrencyControls
    def concurrency_limit
      self.class.concurrency_limit
    end

    def concurrency_duration
      self.class.concurrency_duration
    end

    def concurrency_on_conflict
      self.class.concurrency_on_conflict
    end

    def concurrency_key
      spec = self.class.concurrency_key
      return nil if spec.nil?
      param = _rh_compute_concurrency_parameter(spec)
      group = _rh_compute_concurrency_parameter(self.class.concurrency_group)
      parts = if defined?(ActiveRecord::Base) && param.is_a?(ActiveRecord::Base)
        [group, param.class.name, param.id]
      else
        [group, param]
      end
      parts.compact.join("/")
    end

    def concurrency_limited?
      key = concurrency_key
      !key.nil? && !key.empty?
    end

    def serialize
      @job_id ||= (defined?(SecureRandom) ? SecureRandom.uuid : "rh-#{object_id}-#{Time.now.to_i}")
      @queue_name ||= self.class.rh_declared_queue
      if @arguments_json.nil? || @arguments_json.to_s.empty?
        raw = @arguments || []
        serialized_args = if defined?(ActiveJob::Arguments) && ActiveJob::Arguments.respond_to?(:serialize)
          begin
            ActiveJob::Arguments.serialize(raw)
          rescue StandardError
            raw
          end
        else
          raw
        end
        @arguments_json = begin
          JSON.generate(serialized_args)
        rescue StandardError
          "[]"
        end
      end
      super
    end

    def deserialize(job_data)
      return super if Fiber[:rh_deserializing_claimed_job]
      prev_json = defined?(@arguments_json) ? @arguments_json : nil
      res = super
      if defined?(@arguments_json) && @arguments_json != prev_json
        @arguments = nil
        @_rh_arguments_hydrated_from = nil
      end
      res
    end

    def _rh_eval_callback_cond(cond)
      case cond
      when Symbol, String
        !!send(cond)
      when Proc
        cond.arity == 1 ? !!cond.call(self) : !!instance_exec(&cond)
      else
        !!cond
      end
    end

    def _rh_callback_applies?(entry)
      opts = entry[:opts]
      return true unless opts.is_a?(Hash) && !opts.empty?
      if opts.key?(:if)
        conds = opts[:if].is_a?(Array) ? opts[:if] : [opts[:if]]
        return false unless conds.all? { |c| _rh_eval_callback_cond(c) }
      end
      if opts.key?(:unless)
        conds = opts[:unless].is_a?(Array) ? opts[:unless] : [opts[:unless]]
        return false if conds.any? { |c| _rh_eval_callback_cond(c) }
      end
      true
    end

    def _rh_invoke_callback(entry, &block)
      unless _rh_callback_applies?(entry)
        return block ? block.call : nil
      end
      f = entry[:filter]
      case f
      when Symbol, String
        block ? send(f, &block) : send(f)
      when Proc
        if block
          if f.arity == 2
            f.call(self, block)
          else
            instance_exec(block, &f)
          end
        elsif f.arity == 1
          f.call(self)
        else
          instance_exec(&f)
        end
      else
        block.call if block
      end
    end

    def _rh_run_job_callbacks(stage, &core)
      chain = self.class.rh_callbacks_as_written(stage)
      return core.call if chain.empty?

      res = nil
      halted = false
      # In the order written, an `after` once all that follows it has run: ActiveSupport runs them the last written first.
      run = lambda do |at|
        kind, cb = chain[at]
        case kind
        when nil then res = core.call
        when :before
          # Not one catch around the chain: an abort skips what follows, and an `around` it is inside still finishes.
          halted = true
          catch(:abort) do
            _rh_invoke_callback(cb)
            halted = false
          end
          run.call(at + 1) unless halted
        when :after
          run.call(at + 1)
          _rh_invoke_callback(cb) unless halted
        else
          _rh_invoke_callback(cb) { run.call(at + 1) }
        end
      end
      run.call(0)
      halted ? false : res
    end

    # Not the shared one: `ErrorHandling#perform` restores the job, its retry counters and its own `deserialize` from this.
    def take_payload(job_data, _own)
      Fiber[:rh_executing_job_data] ||= job_data
      nil
    end

    def run_callbacks(kind, &core)
      %i[enqueue perform].include?(kind) ? _rh_run_job_callbacks(kind, &core) : super
    end

    def enqueue(options = {})
      set(options) if options.is_a?(Hash) && !options.empty?
      @job_id ||= (defined?(SecureRandom) ? SecureRandom.uuid : "rh-#{object_id}-#{Time.now.to_i}")
      @queue_name ||= self.class.rh_declared_queue
      raw_args = @_rh_raw_args
      raw_kwargs = @_rh_raw_kwargs || {}
      initial_args = @arguments.is_a?(Array) ? @arguments.dup : @arguments
      @successfully_enqueued = false
      enqueued_ok = false
      _rh_run_job_callbacks(:enqueue) do
        @enqueued_at = Time.now.utc
        # If an enqueue callback mutated or replaced `arguments`, re-serialize
        # from the updated `@arguments` and refresh execution args/kwargs so
        # `perform` runs with the post-callback arguments (preserving kwargs).
        args_changed = @arguments != initial_args
        if args_changed
          @arguments_json = nil
          cur = @arguments.is_a?(Array) ? @arguments : []
          last = cur.last
          is_kw = !cur.empty? && last.is_a?(Hash) && (
            (Hash.respond_to?(:ruby2_keywords_hash?) && Hash.ruby2_keywords_hash?(last)) ||
            (defined?(ActiveJob::Arguments) && ActiveJob::Arguments.respond_to?(:ruby2_keywords_hash?) && ActiveJob::Arguments.ruby2_keywords_hash?(last))
          )
          if is_kw
            raw_args = cur[0...-1]
            raw_kwargs = last
          else
            raw_args = cur
            raw_kwargs = {}
          end
        elsif @_rh_claimed_job_data && @arguments.is_a?(Array)
          # Not the JSON a performing job was read from: `perform` may have changed the arguments it enqueues again.
          @arguments_json = nil
          keywords = (method(:perform).super_method || method(:perform)).parameters.any? { |kind, _| %i[key keyreq keyrest].include?(kind) }
          if keywords && @arguments.last.is_a?(Hash)
            @arguments = @arguments[0...-1] + [Hash.ruby2_keywords_hash(@arguments.last)]
          end
        elsif @arguments.is_a?(Array) && !@arguments.empty? && self.class.rh_has_lifecycle_hooks?
          # Not trusted after a callback: a change inside a nested Hash leaves `@arguments` equal to its shallow copy.
          @arguments_json = nil
        end
        inline = self.class.queue_adapter_name == "inline"
        # Not only under an adapter named solid_queue: where its records are compiled in, `drain` reads them alone (solid_queue_runner.rb).
        if !self.class._rh_hold_for_test_adapter? && !inline && defined?(SolidQueueRunner)
          ActiveJob.check_payload(self) if ActiveJob.respond_to?(:check_payload)
          ActiveJob.record_performed(self.class.name.to_s)
          SolidQueue::Job.enqueue(self, scheduled_at: @scheduled_at || ActiveSupport.now)
          @successfully_enqueued = true
          enqueued_ok = true
          next
        end
        serialized = self.serialize
        klass = self.class
        job_name = klass.name.to_s
        work = lambda do
          ActiveJob.with_enqueued_job_context do
            inst = klass.new
            prev_exec_data = Fiber[:rh_executing_job_data]
            prev_deser_raw = Fiber[:rh_deserialize_raw_serialized_args]
            Fiber[:rh_executing_job_data] = serialized
            begin
              if raw_args
                Fiber[:rh_deserialize_raw_serialized_args] = false
                if raw_kwargs.empty?
                  inst.perform(*raw_args)
                else
                  inst.perform(*raw_args, **raw_kwargs)
                end
              else
                Fiber[:rh_deserialize_raw_serialized_args] = true
                inst.perform
              end
            ensure
              Fiber[:rh_executing_job_data] = prev_exec_data
              Fiber[:rh_deserialize_raw_serialized_args] = prev_deser_raw
            end
          end
          nil
        end
        meta = if raw_args
          serialized.merge("_rh_raw_args" => raw_args, "_rh_raw_kwargs" => raw_kwargs)
        elsif @arguments && !@arguments.empty?
          serialized.merge("_rh_raw_args" => @arguments, "_rh_raw_kwargs" => raw_kwargs)
        else
          serialized.dup
        end
        at = @scheduled_at ? @scheduled_at.to_f : 0.0
        ActiveJob.record_performed(job_name)
        if self.class._rh_hold_for_test_adapter?
          ActiveJob::HELD_SERIALIZED[work.object_id] = meta
          if at > 0.0
            ActiveJob.hold_at(job_name, at, work)
          else
            ActiveJob.hold(job_name, work)
          end
        elsif ActiveJob.drain_registered && !inline
          queue = @queue_name.to_s
          push = -> { at > 0.0 ? ActiveJob.enqueue_at_on(at, queue, work) : ActiveJob.enqueue_on(queue, work) }
          if JobRegistry.respond_to?(:enqueues_after_commit?) && JobRegistry.enqueues_after_commit?(job_name)
            ActiveRecord::Base._after_commit(push)
          else
            push.call
          end
        else
          work.call
        end
        @successfully_enqueued = true
        enqueued_ok = true
      end
      enqueued_ok ? self : false
    end

    private

    def _rh_compute_concurrency_parameter(option)
      case option
      when String, Symbol
        option.to_s
      when Proc
        args = arguments
        last = args.last
        is_kw = !args.empty? && last.is_a?(Hash) && (
          (Hash.respond_to?(:ruby2_keywords_hash?) && Hash.ruby2_keywords_hash?(last)) ||
          (defined?(ActiveJob::Arguments) && ActiveJob::Arguments.respond_to?(:ruby2_keywords_hash?) && ActiveJob::Arguments.ruby2_keywords_hash?(last))
        )
        if is_kw
          instance_exec(*args[0...-1], **last, &option)
        else
          instance_exec(*args, &option)
        end
      end
    end
  end

  module QueueAdapters
    class TestAdapter
      def queue_adapter_name
        "test"
      end
    end unless const_defined?(:TestAdapter)

    if const_defined?(:AsyncAdapter)
      class AsyncAdapter
        def queue_adapter_name
          "async"
        end
      end
    end
  end

  class Base
    attr_accessor :exception_executions
    attr_writer :executions
    singleton_class.prepend(ActiveJob::ClassErrorHandling)
    prepend ActiveJob::ConcurrencyControls

    def self.queue_adapter
      return @_rh_queue_adapter if instance_variable_defined?(:@_rh_queue_adapter) && !@_rh_queue_adapter.nil?
      return superclass.queue_adapter if self != ActiveJob::Base && superclass.respond_to?(:queue_adapter)
      name = (defined?(Rails) && Rails.respond_to?(:application) && Rails.application.respond_to?(:active_job_queue_adapter)) ? Rails.application.active_job_queue_adapter.to_s : ""
      if name == "solid_queue" && defined?(ActiveJob::QueueAdapters::SolidQueueAdapter)
        @_rh_default_solid_queue_adapter ||= ActiveJob::QueueAdapters::SolidQueueAdapter.new
      elsif ActiveJob.respond_to?(:enqueue_only) && ActiveJob.enqueue_only
        @_rh_default_test_adapter ||= ActiveJob::QueueAdapters::TestAdapter.new
      elsif (name.empty? || name == "async") && defined?(ActiveJob::QueueAdapters::AsyncAdapter)
        @_rh_default_async_adapter ||= ActiveJob::QueueAdapters::AsyncAdapter.new
      else
        name.empty? ? :inline : name.to_sym
      end
    end

    def self.queue_adapter=(value)
      @_rh_queue_adapter = case value
      when :solid_queue, "solid_queue"
        defined?(ActiveJob::QueueAdapters::SolidQueueAdapter) ? ActiveJob::QueueAdapters::SolidQueueAdapter.new : :solid_queue
      when :test, "test"
        ActiveJob::QueueAdapters::TestAdapter.new
      when :async, "async"
        defined?(ActiveJob::QueueAdapters::AsyncAdapter) ? ActiveJob::QueueAdapters::AsyncAdapter.new : :async
      else
        value
      end
    end

    def self._rh_hold_for_test_adapter?
      ActiveJob.enqueue_only || (queue_adapter_name == "test" && !Fiber[:rh_performing_enqueued_jobs_block])
    end

    def self.queue_adapter_name
      # The literal in the job's class body, which is read as the app is compiled and not run.
      if @_rh_queue_adapter.nil? && JobRegistry.respond_to?(:adapter_of)
        own = JobRegistry.adapter_of(name.to_s)
        return own unless own == ""
      end
      adapter = queue_adapter
      if adapter.respond_to?(:queue_adapter_name)
        adapter.queue_adapter_name.to_s
      elsif adapter.is_a?(Symbol) || adapter.is_a?(String)
        adapter.to_s
      elsif defined?(ActiveJob) && ActiveJob.respond_to?(:adapter_name)
        ActiveJob.adapter_name(adapter).to_s
          .gsub(/([A-Z]+)([A-Z][a-z])/, '\1_\2')
          .gsub(/([a-z\d])([A-Z])/, '\1_\2')
          .downcase
      else
        Rails.application.active_job_queue_adapter.to_s
      end
    end

    # Leave `@executions` unset (`nil`) until `perform` or an explicit writer
    # sets it so `ErrorHandling#perform` still restores serialized Solid Queue
    # retry counters on freshly initialized job instances, while `#executions`
    # reads `0` beforehand.
    def initialize(*arguments)
      @arguments = arguments
      @executions = nil
      @exception_executions = {}
    end
    ruby2_keywords(:initialize)

    def arguments
      hydrated_stale = defined?(@_rh_arguments_hydrated_from) &&
                       !@_rh_arguments_hydrated_from.nil? &&
                       @_rh_arguments_hydrated_from != :explicit &&
                       defined?(@arguments_json) &&
                       @_rh_arguments_hydrated_from != @arguments_json
      if (@arguments.nil? || @arguments.empty? || hydrated_stale) &&
         defined?(@arguments_json) &&
         @arguments_json.is_a?(String) &&
         !@arguments_json.empty? &&
         (!defined?(@_rh_arguments_hydrated_from) || @_rh_arguments_hydrated_from != @arguments_json)
        parsed = JSON.parse(@arguments_json)
        if parsed.is_a?(Array)
          @arguments = defined?(ActiveJob::Arguments) && ActiveJob::Arguments.respond_to?(:deserialize) ? ActiveJob::Arguments.deserialize(parsed) : parsed
          @_rh_arguments_hydrated_from = @arguments_json
        end
      end
      @arguments || []
    end

    def arguments=(values)
      @arguments = values
      @_rh_arguments_hydrated_from = defined?(@arguments_json) ? @arguments_json : :explicit
    end

    def executions
      @executions.nil? ? 0 : @executions
    end

    def self.deserialize(job_data)
      name = job_data["job_class"].to_s
      job = if defined?(JobRegistry) && JobRegistry.respond_to?(:instantiate)
        JobRegistry.instantiate(name)
      end
      if job.nil?
        klass = if !name.empty?
          begin
            Object.const_get(name)
          rescue NameError
            self
          end
        else
          self
        end
        job = klass.new
      end
      job.deserialize(job_data)
      job
    end

    def self.singleton_method_added(meth)
      super
      return if @_rh_wrapping_perform_later
      if meth == :perform_later && self != ActiveJob::Base && !singleton_class.method_defined?(:__rh_raw_perform_later, false)
        @_rh_wrapping_perform_later = true
        begin
          singleton_class.alias_method :__rh_raw_perform_later, :perform_later
          define_singleton_method(:perform_later) do |*args, **kwargs|
            if !_rh_hold_for_test_adapter? && ActiveJob.drain_registered && !rh_has_lifecycle_hooks? &&
               instance_method(:serialize).owner == ActiveJob::ConcurrencyControls
              return kwargs.empty? ? __rh_raw_perform_later(*args) : __rh_raw_perform_later(*args, **kwargs)
            end
            job = kwargs.empty? ? new(*args) : new(*args, **kwargs)
            job.instance_variable_set(:@_rh_raw_args, args)
            job.instance_variable_set(:@_rh_raw_kwargs, kwargs)
            job.enqueue
          end
        ensure
          @_rh_wrapping_perform_later = false
        end
      elsif meth == :perform_later_with && self != ActiveJob::Base && !singleton_class.method_defined?(:__rh_raw_perform_later_with, false)
        @_rh_wrapping_perform_later = true
        begin
          singleton_class.alias_method :__rh_raw_perform_later_with, :perform_later_with
          define_singleton_method(:perform_later_with) do |at, queue, *args, **kwargs|
            if !_rh_hold_for_test_adapter? && ActiveJob.drain_registered && !rh_has_lifecycle_hooks? &&
               instance_method(:serialize).owner == ActiveJob::ConcurrencyControls
              return kwargs.empty? ? __rh_raw_perform_later_with(at, queue, *args) : __rh_raw_perform_later_with(at, queue, *args, **kwargs)
            end
            job = kwargs.empty? ? new(*args) : new(*args, **kwargs)
            job.instance_variable_set(:@_rh_raw_args, args)
            job.instance_variable_set(:@_rh_raw_kwargs, kwargs)
            opts = {}
            opts[:wait_until] = Time.at(at) if at && at.to_f > 0.0
            opts[:queue] = queue if queue && !queue.to_s.empty?
            job.enqueue(opts)
          end
        ensure
          @_rh_wrapping_perform_later = false
        end
      end
    end

    def self.inherited(subclass)
      super
      unless subclass.ancestors.take_while { |a| a != subclass }.include?(ActiveJob::ErrorHandling)
        subclass.prepend(ActiveJob::ErrorHandling)
      end
    end
  end
end

if defined?(ActiveStorage::PurgeJob)
  ActiveStorage::PurgeJob.class_eval do
    attr_accessor :arguments, :executions, :exception_executions
    singleton_class.prepend(ActiveJob::ClassErrorHandling)
    prepend ActiveJob::ErrorHandling unless ancestors.take_while { |a| a != self }.include?(ActiveJob::ErrorHandling)
  end
end

# CRuby `Rails::Executor`: loaded after `runtime/rails_executor.rb` so we
# track explicit `executor.wrap` nesting depth rather than `Db.in_lease?`
# (which is always true inside transactional unit tests), and reset
# `CurrentAttributes` when exiting the outermost wrap, matching Rails.
if defined?(Rails::Executor)
  module Rails
    class Executor
      def active?
        (Thread.current[:__rh_executor_depth] || 0) > 0
      end

      def wrap
        depth = Thread.current[:__rh_executor_depth] || 0
        Thread.current[:__rh_executor_depth] = depth + 1
        begin
          if Db.in_lease?
            yield
          else
            Db.with_connection { yield }
          end
        ensure
          Thread.current[:__rh_executor_depth] = depth
          if depth == 0 && defined?(ActiveSupport) && ActiveSupport.respond_to?(:reset_current_attributes!)
            ActiveSupport.reset_current_attributes!
          end
        end
      end
    end
  end
end

module ActionMailer
  if defined?(ActiveJob::Base) && !const_defined?(:MailDeliveryJob, false)
    class MailDeliveryJob < ActiveJob::Base
      def perform(mailer, mail_method, delivery_method, args: [], kwargs: nil, params: nil)
        klass = Object.const_get(mailer.to_s)
        target = params ? klass.with(params) : klass
        message = if kwargs && !kwargs.empty?
          target.public_send(mail_method, *args, **kwargs)
        else
          target.public_send(mail_method, *args)
        end
        message.public_send(delivery_method)
      end
    end
  end
end
