# Regenerates expected.json: what the Rails oracle (8.1.4 by default, `RH_RAILS_ORACLE`) answers for
# probes_controller.rb under each Accept header.
#
#   gem install rails
#   ruby tests/support/respond_to_nested/oracle.rb > tests/support/respond_to_nested/expected.json
require_relative "../rails_oracle"
COMPONENTS = ["railties", "actionpack", "actionview", "activerecord"].freeze
abort "#{RailsOracle.label}: railties, actionpack, actionview, activerecord, sqlite3 not all installed" unless RailsOracle.available?(*COMPONENTS, sqlite3: ">= 2.9")
RailsOracle.activate(*COMPONENTS, sqlite3: ">= 2.9")
require "rails"
require "action_controller/railtie"
require "active_record"
require "rack/mock"
require "json"

HERE = __dir__

class OracleApp < Rails::Application
  config.root = HERE
  config.eager_load = false
  config.secret_key_base = "x" * 64
  config.logger = Logger.new(nil)
  config.hosts.clear
  config.consider_all_requests_local = false
  config.action_dispatch.show_exceptions = :rescuable
  config.action_dispatch.show_detailed_exceptions = false
  routes.append do
    PROBES.each { |a| match "/probes/#{a}", to: "probes##{a}", via: [:get, :post] }
  end
end
PROBES = %w[in_block rescued first_wins registration_order conditional branch_beside none_registered two_conditionals arm_locals tx_local tx_action_local]
Rails.application.initialize!
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Schema.verbose = false
ActiveRecord::Schema.define { create_table(:articles) { |t| t.string :title } }
class Article < ActiveRecord::Base; end
class ApplicationController < ActionController::Base; end
require File.join(HERE, "probes_controller")

# label => Accept header (nil = none sent)
ACCEPTS = {
  "html"      => "text/html",
  "json"      => "application/json",
  "star"      => "*/*",
  "none"      => nil,
  "json_html" => "application/json, text/html",
  "png"       => "image/png",
  "browser"   => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"
}

client = Rack::MockRequest.new(Rails.application)
rows = []
record = lambda do |name, path, accept|
  env = {}
  env["HTTP_ACCEPT"] = accept if accept
  r = client.post(path, env)
  rows << { "name" => name, "path" => path, "accept" => accept, "status" => r.status,
            "content_type" => r.headers["content-type"], "body" => r.body }
end
PROBES.each { |a| ACCEPTS.each { |label, accept| record.call("#{a} #{label}", "/probes/#{a}", accept) } }
%w[in_block registration_order].each { |a| record.call("#{a} .json", "/probes/#{a}.json", "text/html") }
record.call("tx_action_local change html", "/probes/tx_action_local?change=1", "text/html")
puts JSON.pretty_generate(rows)
