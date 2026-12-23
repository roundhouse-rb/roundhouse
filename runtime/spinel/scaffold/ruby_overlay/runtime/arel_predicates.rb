# frozen_string_literal: true
# CRuby-only Arel predicates and ordering nodes: `attr.eq(v)`,
# `attr.matches(pattern)`, `attr.in([ids])`, `pred.or(other)`,
# `Arel::Nodes::Ascending.new(attr).nulls_first` — what ancestry's
# materialized path builds its scopes from.
#
# Lives on the CRuby overlay, not shared runtime/ruby/active_record/
# arel.rb: these nodes hand their SQL text on as Strings other nodes
# interpolate, and in Spinel's runtime that sharing stops `Arel.sql`'s
# bind substitution from compiling. Spinel's String handles are being
# redesigned; this moves there once they land.
module Arel
  class Table
    # Rails' `Arel::Table#[]` dynamic alias for `attribute(name)` (e.g.
    # `model.arel_table[col].sum` in blocks where lowering leaves `[]` dynamic).
    def [](name)
      attribute(name.to_s)
    end
  end

  class Attribute
    # A subquery (anything with `to_sql`), or a list of values, which an
    # empty list makes match nothing, as Rails renders it.
    def in(subquery)
      return "#{@qualified} IN (#{subquery.to_sql})" unless subquery.is_a?(Array)
      return "1=0" if subquery.empty?
      "#{@qualified} IN (#{subquery.map { |v| Nodes.embed(v) }.join(", ")})"
    end

    def eq(value)
      return Nodes::Predicate.new("#{@qualified} IS NULL") if value.nil?
      Nodes::Predicate.new("#{@qualified} = #{Nodes.embed(value)}")
    end

    # Rails' SQLite and MySQL visitors render LIKE whatever
    # `case_sensitive` says; only PostgreSQL's turns it into ILIKE.
    def matches(pattern, escape = nil, _case_sensitive = false)
      sql = "#{@qualified} LIKE #{Nodes.embed(pattern)}"
      sql = "#{sql} ESCAPE #{Nodes.embed(escape)}" unless escape.nil?
      Nodes::Predicate.new(sql)
    end

    # The column, without its table, as Rails' Attribute struct holds it.
    def name
      @qualified.rpartition(".").last
    end

    def asc
      Nodes::Ascending.new(self)
    end

    def desc
      Nodes::Descending.new(self)
    end

    def sum
      Nodes::NamedFunction.new("SUM", [self])
    end

    def count(distinct = false)
      Nodes::NamedFunction.new("COUNT", [self], distinct: distinct)
    end

    def minimum
      Nodes::NamedFunction.new("MIN", [self])
    end

    def maximum
      Nodes::NamedFunction.new("MAX", [self])
    end

    def average
      Nodes::NamedFunction.new("AVG", [self])
    end
  end

  module Nodes
    # A WHERE predicate (`attr.eq(v)`) that combines with another.
    class Predicate < Node
      def initialize(sql)
        @sql = sql
      end

      def to_s
        @sql
      end

      def or(other)
        Predicate.new("(#{@sql} OR #{other})")
      end

      def and(other)
        Predicate.new("(#{@sql} AND #{other})")
      end
    end

    # Parenthesised SQL expression (`Arel::Nodes::Grouping.new(expr)`).
    class Grouping < Predicate
      attr_reader :expr

      def initialize(expr)
        @expr = expr
        super("(#{expr})")
      end
    end

    # `Ascending.new(attr).nulls_first` — an ORDER BY term. `expr` is the
    # node it orders by, as in Rails' Arel::Nodes::Unary, so a reader of
    # `relation.order_values` can ask which column a term sorts on.
    class Ordering < Node
      attr_reader :expr

      def initialize(expr)
        @expr = expr
        @nulls = ""
      end

      def nulls_first
        @nulls = " NULLS FIRST"
        self
      end

      def nulls_last
        @nulls = " NULLS LAST"
        self
      end
    end

    class Ascending < Ordering
      def to_s
        "#{@expr} ASC#{@nulls}"
      end
    end

    class Descending < Ordering
      def to_s
        "#{@expr} DESC#{@nulls}"
      end
    end

    # SQL aggregate / named function (`attr.sum`, `attr.sum.as("total")`).
    class NamedFunction < Node
      attr_reader :name, :expressions, :alias_name

      def initialize(name, expressions, alias_name = nil, distinct: false)
        @name = name
        @expressions = expressions
        @alias_name = alias_name
        @distinct = distinct
      end

      def as(alias_name)
        NamedFunction.new(@name, @expressions, alias_name.to_s, distinct: @distinct)
      end

      def to_sql
        args = @expressions.map(&:to_s).join(", ")
        inner = @distinct ? "DISTINCT #{args}" : args
        sql = "#{@name}(#{inner})"
        @alias_name ? "#{sql} AS #{@alias_name}" : sql
      end

      def to_s
        to_sql
      end
    end
  end
end
