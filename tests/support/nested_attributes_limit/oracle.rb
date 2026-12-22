# What activerecord (RailsOracle, 8.1.4 by default) prints for script.rb with limit: declarations:
#   ruby tests/support/nested_attributes_limit/oracle.rb
require_relative "../rails_oracle"
RailsOracle.activate("activerecord", sqlite3: ">= 2.9")
require "active_record"
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Schema.verbose = false
ActiveRecord::Schema.define do
  create_table(:articles) { |t| t.string :title; t.text :body }
  create_table(:comments) { |t| t.integer :article_id; t.string :commenter; t.string :body }
end
class Comment < ActiveRecord::Base; end
class Article < ActiveRecord::Base
  COMMENT_LIMITS = [1, 2]
  has_many :comments
  has_many :notes, class_name: "Comment"
  accepts_nested_attributes_for :comments, limit: COMMENT_LIMITS.size
  accepts_nested_attributes_for :notes, limit: :note_limit
  def note_limit
    1
  end
end
load File.join(__dir__, "script.rb")
