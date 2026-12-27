# frozen_string_literal: true

# delayed_job 4.2's enqueue side: the settings, and a row of `delayed_jobs` that the gem's own worker loads and runs.
# The worker itself, its plugins and its lifecycle are the gem's.
module Delayed
  class Worker
    @default_queue_name = nil
    @destroy_failed_jobs = true

    # As the gem's, which leaves the two above as they are.
    def self.reset
      @max_attempts = 25
      # `4.hours`, as an Integer.
      @max_run_time = 14_400
      @default_priority = 0
      @delay_jobs = true
      @queue_attributes = {}
      @sleep_delay = 5
      @read_ahead = 5
      nil
    end
    reset

    def self.max_attempts = @max_attempts

    def self.max_attempts=(value)
      @max_attempts = value
    end

    def self.max_run_time = @max_run_time

    def self.max_run_time=(value)
      @max_run_time = value
    end

    def self.default_priority = @default_priority

    def self.default_priority=(value)
      @default_priority = value
    end

    def self.default_queue_name = @default_queue_name

    def self.default_queue_name=(value)
      @default_queue_name = value
    end

    def self.delay_jobs = @delay_jobs

    def self.delay_jobs=(value)
      @delay_jobs = value
    end

    def self.queue_attributes = @queue_attributes

    def self.queue_attributes=(value)
      @queue_attributes = value
    end

    # The priority `queue_attributes` gives the queue, whose names and keys are Strings or Symbols alike.
    def self.queue_priority(queue)
      found = nil
      @queue_attributes.each do |name, attributes|
        found = attributes[:priority] || attributes["priority"] if name.to_s == queue
      end
      found
    end

    def self.delay_job?(job)
      answer = @delay_jobs
      return answer ? true : false unless answer.is_a?(Proc)

      (answer.arity == 1 ? answer.call(job) : answer.call) ? true : false
    end

    def self.destroy_failed_jobs = @destroy_failed_jobs

    def self.destroy_failed_jobs=(value)
      @destroy_failed_jobs = value
    end

    def self.sleep_delay = @sleep_delay

    def self.sleep_delay=(value)
      @sleep_delay = value
    end

    def self.read_ahead = @read_ahead

    def self.read_ahead=(value)
      @read_ahead = value
    end
  end

  # What Psych reads back as the call: the worker finds a record again by its key (`!ruby/ActiveRecord:`, the gem's older
  # tag, which `Delayed::PsychExt` still loads).
  module Handler
    PLAIN_SYMBOL = /\A[A-Za-z_][A-Za-z0-9_]*[?!]?\z/

    def self.of_record(record, method_name, args)
      raise ArgumentError, "job cannot be created for non-persisted record: #{record.inspect}" unless record.persisted?

      write(node(record, "  "), method_name, args)
    end

    def self.of_class(name, method_name, args)
      write(" !ruby/class '#{name}'\n", method_name, args)
    end

    def self.write(object, method_name, args)
      "--- !ruby/object:Delayed::PerformableMethod\nobject:#{object}method_name: #{symbol(method_name)}\nargs:#{node(args, "")}"
    end

    # A value after its key or dash, with the lines under it indented by `indent`.
    def self.node(value, indent)
      if value.is_a?(Array)
        return " []\n" if value.empty?
        return "\n" + value.map { |item| "#{indent}-#{node(item, indent + "  ")}" }.join
      end
      if value.is_a?(Hash)
        return " {}\n" if value.empty?
        return "\n" + value.keys.map { |key| "#{indent}#{hash_key(key)}:#{node(value[key], indent + "  ")}" }.join
      end
      if value.is_a?(ActiveRecord::Base)
        key = value.class.primary_key.to_s
        return " !ruby/ActiveRecord:#{value.class.name}\n#{indent}attributes:\n#{indent}  #{key}: #{scalar(value.id)}\n"
      end
      " #{scalar(value)}\n"
    end

    def self.hash_key(key)
      raise ArgumentError, "delayed_job: a Hash key of #{key.class} is not written" unless key.is_a?(Symbol) || key.is_a?(String)

      scalar(key)
    end

    def self.scalar(value)
      return "null" if value.nil?
      return "true" if value == true
      return "false" if value == false
      return symbol(value) if value.is_a?(Symbol)
      return text(value) if value.is_a?(String)
      return value.to_s if value.is_a?(Integer)
      return float(value) if value.is_a?(Float)

      # Not guessed at: a Time's zone, say, would reach the worker as another.
      raise ArgumentError, "delayed_job: a #{value.class} argument is not written"
    end

    def self.float(value)
      return ".nan" if value.nan?
      return value.positive? ? ".inf" : "-.inf" if value.infinite?

      value.to_s
    end

    def self.symbol(value)
      name = value.to_s
      name.match?(PLAIN_SYMBOL) ? ":#{name}" : ":#{text(name)}"
    end

    # YAML's double-quoted text.
    def self.text(value)
      escaped = value.gsub(/["\\\u0000-\u001f\u007f-\u009f\u2028\u2029\ufeff\ufffe\uffff]/) do |char|
        case char
        when "\"" then "\\\""
        when "\\" then "\\\\"
        when "\n" then "\\n"
        when "\t" then "\\t"
        else format("\\u%04x", char.ord)
        end
      end
      "\"#{escaped}\""
    end
  end

  # `x.delay(options).m(args)`: the block is that call, made at once where `delay_jobs` is off, as the gem makes it.
  def self.enqueue_call(handler, options)
    queue = options[:queue].nil? ? Worker.default_queue_name : options[:queue].to_s
    priority = options[:priority] || Worker.queue_priority(queue) || Worker.default_priority
    job = Delayed::Job.new(
      handler: handler,
      queue: queue,
      priority: priority,
      run_at: options[:run_at]
    )
    if Worker.delay_job?(job)
      job.run_at = Time.now.utc if job.run_at.nil?
      job.save
    else
      yield
    end
    job
  end
end
