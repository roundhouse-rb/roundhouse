//! One `index_with` contract shared by the interpreted and native lanes.
//!
//! `index_with` is ActiveSupport's `Enumerable` reopen, the mirror of
//! `index_by`: each element becomes a key, and the value is the argument
//! or what the block answers. The expected values are what Rails 8.1
//! answers for the same calls. A class-body constant is the case that
//! mattered: on Spinel an ungrounded `index_with` left the constant
//! "defined nowhere", with no `check` diagnostic.
//!
//! Lowering rewrites only Array / Relation / Tuple receivers — a Hash
//! (or a gradual receiver that may be one) yields pairs to `index_with`
//! but keys alone to `to_h`. The contract therefore pins Array-typed
//! call sites (literals). A receiver the analyzer could not type (an
//! ActiveModel attribute, `Tally` below) takes the block form through the
//! runtime's `ActiveSupport.index_with`, so a Hash there is keyed by its pairs.

pub fn overlay() -> super::emit_and_run::Overlay {
    super::emit_and_run::real_blog().edit(
        "app/models/article.rb",
        "class Article < ApplicationRecord",
        r#"class Article < ApplicationRecord
  UNSET = %w[draft live].index_with(nil).freeze
  SIZES = %w[a bb].index_with(&:size)

  def self.skipped
    [1, 2, 3].index_with do |n|
      next if n == 1
      next :two if n == 2
      [3].each { |m| next m }
      :three
    end
  end

  def self.skipped_without_a_parameter
    seen = 0
    %w[a b c].index_with do
      seen += 1
      next if seen == 1
      next :two if seen == 2
      :three
    end
  end

  def self.reassigned_parameter
    [1, 2].index_with do |n|
      n *= 10
      next :big if n > 10
      :small
    end
  end

  def self.next_in_a_next
    [1, 2].index_with do |n|
      next(begin; next :inner if n == 1; :outer; end) if n > 0
      :none
    end
  end

  def self.ends_with_next
    [1, 2, 3].index_with do |n|
      next :one if n == 1
      if n == 2 then next :two else next :three end
    end
  end

  def self.reassigned_then_next
    [1].index_with { |n| n = 2; next :value }
  end

  def self.ends_with_a_next_in_a_next
    [1, 2].index_with { |n| next(begin; next :inner if n == 1; :outer; end) }
  end

  def self.counts
    %w[x yy].index_with { |n| n.length * 10 }
  end

  def self.zeroes
    %w[p].index_with(0)
  end

  def self.empty_zeroes
    [].index_with(0)
  end

  RULES = { "identity" => "unverified", "clean" => "dirty" }.freeze
  STAGES = %w[history checkout].freeze

  def self.unset_rules
    RULES.keys.index_with { nil }
  end

  def self.stages_seen
    STAGES.index_with { true }
  end

  def self.captured_names
    __index_with_key = "left"
    __index_with_elem = "right"
    %w[x].index_with { __index_with_key + __index_with_elem }
  end

  def self.__index_with_key
    "method"
  end

  def self.called_key
    %w[x].index_with { __index_with_key }
  end

  def self.reassigned_outer
    __index_with_key = "old"
    seen = %w[x].index_with { _, __index_with_key = "unused", "new"; "seen" }
    __index_with_key + " " + seen.to_a.flatten.join(",")
  end

  def self.pattern_bound_outer
    __index_with_key = "old"
    seen = %w[x].index_with { "new" => __index_with_key; "seen" }
    __index_with_key + " " + seen.to_a.flatten.join(",")
  end

  def self.reassigned_beside_an_outer_key
    __index_with_key = "kept"
    seen = %w[x].index_with { |n| n = "y"; "seen" }
    __index_with_key + " " + seen.to_a.flatten.join(",")
  end

  def self.next_beside_an_outer_key
    __index_with_key = "kept"
    seen = %w[x].index_with { |n| n = "y"; next "seen" if n; "unseen" }
    __index_with_key + " " + seen.to_a.flatten.join(",")
  end

  def self.queried_outer
    __index_with_key = "old"
    [1].index_with { defined?(__index_with_key.even?) }
  end
"#,
    )
    .write("app/models/tally.rb", r#"class Tally
  include ActiveModel::Model

  attr_accessor :items, :table

  def sizes
    items.index_with { |item| item.size }
  end

  def lengths
    items.index_with do |item|
      next :short if item.size < 2
      :long
    end
  end

  def pairs
    table.index_with { |pair| pair.last }
  end
end
"#)
}

pub const ASSERTIONS: &str = r#"
raise "value form: #{Article::UNSET.inspect}" unless Article::UNSET == { "draft" => nil, "live" => nil }
raise "symbol block: #{Article::SIZES.inspect}" unless Article::SIZES == { "a" => 1, "bb" => 2 }
raise "block: #{Article.counts.inspect}" unless Article.counts == { "x" => 10, "yy" => 20 }
raise "next in the block: #{Article.skipped.inspect}" unless Article.skipped == { 1 => nil, 2 => :two, 3 => :three }
raise "next in a block without a parameter: #{Article.skipped_without_a_parameter.inspect}" unless Article.skipped_without_a_parameter == { "a" => nil, "b" => :two, "c" => :three }
raise "a block that assigns its parameter: #{Article.reassigned_parameter.inspect}" unless Article.reassigned_parameter == { 1 => :small, 2 => :big }
raise "next inside the value of a next: #{Article.next_in_a_next.inspect}" unless Article.next_in_a_next == { 1 => :inner, 2 => :outer }
raise "a block that ends with next: #{Article.ends_with_next.inspect}" unless Article.ends_with_next == { 1 => :one, 2 => :two, 3 => :three }
raise "an assigned parameter, then next: #{Article.reassigned_then_next.inspect}" unless Article.reassigned_then_next == { 1 => :value }
raise "a block that ends with a next in a next: #{Article.ends_with_a_next_in_a_next.inspect}" unless Article.ends_with_a_next_in_a_next == { 1 => :inner, 2 => :outer }
raise "value: #{Article.zeroes.inspect}" unless Article.zeroes == { "p" => 0 }
raise "empty: #{Article.empty_zeroes.inspect}" unless Article.empty_zeroes == {}
raise "block without a parameter: #{Article.unset_rules.inspect}" unless Article.unset_rules.to_a == [["identity", nil], ["clean", nil]]
raise "frozen constant: #{Article.stages_seen.inspect}" unless Article.stages_seen.to_a == [["history", true], ["checkout", true]]
raise "captured locals: #{Article.captured_names.inspect}" unless Article.captured_names == { "x" => "leftright" }
raise "multiple assignment to an outer local: #{Article.reassigned_outer.inspect}" unless Article.reassigned_outer == "new x,seen"
raise "a method called like the key: #{Article.called_key.inspect}" unless Article.called_key == { "x" => "method" }
raise "a pattern binding an outer local: #{Article.pattern_bound_outer.inspect}" unless Article.pattern_bound_outer == "new x,seen"
raise "an outer local inside defined?: #{Article.queried_outer.inspect}" unless Article.queried_outer == { 1 => nil }
raise "an assigned parameter beside an outer local: #{Article.reassigned_beside_an_outer_key.inspect}" unless Article.reassigned_beside_an_outer_key == "kept x,seen"
raise "an assigned parameter and a next beside an outer local: #{Article.next_beside_an_outer_key.inspect}" unless Article.next_beside_an_outer_key == "kept x,seen"
raise "an untyped receiver: #{Tally.new(items: %w[a bb]).sizes.inspect}" unless Tally.new(items: %w[a bb]).sizes == { "a" => 1, "bb" => 2 }
raise "an untyped receiver and next: #{Tally.new(items: %w[a bb]).lengths.inspect}" unless Tally.new(items: %w[a bb]).lengths == { "a" => :short, "bb" => :long }
raise "an untyped Hash: #{Tally.new(table: { "k" => 1 }).pairs.inspect}" unless Tally.new(table: { "k" => 1 }).pairs == { ["k", 1] => 1 }
puts "index_with contract passed"
"#;
