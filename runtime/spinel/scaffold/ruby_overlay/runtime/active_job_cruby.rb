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
end
