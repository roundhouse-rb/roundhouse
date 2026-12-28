# frozen_string_literal: true
# Not in active_job_serialization.rb: only an app that enqueues a job object (`ReportJob.new(1).enqueue`) has its jobs carry arguments (`project::apply_job_instances`).
module JobRegistry
  # >>> generated: job-instances
  def self.queue_name_of(job_class)
    "default"
  end

  def self.adapter_of(job_class)
    ""
  end

  def self.keywords?(job_class)
    false
  end

  def self.enqueues_after_commit?(job_class)
    false
  end

  def self.accepts?(job_class, args)
    false
  end
  # <<< generated: job-instances
end

module ActiveJob
  def self.keeps_jobs
    false
  end

  def self.enqueue_job_object(job, at, queue, json)
    enqueue_payload_at_on(at, queue, json)
  end

  # Not queued for the drain to misread: a payload is read back by the types the calls in the app's code pass.
  def self.check_payload(job)
    name = job.class.name.to_s
    unless JobRegistry.accepts?(name, job.arguments)
      raise ActiveJob::SerializationError, name + " can't be queued with " + job.arguments.inspect + ": no call in the app's code gives its perform arguments of these types"
    end
    nil
  end

  def self.enqueue_instance(job)
    check_payload(job)
    name = job.class.name.to_s
    time = job.scheduled_at
    at = time.nil? ? 0.0 : time.to_f
    queue = job.queue_name.to_s
    json = Payload.of(job)
    adapter = JobRegistry.adapter_of(name)
    record_performed(name)
    if adapter == "test" || (adapter == "" && enqueue_only)
      hold_at(name, at, -> { perform_instance(name, json)
      nil })
    elsif adapter == "inline" || !(drain_registered || keeps_jobs)
      perform_instance(name, json)
    elsif JobRegistry.enqueues_after_commit?(name)
      enqueue_payload_after_commit_at_on(at, queue, json)
    else
      enqueue_job_object(job, at, queue, json)
    end
    nil
  end

  # Not `perform_payload`: what the job raises reaches the caller here, as from `perform_later` run inline or held.
  def self.perform_instance(name, json)
    job = JSON.parse(json)
    JobRegistry.perform(name, job["arguments"], job)
    nil
  end

  class Base
    def self.queue_adapter_name
      own = JobRegistry.adapter_of(name.to_s)
      own == "" ? Rails.application.active_job_queue_adapter : own
    end

    def initialize(*arguments)
      @arguments = arguments
    end

    def job_id
      @job_id ||= SecureRandom.uuid
    end

    def queue_name
      @queue_name ||= JobRegistry.queue_name_of(self.class.name.to_s)
    end

    def executions
      @executions.nil? ? 0 : @executions
    end

    def arguments
      json = @arguments_json
      unless json.nil? || @arguments_taken == true
        @arguments = Arguments.deserialize(JSON.parse(json))
        @arguments_json = nil
      end
      @arguments
    end

    def arguments=(values)
      @arguments_json = nil
      @arguments = values
    end

    # Not written when the job is built: what a callback, or the caller, changes in the arguments before the enqueue counts.
    def arguments_json
      json = @arguments_json
      # Not the JSON a performing job was read from: `perform` may have changed the arguments it enqueues again.
      return json unless json.nil? || @arguments_taken == true
      args = @arguments
      last = args.last
      if last.is_a?(Hash) && JobRegistry.keywords?(self.class.name.to_s)
        args = args[0...-1] + [Arguments.ruby2_keywords_hash(last)]
      end
      JSON.generate(Arguments.serialize(args))
    end

    def enqueue(options = {})
      set(options)
      enqueue_in_callbacks
    end

    def enqueue_with(at, queue)
      @scheduled_at = Time.at(at) if at > 0.0
      @queue_name = queue unless queue == ""
      enqueue_in_callbacks
    end

    def enqueue_in_callbacks
      @successfully_enqueued = false
      _run_enqueue_callbacks do
        @enqueued_at = Time.now.utc
        ActiveJob.enqueue_instance(self)
        @successfully_enqueued = true
      end
      @successfully_enqueued == true ? self : false
    end

    def run_callbacks(kind)
      if kind == :enqueue
        _run_enqueue_callbacks { yield }
      else
        yield
      end
    end

    def _run_enqueue_callbacks
      yield
    end
  end
end
