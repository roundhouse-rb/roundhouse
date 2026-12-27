# Writes `rails.txt`: what Ruby's csv answers for the same class.
require_relative "../rails_oracle"
RailsOracle.activate("activesupport")
require "active_support/all"
%w[intake probe].each { |file| load File.join(__dir__, "#{file}.rb") }
File.write(File.join(__dir__, "rails.txt"), LINES.join("\n") + "\n")
