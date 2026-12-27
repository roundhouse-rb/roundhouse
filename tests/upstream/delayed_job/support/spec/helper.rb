# frozen_string_literal: true

# In place of upstream's helper, which loads the gem: Active Record is the real one, and the settings and the row are
# runtime/gems/delayed_job's.
require "active_record"
require "active_support/all"

ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Migration.verbose = false
ActiveRecord::Schema.define do
  create_table(:stories, primary_key: :story_id) { |t| t.string :text }
  create_table :delayed_jobs do |t|
    t.integer :priority, default: 0, null: false
    t.integer :attempts, default: 0, null: false
    t.text :handler, null: false
    t.string :queue
    t.datetime :run_at
    t.timestamps null: true
  end
end

load File.join(ENV.fetch("UPSTREAM_SUITE_RUNTIME"), "gems/delayed_job/delayed_job.rb")

module Delayed
  module MessageSending; end

  class Job < ActiveRecord::Base
    self.table_name = "delayed_jobs"
  end

  # What `src/ingest/delayed_job.rs` writes for the two calls. A plain object, which it refuses, stands here as its class:
  # these specs ask what becomes of the job, not of its handler.
  class Rewritten < BasicObject
    def initialize(target, options)
      @target = target
      @options = options
    end

    def method_missing(name, *args)
      target = @target
      handler = if target.is_a?(::ActiveRecord::Base)
        ::Delayed::Handler.of_record(target, name, args)
      else
        ::Delayed::Handler.of_class((target.is_a?(::Class) ? target : target.class).name, name, args)
      end
      ::Delayed.enqueue_call(handler, @options) { target.public_send(name, *args) }
    end
  end
end

class Object
  def delay(options = {}) = Delayed::Rewritten.new(self, options)
end

class Class
  # An error where an app is compiled. Not left undefined, which would stop the file before its examples of `delay`.
  def handle_asynchronously(*) = nil
end

class Story < ActiveRecord::Base
  self.primary_key = "story_id"
end

RSpec.configure do |config|
  config.after(:each) { Delayed::Worker.reset }
  config.expect_with(:rspec) { |c| c.syntax = :expect }
end
