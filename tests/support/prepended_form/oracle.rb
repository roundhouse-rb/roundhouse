# Writes `rails.txt`: what Rails' ActiveModel answers for the same classes.
require_relative "../rails_oracle"
RailsOracle.activate("activemodel")
require "active_support/all"
require "active_model"
%w[forms bare probe].each { |file| load File.join(__dir__, "#{file}.rb") }
File.write(File.join(__dir__, "rails.txt"), LINES.join("\n") + "\n")
