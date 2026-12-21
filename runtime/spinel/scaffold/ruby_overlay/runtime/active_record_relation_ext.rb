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
      return to_a.select(&block) if specs.empty? && block_given?
      rh_shared_select(*specs)
    end

    # Rails resolves `belongs_to` association names passed to `where` / `find_by` /
    # `where.not` (`where(user: u)`, `where(column: [c1, c2])`, `where(owner: poly)`)
    # into their foreign-key (and polymorphic `*_type`) columns. Lowering rewrites
    # statically-typed call sites; dynamic hashes and test-side calls arrive here.
    alias_method :rh_shared_where_args!, :where_args!

    def where_args!(condition, args)
      rh_shared_where_args!(resolve_belongs_to_conditions(condition), args)
    end

    alias_method :rh_shared_not, :not

    def not(condition = nil, *args)
      rh_shared_not(resolve_belongs_to_conditions(condition), *args)
    end

    # `find_by`, `find_by!`, `find_or_initialize_by`, `find_or_create_by`, and
    # `exists?` borrow a predicate through `add_condition` directly, bypassing
    # `where_args!`. Resolving here too covers every finder entry point.
    alias_method :rh_shared_add_condition, :add_condition

    def add_condition(condition, args, negate)
      rh_shared_add_condition(resolve_belongs_to_conditions(condition), args, negate)
    end

    alias_method :rh_shared_hash_conditions, :hash_conditions

    def hash_conditions(hash)
      rh_shared_hash_conditions(resolve_belongs_to_conditions(hash))
    end

    def resolve_belongs_to_conditions(condition)
      return condition unless condition.is_a?(Hash) && @model.respond_to?(:reflect_on_association)
      cols = @model.respond_to?(:schema_columns) ? @model.schema_columns : nil
      rewritten = nil
      condition.each do |k, v|
        ks = k.to_s
        if !v.is_a?(Hash) && !ks.include?(".") && !(cols && cols.include?(k.to_sym))
          refl = @model.reflect_on_association(k)
          if refl && refl.macro == :belongs_to
            unless rewritten
              rewritten = {}
              condition.each do |pk, pv|
                break if pk.equal?(k)
                rewritten[pk] = pv
              end
            end
            rewritten[refl.foreign_key.to_sym] = coerce_belongs_to_value(v)
            if refl.polymorphic?
              type_key = :"#{ks}_type"
              unless condition.key?(type_key) || condition.key?(type_key.to_s)
                if v.is_a?(ActiveRecord::Base)
                  rewritten[type_key] = v.class.respond_to?(:polymorphic_name) ? v.class.polymorphic_name : v.class.name
                elsif v.nil?
                  rewritten[type_key] = nil
                elsif v.is_a?(Array) && !v.empty? && v.all? { |x| x.is_a?(ActiveRecord::Base) }
                  types = v.map { |x| x.class.respond_to?(:polymorphic_name) ? x.class.polymorphic_name : x.class.name }.uniq
                  rewritten[type_key] = types.length == 1 ? types[0] : types
                end
              end
            end
            next
          end
        end
        rewritten[k] = v if rewritten
      end
      rewritten || condition
    end

    def coerce_belongs_to_value(val)
      if val.is_a?(ActiveRecord::Base)
        val._primary_key_value
      elsif val.is_a?(Array)
        val.map { |x| x.is_a?(ActiveRecord::Base) ? x._primary_key_value : x }
      else
        val
      end
    end
    private :resolve_belongs_to_conditions, :coerce_belongs_to_value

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
      return enum_for(:index_by) unless block_given?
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
      to_a.map { |rec| rec.as_json(options) }
    end

    def to_json(*args)
      to_a.map { |rec| rec.as_json }.to_json(*args)
    end

    # Wrap a direct `has_many` reader's materialized rows in an Array-backed,
    # owner-bound `ActiveRecord::Associations::CollectionProxy` so callers keep
    # folded SQL reads, `is_a?(Array)` / `equal?` identity on preloaded caches,
    # and zero extra queries on iteration/size/empty? while dynamic chaining
    # (`where`, `find_by`, scopes, `select`, `build`, `<<`) works as in Rails.
    def self._association_proxy(model, fk_col, owner_id, owner, assoc_name, rows, type_col = nil, type_val = nil, unscope_fk = false)
      if rows.is_a?(ActiveRecord::Associations::CollectionProxy) &&
          rows._assoc_owner.equal?(owner) && rows._assoc_name == assoc_name
        return rows
      end
      if rows.is_a?(ActiveRecord::Relation)
        rows._attach_association_owner(owner, assoc_name, fk_col, type_col, type_val)
        return rows
      end
      unsaved = owner_id.nil? || (owner_id == 0 && owner.respond_to?(:new_record?) && owner.new_record?)
      rel = if unsaved
        ActiveRecord::Relation.new(model).none
      else
        base = ActiveRecord::Relation.new(model)
        base = base.unscope(where: fk_col) if unscope_fk
        conds = { fk_col => owner_id }
        conds[type_col] = type_val unless type_col.nil?
        base.where(conds)
      end
      rel._attach_association_owner(owner, assoc_name, fk_col, type_col, type_val)
      rel._preload_association_records(rows) unless rows.nil?
      proxy = ActiveRecord::Associations::CollectionProxy.new(rows || [], rel, owner, assoc_name)
      if !owner.nil? && !rows.nil? && !assoc_name.nil?
        cache_ivar = :"@#{assoc_name}_cache"
        if owner.instance_variable_defined?(cache_ivar) && owner.instance_variable_get(cache_ivar).equal?(rows)
          owner.instance_variable_set(cache_ivar, proxy)
        end
      end
      proxy
    end

    def _attach_association_owner(owner, assoc_name, fk_col = nil, type_col = nil, type_val = nil)
      @__assoc_owner = owner
      @__assoc_name = assoc_name
      @__assoc_fk = fk_col
      @__assoc_type_col = type_col
      @__assoc_type_val = type_val
      self
    end

    def _preload_association_records(rows)
      @records = rows
      self
    end

    # Collection-proxy builders/creators with optional args, block, and `<<`.
    def build(conditions = {}, &block)
      attrs = scope_attributes.merge(conditions || {})
      if @__assoc_owner && @__assoc_name
        hold_method = :"__hold_#{@__assoc_name}"
        owner_unsaved = @__assoc_owner.respond_to?(:new_record?) && @__assoc_owner.new_record?
        if owner_unsaved && !@__assoc_owner.respond_to?(hold_method)
          raise NotImplementedError,
            "build through a detached association on unsaved #{@__assoc_owner.class}##{@__assoc_name} requires association holding"
        end
        if !owner_unsaved && @__assoc_fk && !attrs.key?(@__assoc_fk) && @__assoc_owner.respond_to?(:_primary_key_value)
          attrs[@__assoc_fk] = @__assoc_owner._primary_key_value
        end
        if @__assoc_type_col && !attrs.key?(@__assoc_type_col)
          attrs[@__assoc_type_col] = @__assoc_type_val
        end
        rec = @model.new(attrs)
        yield rec if block
        if @__assoc_owner.respond_to?(hold_method)
          @__assoc_owner.public_send(hold_method, rec)
        end
        if @records && !@records.any? { |r| r.equal?(rec) }
          @records = @records + [rec]
        end
        return rec
      end
      rec = @model.new(attrs)
      yield rec if block
      rec
    end
    alias_method :new, :build

    def create(conditions = {}, &block)
      rec = build(conditions, &block)
      begin
        rec.save
      ensure
        unload_records
      end
      rec
    end

    def create!(conditions = {}, &block)
      rec = build(conditions, &block)
      begin
        rec.save!
      ensure
        unload_records
      end
      rec
    end

    def <<(*records)
      flat = records.flatten
      begin
        if @__assoc_owner && @__assoc_name
          push_method = :"__push_#{@__assoc_name}"
          owner_unsaved = @__assoc_owner.respond_to?(:new_record?) && @__assoc_owner.new_record?
          if @__assoc_owner.respond_to?(push_method)
            flat.each { |rec| @__assoc_owner.public_send(push_method, rec) }
            return self
          elsif owner_unsaved
            raise NotImplementedError,
              "<< through a detached association on unsaved #{@__assoc_owner.class}##{@__assoc_name} requires association holding"
          end
        end
        attrs = scope_attributes
        flat.each do |rec|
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
      ensure
        unload_records
      end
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

  module Associations
    # Array-backed association proxy returned by CRuby direct `has_many`
    # readers. Inherits from `Array` so `is_a?(Array)`, `==`, `equal?`
    # identity on preloaded caches, and all Enumerable/Array operations run
    # directly over the folded/preloaded rows with zero extra SQL, while
    # Relation query chains, scopes, and association mutators (`build`,
    # `create`, `create!`, `<<`, `delete_all`, `destroy_all`) delegate to
    # the owner-bound `ActiveRecord::Relation`.
    class CollectionProxy < Array
      attr_reader :_assoc_owner, :_assoc_name, :_relation

      def initialize(rows, relation, owner, assoc_name)
        super(rows)
        @_relation = relation
        @_assoc_owner = owner
        @_assoc_name = assoc_name
      end

      def to_a
        Array.new(self)
      end

      def select(*specs, &block)
        return super(&block) if specs.empty? && block_given?
        @_relation.select(*specs)
      end

      def find(*args, &block)
        if args.empty?
          super(&block)
        elsif block && args.length == 1
          super(args[0], &block)
        elsif args.length == 1
          @_relation.find(args[0])
        else
          @_relation.find(args)
        end
      end

      def count(*args, &block)
        if args.empty? && !block
          @_relation.count
        elsif args.length == 1 && !block && (args[0].is_a?(Symbol) || args[0].is_a?(String))
          @_relation.count_of(args[0])
        else
          super(*args, &block)
        end
      end

      def sum(*args, &block)
        return super(&block) if block
        return super() if args.empty?
        return @_relation.sum(*args) if args.length == 1 && (args[0].is_a?(Symbol) || args[0].is_a?(String))
        super(*args)
      end

      def take(limit = nil)
        return self[0] if limit.nil?
        super(limit)
      end

      def as_json(options = nil)
        map { |rec| rec.as_json(options) }
      end

      def to_json(*args)
        map { |rec| rec.as_json }.to_json(*args)
      end

      def build(conditions = {}, &block)
        rec = @_relation.build(conditions, &block)
        Array.instance_method(:push).bind_call(self, rec) unless any? { |r| r.equal?(rec) }
        rec
      end
      alias_method :new, :build

      def create(conditions = {}, &block)
        begin
          rec = @_relation.create(conditions, &block)
        ensure
          _reset_owner_cache!
        end
        if rec.respond_to?(:persisted?) && rec.persisted? && !any? { |r| r.equal?(rec) }
          Array.instance_method(:push).bind_call(self, rec)
        end
        rec
      end

      def create!(conditions = {}, &block)
        begin
          rec = @_relation.create!(conditions, &block)
        ensure
          _reset_owner_cache!
        end
        Array.instance_method(:push).bind_call(self, rec) unless any? { |r| r.equal?(rec) }
        rec
      end

      def <<(*records)
        flat = records.flatten
        begin
          @_relation.<<(*flat)
        ensure
          _reset_owner_cache!
        end
        flat.each do |rec|
          Array.instance_method(:push).bind_call(self, rec) unless any? { |r| r.equal?(rec) }
        end
        self
      end

      def delete_all
        begin
          @_relation.delete_all
        ensure
          _reset_owner_cache!
          Array.instance_method(:clear).bind_call(self)
        end
      end

      def destroy_all
        begin
          @_relation.destroy_all
        ensure
          _reset_owner_cache!
          Array.instance_method(:clear).bind_call(self)
        end
      end

      def find_or_create_by(conditions = {}, &block)
        begin
          @_relation.find_or_create_by(conditions, &block)
        ensure
          _reset_owner_cache!
        end
      end

      def find_or_create_by!(conditions = {}, &block)
        begin
          @_relation.find_or_create_by!(conditions, &block)
        ensure
          _reset_owner_cache!
        end
      end

      def create_or_find_by(conditions = {}, &block)
        begin
          @_relation.create_or_find_by(conditions, &block)
        ensure
          _reset_owner_cache!
        end
      end

      def create_or_find_by!(conditions = {}, &block)
        begin
          @_relation.create_or_find_by!(conditions, &block)
        ensure
          _reset_owner_cache!
        end
      end

      def reload
        _reset_owner_cache!
        @_relation.unload_records
        Array.instance_method(:replace).bind_call(self, @_relation.to_a)
        self
      end

      def method_missing(method, *args, **kwargs, &block)
        if @_relation.respond_to?(method)
          if kwargs.empty?
            @_relation.public_send(method, *args, &block)
          else
            @_relation.public_send(method, *args, **kwargs, &block)
          end
        else
          super
        end
      end

      def respond_to_missing?(method, include_private = false)
        @_relation.respond_to?(method, include_private) || super
      end

      private

      def _reset_owner_cache!
        return if @_assoc_owner.nil? || @_assoc_name.nil?
        loaded_ivar = :"@#{@_assoc_name}_loaded"
        cache_ivar = :"@#{@_assoc_name}_cache"
        @_assoc_owner.instance_variable_set(loaded_ivar, false) if @_assoc_owner.instance_variable_defined?(loaded_ivar)
        @_assoc_owner.instance_variable_set(cache_ivar, nil) if @_assoc_owner.instance_variable_defined?(cache_ivar)
      end
    end
  end

  # Allow both compiled lambda-arg `after_commit(-> { ... })` and dynamic
  # block-form `connection.current_transaction.after_commit { ... }` on CRuby.
  class Connection
    def current_transaction
      ActiveRecord::Base.current_transaction
    end
  end

  class Transaction
    def after_commit(work = nil, &block)
      cb = work || block
      ActiveRecord::Base._after_commit(cb) unless cb.nil?
    end
  end
end
