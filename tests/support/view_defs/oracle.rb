# Writes `rails.html`: what Rails renders of the template beside it.
require_relative "../rails_oracle"
RailsOracle.activate("actionview")
require "active_support/all"
require "action_view"
view = ActionView::Base.with_empty_template_cache.with_view_paths([__dir__], { names: %w[ann <bo> cy di] })
File.write(File.join(__dir__, "rails.html"), view.render(template: "index").gsub(/\n+/, "\n"))
