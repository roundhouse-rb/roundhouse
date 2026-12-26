# Writes `rails.txt`: what the closure_tree gem (9.8.0) answers for the same models.
require_relative "../rails_oracle"
RailsOracle.activate("activerecord", sqlite3: ">= 2.9")
gem "closure_tree", "9.8.0"
require "active_support/all"
require "active_record"
require "closure_tree"
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Schema.verbose = false
class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
%w[schema book region shelf probe].each { |file| load File.join(__dir__, "#{file}.rb") }
File.write(File.join(__dir__, "rails.txt"), LINES.join("\n") + "\n")
