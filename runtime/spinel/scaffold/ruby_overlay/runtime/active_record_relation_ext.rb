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

    # Rails' `QueryMethods#select`: with a block and no column specs, delegates
    # to `Enumerable#select` over the loaded records (`rel.select { |r| ... }`);
    # otherwise delegates to the SQL projection in the shared Relation.
    alias_method :rh_shared_select, :select

    def select(*specs, &block)
      return to_a.select(&block) if block && specs.empty?
      rh_shared_select(*specs)
    end

    # Dynamic association joins (`joins(:card)`, `joins(card: :column)`,
    # `left_outer_joins([:column, { card: :board }])`) when the receiver's
    # model was not statically visible to `lower::scope_chain` (for example,
    # a relation returned by a helper method). Resolves via `Model._join_tail`
    # when present and falls back to `reflect_on_association` + target class
    # metadata so nested Hashes and Arrays compose hop by hop.
    def joins_specs!(method, specs)
      raise ArgumentError, "The method .#{method}() must contain arguments." if specs.empty?
      kind = method == "joins" ? "INNER JOIN" : "LEFT OUTER JOIN"
      specs.each do |spec|
        if spec.is_a?(String)
          joins!(spec)
        else
          frags = rh_resolve_join_spec(@model, spec, kind)
          if frags
            frags.each { |frag| joins!(frag) }
          else
            joins!(spec)
          end
        end
      end
      self
    end

    private

    def rh_resolve_join_spec(from_model, spec, kind)
      case spec
      when String
        [spec]
      when Symbol
        frags, _next = rh_resolve_single_join(from_model, spec, kind)
        frags
      when Array
        out = []
        spec.each do |item|
          part = rh_resolve_join_spec(from_model, item, kind)
          return nil if part.nil?
          out.concat(part)
        end
        out
      when Hash
        out = []
        spec.each do |assoc, nested|
          head, next_model = rh_resolve_single_join(from_model, assoc, kind)
          return nil if head.nil? || next_model.nil?
          out.concat(head)
          tail = rh_resolve_join_spec(next_model, nested, kind)
          return nil if tail.nil?
          out.concat(tail)
        end
        out
      end
    end

    def rh_resolve_single_join(from_model, assoc, kind)
      return [nil, nil] if from_model.nil?
      sym = assoc.to_sym
      target = from_model._association_target_class(sym)
      if from_model.respond_to?(:_join_tail)
        tail = from_model._join_tail(sym)
        unless tail.nil?
          rendered = kind == "INNER JOIN" ? "#{kind} #{tail}" : "#{kind} #{tail.gsub(" INNER JOIN ", " #{kind} ")}"
          return [[rendered], target]
        end
      end
      refl = from_model.reflect_on_association(sym)
      return [nil, nil] if refl.nil? || refl.polymorphic? || target.nil?
      from_table = from_model.table_name
      to_table = target.table_name
      fk = refl.foreign_key
      return [nil, nil] if fk.nil? || fk.empty?
      frag = case refl.macro
             when :belongs_to
               "#{kind} #{to_table} ON #{to_table}.#{target.primary_key} = #{from_table}.#{fk}"
             when :has_many, :has_one
               "#{kind} #{to_table} ON #{to_table}.#{fk} = #{from_table}.#{from_model.primary_key}"
             else
               return [nil, nil]
             end
      [[frag], target]
    end
  end

  module Reflection
    class AssociationReflection
      attr_writer :_target_class_name

      def klass
        cname = @_target_class_name
        return nil if cname.nil? || cname.empty?
        Object.const_get(cname)
      rescue NameError
        nil
      end
    end
  end

  class Base
    def self._association_class_name(name)
      needle = name.to_s
      names = _association_names
      cnames = _association_class_names
      i = 0
      while i < names.length
        return cnames[i].to_s if names[i].to_s == needle
        i += 1
      end
      ""
    end

    def self._association_target_class(name)
      cname = _association_class_name(name)
      return nil if cname.empty?
      Object.const_get(cname)
    rescue NameError
      nil
    end

    class << self
      alias_method :rh_shared_reflect_on_association, :reflect_on_association

      def reflect_on_association(name)
        refl = rh_shared_reflect_on_association(name)
        return nil if refl.nil?
        refl._target_class_name = _association_class_name(name)
        refl
      end
    end
  end
end
