# Writes `rails.txt`: what Rails answers for the same classes.
require_relative "../rails_oracle"
RailsOracle.activate("activerecord", sqlite3: ">= 2.9")
require "active_support/all"
require "active_record"
gem "actionpack", ActiveRecord::VERSION::STRING
require "action_controller"
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Schema.verbose = false
ActiveRecord::Schema.define { create_table(:shops) { |t| t.string :name } }
load File.join(__dir__, "app.rb")
File.write(File.join(__dir__, "rails.txt"), Asker.asked.join("\n") + "\n")
