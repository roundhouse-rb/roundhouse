# With no argument, writes `gem.txt`: what audited 5.8.0 does with the app. With `--check`, compares.
require_relative "../rails_oracle"
unless RailsOracle.available?("activerecord", "railties", "actionpack", sqlite3: ">= 2.9", audited: "5.8.0")
  puts "#{RailsOracle.label} with audited 5.8.0 is not installed"
  exit 77
end
RailsOracle.activate("activerecord", "railties", "actionpack", sqlite3: ">= 2.9")
require "rails"
require "active_record"
gem "audited", "5.8.0"
require "audited"
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Schema.verbose = false
Time.zone = "UTC"
Audited.config { |config| config.audit_class = "ShopAudit" }
%w[schema app].each { |file| load File.join(__dir__, "#{file}.rb") }
text = (Recorder.changes + Recorder.redacted + Recorder.keyed + Recorder.readers).join("\n") + "\n"
file = File.join(__dir__, "gem.txt")
if ARGV[0] == "--check"
  abort "audited answers\n#{text}and gem.txt has\n#{File.read(file)}" unless File.read(file) == text
else
  File.write(file, text)
end
