# What activerecord (RailsOracle, 8.1.4 by default) prints for script.rb over STI targets:
#   ruby tests/support/nested_attributes_sti/oracle.rb
require_relative "../rails_oracle"
RailsOracle.activate("activerecord", sqlite3: ">= 2.9")
require "active_record"
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Schema.verbose = false
ActiveRecord::Schema.define do
  create_table(:articles) { |t| t.string :title; t.text :body; t.timestamps }
  create_table(:comments) { |t| t.integer :article_id, null: false; t.string :commenter; t.text :body; t.string :type; t.timestamps }
end
class Article < ActiveRecord::Base
  has_many :comments, dependent: :destroy
  has_many :special_comments, class_name: "SpecialComment"
  has_one :pinned_comment, class_name: "PinnedComment", dependent: :destroy
  accepts_nested_attributes_for :special_comments, allow_destroy: true
  accepts_nested_attributes_for :pinned_comment
end
class Comment < ActiveRecord::Base
  belongs_to :article
end
class SpecialComment < Comment; end
class PinnedComment < Comment; end
load File.join(__dir__, "script.rb")
