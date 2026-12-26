# file app/models/application_record.rb
class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
# file app/controllers/application_controller.rb
class ApplicationController < ActionController::Base
end
# file app/models/gate.rb
class Gate
  class BadRequest < StandardError; end
  class Missing < StandardError; end
  def own = raise(BadRequest.new("own"))
end
# file app/models/side_gate.rb
class SideGate < Gate
  def inherited = raise(BadRequest, "inherited")
end
# file app/models/errors_of.rb
module ErrorsOf
  class Late < StandardError; end
  def late = raise(Late.new("late"))
end
# file app/models/shop.rb
class Shop < ApplicationRecord
  include ErrorsOf
  def mixed_in = raise(Late.new("mixed in"))
  def new_with = raise(BadRequest.new("lost"))
  def two_args = raise(BadRequest, "lost")
  def bare = raise(Missing)
  def guarded(on)
    raise BadRequest.new("lost") if on
    "went on"
  end
  def argument_first(log)
    raise BadRequest.new(log << "asked")
  end
  def rescued
    raise Missing.new("lost")
  rescue ArgumentError
    "wrong"
  rescue => e
    "rescued #{e.class}"
  end
end
# file app/models/depot.rb
module Depot
  class Closed < StandardError; end
end
# file app/models/depot/desk.rb
module Depot
  class Desk
    def shut = raise(Closed.new("shut"))
  end
end
# file app/jobs/count_job.rb
class CountJob
  def perform = raise(Closed.new("lost"))
  def self.perform_all = raise(Closed.new("lost"))
end
# file app/models/asker.rb
class Asker
  def self.told
    yield.inspect
  rescue StandardError => e
    "#{e.class}: #{e.message}"
  end

  def self.asked
    shop = Shop.new
    log = []
    [
      told { Gate.new.own }, told { SideGate.new.inherited }, told { shop.late }, told { shop.mixed_in }, told { Depot::Desk.new.shut },
      told { shop.new_with }, told { shop.two_args }, told { shop.bare }, told { shop.guarded(false) }, told { shop.guarded(true) },
      told { shop.argument_first(log) }, log.inspect, shop.rescued, told { CountJob.new.perform }, told { CountJob.perform_all }
    ]
  end
end
