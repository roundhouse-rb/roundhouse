# Writes `rails.txt`: what Rails answers for the same models. With `--check`, compares the two instead.
require_relative "../rails_oracle"
if ARGV == ["--check"] && !RailsOracle.available?("activerecord", sqlite3: ">= 2.9")
  puts "#{RailsOracle.label} is not installed"
  exit 77
end
RailsOracle.activate("activerecord", sqlite3: ">= 2.9")
require "active_support/all"
require "active_record"
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Schema.verbose = false
%w[schema app].each { |file| load File.join(__dir__, "#{file}.rb") }
text = Runner.asked.join("\n") + "\n"
file = File.join(__dir__, "rails.txt")
if ARGV == ["--check"]
  abort "#{RailsOracle.label} answers\n#{text}and rails.txt has\n#{File.read(file)}" unless File.read(file) == text
  puts "checked"
else
  File.write(file, text)
end
