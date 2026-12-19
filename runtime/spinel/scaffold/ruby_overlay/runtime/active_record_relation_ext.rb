# frozen_string_literal: true
# CRuby-only ActiveRecord::Relation extensions: enumerable terminals,
# record-valued IN lists, and `order_values` as the Arel orderings that
# live beside them on this overlay (`arel_predicates.rb`).
#
# Lives on the CRuby overlay, not shared runtime/ruby/active_record/
# relation.rb: the IN-list coercion dispatches on
# is_a?(ActiveRecord::Base) — exactly the shape the typed shared
# runtime refuses (see the monomorphic-API rule). When lobsters comes
# up on another target, that target grows its own variant.
# (`Relation#+` lived here too until it moved to the shared runtime.)
module ActiveRecord
  class Relation
    # Enumerable terminal Rails relations answer via to_a delegation;
    # lobsters' Comment.arrange_for_user groups its ordered relation by
    # parent id.
    def group_by(&block)
      to_a.group_by(&block)
    end

    # query_methods.rb `order_values`: each `order` argument as Rails'
    # `preprocess_order_args` keeps it. A Symbol or a Hash key is the
    # Ascending/Descending of the column's attribute, a node is the node,
    # a String the String as written. The relation keeps rendered SQL
    # (`@orders`), so the terms an `order` call rendered remember what it
    # was given, keyed by the very String it pushed: a term rebuilt from
    # SQL (`reverse_order`'s) answers its SQL.
    def order_values
      known = @order_nodes || {}
      @orders.flat_map { |term| known[term] || [term] }
    end

    alias_method :order_term_sql, :order_term

    # The ordering's SQL, as before, and what Rails holds for it. A fresh
    # Hash each time: a spawned relation shares the receiver's ivars.
    def order_term(part)
      sql = order_term_sql(part)
      known = {}.compare_by_identity
      known.update(@order_nodes) unless @order_nodes.nil?
      known[sql] = order_nodes(part)
      @order_nodes = known
      sql
    end

    alias_method :order_parts_sql!, :order_parts!

    # Rails flattens `order` / `reorder` arguments, so a list read back
    # from `order_values` orders a relation again.
    def order_parts!(parts)
      order_parts_sql!(parts.flatten)
    end

    alias_method :copy_query_state_sql_to, :copy_query_state_to

    # A relation built from a scope (`Model.all` under `scoping`) is
    # Rails' clone of it, orderings included: the nodes go with the SQL
    # terms they describe. Shared, as `order_term` replaces the Hash
    # rather than writing into it.
    def copy_query_state_to(target)
      copy_query_state_sql_to(target)
      target.take_order_nodes(@order_nodes)
    end

    def take_order_nodes(nodes)
      @order_nodes = nodes
      self
    end

    private

    def order_nodes(part)
      if part.is_a?(Symbol)
        [order_attribute(part).asc]
      elsif part.is_a?(Hash)
        part.flat_map do |column, direction|
          if direction.is_a?(Hash)
            direction.map { |field, dir| order_node(Arel::Table.new(column.to_s).attribute(field.to_s), dir) }
          else
            [order_node(order_attribute(column), direction)]
          end
        end
      else
        [part]
      end
    end

    # `order_column`: the model's column, or a named table's
    # (`order("stories.id": :desc)`).
    def order_attribute(column)
      table, _, name = column.to_s.rpartition(".")
      table.empty? ? @model.arel_table.attribute(name) : Arel::Table.new(table).attribute(name)
    end

    def order_node(attribute, direction)
      direction.to_s.downcase == "desc" ? attribute.desc : attribute.asc
    end

    # Rails casts an ActiveRecord object used as a condition value to its
    # id (`where(story_id: [<Story rows>, 7])` → `IN (3, 5, 7)`). The
    # shared escape_list feeds values straight to the adapter, which only
    # knows scalars — so the record→id cast happens here, on the overlay.
    def escape_list(vals, separator = ", ")
      out = []
      vals.each do |v|
        v = v._primary_key_value if v.is_a?(ActiveRecord::Base)
        out << ActiveRecord.adapter.escape_value(v)
      end
      out.join(separator)
    end

    # Public, as the shared method it replaces is.
    public

    # Rails' HomogeneousIn of plain Integers. When every value is an Integer
    # inside the column's limit (4 bytes, or 8 for any other limit), the
    # shared walk keeps each as given: the list is written from them
    # directly, without an IntegerKeyCast and two Arrays per call. A preload
    # writes one such list per association (40 ids on a Campfire page).
    # Anything else (nil, a Range, a String, a Float, a value out of range,
    # an empty list) takes the shared walk.
    alias_method :rh_shared_integer_list_predicate, :integer_list_predicate

    def integer_list_predicate(qcol, vals, limit)
      unless vals.empty?
        max = limit == 4 ? 2147483647 : 9223372036854775807
        min = -max - 1
        return "#{qcol} IN (#{escape_list(vals)})" if vals.all? { |x| x.instance_of?(Integer) && x >= min && x <= max }
      end
      rh_shared_integer_list_predicate(qcol, vals, limit)
    end

    # Rails' 2-argument `from(subquery, alias_name)` where `subquery` may be a
    # Relation or SQL string. The shared `from` takes a single String for strict
    # targets; CRuby widens it here without adding union dispatch to Spinel.
    alias_method :rh_shared_from, :from
    alias_method :rh_shared_from!, :from!

    def from(source, subquery_name = nil)
      spawn.from!(source, subquery_name)
    end

    def from!(source, subquery_name = nil)
      if source.is_a?(ActiveRecord::Relation)
        alias_name = subquery_name.nil? ? @table : subquery_name.to_s
        quoted = ActiveRecord.adapter.quote_column_name(alias_name)
        return rh_shared_from!("(#{source.to_sql}) #{quoted}")
      end
      if !subquery_name.nil? && !source.nil?
        quoted = ActiveRecord.adapter.quote_column_name(subquery_name.to_s)
        return rh_shared_from!("(#{source}) #{quoted}")
      end
      rh_shared_from!(source)
    end

    # Rails' `where.missing(:assoc)` / `where.associated(:assoc)`. Zero-arg
    # `where` returns a spawned Relation, so `.missing(...)` / `.associated(...)`
    # land directly on the Relation and consult the per-model `_missing_join`
    # table synthesized at Ruby emit time.
    def missing(*assocs)
      spawn.missing!(*assocs)
    end

    def missing!(*assocs)
      unload_records
      assocs.flatten.each do |assoc|
        spec = @model.respond_to?(:_missing_join) ? @model._missing_join(assoc.to_sym) : nil
        raise ArgumentError, "Association named '#{assoc}' was not found on #{@model.name}" if spec.nil?
        joins!(spec[0])
        where_args!("#{spec[1]} IS NULL", [])
      end
      self
    end

    def associated(*assocs)
      spawn.associated!(*assocs)
    end

    def associated!(*assocs)
      unload_records
      assocs.flatten.each do |assoc|
        spec = @model.respond_to?(:_missing_join) ? @model._missing_join(assoc.to_sym) : nil
        raise ArgumentError, "Association named '#{assoc}' was not found on #{@model.name}" if spec.nil?
        joins!(spec[0])
        where_args!("#{spec[1]} IS NOT NULL", [])
      end
      self
    end
  end
end
