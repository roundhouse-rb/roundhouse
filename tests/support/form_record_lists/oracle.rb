# What the Rails oracle (8.1.4 by default, `RH_RAILS_ORACLE`) renders for `_list_form` handed a record list two ways:
# `[:admin, article]` and `[article]`, for a persisted and a new article.
#
#   ruby tests/support/form_record_lists/oracle.rb > tests/support/form_record_lists/expected.txt
require_relative "../rails_oracle"
COMPONENTS = ["railties", "actionpack", "actionview", "activerecord"].freeze
abort "#{RailsOracle.label}: railties, actionpack, actionview, activerecord, sqlite3 not all installed" unless RailsOracle.available?(*COMPONENTS, sqlite3: ">= 2.9")
RailsOracle.activate(*COMPONENTS, sqlite3: ">= 2.9")
require "rails"
require "action_controller/railtie"
require "active_record"
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Schema.verbose = false
ActiveRecord::Schema.define { create_table(:articles) { |t| t.string :title } }
class Article < ActiveRecord::Base; end
class OracleApp < Rails::Application
  config.load_defaults 8.1
  config.root = __dir__
  config.eager_load = false
  config.secret_key_base = "x" * 64
  config.logger = Logger.new(nil)
  routes.append do
    resources :articles
    namespace(:admin) { resources :articles }
  end
end
Rails.application.initialize!
class ApplicationController < ActionController::Base; end
ActionController::Base.prepend_view_path(File.join(__dir__, "views"))
saved = Article.create!(title: "T")
controller = ApplicationController.new
controller.request = ActionDispatch::TestRequest.create
view = controller.view_context
[[[:admin, saved], "admin persisted"], [[saved], "plain persisted"], [[:admin, Article.new], "admin new"], [[Article.new], "plain new"]].each do |model, label|
  html = view.render(partial: "articles/list_form", locals: { model: model })
  puts "#{label}: #{html.gsub(/<input type="hidden" name="authenticity_token"[^>]*>/, "").strip}"
end
# A view's own local holding the list, reassigned under a condition.
[["T", "local admin"], ["P", "local plain"]].each do |title, label|
  record = Article.create!(title: title)
  view.assign(article: record)
  html = view.render(template: "articles/local_list")
  puts "#{label}: #{html.gsub(/<input type="hidden" name="authenticity_token"[^>]*>/, "").gsub(%r{/#{record.id}"}, "/ID\"").strip}"
end
