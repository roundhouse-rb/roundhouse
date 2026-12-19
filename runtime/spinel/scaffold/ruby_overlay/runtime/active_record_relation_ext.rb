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

    # Rails' `FinderMethods#find`: with a block, delegates to Enumerable#find
    # over the loaded records (`columns.find { |c| c.role == "todo" }`);
    # without a block, delegates to the primary-key finder (supporting
    # multi-arg `find(1, 2)` and zero-arg `RecordNotFound`).
    alias_method :rh_shared_find, :find

    def find(*args, &block)
      return to_a.find(*args, &block) if block
      return rh_shared_find(args[0]) if args.length == 1
      return rh_shared_find(args) if args.length > 1
      rh_shared_find(nil)
    end

    # Multi-statement grouped relations (`rel = Model.group(:a); rel.count(:b)`)
    # still lower to `count_of(:b)`; on CRuby, dispatch to `group_count_of`
    # instead of raising `NotImplementedError`.
    alias_method :rh_shared_count_of, :count_of

    def count_of(column)
      return group_count_of(column) unless @groups.empty?
      rh_shared_count_of(column)
    end
  end

  module Associations
    # CRuby reopen of `ActiveRecord::Associations::Preloader` adding support for
    # Rails' optional `scope:` Relation keyword (omitted from the shared
    # `preloading.rb` because Spinel cannot type a `scope: nil` default).
    class Preloader
      def initialize(records:, associations:, scope: nil)
        if !scope.nil? && !scope.is_a?(ActiveRecord::Relation)
          raise ArgumentError, "Preloader scope must be an ActiveRecord::Relation (got #{scope.class})"
        end
        @records = records
        @associations = associations
        @scope = scope
      end

      def call
        specs = @associations.is_a?(Array) ? @associations : [@associations]
        if @scope.nil?
          Preloading.records(@records, specs)
        else
          preload_scoped_records(@records, specs, @scope)
        end
        nil
      end

      private

      def preload_scoped_records(records, specs, scope)
        return nil if records.nil? || records.empty?
        records.group_by(&:class).each do |model, group|
          preload_scoped_group(model, group, specs, scope)
        end
        nil
      end

      def preload_scoped_group(model, group, specs, scope)
        specs.each do |spec|
          if spec.is_a?(Hash)
            spec.each { |name, nested| preload_scoped_assoc(model, group, name, nested, scope) }
          elsif spec.is_a?(Array)
            preload_scoped_group(model, group, spec, scope)
          elsif !spec.nil?
            preload_scoped_assoc(model, group, spec, nil, scope)
          end
        end
      end

      def preload_scoped_assoc(model, group, name, nested, scope)
        refl = model.respond_to?(:reflect_on_association) ? model.reflect_on_association(name) : nil
        return nil if refl.nil?
        loaded_m = :"#{name}_loaded?"
        setter_m = :"_preload_#{name}"
        target_m = :"#{name}_target"
        return nil unless group[0].respond_to?(loaded_m) && group[0].respond_to?(setter_m)

        out = []
        case refl.macro
        when :belongs_to
          fk = refl.foreign_key.to_sym
          ids = []
          group.each do |r|
            next if r.public_send(loaded_m)
            v = r[fk]
            ids << v unless v.nil? || v == 0
          end
          ids.uniq!
          by_id = {}
          if ids.any?
            pk = scope.model.primary_key.to_sym
            scope.where(pk => ids).to_a.each do |rec|
              by_id[rec._primary_key_value] = rec
            end
          end
          out = by_id.values
          group.each do |r|
            if r.public_send(loaded_m)
              held = r.public_send(name)
              out << held unless held.nil?
            else
              r.public_send(setter_m, by_id[r[fk]])
            end
          end
        when :has_many, :has_one
          if model.respond_to?(:"_preload_batch_#{name}")
            out = preload_scoped_direct_children(group, refl, name, loaded_m, setter_m, target_m, scope)
          else
            # Scoped association without a raw batch loader (e.g. `has_many :active_cards, -> { ... }`):
            # merge the preloader scope onto the association's relation when it returns a Relation;
            # otherwise fall back to the batched FK query.
            unloaded_persisted = group.reject { |r| r.public_send(loaded_m) || r._primary_key_value.nil? }
            sample_rel = unloaded_persisted.empty? ? nil : unloaded_persisted[0].public_send(name)
            if sample_rel.is_a?(ActiveRecord::Relation)
              group.each do |r|
                if r.public_send(loaded_m)
                  if refl.macro == :has_many && r.respond_to?(target_m)
                    out.concat(r.public_send(target_m))
                  elsif refl.macro == :has_one
                    held = r.public_send(name)
                    out << held unless held.nil?
                  end
                elsif r._primary_key_value.nil?
                  r.public_send(setter_m, refl.macro == :has_many ? [] : nil)
                else
                  rel = r.equal?(unloaded_persisted[0]) ? sample_rel : r.public_send(name)
                  rows = rel.is_a?(ActiveRecord::Relation) ? rel.merge(scope).to_a : []
                  r.public_send(setter_m, refl.macro == :has_many ? rows : rows.first)
                  out.concat(rows)
                end
              end
            else
              out = preload_scoped_direct_children(group, refl, name, loaded_m, setter_m, target_m, scope)
            end
          end
        end

        preload_scoped_records(out, [nested], scope) if !nested.nil? && !out.empty?
        nil
      end

      def preload_scoped_direct_children(group, refl, name, loaded_m, setter_m, target_m, scope)
        fk = refl.foreign_key.to_sym
        ids = []
        group.each do |r|
          next if r.public_send(loaded_m)
          k = r._primary_key_value
          ids << k unless k.nil?
        end
        ids.uniq!
        fetched = ids.any? ? scope.where(fk => ids).to_a : []
        grouped = {}
        fetched.each do |rec|
          k = rec.respond_to?(fk) ? rec.public_send(fk) : rec[fk]
          (grouped[k] ||= []) << rec
        end
        out = fetched.dup
        group.each do |r|
          if r.public_send(loaded_m)
            if refl.macro == :has_many && r.respond_to?(target_m)
              out.concat(r.public_send(target_m))
            elsif refl.macro == :has_one
              held = r.public_send(name)
              out << held unless held.nil?
            end
          else
            list = grouped[r._primary_key_value] || []
            r.public_send(setter_m, refl.macro == :has_many ? list : list.first)
          end
        end
        out
      end
    end
  end
end
