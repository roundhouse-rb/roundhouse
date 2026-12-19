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
      return to_a.select(&block) if specs.empty?
      rh_shared_select(*specs)
    end

    # Enumerator parity when Enumerable/Relation iterators are called without a block
    # (e.g. `board.columns.each.with_index(1)`, `cards.map.with_index`).
    alias_method :rh_shared_each, :each
    def each(&block)
      return to_a.each unless block_given?
      rh_shared_each(&block)
    end

    alias_method :rh_shared_map, :map
    def map(&block)
      return to_a.map unless block_given?
      rh_shared_map(&block)
    end
    alias_method :collect, :map

    alias_method :rh_shared_reject, :reject
    def reject(&block)
      return to_a.reject unless block_given?
      rh_shared_reject(&block)
    end

    alias_method :rh_shared_find_each, :find_each
    def find_each(order: :asc, &block)
      return enum_for(:find_each, order: order) unless block_given?
      rh_shared_find_each(order: order, &block)
    end

    alias_method :rh_shared_detect, :detect
    def detect(&block)
      return to_a.detect unless block_given?
      rh_shared_detect(&block)
    end

    alias_method :rh_shared_filter_map, :filter_map
    def filter_map(&block)
      return to_a.filter_map unless block_given?
      rh_shared_filter_map(&block)
    end

    alias_method :rh_shared_flat_map, :flat_map
    def flat_map(&block)
      return to_a.flat_map unless block_given?
      rh_shared_flat_map(&block)
    end

    alias_method :rh_shared_sort_by, :sort_by
    def sort_by(&block)
      return to_a.sort_by unless block_given?
      rh_shared_sort_by(&block)
    end

    alias_method :rh_shared_index_by, :index_by
    def index_by(&block)
      return to_a.index_by unless block_given?
      rh_shared_index_by(&block)
    end

    alias_method :rh_shared_partition, :partition
    def partition(&block)
      return to_a.partition unless block_given?
      rh_shared_partition(&block)
    end

    alias_method :rh_shared_each_with_index, :each_with_index
    def each_with_index(&block)
      return to_a.each_with_index unless block_given?
      rh_shared_each_with_index(&block)
    end

    alias_method :rh_shared_each_with_object, :each_with_object
    def each_with_object(memo, &block)
      return to_a.each_with_object(memo) unless block_given?
      rh_shared_each_with_object(memo, &block)
    end

    alias_method :rh_shared_all?, :all?
    def all?(&block)
      return to_a.all? unless block_given?
      rh_shared_all?(&block)
    end

    # Array-style indexing, Enumerable `find` with block / multi-id `find`,
    # `count(col_or_item)`, `sum { ... }`, and JSON serialization.
    def [](*args)
      to_a[*args]
    end

    alias_method :rh_shared_find, :find
    def find(*args, &block)
      if args.empty?
        to_a.find(&block)
      elsif block && args.length == 1
        to_a.find(args[0], &block)
      elsif args.length == 1
        rh_shared_find(args[0])
      else
        rh_shared_find(args)
      end
    end

    alias_method :rh_shared_count, :count
    def count(*args, &block)
      if args.empty?
        rh_shared_count(&block)
      elsif args.length == 1 && !block && (args[0].is_a?(Symbol) || args[0].is_a?(String))
        count_of(args[0])
      else
        to_a.count(*args, &block)
      end
    end

    alias_method :rh_shared_sum, :sum
    def sum(*args, &block)
      return to_a.sum(*args, &block) if block
      return to_a.sum if args.empty?
      rh_shared_sum(*args)
    end

    def as_json(options = nil)
      to_a.as_json(options)
    end

    def to_json(*args)
      to_a.to_json(*args)
    end

    # Collection-proxy builders/creators with optional args, block, and `<<`.
    def build(conditions = {}, &block)
      rec = @model.new(scope_attributes.merge(conditions || {}))
      yield rec if block
      rec
    end
    alias_method :new, :build

    def create(conditions = {}, &block)
      rec = build(conditions, &block)
      rec.save
      unload_records
      rec
    end

    def create!(conditions = {}, &block)
      rec = build(conditions, &block)
      rec.save!
      unload_records
      rec
    end

    def <<(*records)
      attrs = scope_attributes
      records.flatten.each do |rec|
        attrs.each do |k, v|
          setter = :"#{k}="
          if rec.respond_to?(setter)
            rec.public_send(setter, v)
          else
            rec[k] = v
          end
        end
        rec.save!
      end
      unload_records
      self
    end

    # Delegate model class methods/scopes under `scoping`, and remaining
    # Array/Enumerable methods (`uniq`, `compact`, `min_by`, `reverse`, etc.)
    # to the loaded records, matching Rails' `Relation::Delegation`.
    def method_missing(method, *args, **kwargs, &block)
      if @model.respond_to?(method)
        scoping do
          if kwargs.empty?
            @model.public_send(method, *args, &block)
          else
            @model.public_send(method, *args, **kwargs, &block)
          end
        end
      elsif [].respond_to?(method)
        if kwargs.empty?
          to_a.public_send(method, *args, &block)
        else
          to_a.public_send(method, *args, **kwargs, &block)
        end
      else
        super
      end
    end

    def respond_to_missing?(method, include_private = false)
      @model.respond_to?(method) || [].respond_to?(method) || super
    end
  end
end
