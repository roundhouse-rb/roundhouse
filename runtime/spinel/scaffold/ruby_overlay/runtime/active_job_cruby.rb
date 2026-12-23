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
  @drain_pid = nil
  @drain_mutex = Mutex.new
  @wake = nil
  @serving = false
  @recurring_pid = nil

  def self.drain_in_background!
    register_drain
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
    loop do
      # Until something is enqueued, or the soonest scheduled job is due.
      due_in = next_due_in
      due_in < 0.0 ? wake.pop : wake.pop(timeout: due_in)
      wake.clear
      begin
        Db.with_connection { promote_due } if next_due_in == 0.0
        Db.with_connection { drain } while pending_count > 0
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
  class << self
    alias_method :perform_held_without_deserialization_flag, :perform_held
    alias_method :hold_at_without_deserialization_flag, :hold_at
    alias_method :enqueue_on_without_deserialization_flag, :enqueue_on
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

  # Prepended onto every ActiveJob::Base subclass on CRuby so `discard_on` and
  # `retry_on` policies and enqueued-argument deserialization run around
  # `perform` for both `perform_now` and `perform_later`.
  module ErrorHandling
    def perform(*args, **kwargs)
      return super if @_rh_in_perform
      @_rh_in_perform = true
      enqueued = Fiber[:rh_performing_enqueued_job]
      Fiber[:rh_performing_enqueued_job] = false
      retry_state = Fiber[:rh_job_retry_state]
      if retry_state
        Fiber[:rh_job_retry_state] = nil
        if @executions.nil?
          @executions = retry_state[:executions] unless retry_state[:executions].nil?
          @exception_executions = retry_state[:exception_executions].dup if retry_state[:exception_executions].is_a?(Hash)
        end
      end
      @arguments = kwargs.empty? ? args : (args + [kwargs])
      @executions = 1 if @executions.nil?
      @exception_executions = {} if @exception_executions.nil?
      begin
        if enqueued
          args = args.map { |a| ActiveJob.rh_deserialize_enqueued_arg(a) }
          kwargs = kwargs.transform_values { |v| ActiveJob.rh_deserialize_enqueued_arg(v) } unless kwargs.empty?
          @arguments = kwargs.empty? ? args : (args + [kwargs])
        end
        if kwargs.empty?
          super(*args)
        else
          super(*args, **kwargs)
        end
      rescue Exception => e
        self.class.rh_handle_job_error(self, e, args, kwargs)
      ensure
        Fiber[:rh_performing_enqueued_job] = enqueued
        @_rh_in_perform = false
      end
    end
  end

  # Prepended onto `ActiveJob::Base.singleton_class` after `solid_queue_runner`
  # loads so serialized retry counters (`executions`, `exception_executions`)
  # flow from the claimed Solid Queue payload into the instantiated job.
  module SolidQueueRetryState
    def execute(job_data)
      prev_retry = Fiber[:rh_job_retry_state]
      if job_data.is_a?(Hash) && (job_data.key?("executions") || job_data.key?("exception_executions"))
        execs = job_data["executions"]
        exc_execs = job_data["exception_executions"]
        Fiber[:rh_job_retry_state] = {
          executions: execs.nil? ? nil : execs.to_i,
          exception_executions: exc_execs.is_a?(Hash) ? exc_execs : nil
        }
      end
      super
    ensure
      Fiber[:rh_job_retry_state] = prev_retry
    end
  end

  module ClassErrorHandling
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

    def rh_enqueue_solid_queue_retry(queue_name, at, next_exec, next_exc_execs, args, kwargs)
      return false unless defined?(SolidQueue::Job) && defined?(JobRegistry) && ActiveJob.respond_to?(:enqueue_payload_on)
      return false unless kwargs.empty?
      meth = rh_payload_method_name
      return false unless JobRegistry.respond_to?(meth)
      raw = JobRegistry.public_send(meth, *args)
      data = JSON.parse(raw)
      data["executions"] = next_exec
      data["exception_executions"] = next_exc_execs
      data["queue_name"] = queue_name
      data["scheduled_at"] = Time.at(at).utc.iso8601(9)
      ActiveJob.enqueue_payload_on(queue_name, JSON.generate(data))
      true
    end

    def rh_handle_job_error(job, error, args, kwargs)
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
        retry_proc = -> {
          retried = new
          retried.executions = next_exec
          retried.exception_executions = next_counts.dup
          if kwargs.empty?
            retried.perform(*args)
          else
            retried.perform(*args, **kwargs)
          end
          nil
        }
        at = ActiveJob.clock + delay
        queue_name = (handler[:queue] || "default").to_s
        if ActiveJob.enqueue_only
          ActiveJob.record_performed(name)
          ActiveJob.hold_at(name, at, retry_proc)
        elsif ActiveJob.drain_registered
          ActiveJob.record_performed(name)
          unless rh_enqueue_solid_queue_retry(queue_name, at, next_exec, next_counts, args, kwargs)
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

  class Base
    attr_accessor :arguments, :executions, :exception_executions
    singleton_class.prepend(ActiveJob::ClassErrorHandling)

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
