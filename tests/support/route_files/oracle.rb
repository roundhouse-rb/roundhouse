require_relative "../rails_oracle"
unless RailsOracle.available?("railties", "actionpack", minitest: ">= 5.1")
  warn "skipping #{RailsOracle.label}: railties, actionpack and minitest are required"
  exit 77
end
RailsOracle.activate("railties", "actionpack", minitest: ">= 5.1")
require "rails"
require "action_controller/railtie"
require "rack/mock"
require "json"
require "tmpdir"
require "fileutils"

here = __dir__
root = Dir.mktmpdir("route-files")
at_exit { FileUtils.rm_rf(root) }
FileUtils.mkdir_p(File.join(root, "config/routes/api"))
FileUtils.mkdir_p(File.join(root, "config/routes/zz"))
File.write(File.join(root, "config/routes.rb"), "#{File.read(File.join(here, "route_constants.rb"))}Rails.application.routes.draw do\n#{File.read(File.join(here, "routes.rb")).sub(/^  root .*\n/, "")}end\n")
FileUtils.cp(File.join(here, "api_v1.rb"), File.join(root, "config/routes/api/v1.rb"))
FileUtils.cp(File.join(here, "zz.rb"), File.join(root, "config/routes/zz.rb"))
FileUtils.cp(File.join(here, "zz_a.rb"), File.join(root, "config/routes/zz/a.rb"))
FileUtils.cp(File.join(here, "hidden.rb"), File.join(root, "config/routes/.hidden.rb"))
%w[priority listed never].each { |name| FileUtils.cp(File.join(here, "#{name}.rb"), File.join(root, "config/#{name}.rb")) }

class RouteFilesApplication < Rails::Application
  config.load_defaults 8.1
  config.eager_load = false
  config.secret_key_base = "route-files-synthetic-control"
  config.hosts.clear
  config.logger = Logger.new(File::NULL)
end
RouteFilesApplication.config.root = root
# The lines the emitted app's application.rb carries, run in the class body as Rails does.
RouteFilesApplication.class_eval(File.read(File.join(here, "application_lines.rb")).gsub("Rails.root", "Pathname(root)"))
RouteFilesApplication.initialize!
class ApplicationController < ActionController::Base; end
require_relative "controller"
require_relative "api_controller"

expected = JSON.parse(File.read(File.join(here, "expected.json")))
actual = expected.to_h do |key, _|
  path, accept = key.split("|", 2)
  response = Rack::MockRequest.new(RouteFilesApplication).get(path, accept ? { "HTTP_ACCEPT" => accept } : {})
  [key, [response.status, response.status == 200 ? response.body : ""]]
end
raise "route files: #{actual.inspect}" unless actual == expected
puts "Rails route files contract passed"
