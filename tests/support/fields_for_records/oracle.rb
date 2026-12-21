# Regenerates rails_nested.html: what the Rails oracle (8.1.4 by default, `RH_RAILS_ORACLE`) renders for a
# `fields_for` over a nested-attributes has_many, and prints the two
# belongs_to cases `emit_and_run/fields_for_records.rs` asserts inline.
#
#   ruby tests/support/fields_for_records/oracle.rb
require_relative "../rails_oracle"
COMPONENTS = ["railties", "activerecord", "actionview"].freeze
abort "#{RailsOracle.label}: railties, activerecord, actionview, sqlite3: >= 2.9 not all installed" unless RailsOracle.available?(*COMPONENTS, sqlite3: ">= 2.9")
RailsOracle.activate(*COMPONENTS, sqlite3: ">= 2.9")
require "rails"
require "active_record"
require "action_view"
# real-blog's `load_defaults 8.1`: a hidden field writes no autocomplete.
ActionView::Base.remove_hidden_field_autocomplete = true
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord.default_timezone = :utc
ActiveRecord::Schema.verbose = false
ActiveRecord::Schema.define do
  create_table(:articles) { |t| t.string :title; t.text :body; t.time :starts_at; t.timestamps }
  create_table(:comments) { |t| t.integer :article_id; t.text :body; t.time :starts_at; t.timestamps }
end
class Article < ActiveRecord::Base
  has_many :comments
  accepts_nested_attributes_for :comments
end
class Comment < ActiveRecord::Base
  belongs_to :article
end
a = Article.create!(title: "T", body: "B", starts_at: "2000-01-01 07:30:00")
c = a.comments.create!(body: "C", starts_at: "2000-01-01 09:15:00")
view = ActionView::Base.empty
nested = view.form_with(model: a, url: "/x") { |f| f.fields_for(:comments) { |cf| cf.time_select(:starts_at) } }
from = nested.index('<input type="hidden" id="article_comments')
File.write(File.join(__dir__, "rails_nested.html"), nested[from...nested.rindex("</form>")])
# belongs_to with no nested attributes: the nested builder's object is nil unless one is given.
puts view.form_with(model: c, url: "/x") { |f| f.fields_for(:article) { |af| af.text_field(:title) } }[/<input type="text"[^>]*>/]
puts view.form_with(model: c, url: "/x") { |f| f.fields_for(:article, a) { |af| af.text_field(:title) } }[/<input type="text"[^>]*>/]
# Under that nil builder, a nested `fields_for` asks nil, and holds nil too.
puts view.form_with(model: c, url: "/x") { |f| f.fields_for(:article) { |af| af.fields_for(:comments) { |cf| cf.label(:body) + cf.text_field(:body) } } }[/<label.*?<input[^>]*>/]
