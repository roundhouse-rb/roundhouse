# An overlay's own app under the Rails the tests compare with (`Overlay::requests_under_rails`): its models,
# controllers, views, routes and schema as written, over an in-memory SQLite database. Usage: rails_app.rb APP_DIR,
# with {"gems" => {name => version}, "setup" => ruby, "requests" => [[path, query]]} on stdin. Prints a JSON line for
# each request: [status, body], or [error class, its cause's class, its message's first line].
require "json"
require_relative "rails_oracle"
input = JSON.parse($stdin.read)
gems = input.fetch("gems").transform_keys(&:to_sym)
components = %w[railties actionpack actionview activerecord]
exit 77 unless RailsOracle.available?(*components, **gems, sqlite3: ">= 2.9")
RailsOracle.activate(*components, **gems, sqlite3: ">= 2.9")
require "rails"
require "active_record"
require "action_controller/railtie"
require "rack/mock"
gems.each_key { |name| require name.to_s }

class ComparedApp < Rails::Application
  config.root = File.expand_path(ARGV.fetch(0))
  config.eager_load = false
  config.secret_key_base = "compared-app"
  config.hosts.clear
  config.logger = Logger.new(File::NULL)
  config.consider_all_requests_local = false
  # An error is what the comparison reads, not its page.
  config.action_dispatch.show_exceptions = :none
end
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Schema.verbose = false
ComparedApp.initialize!
load File.join(Rails.root, "db/schema.rb")
eval(input.fetch("setup"), TOPLEVEL_BINDING)

input.fetch("requests").each do |path, query|
  status, _, body = ComparedApp.call(Rack::MockRequest.env_for("#{path}?#{query}"))
  text = +""
  body.each { |part| text << part }
  puts JSON.generate([status, text])
rescue => e
  puts JSON.generate([e.class.name, e.cause&.class&.name, e.message.lines.first.to_s.strip])
end
