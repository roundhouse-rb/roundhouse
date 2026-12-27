# With no argument, writes `gem.txt`: what the app does under the real delayed_job. With `--check`, compares the two, and has
# the gem's worker run `rows.json`, the handlers the emitted program writes: what they do is what the gem's own rows do.
require "json"
require_relative "../rails_oracle"
GEMS = { delayed_job: "4.2.0", delayed_job_active_record: "4.1.11" }.freeze
unless RailsOracle.available?("activerecord", sqlite3: ">= 2.9", **GEMS)
  puts "#{RailsOracle.label} with delayed_job 4.2.0 is not installed"
  exit 77
end
RailsOracle.activate("activerecord", sqlite3: ">= 2.9")
require "active_support/all"
require "active_record"
require "logger"
GEMS.each { |name, version| gem name.to_s, version }
require "delayed_job"
require "delayed_job_active_record"
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Schema.verbose = false
Time.zone = "UTC"
Delayed::Worker.logger = Logger.new(nil)
module Rails
  def self.env = ActiveSupport::StringInquirer.new("test")
end
%w[schema app initializer].each { |file| load File.join(__dir__, "#{file}.rb") }

def worked(handlers)
  RunLog.lines.clear
  Delayed::Job.update_all(run_at: Time.now.utc - 60)
  Delayed::Job.order(:id).zip(handlers).each { |job, handler| job.update_columns(handler: handler) }
  Delayed::Job.order(:id).each(&:invoke_job)
  RunLog.lines.dup
end

text = (Enqueuer.calls + Enqueuer.at_once).join("\n") + "\n"
file = File.join(__dir__, "gem.txt")
case ARGV[0]
when "--check"
  abort "delayed_job answers\n#{text}and gem.txt has\n#{File.read(file)}" unless File.read(file) == text
  want = worked(Enqueuer.handlers)
  got = worked(JSON.parse(File.read(File.join(__dir__, "rows.json"))))
  abort "the worker ran\n#{got.join("\n")}\nof the emitted rows, and of its own\n#{want.join("\n")}" unless got == want && got.size == 12
else
  File.write(file, text)
  puts worked(Enqueuer.handlers)
end
