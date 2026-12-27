# file app/models/application_record.rb
class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
# file app/models/run_log.rb
class RunLog
  @lines = []

  def self.lines = @lines

  def self.add(line)
    @lines << line
    nil
  end
end
# file app/models/document.rb
class Document < ApplicationRecord
  def scrape = RunLog.add("scrape #{name}")
  def tag(word, times, opts) = RunLog.add("tag #{name} #{word.inspect} #{times.inspect} #{opts[:deep].inspect}")
  def join(other, list) = RunLog.add("join #{name} #{other.name} #{list.inspect}")
  def later = delay(queue: "own").scrape
  def self.collect(count, mode) = RunLog.add("collect #{count.inspect} #{mode.inspect}")
  def self.later_all = delay.collect(3, :all)
  def self.later_self = self.delay.collect(4, :self)
end
# file app/models/admin/document.rb
module Admin
  class Document < ApplicationRecord
    self.table_name = "documents"

    def self.collect(count, mode) = RunLog.add("admin #{count.inspect} #{mode.inspect}")
    def self.nested = Document.delay.collect(5, :in)
  end
end
# file app/models/enqueuer.rb
class Enqueuer
  def self.told
    yield
  rescue StandardError => e
    "#{e.class}: #{e.message}"
  end

  def self.evaluated(record)
    RunLog.add("evaluated")
    record
  end

  def self.noted(what, value)
    RunLog.add(what)
    value
  end

  # What each call adds to the table, as the worker's queries see it.
  def self.calls
    one = Document.create!(name: "one")
    two = Document.create!(name: "it's: \"two\"\n# é")
    one.delay.scrape
    two.delay(queue: "low", priority: 7, run_at: Time.utc(2020, 1, 2)).tag("a: b", 1.5, { deep: [nil, true, "x"] })
    one.delay.join(two, [1, [:two, "three"], {}])
    Document.delay.collect(-2, :"odd mode")
    evaluated(one).delay.scrape
    evaluated(one).delay(priority: noted("option", 1)).join(noted("argument", two), [])
    one.later
    Document.later_all
    Document.later_self
    Admin::Document.nested
    queue = "low"
    one.delay(queue: queue).join(two, [queue = "own", "\u0080\u009f"])
    job = Document.delay(priority: 3).collect(0, nil)
    [
      RunLog.lines.inspect,
      Delayed::Job.order(:id).map { |j| [j.queue, j.priority, j.attempts, j.run_at.nil?, j.locked_by] }.inspect,
      [job.id == Delayed::Job.maximum(:id), job.priority].inspect,
      told { Document.new(name: "new").delay.scrape.id.to_s }[0, 58],
      [Delayed::Worker.max_run_time, Delayed::Worker.max_attempts, Delayed::Worker.default_queue_name, Delayed::Worker.destroy_failed_jobs].inspect
    ]
  end

  # `delay_jobs` off: made at once, no row.
  def self.at_once
    before = Delayed::Job.count
    RunLog.lines.clear
    Delayed::Worker.delay_jobs = false
    job = Document.order(:id).first.delay.tag("now", 1, { deep: 2 })
    Document.delay.collect(9, "x")
    Delayed::Worker.delay_jobs = ->(delayed) { delayed.priority > 100 }
    Document.delay(priority: 1).collect(8, "proc")
    @count = 1
    Delayed::Worker.delay_jobs = ->(_delayed) { (@count = 9) == 0 }
    Document.delay.collect(@count, "kept")
    Delayed::Worker.delay_jobs = true
    [RunLog.lines.inspect, (Delayed::Job.count - before).to_s, job.id.inspect]
  end

  def self.handlers = Delayed::Job.order(:id).map(&:handler)
end
