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

    # Rails' `Calculations#pluck`: decode table-qualified column specs such as
    # `"columns.work"` or `"\"columns\".\"work\""` through the owning table's
    # model (`Column.decode_plucked(:work, raw)`) so SQLite boolean/temporal/JSON
    # columns from joined tables return typed Ruby values (`true`/`false`, etc.)
    # rather than raw `1`/`0` integers.
    QUALIFIED_COLUMN_RE = /\A[a-zA-Z_][a-zA-Z0-9_]*\.[a-zA-Z_][a-zA-Z0-9_]*\z/.freeze

    alias_method :rh_shared_pluck, :pluck

    def pluck(*cols)
      return [] if @null
      return pluck_sql(cols) if cols.any? { |col| col.is_a?(Arel::Nodes::SqlLiteral) }
      columns = cols.length == 0 ? @model.schema_columns : cols
      # Match shared Relation#pluck: plain distinct own-table columns need no
      # `AS v0` alias, preserving Rails' `SELECT "t"."c1", "t"."c2"` SQL shape.
      raw_projections = columns.map { |col| pluck_column_sql(col) }
      table_prefix = "#{quoted_table}."
      plain_keys = raw_projections.map do |col_sql|
        if col_sql.start_with?(table_prefix)
          rest = col_sql[table_prefix.length, col_sql.length - table_prefix.length].to_s
          if rest.start_with?("\"") && rest.end_with?("\"") && rest.length >= 2
            rest[1, rest.length - 2].to_s.gsub("\"\"", "\"")
          else
            ""
          end
        else
          ""
        end
      end
      schema_col_names = @model.schema_columns.map(&:to_s)
      unambiguous = plain_keys.none? { |k| k.empty? || !schema_col_names.include?(k) } &&
                    plain_keys.uniq.length == plain_keys.length
      projections = []
      raw_projections.each_with_index do |col_sql, index|
        projections << (unambiguous ? col_sql : "#{col_sql} AS v#{index}")
      end
      prior = @select_sql
      begin
        @select_sql = projections.join(", ")
        rows = ActiveRecord.adapter.select_rows(bound_sql)
      ensure
        @select_sql = prior
      end
      decoders = columns.map { |col| _cruby_pluck_decoder(col) }
      if columns.length == 1
        target_model, target_col = decoders[0]
        first_key = unambiguous ? plain_keys[0] : "v0"
        return rows.map { |row| _cruby_decode_plucked_value(target_model, target_col, row[first_key]) }
      end
      rows.map do |row|
        values = Array.new(columns.length)
        i = 0
        while i < columns.length
          target_model, target_col = decoders[i]
          row_key = unambiguous ? plain_keys[i] : "v#{i}"
          values[i] = _cruby_decode_plucked_value(target_model, target_col, row[row_key])
          i += 1
        end
        values
      end
    end

    # Rails' `unscope(*args)`: accepts positional part symbols (`:order`,
    # `:where`, `:limit`, `:offset`, `:group`, `:having`, `:select`, `:distinct`,
    # `:joins`, `:includes`, `:preload`, `:eager_load`, `:from`, `:lock`, `:readonly`)
    # and/or `where: :col` / `where: [:a, :b]` hash forms.
    alias_method :rh_shared_unscope, :unscope

    def unscope(*parts, **kwargs)
      rel = unloaded_spawn
      parts.each do |part|
        if part.is_a?(Hash)
          part.each do |k, v|
            if k.to_sym == :where
              rel = rel.unscope!(where: v)
            else
              rel.send(:unscope_cruby_part!, k.to_sym)
            end
          end
        else
          rel.send(:unscope_cruby_part!, part.to_sym)
        end
      end
      kwargs.each do |k, v|
        if k.to_sym == :where
          rel = rel.unscope!(where: v)
        else
          rel.send(:unscope_cruby_part!, k.to_sym)
        end
      end
      rel
    end

    def unscope_cruby_part!(part)
      case part
      when :where, :order, :limit, :offset
        unscope_part!(part)
      when :group
        own_lists
        @groups = []
      when :having
        own_lists
        @havings = []
      when :select
        @select_sql = nil
      when :distinct
        @distinct = false
      when :joins
        own_lists
        @joins = []
      when :includes, :preload, :eager_load
        own_lists
        @includes = []
      when :from
        @from = nil
      when :lock, :readonly
        nil
      else
        raise ArgumentError, "Called unscope() with invalid unscoping argument ':#{part}'"
      end
      self
    end
    private :unscope_cruby_part!

    # Rails' grouped `sum` / `sum_integer`: when `group(...)` is present,
    # return `{ group_key => sum }` (or `{}` on `none`), matching `grouped_extreme`.
    alias_method :rh_shared_sum, :sum
    alias_method :rh_shared_sum_integer, :sum_integer

    def sum(*args, &block)
      return to_a.sum(*args, &block) if block
      return to_a.sum if args.empty?
      expr = args[0]
      if @groups.length > 0
        return {} if @null
        return grouped_sum(expr, false)
      end
      rh_shared_sum(expr)
    end

    def sum_integer(expr)
      if @groups.length > 0
        return {} if @null
        return grouped_sum(expr, true)
      end
      rh_shared_sum_integer(expr)
    end

    def grouped_sum(expr, integer_only)
      grouped = {}
      ActiveRecord.adapter.select_rows(grouped_aggregate_sql("SUM", expr)).each do |row|
        raw = row[grouped_alias("SUM", expr)]
        grouped[grouped_key(row)] = integer_only || raw.nil? ? raw.to_i : raw.is_a?(Integer) ? raw : raw.to_f
      end
      grouped
    end
    private :grouped_sum

    # Rails' `ActiveRecord::Relation#first_or_create!(attributes = nil, &block)`.
    def first_or_create!(attributes = nil, &block)
      record = first
      return record unless record.nil?
      created = @model.new(scope_attributes.merge(attributes || {}))
      yield created if block_given?
      created.save!
      created
    end

    # Accept Rails' `batch_size:`, `start:`, `finish:`, `error_on_ignore:` keywords
    # alongside `order:` on CRuby, and return an Enumerator when no block is given.
    alias_method :rh_shared_find_each, :find_each

    def find_each(start: nil, finish: nil, batch_size: 1000, error_on_ignore: nil, order: :asc, &block)
      return enum_for(:find_each, start: start, finish: finish, batch_size: batch_size, error_on_ignore: error_on_ignore, order: order) unless block_given?
      rel = self
      pk = "#{@table}.#{@model.primary_key}"
      rel = rel.where("#{pk} >= ?", start) unless start.nil?
      rel = rel.where("#{pk} <= ?", finish) unless finish.nil?
      rel.send(:rh_shared_find_each, order: order, &block)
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
    # Only that chaining uses the proxy's Relation, so a read keeps what builds
    # it (`_association_relation`): a page that walks preloaded rows builds none.
    # `cache_ivar` is where the owner keeps preloaded rows, `:@cards_cache` for `:cards`: the emitted
    # reader names it, so that no read spells it out.
    def self._association_proxy(model, fk_col, owner_id, owner, assoc_name, rows, cache_ivar, type_col = nil, type_val = nil, unscope_fk = false)
      if rows.is_a?(ActiveRecord::Associations::CollectionProxy) &&
          rows._assoc_owner.equal?(owner) && rows._assoc_name == assoc_name
        return rows
      end
      if rows.is_a?(ActiveRecord::Relation)
        rows._attach_association_owner(owner, assoc_name, fk_col, type_col, type_val)
        return rows
      end
      # An owner unsaved at the read keeps `none`, also when it is saved before the Relation is built.
      owner_id = nil if owner_id == 0 && owner.respond_to?(:new_record?) && owner.new_record?
      # The scope is the read's, default or current, not that of the first use: a scoped model's Relation starts here.
      base = new(model) if model._read_through_relation?
      source = [model, base, fk_col, owner_id, type_col, type_val, unscope_fk, rows]
      proxy = ActiveRecord::Associations::CollectionProxy.new(rows || [], source, owner, assoc_name)
      if !owner.nil? && !rows.nil? && owner.instance_variable_defined?(cache_ivar) && owner.instance_variable_get(cache_ivar).equal?(rows)
        owner.instance_variable_set(cache_ivar, proxy)
      end
      proxy
    end

    # The Relation behind a `has_many` proxy, from what the read kept: the
    # owner's rows by foreign key, already loaded with those the read holds.
    def self._association_relation(owner, assoc_name, source)
      model, base, fk_col, owner_id, type_col, type_val, unscope_fk, rows = source
      base ||= new(model, false)
      rel = if owner_id.nil?
        base.none
      else
        base = base.unscope(where: fk_col) if unscope_fk
        conds = { fk_col => owner_id }
        conds[type_col] = type_val unless type_col.nil?
        base.where(conds)
      end
      rel._attach_association_owner(owner, assoc_name, fk_col, type_col, type_val)
      rel._preload_association_records(rows) unless rows.nil?
      rel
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

    private

    def _cruby_pluck_decoder(col)
      if col.is_a?(String) && col.include?(".")
        cleaned = col.delete('"').delete("`").strip
        if QUALIFIED_COLUMN_RE.match?(cleaned)
          table, attr = cleaned.split(".", 2)
          attr_sym = attr.to_sym
          if table == @model.table_name.to_s
            return [@model, attr_sym]
          elsif ActiveRecord::Base.respond_to?(:_cruby_models_for_table)
            candidates = ActiveRecord::Base._cruby_models_for_table(table)
            target = candidates.find { |m| m.respond_to?(:schema_columns) && m.schema_columns.include?(attr_sym) } || candidates.first
            return [target, attr_sym] if target
          end
        end
      end
      [@model, col.respond_to?(:to_sym) ? col.to_sym : col]
    end

    def _cruby_column_type(target_model, table_name, attr_sym)
      has_generated_schema = target_model.respond_to?(:schema_boolean_columns) &&
                             target_model.method(:schema_boolean_columns).owner != ActiveRecord::Base.singleton_class
      if has_generated_schema
        return :boolean if target_model.schema_boolean_columns.include?(attr_sym)
        return :datetime if target_model.respond_to?(:schema_time_columns) && target_model.schema_time_columns.include?(attr_sym)
        return :date if target_model.respond_to?(:schema_date_columns) && target_model.schema_date_columns.include?(attr_sym)
        return :decimal if target_model.respond_to?(:schema_decimal_columns) && target_model.schema_decimal_columns.include?(attr_sym)
        return nil
      end
      return nil unless defined?(ActiveRecord::Connection) && ActiveRecord::Connection.respond_to?(:shared)
      t = table_name.to_s
      return nil if t.empty?
      cache = (Thread.current[:__rh_pluck_schema_types] ||= {})
      slot = defined?(::Db) && ::Db.respond_to?(:connection_slot) ? ::Db.connection_slot(false) : nil
      key = [slot, t]
      cols = cache[key]
      if cols.nil?
        prev_suppressed = Thread.current[:active_support_publishing_sql]
        Thread.current[:active_support_publishing_sql] = true
        begin
          raw_cols = ActiveRecord::Connection.shared.schema_cache.columns_hash(t)
          cols = {}
          raw_cols.each { |name, col_obj| cols[name.to_sym] = col_obj.type }
          cache[key] = cols unless cols.empty?
        rescue StandardError
          cols = {}
        ensure
          Thread.current[:active_support_publishing_sql] = prev_suppressed
        end
      end
      cols[attr_sym]
    end

    def _cruby_decode_plucked_value(target_model, attr_sym, raw)
      val = target_model.decode_plucked(attr_sym, raw)
      return nil if val.nil?
      return val unless attr_sym.is_a?(Symbol)
      table_name = target_model.respond_to?(:table_name) ? target_model.table_name : nil
      col_type = _cruby_column_type(target_model, table_name, attr_sym)
      case col_type
      when :boolean
        return val if val == true || val == false
        return val != 0 if val.is_a?(Integer)
        s = val.to_s.downcase
        return false if s == "0" || s == "f" || s == "false" || s.empty?
        true
      when :datetime
        val.is_a?(String) ? ActiveSupport.present_db(ActiveSupport.parse_db_time(val)) : val
      when :date
        if val.is_a?(String) && defined?(Date)
          begin
            Date.iso8601(val[0, 10])
          rescue ArgumentError
            val
          end
        else
          val
        end
      when :decimal
        defined?(BigDecimal) && !val.is_a?(BigDecimal) ? BigDecimal(val.to_s) : val
      else
        val
      end
    end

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
      return [nil, nil] unless from_model._association_direct_joinable?(sym)
      refl = from_model.reflect_on_association(sym)
      return [nil, nil] if refl.nil? || refl.polymorphic? || target.nil?
      return [nil, nil] unless target.method(:_default_scope_where).owner == ActiveRecord::Base.singleton_class
      return [nil, nil] unless target._sti_type_names.empty?
      fk = refl.foreign_key
      return [nil, nil] if fk.nil? || fk.empty?
      adapter = ActiveRecord.adapter
      from_table = adapter.quote_column_name(from_model.table_name)
      to_table = adapter.quote_column_name(target.table_name)
      q_fk = adapter.quote_column_name(fk)
      frag = case refl.macro
             when :belongs_to
               q_pk = adapter.quote_column_name(target.primary_key)
               "#{kind} #{to_table} ON #{to_table}.#{q_pk} = #{from_table}.#{q_fk}"
             when :has_many, :has_one
               q_pk = adapter.quote_column_name(from_model.primary_key)
               "#{kind} #{to_table} ON #{to_table}.#{q_fk} = #{from_table}.#{q_pk}"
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

  # Emit `instantiation.active_record` for explicit-`select` relations too
  # (the default `@select_sql.nil?` path fires via `_hydrate_all`).
  # Prepended so it composes cleanly with `RelationSqlLoadName` (also prepended)
  # instead of `alias_method` creating a super-chain cycle.
  module RelationInstantiationInstrumentation
    def load_records
      listening = !@select_sql.nil? &&
                  defined?(ActiveSupport::Notifications) &&
                  ActiveSupport::Notifications.respond_to?(:listening?) &&
                  ActiveSupport::Notifications.listening?("instantiation.active_record")
      start = listening ? ActiveSupport::Notifications.monotonic_now : nil
      records = super
      if listening && records.is_a?(Array) && !records.empty?
        ActiveSupport::Notifications.publish(
          "instantiation.active_record",
          start,
          ActiveSupport::Notifications.monotonic_now,
          { record_count: records.length, class_name: @model.name }
        )
      end
      records
    end
  end
  Relation.prepend(RelationInstantiationInstrumentation)

  module Associations
    # Array-backed association proxy returned by CRuby direct `has_many`
    # readers. Inherits from `Array` so `is_a?(Array)`, `==`, `equal?`
    # identity on preloaded caches, and all Enumerable/Array operations run
    # directly over the folded/preloaded rows with zero extra SQL, while
    # Relation query chains, scopes, and association mutators (`build`,
    # `create`, `create!`, `<<`, `delete_all`, `destroy_all`) delegate to
    # the owner-bound `ActiveRecord::Relation`.
    class CollectionProxy < Array
      attr_reader :_assoc_owner, :_assoc_name

      # `relation_source` is the Relation, or the Array of what builds it.
      def initialize(rows, relation_source, owner, assoc_name)
        super(rows)
        @_relation_source = relation_source
        @_assoc_owner = owner
        @_assoc_name = assoc_name
      end

      # The owner-bound Relation, built once, by the first method that needs it.
      # One ivar holds the Relation and, until then, what builds it: a proxy is
      # an Array, so an ivar past the third costs every read another object. It
      # is read once here: another thread may store the Relation meanwhile.
      def _relation
        source = @_relation_source
        return source unless source.is_a?(Array)
        relation = ActiveRecord::Relation._association_relation(@_assoc_owner, @_assoc_name, source)
        @_relation_source = relation unless frozen?
        relation
      end

      # A copy shares the Relation, so a record written through one is seen by the other.
      def initialize_copy(other)
        super
        @_relation_source = other._relation
      end

      def to_a
        Array.new(self)
      end

      def select(*specs, &block)
        return super(&block) if specs.empty? && block_given?
        _relation.select(*specs)
      end

      def find(*args, &block)
        if args.empty?
          super(&block)
        elsif block && args.length == 1
          super(args[0], &block)
        elsif args.length == 1
          _relation.find(args[0])
        else
          _relation.find(args)
        end
      end

      def count(*args, &block)
        if args.empty? && !block
          _relation.count
        elsif args.length == 1 && !block && (args[0].is_a?(Symbol) || args[0].is_a?(String))
          _relation.count_of(args[0])
        else
          super(*args, &block)
        end
      end

      def sum(*args, &block)
        return super(&block) if block
        return super() if args.empty?
        return _relation.sum(*args) if args.length == 1 && (args[0].is_a?(Symbol) || args[0].is_a?(String))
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
        rec = _relation.build(conditions, &block)
        Array.instance_method(:push).bind_call(self, rec) unless any? { |r| r.equal?(rec) }
        rec
      end
      alias_method :new, :build

      def create(conditions = {}, &block)
        begin
          rec = _relation.create(conditions, &block)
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
          rec = _relation.create!(conditions, &block)
        ensure
          _reset_owner_cache!
        end
        Array.instance_method(:push).bind_call(self, rec) unless any? { |r| r.equal?(rec) }
        rec
      end

      def <<(*records)
        flat = records.flatten
        begin
          _relation.<<(*flat)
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
          _relation.delete_all
        ensure
          _reset_owner_cache!
          Array.instance_method(:clear).bind_call(self)
        end
      end

      def destroy_all
        begin
          _relation.destroy_all
        ensure
          _reset_owner_cache!
          Array.instance_method(:clear).bind_call(self)
        end
      end

      def find_or_create_by(conditions = {}, &block)
        begin
          _relation.find_or_create_by(conditions, &block)
        ensure
          _reset_owner_cache!
        end
      end

      def find_or_create_by!(conditions = {}, &block)
        begin
          _relation.find_or_create_by!(conditions, &block)
        ensure
          _reset_owner_cache!
        end
      end

      def create_or_find_by(conditions = {}, &block)
        begin
          _relation.create_or_find_by(conditions, &block)
        ensure
          _reset_owner_cache!
        end
      end

      def create_or_find_by!(conditions = {}, &block)
        begin
          _relation.create_or_find_by!(conditions, &block)
        ensure
          _reset_owner_cache!
        end
      end

      def reload
        _reset_owner_cache!
        _relation.unload_records
        Array.instance_method(:replace).bind_call(self, _relation.to_a)
        self
      end

      def method_missing(method, *args, **kwargs, &block)
        if _relation.respond_to?(method)
          if kwargs.empty?
            _relation.public_send(method, *args, &block)
          else
            _relation.public_send(method, *args, **kwargs, &block)
          end
        else
          super
        end
      end

      def respond_to_missing?(method, include_private = false)
        _relation.respond_to?(method, include_private) || super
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

  class Base
    def self.find_each(start: nil, finish: nil, batch_size: 1000, error_on_ignore: nil, order: :asc, &block)
      all.find_each(start: start, finish: finish, batch_size: batch_size, error_on_ignore: error_on_ignore, order: order, &block)
    end

    def self._association_class_name(name)
      needle = name.to_s
      names = _association_names
      cnames = _association_class_names
      i = names.length - 1
      while i >= 0
        return cnames[i].to_s if names[i].to_s == needle
        i -= 1
      end
      ""
    end

    def self._association_direct_joinable?(name)
      needle = name.to_s
      names = _association_names
      flags = _association_direct_joinable
      i = names.length - 1
      while i >= 0
        return !!flags[i] if names[i].to_s == needle
        i -= 1
      end
      false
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

  # Allow both compiled lambda-arg `after_commit(-> { ... })` and dynamic
  # block-form `connection.current_transaction.after_commit { ... }` on CRuby.
  class Transaction
    def after_commit(work = nil, &block)
      cb = work || block
      ActiveRecord::Base._after_commit(cb) unless cb.nil?
    end

    # Rails 7.2's `current_transaction.joinable?`.
    def joinable?
      depth = Db._txn_depth
      depth > 0 && ActiveRecord::Base._txn_parent_joinable?(depth)
    end
  end

  class Connection
    ForeignKeyDefinition = Struct.new(:from_table, :to_table, :column, :primary_key, :on_delete, :on_update) unless const_defined?(:ForeignKeyDefinition)

    def tables
      select_rows("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name").map { |row| row[0].to_s }
    end

    def open_transactions
      Db._txn_depth
    end

    def current_transaction
      ActiveRecord::Base.current_transaction
    end

    def query_value(sql)
      select_value(sql)
    end

    def quote_table_name(name)
      "\"#{name.to_s.gsub('"', '""')}\""
    end

    def quote_column_name(name)
      "\"#{name.to_s.gsub('"', '""')}\""
    end

    def update(sql, name = nil, binds = [])
      exec_update(sql, name, binds)
    end

    def insert(sql, name = nil, _pk = nil, id_value = nil, _sequence_name = nil, binds = [])
      exec_update(sql, name, binds)
      id_value || select_value("SELECT last_insert_rowid()")
    end

    def foreign_keys(table)
      rows = select_rows("PRAGMA foreign_key_list(#{quote(table.to_s)})")
      rows.map do |row|
        on_del = normalize_fk_action(row[6])
        on_upd = normalize_fk_action(row[5])
        ForeignKeyDefinition.new(table.to_s, row[2].to_s, row[3].to_s, row[4].to_s, on_del, on_upd)
      end
    end

    def alter_table(_table_name, *_args, **_options)
      yield if block_given?
      nil
    end

    def add_reference(table, ref_name, type: :integer, foreign_key: false, index: true, null: true, polymorphic: false, default: NO_DEFAULT, **_options)
      if foreign_key && polymorphic
        raise ArgumentError, "Cannot add a foreign key on a polymorphic reference"
      end
      col_name = "#{ref_name}_id"
      sql_type = case type.to_sym
      when :string then "varchar"
      when :integer, :bigint then "integer"
      else type.to_s
      end
      sql = +"ALTER TABLE #{quote_table_name(table)} ADD COLUMN #{quote_column_name(col_name)} #{sql_type}"
      sql << " DEFAULT " << quote_default_for_ddl(default, type) unless default.equal?(NO_DEFAULT)
      sql << " NOT NULL" if null == false
      if foreign_key
        fk_opts = foreign_key.is_a?(Hash) ? foreign_key : {}
        to_table = fk_opts[:to_table] || fk_opts["to_table"] || ActiveSupport::Inflector.pluralize(ref_name.to_s)
        pk = fk_opts[:primary_key] || fk_opts["primary_key"] || "id"
        on_delete = fk_action_sql(fk_opts[:on_delete] || fk_opts["on_delete"])
        on_update = fk_action_sql(fk_opts[:on_update] || fk_opts["on_update"])
        sql << " REFERENCES #{quote_table_name(to_table)} (#{quote_column_name(pk)})"
        sql << " ON DELETE #{on_delete}" if on_delete
        sql << " ON UPDATE #{on_update}" if on_update
        alter_table(table) {}
      end
      # Not with foreign keys on: SQLite refuses a REFERENCES column with a default on a table that holds rows.
      fk_off = foreign_key && !default.equal?(NO_DEFAULT) && !default.nil? && select_value("PRAGMA foreign_keys").to_i == 1
      begin
        execute("PRAGMA foreign_keys = OFF") if fk_off
        execute(sql)
      ensure
        execute("PRAGMA foreign_keys = ON") if fk_off
      end
      if polymorphic
        poly_sql = +"ALTER TABLE #{quote_table_name(table)} ADD COLUMN #{quote_column_name("#{ref_name}_type")} varchar"
        poly_sql << " NOT NULL" if null == false
        execute(poly_sql)
      end
      if index
        idx_cols = polymorphic ? ["#{ref_name}_type", col_name] : [col_name]
        idx_opts = index.is_a?(Hash) ? index.transform_keys(&:to_sym) : {}
        idx_opts = { name: "index_#{table}_on_#{ref_name}" }.merge(idx_opts) if polymorphic
        add_index(table, idx_cols, **idx_opts)
      end
      nil
    end

    private

    def fk_action_sql(action)
      return nil if action.nil?
      case action.to_sym
      when :cascade then "CASCADE"
      when :nullify then "SET NULL"
      when :restrict then "RESTRICT"
      else raise ArgumentError, "Unsupported foreign key action: #{action.inspect}"
      end
    end

    def normalize_fk_action(action)
      case action.to_s.upcase
      when "CASCADE" then :cascade
      when "SET NULL" then :nullify
      when "RESTRICT" then :restrict
      else nil
      end
    end
  end

  # Rails' `ActiveRecord::Migration.suppress_messages` / `#suppress_messages`
  # (used by migration tests to silence DDL log output).
  class Migration
    def self.suppress_messages
      yield
    end

    def suppress_messages
      yield
    end
  end
end
