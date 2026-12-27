# Writes `rails.txt`: what Rails answers for the same models. With `--check`, compares the two instead.
require_relative "../rails_oracle"
if ARGV == ["--check"] && !RailsOracle.available?("activerecord", sqlite3: ">= 2.9")
  puts "#{RailsOracle.label} is not installed"
  exit 77
end
RailsOracle.activate("activerecord", sqlite3: ">= 2.9")
require "active_support/all"
require "active_record"
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Schema.verbose = false
# scenic's, on SQLite: the casts of a literal are PostgreSQL's spelling.
module CreateView
  def create_view(name, sql_definition:, materialized: false)
    execute("CREATE VIEW #{name} AS #{sql_definition.gsub("::text", "").gsub("::bigint", "")}")
  end

  # SQLite indexes no view.
  def add_index(table, ...) = table == "shop_totals" ? nil : super
end
ActiveRecord::Base.connection.class.prepend(CreateView)
%w[schema app].each { |file| load File.join(__dir__, "#{file}.rb") }
text = ShopVisit.asked.join("\n") + "\n"
file = File.join(__dir__, "rails.txt")
if ARGV == ["--check"]
  abort "#{RailsOracle.label} answers\n#{text}and rails.txt has\n#{File.read(file)}" unless File.read(file) == text
  puts "checked"
else
  File.write(file, text)
end
