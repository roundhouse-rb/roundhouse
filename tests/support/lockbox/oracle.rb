# Writes `rails.txt`, what the lockbox gem (2.2.0) answers for the same models, and `gem_texts.txt`, what it encrypts. Reads
# back what our runtime encrypts.
require_relative "../rails_oracle"
gem "lockbox", "2.2.0"
RailsOracle.activate("activerecord", sqlite3: ">= 2.9")
require "active_support/all"
require "active_record"
key = "0f" * 32
module Lockbox; end
Ours = Module.new { module_eval(File.read(File.join(__dir__, "../../../runtime/gems/lockbox/lockbox.rb"))) }::Lockbox
Ours.master_key = key
Object.send(:remove_const, :Lockbox)
require "lockbox"
ActiveRecord::Base.extend(Lockbox::Model) unless ActiveRecord::Base.respond_to?(:has_encrypted)
Lockbox.master_key = key
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Schema.verbose = false
class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
%w[schema account keeper].each { |file| load File.join(__dir__, "#{file}.rb") }
texts = ["from the gem", "fr\u00f6m \u6f22\u5b57", "a" * 500]
texts.each do |text|
  back = Account.decrypt_secret_ciphertext(Ours.encrypt_text("accounts", "secret_ciphertext", text))
  raise "the gem reads #{back.inspect} for #{text.inspect}" unless back == text
end
GEM_TEXTS = texts.map { |text| Account.generate_secret_ciphertext(text) }
File.write(File.join(__dir__, "gem_texts.txt"), GEM_TEXTS.join("\n") + "\n")
load File.join(__dir__, "probe.rb")
File.write(File.join(__dir__, "rails.txt"), LINES.join("\n") + "\n")
