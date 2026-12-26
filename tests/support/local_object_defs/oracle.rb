# Writes `rails.txt`: what the same classes answer under Rails' ActiveModel.
require_relative "../rails_oracle"
RailsOracle.activate("activemodel")
require "active_support/all"
require "active_model"
%w[forms parts probe].each { |file| load File.join(__dir__, "#{file}.rb") }
File.write(File.join(__dir__, "rails.txt"), LINES.join("\n") + "\n")
