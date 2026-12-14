# frozen_string_literal: true
# The Rails side of the view probes of tests/support/differential_probes.rs: what ActionView writes.
#
#   ruby differential_probes_view_oracle.rb <cells.json>
#
# Input: {"partials": {"<path under app/views>": "<ERB>"}, "query": "<QUERY_STRING>", "user_agent": "...",
# "cells": [{"id", "path", "tuples", "fragments"}]}, each fragment the cell's ERB on one of its tuples.
# Each fragment is rendered on a request of its own (GET <path>?<query>, served in process) by a
# controller of a `config.load_defaults 8.1` application with a cookie session, as the blog's, so the
# helpers write what a new app's views write. A tuple whose fragment raises, or answers other than
# 200, is dropped.
#
# Output, one JSON document on stdout: {"<id>": {"tuples": [...], "answers": [<HTML>...]}} for the
# cells with a kept tuple. Exit 3, with the reason on stderr, when the Rails components are not installed.
require "json"
require "fileutils"
require "logger"
require "tmpdir"
require_relative "rails_oracle"

COMPONENTS = %w[activesupport actionpack actionview railties].freeze
COMPONENTS.each do |c|
  next if RailsOracle.available?(c)
  warn "#{RailsOracle.label}: #{c} is not installed"
  exit 3
end
RailsOracle.activate(*COMPONENTS)
require "rails"
require "action_controller/railtie"
require "action_view/railtie"

input = JSON.parse(File.read(ARGV.fetch(0)))
VIEWS = Dir.mktmpdir("differential-probes-views")
at_exit { FileUtils.remove_entry(VIEWS) }
input.fetch("partials").each do |path, erb|
  full = File.join(VIEWS, path)
  FileUtils.mkdir_p(File.dirname(full))
  File.write(full, erb)
end

class ViewOracle < Rails::Application
  config.load_defaults 8.1
  # A test's own key, as rails_session_oracle.rb's: it signs the oracle's session cookie, nothing else.
  config.secret_key_base = "roundhouse-differential-probes-view-oracle"
  config.eager_load = false
  config.logger = Logger.new(nil)
  config.session_store :cookie_store, key: "_blog_session"
  config.hosts.clear
  # A raise reaches the caller, which drops the tuple, instead of an error page compared as HTML.
  config.action_dispatch.show_exceptions = :none
  routes.append { get "/fz/:cell" => "fz#show" }
end
ViewOracle.initialize!

# One action renders every cell, at the cell's own path; its ERB comes with the request.
class FzController < ActionController::Base
  layout false

  def show
    render inline: request.get_header("fz.template")
  end
end
FzController.prepend_view_path(VIEWS)

out = {}
input.fetch("cells").each do |cell|
  kept = cell.fetch("tuples").zip(cell.fetch("fragments")).filter_map do |tuple, erb|
    env = Rack::MockRequest.env_for(
      "#{cell.fetch('path')}?#{input.fetch('query')}",
      "HTTP_USER_AGENT" => input.fetch("user_agent"),
      "fz.template" => erb,
    )
    status, _headers, body = ViewOracle.call(env)
    html = +""
    body.each { |part| html << part }
    body.close if body.respond_to?(:close)
    [tuple, html] if status == 200
  rescue StandardError, SyntaxError
    nil
  end
  next if kept.empty?
  out[cell.fetch("id").to_s] = { "tuples" => kept.map(&:first), "answers" => kept.map(&:last) }
end
puts JSON.generate(out)
