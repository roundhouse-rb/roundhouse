# frozen_string_literal: true
# Multi-id finder misses need the pluralizer even without app view helpers.
require_relative "../inflector"

module ActiveRecord
  # The `where` casts of an enum column live beside the Relation that
  # calls them (through a model's generated `_enum_where_value`), not in
  # base.rb: the strict runtimes translate base.rb and have no runtime
  # Relation, so they never cast a `where` value at run time.

  # A `where` value on an Integer enum column, cast as Rails' enum type
  # serializes one (activerecord 8.1.4): a label, Symbol or String, is
  # its stored value, an Integer passes, and anything else casts as the
  # Integer column would: a numeric String or a Float is its Integer,
  # `true`/`false` are 1/0, and a label no mapping names is nil, which
  # the predicate writes as `IS NULL`. `nil_label` is the mapping's `nil`
  # entry's label (`unknown: nil`), "" when it has none. Unlike the
  # writer's `enum_int` this does not raise: Rails' `where` doesn't.
  def self.enum_where_int(value, labels, values, nil_label)
    result = nil
    if value.is_a?(Integer)
      result = value
    elsif value.is_a?(Float)
      result = value.to_i
    elsif value == true
      result = 1
    elsif value == false
      result = 0
    elsif value.is_a?(Symbol) || value.is_a?(String)
      text = value.to_s
      found = nil_label != "" && text == nil_label
      i = 0
      while !found && i < labels.length
        if labels[i] == text
          result = values[i]
          found = true
        end
        i += 1
      end
      result = text.to_i if !found && value.is_a?(String) && text.match?(/\A\s*[+-]?\d/)
    end
    result
  end

  # A value assigned to an Integer enum, cast as Rails' enum type casts one
  # (activerecord 8.1.4), by its own type: a String or Symbol names a label
  # only, a number a stored value only. nil for one no entry names.
  def self.enum_stored_int(value, labels, values)
    result = nil
    i = 0
    if value.is_a?(Symbol) || value.is_a?(String)
      text = value.to_s
      while result.nil? && i < labels.length
        result = values[i] if labels[i] == text
        i += 1
      end
    elsif value.is_a?(Integer) || value.is_a?(Float)
      while result.nil? && i < values.length
        result = values[i] if values[i] == value
        i += 1
      end
    end
    result
  end

  # The enum writer's cast: nil for a blank, whatever the column allows (the
  # INSERT is what a NOT NULL column refuses it at).
  def self.enum_cast_int(value, labels, values, attr)
    result = ActiveRecord.enum_stored_int(value, labels, values)
    text = value.to_s
    if result.nil? && value != false && text.match?(/[^[:space:]]/)
      raise ArgumentError, "'" + text + "' is not a valid " + attr
    end
    result
  end

  # `enum_where_int` for a String-valued mapping: a label is its stored
  # value, and anything else binds as Rails' String column type
  # serializes it: a Symbol or a number is its text, `true`/`false` are
  # "t"/"f".
  def self.enum_where_str(value, labels, values, nil_label)
    result = nil
    if value.is_a?(Symbol) || value.is_a?(String)
      text = value.to_s
      result = text
      found = nil_label != "" && text == nil_label
      result = nil if found
      i = 0
      while !found && i < labels.length
        if labels[i] == text
          result = values[i]
          found = true
        end
        i += 1
      end
    elsif value == true
      result = "t"
    elsif value == false
      result = "f"
    elsif value.is_a?(Integer) || value.is_a?(Float)
      result = value.to_s
    end
    result
  end

  # A lazy, chainable query builder — the metaprogramming-free analog of
  # ActiveRecord::Relation. Lowered model code drives it: `scope`s become
  # class methods that take/return a Relation, associations return one,
  # and a query chain (`Model.where(...).order(...).limit(...)`) is a
  # sequence of Relation method calls that only touches the database at a
  # terminal (`to_a`/`each`/`first`/`count`/…).
  #
  # No `method_missing`, no `define_method`: every method is written out.
  # The model is held as a plain class-object value (`@model`) whose
  # `_table_sql` / `instantiate` class methods supply the per-model facts;
  # calling them is ordinary dispatch.
  #
  # Database access and value escaping go through `ActiveRecord.adapter`
  # (the `AdapterInterface`) rather than the raw `Db` primitive, so the
  # whole class types against the same adapter contract `Base` uses — no
  # target-specific surface leaks in here. Chain methods answer a new
  # relation (`spawn` plus an in-place `*!` step) and leave the receiver
  # as it was, as in Rails, so two relations derived from one base never
  # see each other's clauses.
  #
  # Terminals memoize: the first `to_a` loads and caches the records
  # (Rails' loaded-relation contract), so `map` + `each` + `empty?` on
  # the same relation hit the database once, not once per call — and
  # record mutations made between terminals (lobsters' current_vote
  # stamping) survive to the render. A chain method answers a relation
  # without the receiver's cache (or, for `order`, a sorted copy of it),
  # and the receiver keeps its own.
  # An association the relation's own query reads in a JOIN. Rails loads
  # `includes(:tags).where(tags: …).order(tags: …)` in one query, so each
  # record's `tags` holds only the rows it keeps, in its order:
  # `Relation#eager_rows` asks for them. `nested` is what those rows
  # preload in turn.
  class EagerFilter
    def initialize(nested)
      @nested = nested
    end

    def nested
      @nested
    end
  end

  # Rails' `ActiveRecord::Promise` (promise.rb), what an `async_*` query
  # answers: `value` is the query's result, `then` chains a block onto it
  # and answers a Promise of the block's value. With no async executor
  # configured Rails runs the query at once and answers a
  # `Promise::Complete`; this runtime has no executor, so every Promise
  # is complete.
  class Promise
    def initialize(value)
      @value = value
    end

    def value
      @value
    end

    def pending?
      false
    end

    def then
      Complete.new(yield(@value))
    end

    class Complete < Promise
    end
  end

  # The value of `where(subject: value)` on a polymorphic belongs_to whose records only the run knows.
  class PolymorphicCondition
    def initialize(type_column, value)
      @type_column = type_column
      @value = value
    end

    def type_column
      @type_column
    end

    def value
      @value
    end

    # What a value other than a relation holds: a list's members, or the one record, key or nil.
    def records
      return [@value] if @value.nil? || @value.is_a?(Base) || @value.is_a?(String) || @value.is_a?(Integer) || @value.is_a?(Symbol) || @value.is_a?(Range)
      return @value if @value.is_a?(Array)
      @value.respond_to?(:to_a) ? @value.to_a : [@value]
    end
  end

  class Relation
    # `scoped` false is `Model.unscoped`: no default scope. Otherwise the
    # model's `default_scope { where(…) }` is added here, when the
    # relation is built, as Rails evaluates it — every query root on a
    # model is a `Relation.new`, so this is the one place it applies.
    #
    # Inside `rel.scoping { … }` of the same model the root starts from
    # that relation instead, as Rails' `all` answers `scope.clone`
    # (scoping/named.rb): its conditions, order, limit, offset, select
    # and preloads, in place of the default scope. `Model.unscoped`
    # (`scoped` false) is Rails' bare `relation`, which never reads it.
    #
    # Known gap: Rails builds an association's relation from
    # `scope_for_association`, which ignores the current scope. The
    # compiler's association seeds are `Relation.new(Target)` too; the
    # `where_scope` seed (a class method reached through an association)
    # drops what it copied, and so does the preload batch of a belongs_to,
    # but the `where` seeds (an association chain such as
    # `owner.items.where(…)`, a through reader, the other preload batches)
    # cannot be told from a class-level `Target.where`, so under a
    # `scoping` of their target model they keep that scope.
    def initialize(model, scoped = true)
      @model = model
      @table = model._table_sql
      _start_lists
      # Rails' `reordering_value`: set by `reorder`, so a merge of this
      # relation replaces the receiver's ordering instead of extending it.
      @reordering = false
      @select_sql = nil
      @distinct = false
      @optimizer_hints = ""
      @limit = nil
      @offset = nil
      @skip_preloading = false
      # Rails' NullRelation flag: `Model.none` and `where(id: [])` must not
      # hit the database. Chain methods call `unload_records`, which keeps
      # an empty loaded cache when `@null` is set so terminals stay quiet.
      @null = false
      # `none` itself, apart from the `(1 = 0)` it adds: `unscope(:where)` keeps it, as Rails' NullRelation does.
      @none = false
      # The list of an owner with no id (`_null_without`), through which nothing is created.
      @unsaved_owner = false
      @records = nil
      @opaque_wheres = false
      @from = nil
      # The name a relation given to `from` goes by there (`from(rel, :recent)`).
      @from_name = nil
      # `readonly`: every record this relation loads is read-only.
      @readonly = false
      # `lock`'s clause (`FOR UPDATE`), after the LIMIT/OFFSET; "" for
      # none, and on SQLite, which takes none (connection.rb's `lock`).
      @lock_clause = ""
      @friendly = false
      # The record whose has_many this relation was built off, and the
      # association's name (`_inversed_from`); nil for any other relation.
      @inverse_owner = nil
      @inverse_name = nil
      # The columns that have the owner's id and, for `as:`, its class.
      @owner_key = nil
      @owner_type = nil
      # The owner's own rows of it, when they were loaded, and what the list gives each of its records.
      @list_target = nil
      @list_seeds = @scope_attributes
      # This relation itself, while it is an owner's whole list (`joined_list?`).
      @whole_list = nil
      names = @model._sti_type_names
      where!(type: names) unless names.empty?
      @inherited_scope = false
      scope = scoped ? Relation.current_scope_for(@model) : nil
      if scope.nil?
        apply_default_scope! if scoped
      else
        scope.copy_query_state_to(self)
        @inherited_scope = true
      end
    end

    # The empty lists a new relation starts from, each its own. The CRuby
    # and JRuby trees start every relation from one empty list instead
    # (active_record_relation_ext.rb).
    def _start_lists
      @wheres = []
      @where_cols = []
      # Parallel to `@wheres`: true when that clause forced NullRelation
      # (`none` / empty IN). Unscope clears `@null` only when none remain —
      # never by scanning SQL text (a value like title "1=0" must not stick).
      @where_null = []
      @joins = []
      @orders = []
      @groups = []
      @havings = []
      @ctes = []
      @includes = []
      @references = []
      # `annotate`'s comments, as given (Rails' `annotate_values`).
      @annotations = []
      @hash_columns = []
      @scope_attributes = {}
      # Which of these lists `spawn` left shared with another relation
      # (see `spawn`): the where clauses (with their columns and null
      # flags), joins, orders, groups, havings, CTEs, includes, references.
      @shared_wheres = false
      @shared_joins = false
      @shared_orders = false
      @shared_groups = false
      @shared_havings = false
      @shared_ctes = false
      @shared_includes = false
      @shared_references = false
      nil
    end

    # The innermost `scoping { … }` relation of exactly this model on
    # this thread, or nil. A scope of an STI relative is not taken: Rails
    # merges an ancestor's scope (`relation.merge!(scope)`) rather than
    # cloning it, which this runtime does not model.
    def self.current_scope_for(model)
      scopes = Db._current_scopes
      return nil if scopes.nil?
      # Innermost last: the last match wins.
      found = nil
      scopes.each { |scope| found = scope if scope.model.name == model.name }
      found
    end

    # Rails' `Relation#scoping`: for the block, this relation is the
    # current scope of its model, so `Model.all`, `Model.where` and every
    # other class-level query start from it. Per thread, as Rails' scope
    # registry is, and restored after the block, also when it raises.
    # Answers the block's value.
    def scoping
      scopes = Db._push_current_scope(self)
      value = nil
      begin
        value = yield
      ensure
        scopes.pop
      end
      value
    end

    # Copy this relation's query state onto `target`, as Rails' `clone`
    # copies a relation's values: not its loaded rows or memos.
    def copy_query_state_to(target)
      target.take_query_lists(
        @wheres,
        @where_cols,
        @where_null,
        @joins,
        @orders,
        @groups,
        @havings,
        @ctes,
        @includes,
        @references,
        @scope_attributes
      )
      target.take_query_scalars(
        @select_sql,
        @distinct,
        @optimizer_hints,
        @limit,
        @offset,
        @skip_preloading,
        @null,
        @none,
        @opaque_wheres,
        @from,
        @from_name,
        @readonly,
        @lock_clause,
        @friendly,
        @reordering
      )
    end

    def take_query_scalars(select_sql, distinct, hints, limit, offset, skip_preloading, null, none, opaque, from, from_name, readonly, lock_clause, friendly, reordering)
      @select_sql = select_sql
      @distinct = distinct
      @optimizer_hints = hints
      @limit = limit
      @offset = offset
      @skip_preloading = skip_preloading
      @null = null
      @none = none
      @opaque_wheres = opaque
      @from = from
      @from_name = from_name
      @readonly = readonly
      @lock_clause = lock_clause
      @friendly = friendly
      @reordering = reordering
      unload_records
      self
    end

    # An association's relation ignores the current scope, as Rails'
    # `scope_for_association` does: put back what a root built outside
    # any `scoping` holds (the bare relation, then the default scope).
    # Only the compiler reaches it, straight on a `Relation.new` (the
    # association seed `where_scope`, the preload batch of a belongs_to),
    # so nothing else is lost.
    def drop_inherited_scope!
      return self unless @inherited_scope
      @inherited_scope = false
      Relation.new(@model, false).copy_query_state_to(self)
      apply_default_scope!
      self
    end

    # Rails' `default_scope`: the model's conditions (`{}` for a model
    # with none), skipped inside the model's `unscoped { … }` block.
    # Added with `where!`, so they are attributed to their columns:
    # `unscope(where: :col)` and `rewhere` lift them, and a record built
    # through the relation starts with them.
    def apply_default_scope!
      return if Relation.unscoped_tables.include?(@table)
      conditions = @model._default_scope_where
      where!(conditions) unless conditions.empty?
      apply_relation_scopes! if @model._default_scoped?
      nil
    end

    # The model's own scopes for its default ones, run on this relation.
    # Rails evaluates them with the model's default scope off
    # (`evaluate_default_scope`), so a query on the model inside one is not
    # scoped again; another model's is.
    def apply_relation_scopes!
      tables = Relation.unscoped_tables
      tables << @table
      scoped = self
      begin
        scoped = @model._apply_default_scopes(self)
      ensure
        tables.pop
      end
      scoped.copy_query_state_to(self)
      nil
    end

    # This relation's conditions as the rest of an ON clause. One that
    # joins would need its own joins ahead of them, so it is refused
    # rather than narrowed by less than it says.
    def join_scope_sql
      raise("a default scope that joins cannot be joined into (#{@table})") if @joins.length > 0
      return "" if @wheres.length == 0
      Relation.inline_sql(" AND #{@wheres.join(" AND ")}")
    end

    # The tables whose model is inside `Model.unscoped { … }`, innermost
    # last. Per thread, as Rails' scope registry is: a request served on
    # another thread meanwhile keeps the scope. Held by the Db shim, as
    # the transaction state is, so the list is typed `Array[String]`.
    def self.unscoped_tables
      Db._unscoped_tables
    end

    # Drop the loaded-records memo. A null relation keeps `[]` so a later
    # `to_a` / `ids` / `exists?` does not re-query through `(1 = 0)`.
    #
    # Also drops `@cache_keys`/`@cache_versions` (roundhouse #1034,
    # CodeRabbit): `cache_key`/`cache_version` memoize by timestamp
    # column, keyed off `to_sql` at the time of the FIRST call. Chain
    # methods (`where`, `order`, …) mutate this same relation object in
    # place and call `unload_records`, but until now never touched
    # those two memos — `rel.cache_key; rel.where(...); rel.cache_key`
    # answered the OLD digest, over SQL the relation no longer runs, on
    # every one of those chain methods. `unload_records` already runs
    # on exactly the chain methods that change `bound_sql`, so clearing
    # the memos here (rather than duplicating that same call list) keeps
    # them invalidated together by construction.
    def unload_records
      if @null
        @records = []
      else
        @records = nil
      end
      @cache_keys = nil
      @cache_versions = nil
    end

    # Rails NullRelation — set only from `none` / a lasting non-negated
    # empty-IN `where`, never from the pure predicate builder.
    def null_relation?
      @null
    end

    # Set by `none` alone, which `unscope(:where)` does not undo.
    def explicit_none?
      @none
    end

    def mark_null!
      @null = true
      unload_records
    end

    # True when a hash condition contains an empty IN list (`id: []`) or no conditions on a table it names
    # (`rooms: {}`). Not a coded column's value compared whole: an empty Array under `type: Array` is the NULL it
    # stores, a Hash's Arrays are its contents.
    def hash_has_empty_in?(condition)
      condition.each do |key, val|
        # (`"posts.options" => []` is the column's own, as `where` reads it)
        column = condition_column(key)
        own = own_column_name(column)
        if val.is_a?(Hash) && !own_column?(column)
          return true if val.empty?
          # (which of its keys are columns, the model of the table named knows)
          named = table_relation(column)
          return true if (named.nil? ? self : named).hash_has_empty_in?(val)
        elsif coded_column?(own) && @model._coded_forces_equality(own, val)
          next
        elsif val.is_a?(Array) || val.is_a?(Set)
          return true if val.empty?
        elsif val.is_a?(PolymorphicCondition)
          return true if !val.value.is_a?(Relation) && val.records.empty?
        end
      end
      false
    end

    # Rails' `Relation#spawn`: a new relation that shares this one's
    # query state but not its accumulator arrays. Every chain method
    # starts with it, and scopes call it on entry, so a fork like
    # campfire's sidebar (`visible.with_direct_rooms` beside
    # `visible.with_ordered_room.without_direct_rooms`) does not let
    # one branch's joins/orders/wheres pollute the other.
    #
    # Copy-on-write, per list: `clone` already shares the list objects.
    # Both sides mark every list shared, and a list is copied by the side
    # that writes to it, just before the write (`own_wheres`, `own_orders`,
    # …): every in-place write of a list goes through its owner, so no
    # relation sees another's. A chain method copies only what it writes:
    # `order` the orders, `where` the where clauses, `limit` nothing, where
    # copying all ten lists on the first write made ten Arrays per step
    # (campfire's sidebar takes 32 steps a request). Accumulators are
    # copied element-wise (no `Array#dup` — keep the element type the
    # typer already knows); `@records` is shared until a chain method
    # clears it, matching Rails' loaded-spawn contract.
    def spawn
      share_lists
      clone
    end

    def share_lists
      @shared_wheres = true
      @shared_joins = true
      @shared_orders = true
      @shared_groups = true
      @shared_havings = true
      @shared_ctes = true
      @shared_includes = true
      @shared_references = true
      nil
    end

    # A fork that queries again, as every Rails query method's is
    # (`initialize_copy` resets the loaded rows): for a chain method
    # that changes no query state, so a reload of the receiver is not
    # answered from rows the fork kept.
    def unloaded_spawn
      fork = spawn
      fork.unload_records
      fork
    end

    # Every list copied, when any is still shared: for the chain methods
    # that rework several lists at once (`merge!`, `or!`, `unscope`, …).
    # Through `take_query_lists`, the copy every list's type is checked on
    # (called here with this relation's own lists, it keeps their types).
    def own_lists
      if @shared_wheres || @shared_joins || @shared_orders || @shared_groups ||
         @shared_havings || @shared_ctes || @shared_includes || @shared_references
        take_query_lists(
          @wheres,
          @where_cols,
          @where_null,
          @joins,
          @orders,
          @groups,
          @havings,
          @ctes,
          @includes,
          @references,
          @scope_attributes
        )
      end
      self
    end

    # The where clauses, their columns and null flags are one list each but
    # are written together (`push_where_cols`, `pop_where`).
    def own_wheres
      if @shared_wheres
        @shared_wheres = false
        @wheres = copy_string_list(@wheres)
        @where_cols = copy_cols_list(@where_cols)
        @where_null = copy_bool_list(@where_null)
      end
      self
    end

    def own_joins
      if @shared_joins
        @shared_joins = false
        @joins = copy_string_list(@joins)
      end
      self
    end

    def own_orders
      if @shared_orders
        @shared_orders = false
        @orders = copy_string_list(@orders)
      end
      self
    end

    def own_groups
      if @shared_groups
        @shared_groups = false
        @groups = copy_string_list(@groups)
      end
      self
    end

    def own_havings
      if @shared_havings
        @shared_havings = false
        @havings = copy_string_list(@havings)
      end
      self
    end

    def own_ctes
      if @shared_ctes
        @shared_ctes = false
        @ctes = copy_string_list(@ctes)
      end
      self
    end

    def own_includes
      if @shared_includes
        @shared_includes = false
        @includes = copy_symbol_list(@includes)
      end
      self
    end

    def own_references
      if @shared_references
        @shared_references = false
        @references = copy_string_list(@references)
      end
      self
    end

    # List accumulators go through copy_* so inference types the
    # parameters. Scalars come from `clone` (shallow ivar copy).
    def take_query_lists(wheres, where_cols, where_null, joins, orders, groups, havings, ctes, includes, references, attrs)
      @wheres = copy_string_list(wheres)
      @where_cols = copy_cols_list(where_cols)
      @where_null = copy_bool_list(where_null)
      @joins = copy_string_list(joins)
      @orders = copy_string_list(orders)
      @groups = copy_string_list(groups)
      @havings = copy_string_list(havings)
      @ctes = copy_string_list(ctes)
      @includes = copy_symbol_list(includes)
      @references = copy_string_list(references)
      @scope_attributes = copy_scope_attributes(attrs)
      # Every list is this relation's own now.
      @shared_wheres = false
      @shared_joins = false
      @shared_orders = false
      @shared_groups = false
      @shared_havings = false
      @shared_ctes = false
      @shared_includes = false
      @shared_references = false
      self
    end

    def copy_string_list(xs)
      out = []
      xs.each { |x| out << x }
      out
    end

    def copy_bool_list(xs)
      out = []
      xs.each { |x| out << x }
      out
    end

    # Each inner list is built fresh per clause by `push_where_cols` and
    # nothing appends to it afterwards, so a shallow copy of the outer
    # list is a faithful copy.
    def copy_cols_list(xs)
      out = []
      xs.each { |x| out << x }
      out
    end

    def copy_symbol_list(xs)
      out = []
      xs.each { |x| out << x }
      out
    end

    def copy_scope_attributes(attrs)
      attrs
    end

    # ---- chain methods (return a new relation) ----------------------

    # `with_recursive(parents: [base, step])` — a recursive common table
    # expression, each named part the UNION ALL of its relations (Rails
    # 7.1). Rendered ahead of the SELECT; `from("parents")` then reads
    # from it. lobsters walks a comment's ancestors this way on the reply
    # page (`Comment#parents`).
    def with_recursive(ctes)
      spawn.with_recursive!(ctes)
    end

    def with_recursive!(ctes)
      unload_records
      ctes.each do |name, parts|
        # Build the UNION list with pushes rather than `map.join`: the
        # body typer's Array#map still returns Untyped, so the join
        # terminal would stay Ty::Var under RBS-seeded typing.
        sql_parts = []
        parts.each { |p| sql_parts << p.bound_sql }
        own_ctes
        @ctes << "#{name} AS (#{sql_parts.join(" UNION ALL ")})"
      end
      self
    end

    # `from("parents")` — the FROM source, in place of this model's own
    # table. A relation is a subquery under the name given; a String is
    # read as written and the name beside it is not used, as in Rails.
    def from(source, subquery_name = nil)
      spawn.from!(source, subquery_name)
    end

    def from!(source, subquery_name = nil)
      unload_records
      if source.is_a?(Relation)
        @from_name = (subquery_name || "subquery").to_s
        @from = "(#{source.bound_sql}) #{@from_name}"
      else
        @from_name = nil
        @from = source
      end
      self
    end

    # `where(hash)` / `where("raw sql")` / `where("a = ? AND b = ?", x, y)`.
    # A hash of seedable equality predicates also feeds `scope_for_create`
    # (Rails' `where_values_hash`), so `rel.where(account_id: 7).
    # find_or_initialize_by(name: "A")` builds a record carrying
    # `account_id`. Non-seedable values (arrays, ranges, nested hashes,
    # relations, qualified keys) filter only.
    def where(condition = nil, *args)
      spawn.where_args!(condition, args)
    end

    # The in-place step of `where` / `where!`, the binds as one list.
    def where_args!(condition, args)
      merge_seedable_scope(condition) if condition.is_a?(Hash)
      if condition.is_a?(Hash)
        # A clause for each column, as Rails keeps them, another table's
        # (`where(articles: { title: "a", body: "b" })`) too:
        # `unscope(where: :body)` then takes that one out.
        condition.each do |key, value|
          if value.is_a?(Hash) && !value.empty? && !own_column?(condition_column(key))
            single_table_conditions(key.to_s, value).each do |nested|
              one = {}
              one[key] = nested
              add_condition(one, args, false)
            end
          elsif value.is_a?(PolymorphicCondition)
            by_column = polymorphic_columns(key.to_s, value)
            if by_column.empty?
              one = {}
              one[key] = value
              by_column << one
            end
            by_column.each { |one| add_condition(one, args, false) }
          else
            one = {}
            one[key] = value
            add_condition(one, args, false)
          end
        end
      else
        add_condition(condition, args, false)
      end
      self
    end

    # Conditions on a table, each column's in a Hash of its own, a further table's (`table_conditions`) nested in one.
    def single_table_conditions(table, conditions)
      named = table_relation(table)
      singles = []
      conditions.each do |column, inner|
        if inner.is_a?(Hash) && !inner.empty? && !named.nil? && !named.own_column?(column)
          named.single_table_conditions(column.to_s, inner).each { |deeper| singles << { column => deeper } }
        else
          singles << { column => inner }
        end
      end
      singles
    end

    # The column a condition's key names: Rails reads an `alias_attribute` name as its column's, but for one nested under
    # a table's. The lowering renames a key written in the call, not one of a Hash made elsewhere.
    def condition_column(key)
      @model._resolve_attribute_alias(key.to_s)
    end

    # A Hash on one of the model's columns is that column's value, as Rails'
    # `has_column?` makes it (an association of the column's name or not), and
    # any other is conditions on the table the key names.
    def own_column?(key)
      @model.schema_column_types.key?(key.to_sym)
    end

    # An association's scope: `where(fk => owner.id)` that ALSO presets
    # what a `create` through this relation writes. The compiler's
    # association seed uses this so the FK is recorded even when the
    # ordinary `where` path would refuse it as non-seedable.
    def where_scope(condition)
      spawn.where_scope!(condition)
    end

    def where_scope!(condition)
      drop_inherited_scope!
      own_lists
      @scope_attributes = condition
      add_condition(condition, [], false)
      self
    end

    # Rails' `scope_for_create`: the attributes a record built through
    # this relation starts with. Empty for a relation nobody scoped.
    def scope_attributes
      @scope_attributes
    end

    def merge_scalar_scope(values)
      @scope_attributes = @scope_attributes.merge(values)
      nil
    end

    # Equality predicates from `where(hash)` that a new record can carry.
    # Later keys win. Arrays / ranges / nested hashes / relations and
    # another table's `table.col` keys are filters only, but for an Array of
    # one, which Rails compares with `=`, the Array a coded column compares
    # whole (`where(options: ["a"])` under `type: Array`) and a column's own
    # Hash: each is an equality, and Rails seeds it as given.
    # No list is written: `@scope_attributes` is replaced, never changed.
    # `nested` conditions stand under the model's own table, where Rails
    # reads a Hash's key as a table's name and not as an alias.
    def merge_seedable_scope(hash, nested = false)
      hash.each do |key, val|
        name = condition_column(key)
        if val.is_a?(Hash)
          name = key.to_s if nested
          unless own_column?(name)
            # Conditions on the model's own table seed as its columns do, on another none.
            merge_seedable_scope(val, true) if name == @table
            next
          end
          # (an empty Hash is blank to an enum's writer; it refuses another)
          val = nil if val.empty? && integer_enum?(name)
        end
        name = name.delete_prefix("#{@table}.") if name.start_with?("#{@table}.")
        whole = coded_column?(name) && @model._coded_forces_equality(name, val)
        next if val.is_a?(Relation) || val.is_a?(Range)
        next if name.include?(".")
        if val.is_a?(PolymorphicCondition)
          if val.value.is_a?(Relation)
            @scope_attributes = @scope_attributes.merge({ val.type_column.to_sym => val.value.polymorphic_type })
            next
          end
          records = val.records
          types = records.map { |record| polymorphic_type_of(record) }.uniq
          @scope_attributes = @scope_attributes.merge({ val.type_column.to_sym => types[0] }) if types.length == 1 && types[0] != ""
          next if records.length != 1 || records[0].is_a?(Relation) || records[0].is_a?(Range)
          one = records[0]
          @scope_attributes = @scope_attributes.merge({ name.to_sym => one.is_a?(Base) ? one._primary_key_value : one })
          next
        end
        val = set_values(val) if val.is_a?(Set)
        if val.is_a?(Array) && !whole
          merge_seedable_scope({ name => val[0] }) if val.length == 1 && !val[0].is_a?(Array)
          next
        end
        # Not the record itself: the key was renamed to the foreign key at lower time (`where(story: s)` → `story_id`), so the column wants its id.
        seed = val.is_a?(Base) ? val._primary_key_value : val
        merge_scalar_scope({ name.to_sym => seed })
      end
    end

    # `where.not(...)` is lowered to `not(...)` on the relation: negate the
    # condition back onto this relation. Negated predicates never seed.
    def not(condition = nil, *args)
      rel = spawn
      rel.add_condition(condition, args, true)
      rel
    end

    # For single associations whose name is the joined table and whose
    # primary key is id. The join builder reuses an existing join, including
    # a left join, so associated still needs a non-null key predicate.
    def where_missing(association)
      rel = spawn.joins_with_kind!("LEFT OUTER JOIN", association)
      key = quote_qualified_ident("#{association}.id")
      rel.push_where_cols("#{key} IS NULL", ["id"], false)
    end

    def where_associated(association)
      # Reuse a left join so an OR sibling can still select unmatched owners.
      rel = spawn
      rel.unload_records
      frag = join_fragment_for("INNER JOIN", association)
      rel.append_join_clauses!(frag) unless join_already_present?(frag)
      key = quote_qualified_ident("#{association}.id")
      rel.push_where_cols("#{key} IS NOT NULL", ["id"], false)
    end

    # Rails' `excluding(…)` — everything in this relation except what is
    # named. Rails accepts records, arrays of records, and relations, and
    # all three already have a spelling here: `column_predicate` reads a
    # `Base` as its id, an `Array` as an IN list, and a `Relation` as an
    # IN subquery. So this is a negated primary-key condition and nothing
    # more — the polymorphism it looks like it needs is the polymorphism
    # `where` already carries.
    #
    # The one-argument case unwraps rather than passing the splat array
    # through: `excluding(some_relation)` has to reach the SUBQUERY
    # branch, and wrapped in an array it would reach the IN-list branch
    # and escape a Relation object into the SQL text.
    def excluding(*records)
      spawn.excluding_value!(records.length == 1 ? records[0] : records)
    end

    def excluding_value!(val)
      unload_records
      # Empty exclusion is a no-op (Rails). Never mark_null!: `NOT (1=0)`
      # is always true — sticky null would invert the relation.
      return self if val.is_a?(Array) && val.empty?
      pred = key_condition(val)
      push_where_cols("NOT (#{pred})", [@model.primary_key.to_s]) unless pred.empty?
      self
    end

    # `without` — Rails' own alias for `excluding`, on both Relation and
    # Enumerable. campfire's sidebar splits its memberships in two and
    # writes `all_memberships.without(@direct_memberships)` for the
    # remainder.
    def without(*records)
      excluding(*records)
    end

    # `rel.or(other)` — Rails' Relation#or: this relation's accumulated
    # WHERE conjunction OR'd with the other's, grouped as one condition.
    # Rails requires matching structure (joins/limit) on both sides;
    # the receiver's structural clauses are kept here. An empty side is
    # an always-true condition (matches Rails: no filter to OR against).
    def or(other)
      # Rails NullRelation#or: left-null yields the other side; right-null
      # (including both-null) leaves the receiver.
      return other.spawn if @null && !other.null_relation?
      spawn.or!(other)
    end

    def or!(other)
      own_lists
      unload_records
      merge_reference_names!(other)
      return self if other.null_relation?
      mine = @wheres.length > 0 ? @wheres.join(" AND ") : "1=1"
      other_wheres = other.where_clauses
      theirs = other_wheres.length > 0 ? other_wheres.join(" AND ") : "1=1"
      @opaque_wheres = true
      @scope_attributes = common_seeds(other.scope_attributes)
      @wheres = ["((#{mine}) OR (#{theirs}))"]
      @where_cols = [[]]
      @where_null = [false]
      self
    end

    # What both sides of an `or` hold: Rails seeds a record from the conditions it factors out of the two, and from the
    # list itself (its owner's key and type) whatever they say.
    def common_seeds(theirs)
      kept = {}
      @scope_attributes.each do |name, value|
        kept[name] = value if @list_seeds.key?(name) || (theirs.key?(name) && theirs[name] == value)
      end
      kept
    end

    # `rel.and(other)` — Rails' Relation#and: the intersection, this
    # relation's WHEREs and HAVINGs and the other's together (a condition
    # both hold is kept once, as Rails' `where_clause |=` keeps it).
    # Either side matching nothing leaves nothing. The rest of the two
    # queries must agree, or it raises ArgumentError, as Rails does.
    def and(other)
      spawn.and!(other)
    end

    def and!(other)
      incompatible = structurally_incompatible_with(other)
      unless incompatible.empty?
        raise ArgumentError, "Relation passed to #and must be structurally compatible. Incompatible values: [#{incompatible.map { |name| ":#{name}" }.join(", ")}]"
      end
      own_lists
      unload_records
      other.where_clauses.each do |w|
        unless @wheres.include?(w)
          push_where(w)
          @opaque_wheres = true
        end
      end
      other.having_clauses.each do |h|
        unless @havings.include?(h)
          own_havings
          @havings << h
        end
      end
      merge_reference_names!(other)
      mark_null! if other.null_relation?
      @none = true if other.explicit_none?
      self
    end

    # Rails' `structurally_incompatible_values_for`: the query parts
    # other than the conditions that differ between the two relations.
    # A list part the other relation never set (`joins`, `order`, …)
    # does not count, as Rails relaxes it.
    def structurally_incompatible_with(other)
      theirs = other.structural_values
      out = []
      structural_values.each_with_index do |mine, i|
        their = theirs[i]
        next if mine[1] == their[1]
        next if mine[2] == "list" && their[1] == ""
        out << mine[0]
      end
      out
    end

    # Each structural part as [name, its text, "list" for a list part].
    def structural_values
      [
        ["joins", @joins.join("\n"), "list"],
        ["order", @orders.join("\n"), "list"],
        ["group", @groups.join("\n"), "list"],
        ["includes", @includes.map { |name| name.to_s }.join("\n"), "list"],
        ["with", @ctes.join("\n"), "list"],
        ["select", @select_sql.to_s, "list"],
        ["distinct", @distinct.to_s, ""],
        ["limit", @limit.to_s, ""],
        ["offset", @offset.to_s, ""],
        ["from", @from.to_s, ""],
        ["lock", @lock_clause, ""],
        ["readonly", @readonly.to_s, ""]
      ]
    end

    # Answers whether it actually PUSHED a clause — a nil or empty
    # condition pushes none. `find_by` is the caller that needs the
    # answer: it borrows a predicate and gives it back, so it has to
    # know whether there is one to pop. The chain methods ignore it.
    def add_condition(condition, args, negate)
      unload_records
      return false if condition.nil?
      @hash_columns = []
      sql = if condition.is_a?(Hash)
        hash_conditions(condition)
      else
        substitute_binds(condition.to_s, args)
      end
      return false if sql == ""
      # Rails writes a hash condition's predicates bare and puts a SQL
      # fragment in parentheses. Each predicate that holds an OR groups it
      # itself, and `or` groups each side, so the bare form binds the same.
      clause = if negate
        "NOT (#{sql})"
      elsif condition.is_a?(Hash)
        sql
      else
        "(#{sql})"
      end
      empty_in = !negate && condition.is_a?(Hash) && hash_has_empty_in?(condition)
      push_where_cols(clause, @hash_columns, empty_in)
      # Empty IN is NullRelation only on a lasting positive where — never
      # under `not` / temporary find_by·exists? (those restore via caller).
      mark_null! if empty_in
      true
    end

    # `@wheres`, `@where_cols`, and `@where_null` are parallel lists:
    # entry i of cols names the columns a hash-built clause i constrains
    # (empty for raw SQL / `or` / `and`; a merged clause keeps those it
    # had, see `merge!`); `@where_null[i]` is true when
    # that clause forced NullRelation. Every push and pop goes through
    # these so the lists cannot drift apart.
    def push_where(sql)
      push_where_cols(sql, [], false)
    end

    def push_where_cols(sql, cols, null_clause = false)
      own_wheres
      @wheres << sql
      @where_cols << cols.map { |c| c }
      @where_null << null_clause
      self
    end

    def where_columns = @where_cols
    def opaque_wheres? = @opaque_wheres

    def pop_where
      own_wheres
      @where_null.pop
      @where_cols.pop
      @wheres.pop
    end

    # Hash-built WHERE clauses record the columns they constrain in
    # `@where_cols`, aligned with `@wheres`, so `unscope(where:)` can
    # take them back out. A nested
    # `table => { col => v }` hash is recorded as `"table."`, which no
    # bare `unscope(where: :col)` target matches.
    # Rails' `unscope(where: :col)` / `unscope(where: [:a, :b])`: drop
    # every hash-built condition on those columns, keep the rest. Only
    # the `where:` form exists here. A `where` hash is a clause per key;
    # one clause that still names several columns (`where.not` of two
    # keys) cannot be split, so that case raises instead of dropping the
    # other columns' conditions. Raw-SQL clauses are never touched, as in
    # Rails.
    def unscope(where: nil)
      spawn.unscope!(where: where)
    end

    # Rails' `rewhere`: these conditions in place of the ones on the same columns.
    def rewhere(conditions)
      # (`where` leaves out a Hash of no conditions; Rails reads it here as it does one on a table)
      return spawn.no_conditions! if conditions.empty?
      columns = conditions.keys.map { |name| name.to_s }
      # A nested or qualified name is recorded by its column; a Range's condition, by none.
      # Not a relation of the model's own scope, whose conditions would go with them.
      Relation.new(@model, false).where(conditions).where_columns.each { |names| columns.concat(names) }
      unscope(where: columns).where(conditions)
    end

    # Rails' `expand_from_hash` of an empty Hash, `1=0`.
    def no_conditions!
      push_where_cols("1=0", [], true)
      mark_null!
      self
    end

    # Rails' `in_order_of`: the rows whose column holds one of `values`, in the order `values` gives them. With
    # `filter: false` the others too, last.
    def in_order_of(column, values, filter: true)
      return none if values.empty?
      name = column.to_s
      sql = +"CASE"
      position = 0
      values.each do |value|
        position += 1
        sql << " WHEN #{column_predicate(name, value)} THEN #{position}"
      end
      sql << " ELSE #{position + 1}" unless filter
      sql << " END ASC"
      ordered = order_sql(sql)
      # Another table's column brings the `includes` of it into the query, as a condition on one does.
      ordered.reference_names!([name.split(".")[0].to_s]) if name.include?(".")
      filter ? ordered.where({ name.to_sym => values }) : ordered
    end

    # Rails hands it to the model: the relation's own conditions are not in the statement.
    def find_by_sql(sql)
      records = @model.find_by_sql(sql)
      records.each { |record| yield record } if block_given?
      records
    end

    # Rails' `unscope(:where)`: every WHERE condition goes, whatever
    # built it (a hash, raw SQL, a merge), and the create attributes
    # those conditions seeded. A `none` stays.
    def unscope_where
      spawn.unscope_where!
    end

    # Rails' `unscope(:order)`, `unscope(:limit, :offset)`: each named
    # part of the query goes (`:where` as `unscope_where`). The lowering
    # rewrites a literal list of these to this call
    # (`lower::unscope_check`); any other part is refused there.
    def unscope_parts(parts)
      rel = spawn
      parts.each { |part| rel.unscope_part!(part) }
      rel
    end

    def unscope_part!(part)
      if part == :where
        unscope_where!
      elsif part == :order
        own_lists
        clear_ordering
      elsif part == :limit
        limit!(nil)
      elsif part == :offset
        offset!(nil)
      else
        raise ArgumentError, "Called unscope() with invalid unscoping argument ':#{part}'"
      end
      self
    end

    # Rails' `SpawnMethods#except(*skips)`: this relation without the
    # named query values (`values.except(*skips)`), the rest kept.
    # `scope.except(:order).order(...)` orders a scope afresh; a name
    # this relation holds no value for drops nothing, as `Hash#except`.
    def except(*skips)
      unloaded_spawn.except_parts!(skips)
    end

    # Rails' `SpawnMethods#only(*onlies)`: the relation with just the
    # named query values (`values.slice(*onlies)`), so `distinct` goes
    # too unless named. `merge(scope.only(:order))` carries a scope's
    # ordering onto another relation.
    def only(*onlies)
      skips = []
      query_parts.each { |part| skips << part unless onlies.include?(part) }
      unloaded_spawn.except_parts!(skips)
    end

    # The query values this relation holds, named as Rails'
    # `Relation::VALUE_METHODS` key them. `:reordering` is its own value
    # there, so `only(:order)` of a reordered relation merges as an
    # ordering that extends, not replaces.
    def query_parts
      [:where, :order, :reordering, :limit, :offset, :select, :group, :having, :distinct, :joins, :left_outer_joins,
       :includes, :preload, :eager_load, :from, :with, :lock, :readonly, :optimizer_hints]
    end

    def except_parts!(skips)
      # Rails keeps `joins` and `left_outer_joins` apart, and `includes`,
      # `preload` and `eager_load`; here each group is one list, so
      # dropping one member and keeping another cannot be told apart.
      split_parts!(skips, [:joins, :left_outer_joins], !@joins.empty?)
      split_parts!(skips, [:includes, :preload, :eager_load], !@includes.empty?)
      skips.each { |part| except_part!(part) }
      self
    end

    def split_parts!(skips, group, held)
      return nil unless held
      named = 0
      group.each { |part| named += 1 if skips.include?(part) }
      return nil if named == 0 || named == group.length
      raise NotImplementedError, "except/only: :#{group.join(", :")} are one list here, so they are dropped or kept together"
    end

    def except_part!(part)
      if part == :where || part == :order || part == :limit || part == :offset
        unscope_part!(part)
      elsif part == :reordering
        @reordering = false
      elsif part == :select
        @select_sql = nil
      elsif part == :group
        @groups = []
      elsif part == :having
        @havings = []
      elsif part == :distinct
        @distinct = false
      elsif part == :joins || part == :left_outer_joins
        @joins = []
      elsif part == :includes || part == :preload || part == :eager_load
        @includes = []
      elsif part == :from
        @from = nil
        @from_name = nil
      elsif part == :with
        @ctes = []
      elsif part == :lock
        @lock_clause = ""
      elsif part == :readonly
        @readonly = false
      elsif part == :optimizer_hints
        @optimizer_hints = ""
      end
      self
    end

    def unscope_where!
      own_lists
      @wheres = []
      @where_cols = []
      @where_null = []
      @opaque_wheres = false
      # A record built through the relation took these from the WHEREs just dropped.
      @scope_attributes = {}
      @null = @none
      push_where_cols("(1 = 0)", [], true) if @none
      unload_records
      self
    end

    def unscope!(where: nil)
      own_lists
      @records = nil
      if @opaque_wheres
        raise NotImplementedError, "unscope(where:) after or, and, a through association's scope or a merge of an SQL condition: their conditions are not attributed to columns here, so they would silently survive"
      end
      targets = []
      if where.is_a?(Symbol) || where.is_a?(String)
        targets << where.to_s
      elsif where.is_a?(Array)
        i = 0
        while i < where.length
          targets << where[i].to_s
          i += 1
        end
      else
        raise ArgumentError, "unscope supports only where: :column or where: [:a, :b]"
      end
      kept = []
      kept_cols = []
      kept_null = []
      @wheres.each_with_index do |clause, idx|
        cols = @where_cols[idx]
        hit = false
        other = false
        j = 0
        while j < cols.length
          if targets.include?(cols[j])
            hit = true
          else
            other = true
          end
          j += 1
        end
        if cols.include?("")
          # One predicate over several columns (a polymorphic condition of several types) goes with all of them, or stays.
          hit = cols.all? { |col| col == "" || targets.include?(col) }
          other = false
        end
        if hit && other
          raise ArgumentError, "unscope(where:) cannot split the multi-column condition #{clause}"
        end
        unless hit
          kept << clause
          kept_cols << cols
          kept_null << @where_null[idx]
        end
      end
      @wheres = kept
      @where_cols = kept_cols
      @where_null = kept_null
      # A record built through the relation took each of these from a WHERE, so the columns just dropped
      # seed nothing (`unscope(:where)` clears them all). Replaced, not changed: a spawned relation shares the hash.
      seeds = @scope_attributes.dup
      ti = 0
      while ti < targets.length
        seeds.delete(targets[ti].to_sym)
        ti += 1
      end
      @scope_attributes = seeds
      # Clear NullRelation when no forcing clause remains (Thermos M1).
      # Tracked structurally — never by searching SQL text for `1=0`.
      # Index walk (not Enumerable#any?) so strict targets keep one
      # counter while, matching the rest of this file.
      if @null
        forced = false
        wi = 0
        wn = @where_null.length
        while wi < wn
          forced = true if @where_null[wi]
          wi += 1
        end
        @null = false unless forced
      end
      # Retained null must keep the empty cache (`[]`), not `nil`, or a
      # limited `size` path would query again (CodeRabbit).
      unload_records
      self
    end

    # `order` on a LOADED relation sorts the loaded records in memory
    # rather than dropping them and re-querying. This is the shape a
    # preloaded association takes through a scope: campfire's message
    # partial renders `message.boosts.ordered` for every message on the
    # page, and with `includes(boosts: :booster)` already loaded those
    # boosts, re-querying them was one round trip per message -- the room
    # page's last N+1. (Rails re-queries here too, and hides it behind
    # its fragment cache; a per-request renderer cannot.)
    #
    # Only a term that names a bare column, optionally with a table
    # prefix and ASC/DESC, sorts in memory; anything else (an expression,
    # a function, RANDOM()) drops the memo and the SQL path answers. The
    # sort is STABLE and applies the terms last-to-first, so ties under
    # the first term keep the loaded order -- which is the table's row
    # order, the same order SQLite hands back for tied keys -- and a
    # page sorted here matches one sorted by the database byte for byte.
    def order(*parts)
      spawn.order_parts!(parts)
    end

    # The in-place step of `order` / `order!` / `reorder`. The loaded
    # cache is sorted into a new array, so the receiver of `order` keeps
    # its own rows and order.
    def order_parts!(parts)
      # Rails drops a blank part: ancestry's `reorder(column, order)` passes a nil `order`.
      terms = parts.compact.map { |p| order_term(p) }
      own_orders
      terms.each { |t| @orders << t }
      # `@orders` just changed `to_sql`, so any `cache_key`/`cache_version`
      # memo taken before this call is for the OLD ordering (roundhouse
      # #1034, CodeRabbit — the same stale-memo problem `unload_records`
      # fixes for `@wheres`/`@limit`/etc, but this method does not always
      # reach `unload_records`: the `loaded.nil?` branch returns early
      # below, and the in-memory resort branch further down keeps
      # `@records` without calling it either). Cleared unconditionally,
      # before either branch, rather than duplicated in both.
      @cache_keys = nil
      @cache_versions = nil
      loaded = @records
      return self if loaded.nil?
      # The database answers no record that the list holds unsaved.
      if eager_rows_loaded? || any_unsaved?(loaded)
        unload_records
        return self
      end
      # An explicit copy rather than `dup`: built by pushes, the copy has
      # the records array's own type where a `dup` of a nilable read does
      # not, and it is assigned back into `@records` below. An index loop
      # rather than `each`, whose block parameter the typer cannot derive
      # from a receiver it only knows as nilable.
      sorted = []
      i = 0
      while i < loaded.length
        sorted << loaded[i]
        i += 1
      end
      # The whole ordering: appended terms only break the earlier terms' ties.
      if sort_in_place!(sorted, @orders)
        @records = sorted
      else
        unload_records
      end
      self
    end

    # `order(Arel.sql("…"))` — a caller-authored ordering fragment, kept
    # as written (Rails takes an `Arel.sql` literal past its column-name
    # check; campfire's `reorder(Arel.sql("+messages.created_at"))`
    # keeps SQLite off an index). `lower::arel_sql_order` renames the
    # call; the bare String `order` still validates. A loaded relation
    # reads again rather than guess at a fragment's sort.
    def order_sql(fragment)
      spawn.order_sql!(fragment)
    end

    def order_sql!(fragment)
      own_orders
      @orders << fragment
      unload_records
      self
    end

    def reorder_sql(fragment)
      rel = spawn
      rel.clear_ordering
      rel.reordered!
      rel.order_sql!(fragment)
    end

    def reordered!
      @reordering = true
      self
    end

    # Rails requires at least one argument to the public `reorder` API.
    # Aggregate calculations need to discard ordering internally; keep this
    # operation distinct from the public, argument-requiring `reorder` API.
    def clear_ordering
      @orders = []
      @records = nil
      # Same stale-memo fix as `order_parts!`, same reason: this changes
      # `to_sql` (drops the ORDER BY) without going through
      # `unload_records`.
      @cache_keys = nil
      @cache_versions = nil
      self
    end

    # `reorder(*parts)` — Rails' "replace the ordering": drop every term
    # gathered so far, then order by these. Same in-memory resort as
    # `order` when the records are already loaded.
    def reorder(*parts)
      raise ArgumentError, "The method .reorder() must contain arguments." if parts.empty?
      spawn.reorder_parts!(parts)
    end

    # Keeps a loaded cache for the in-memory resort, as `order` does.
    def reorder_parts!(parts)
      # A new list, this relation's own: no other list is written.
      @orders = []
      @shared_orders = false
      @reordering = true
      order_parts!(parts)
    end

    # Rails' mutating spellings: the in-place step without the `spawn`.
    # The rest args reach the step as one list (strict targets inline,
    # not forward, rest args).
    def where!(condition = nil, *args)
      where_args!(condition, args)
    end

    def order!(*parts)
      order_parts!(parts)
    end

    # Sort `sorted` (a copy of the loaded records) by `terms` in place;
    # true when every term was a bare column, false when one was not --
    # the caller then drops the memo and the database orders instead.
    # Stable insertion sort: the memo is a page, not a table, and
    # stability is the property that keeps tied rows in database order.
    def sort_in_place!(sorted, terms)
      i = terms.length - 1
      while i >= 0
        col = order_column(terms[i])
        return false if col.nil?
        desc = order_descending?(terms[i])
        # Keys once per row, not once per comparison: `attributes` builds
        # a Hash on every call.
        keys = sorted.map { |r| order_key_of(r, col) }
        n = sorted.length
        j = 1
        while j < n
          moving = sorted[j]
          key = keys[j]
          k = j - 1
          while k >= 0
            cmp = compare_order_keys(keys[k], key)
            return false if cmp.nil?
            cmp = -cmp if desc
            break if cmp <= 0
            sorted[k + 1] = sorted[k]
            keys[k + 1] = keys[k]
            k -= 1
          end
          sorted[k + 1] = moving
          keys[k + 1] = key
          j += 1
        end
        i -= 1
      end
      true
    end

    # One row's value under `col`, as the database would order it. The
    # synthesized `attributes` hash carries datetimes as their raw stored
    # text (which orders as the database orders them); `id` is read off
    # the record itself.
    def order_key_of(record, col)
      return record.id if col == "id"
      record.attributes[col]
    end

    # The bare column an order term names -- `"created_at"`, the
    # relation's own `"boosts.created_at DESC"` on boosts, and the quoted
    # `"\"created_at\" DESC"` all answer `"created_at"` -- or nil for
    # anything that is not one column of this table with an optional
    # ASC/DESC.
    def order_column(term)
      words = term.strip.split(/\s+/)
      return nil if words.length == 0 || words.length > 2
      col = words[0]
      dot = col.rindex(".")
      unless dot.nil?
        # Another table's column (a through scope's `beds.position`) is not
        # one the loaded rows carry: answer nil, so the query runs again.
        table = col[0, dot].to_s
        table = table[1, table.length - 2].to_s if table.length > 2 && table.start_with?("\"") && table.end_with?("\"")
        # (its bare name: `@table` is quoted when that is a keyword)
        return nil unless table == @model.table_name.to_s
        col = col[(dot + 1)..].to_s
      end
      col = col[1, col.length - 2].to_s if col.length > 2 && col.start_with?("\"") && col.end_with?("\"")
      return nil unless col.match?(/\A[A-Za-z_][A-Za-z0-9_]*\z/)
      if words.length == 2
        dir = words[1].upcase
        return nil unless dir == "ASC" || dir == "DESC"
      end
      col
    end

    # Whether an order term (already accepted by `order_column`) says DESC.
    def order_descending?(term)
      words = term.strip.split(/\s+/)
      words.length == 2 && words[1].upcase == "DESC"
    end

    # Flip ASC/DESC so `last_n` can LIMIT the tail in SQL. A term with
    # no direction is ASC (SQLite and Rails). `order_term` joins a Hash
    # into one comma-separated string (`"a ASC, b DESC"`), and a raw
    # `"created_at DESC, id DESC"` is stored as one `@orders` entry, so
    # each comma-separated fragment is reversed on its own. Not at a comma
    # inside a quoted value: `in_order_of` writes the values it is given.
    def reverse_order_term(term)
      t = term.strip
      out = ""
      start = 0
      i = 0
      n = t.length
      quoted = false
      while i <= n
        comma = false
        quoted = !quoted if i < n && t[i] == "'"
        comma = true if i < n && !quoted && t[i] == ","
        if i == n || comma
          part = t[start, i - start].to_s.strip
          if part.length > 0
            out = "#{out}, " if out.length > 0
            out = "#{out}#{reverse_one_order_term(part)}"
          end
          start = i + 1
        end
        i += 1
      end
      out
    end

    def reverse_one_order_term(term)
      t = term.to_s.strip
      upper = t.upcase
      nulls = ""
      if upper.end_with?(" NULLS FIRST")
        nulls = " NULLS LAST"
        t = t[0, t.length - 12].to_s.strip
        upper = t.upcase
      elsif upper.end_with?(" NULLS LAST")
        nulls = " NULLS FIRST"
        t = t[0, t.length - 11].to_s.strip
        upper = t.upcase
      end
      reversed = if upper.end_with?(" DESC")
        "#{t[0, t.length - 5]} ASC"
      elsif upper.end_with?(" ASC")
        "#{t[0, t.length - 4]} DESC"
      else
        "#{t} DESC"
      end
      nulls.empty? ? reversed : "#{reversed}#{nulls}"
    end

    # SQLite's ordering of two attribute values: NULL sorts first, then
    # like compares with like. nil for a pair this cannot order, which
    # sends the caller back to the database.
    def compare_order_keys(a, b)
      return 0 if a.nil? && b.nil?
      return -1 if a.nil?
      return 1 if b.nil?
      a <=> b
    end

    # The value is a request param as often as a literal
    # (`limit(params[:per_page])`), and it is spliced into the SQL, so
    # both pass through Rails' own casts here: `limit` is
    # `sanitize_limit` (`Integer()`, which raises on anything that is
    # not an integer) and `offset` is `build_arel`'s `to_i`. nil clears
    # either, as in Rails.
    def limit(n)
      spawn.limit!(n)
    end

    def limit!(n)
      unload_records
      # Split rather than `n.nil? ? nil : sql_limit(n)`: Spinel cannot
      # unify nil with Integer in a conditional expression.
      if n.nil?
        @limit = nil
      else
        @limit = sql_limit(n)
      end
      self
    end

    def offset(n)
      spawn.offset!(n)
    end

    def offset!(n)
      unload_records
      if n.nil?
        @offset = nil
      else
        @offset = n.to_i
      end
      self
    end

    # ---- page / per / paginate: LIMIT / OFFSET arithmetic ------------
    #
    # The catalog types `page`, `per`, and `paginate` as builders and
    # the readers below as terminals. `total_count` leaves LIMIT and
    # OFFSET out of its SQL (`bound_count_sql`), the unpaginated total
    # Kaminari answers. Not here: `padding`, `without_count` and the
    # limits, which `runtime/gems/kaminari/relation.rb` adds on demand.
    #
    # The readers go through locals rather than doing arithmetic on the
    # ivars: a runtime ivar reads as `T | Nil` (see `ActionController::
    # Page`).

    # `page(n)`: page `n` at the app's default page size. A nil, blank,
    # non-numeric or non-positive `n` is page 1 (`to_i`).
    def page(num = nil)
      per_page = Rails.application.default_per_page
      n = num.to_s.to_i
      n = 1 if n < 1
      limit(per_page).offset!((n - 1) * per_page)
    end

    # Same builder as `page` under the `paginate` spelling. A
    # positional page number, or `page:` / `per_page:` keywords.
    # `per(nil)` is a no-op (`per` only applies a numeric string).
    def paginate(num = nil, page: nil, per_page: nil)
      self.page(page || num).per(per_page)
    end

    # `per(n)`: the same page at `n` rows. A nil, blank or negative `n`
    # (the `/^\d/` test) leaves the relation as it is, so
    # `per(params[:per])` without the parameter keeps the default size;
    # `per(0)` is `limit(0)`.
    def per(num)
      text = num.to_s
      return unloaded_spawn unless text.match?(/\A\d/)
      n = text.to_i
      return limit(0) if n == 0
      page_now = current_page
      limit(n).offset!((page_now - 1) * n)
    end

    def limit_value
      @limit
    end

    def offset_value
      @offset
    end

    # 1 for a relation that was never paged (divide-by-nil limit);
    # `per(0)` raises ZeroDivisionError.
    def current_page
      per_page = @limit
      return 1 if per_page.nil?
      raise ZeroDivisionError, "Current page was incalculable. Perhaps you called .per(0)?" if per_page == 0
      skipped = @offset
      skipped = 0 if skipped.nil? || skipped < 0
      skipped / per_page + 1
    end

    # Not `count`: Kaminari counts the relation without its window (`except(:offset, :limit, :order)`).
    def total_count
      return 0 if @null
      count_rows(bound_count_sql)
    end

    # Rounded up; 0 for an empty relation, which makes page 1 of
    # nothing out of range rather than the last page. A relation that
    # was never paged is one page.
    def total_pages
      per_page = @limit
      return 1 if per_page.nil?
      raise ZeroDivisionError, "Total pages was incalculable. Perhaps you called .per(0)?" if per_page == 0
      (total_count + per_page - 1) / per_page
    end

    def first_page?
      current_page == 1
    end

    # Loaded non-empty short page cannot have a successor — skip COUNT.
    # Empty pages are ambiguous (page 1 of nothing vs. out of range).
    def last_page?
      per_page = @limit
      return true if per_page.nil?
      raise ZeroDivisionError, "Total pages was incalculable. Perhaps you called .per(0)?" if per_page == 0
      r = @records
      return true if !r.nil? && r.length > 0 && r.length < per_page
      current_page == total_pages
    end

    def out_of_range?
      current_page > total_pages
    end

    def next_page
      return nil if last_page? || out_of_range?
      current_page + 1
    end

    def prev_page
      return nil if first_page? || out_of_range?
      current_page - 1
    end

    def group(*parts)
      spawn.group_parts!(parts)
    end

    # Rails looks up the whole name before interpreting a dot as a
    # qualifier. A stored :"a.b" and an alias-qualified :"i.category"
    # therefore need different quoting.
    def group_column_sql(column)
      if column.include?(".") && !@model.schema_columns.include?(column.to_sym)
        quote_qualified_ident(column)
      else
        aggregate_column(column)
      end
    end

    def group_parts!(parts)
      unload_records
      # Quote symbol columns against the current source, just as for
      # calculations. Strings remain caller-supplied SQL expressions.
      own_groups
      parts.each do |p|
        @groups << (p.is_a?(Symbol) ? group_column_sql(p.to_s) : p.to_s)
      end
      self
    end

    def having(condition, *args)
      spawn.having_args!(condition, args)
    end

    def having_args!(condition, args)
      unload_records
      having = substitute_binds(condition.to_s, args)
      own_havings
      @havings << having
      self
    end

    # `joins("INNER JOIN memberships ON …")` — a raw SQL fragment, which
    # is what reaches this runtime. The ASSOCIATION form
    # (`joins(:users)`) is resolved at transpile time by
    # `lower::scope_chain`, which owns the only table that knows a
    # join's ON clause; a Symbol arriving here means that lowering
    # DECLINED, and appending the bare name produces `FROM rooms users`
    # — which SQLite reads as an alias, so the query runs and answers
    # the wrong rows.
    #
    # `AssocRegistry`'s own doc says an unresolvable shape is "left
    # untouched (visible at runtime rather than silently mis-joined)".
    # It was not visible: this method made it silent. Raising is what
    # that sentence always meant, and it names the association so the
    # ledger line and the failure agree.
    #
    # Found via `Rooms::Direct.all.joins(:users)` — an STI subclass is
    # not in the registry, so nothing could resolve it.
    # An identical join is added ONCE, as Rails' `joins_values` are
    # uniq'd: two scopes that each `joins(:story)` — lobsters'
    # `on_stories_not_authored_by.above_average` — render one INNER JOIN,
    # where appending both made SQLite reject every column of the joined
    # table as ambiguous.
    def joins(*specs)
      spawn.joins_specs!("joins", specs)
    end

    def joins_specs!(method, specs)
      raise ArgumentError, "The method .#{method}() must contain arguments." if specs.empty?
      kind = method == "joins" ? "INNER JOIN" : "LEFT OUTER JOIN"
      specs.each { |spec| joins_with_kind!(kind, spec) }
      self
    end

    def joins!(spec)
      joins_with_kind!("INNER JOIN", spec)
    end

    def joins_with_kind!(kind, spec)
      unload_records
      frag = join_fragment_for(kind, spec)
      append_join_clauses!(frag)
      self
    end

    # Split multi-hop SQL join strings (e.g. "INNER JOIN a ON ... INNER JOIN b ON ...")
    # into individual clauses before deduplicating, so combining `joins(:a)` and
    # `joins(a: :b)` never repeats `INNER JOIN a ON ...` (which SQLite rejects as
    # ambiguous column references).
    def append_join_clauses!(frag)
      clauses = split_join_clauses(frag)
      clauses.each do |clause|
        if !join_already_present?(clause)
          own_joins
          @joins << clause
        elsif clause.start_with?("INNER JOIN ") && !@joins.include?(clause)
          # An explicit inner join wins in either order. Replace in place
          # in the clause sequence so later joins still see their parent.
          @joins = @joins.map { |existing| normalize_join_kind(existing) == clause ? clause : existing }
        end
      end
      nil
    end

    def split_join_clauses(frag)
      markers = [" INNER JOIN ", " LEFT OUTER JOIN ", " LEFT JOIN ", " RIGHT OUTER JOIN ", " CROSS JOIN "]
      out = []
      n = frag.length
      start = 0
      i = 0
      in_single = false
      in_double = false
      in_line_comment = false
      in_block_comment = false
      paren_depth = 0
      while i < n
        ch = frag[i].to_s
        nxt = (i + 1 < n) ? frag[i + 1].to_s : ""
        if in_line_comment
          in_line_comment = false if ch == "\n"
          i += 1
        elsif in_block_comment
          if ch == "*" && nxt == "/"
            in_block_comment = false
            i += 2
          else
            i += 1
          end
        elsif in_single
          if ch == "'" && nxt == "'"
            i += 2
          elsif ch == "'"
            in_single = false
            i += 1
          else
            i += 1
          end
        elsif in_double
          if ch == "\"" && nxt == "\""
            i += 2
          elsif ch == "\""
            in_double = false
            i += 1
          else
            i += 1
          end
        elsif ch == "-" && nxt == "-"
          in_line_comment = true
          i += 2
        elsif ch == "/" && nxt == "*"
          in_block_comment = true
          i += 2
        elsif ch == "'"
          in_single = true
          i += 1
        elsif ch == "\""
          in_double = true
          i += 1
        elsif ch == "("
          paren_depth += 1
          i += 1
        elsif ch == ")"
          paren_depth -= 1 if paren_depth > 0
          i += 1
        else
          matched = false
          if i > start && paren_depth == 0
            markers.each do |marker|
              if !matched && frag[i, marker.length] == marker
                raw_piece = frag[start, i - start].to_s
                piece = raw_piece.strip
                if !piece.empty?
                  out << (raw_piece.include?("--") ? "#{piece}\n" : piece)
                end
                start = i + 1
                i += marker.length
                matched = true
              end
            end
          end
          i += 1 unless matched
        end
      end
      if start < n
        raw_tail = frag[start, n - start].to_s
        tail = raw_tail.strip
        if !tail.empty?
          out << (raw_tail.include?("--") ? "#{tail}\n" : tail)
        end
      end
      out
    end

    def normalize_join_kind(frag)
      frag.gsub("LEFT OUTER JOIN ", "INNER JOIN ").gsub("LEFT JOIN ", "INNER JOIN ")
    end

    def join_already_present?(frag)
      return true if @joins.include?(frag)
      norm = normalize_join_kind(frag)
      @joins.any? { |existing| normalize_join_kind(existing) == norm }
    end

    def left_outer_joins(*specs)
      spawn.joins_specs!("left_outer_joins", specs)
    end

    def join_fragment(spec)
      join_fragment_for("INNER JOIN", spec)
    end

    def association_join_tail(spec)
      @model._join_tail(spec)
    end
    private :association_join_tail

    def join_fragment_for(kind, spec)
      return spec if spec.is_a?(String)
      if spec.is_a?(Symbol)
        tail = association_join_tail(spec)
        unless tail.nil?
          adjusted = kind == "INNER JOIN" ? tail : tail.gsub(" INNER JOIN ", " #{kind} ")
          return "#{kind} #{adjusted}"
        end
      end
      raise("joins(#{spec}): an association join is resolved at transpile " \
            "time and this one was not — the receiver's class has no entry " \
            "in the association registry (an STI subclass, a habtm, or an " \
            "unresolvable `through`), or the association's or its target's " \
            "scope does not render as SQL. Appending the name raw would answer " \
            "the wrong rows rather than fail.")
    end

    # `left_joins` — Rails alias for `left_outer_joins`.
    def left_joins(*specs)
      spawn.joins_specs!("left_joins", specs)
    end

    # `select(:id, :username, "raw AS x")` — the PROJECTION, and the
    # only thing this name means here. Symbols qualify against this
    # relation's table (as Rails renders them); raw strings ride
    # verbatim.
    #
    # WITH A BLOCK Rails means a different method sharing the name:
    # Enumerable's filter over the loaded records, answering an Array.
    # That form lives on `filter` below, and `relation_select_block`
    # lowers every relation-typed `select { … }` call site onto it — so
    # this method answers a Relation and nothing else.
    #
    # It is worth saying why the fork is a lowering rather than a
    # `specs.empty?` branch here, which is what it used to be. A method
    # answering `Relation | Array` types its whole receiver chain POLY,
    # and on the strict targets poly is not merely the slow path: it is
    # a DIFFERENT dispatch path. spinel's does not apply the
    # braceless-keyword-args → trailing-positional-Hash conversion, so
    # `Story.select(:id).where(merged_story_id: id)` bound `where`'s
    # optional `condition` to its `nil` default and dropped the filter
    # on the floor — lobsters' `/s/:story_id` rendered the comments of
    # every merged story instead of its own, with no warning anywhere.
    #
    # Zero specs therefore means the lowering did not fire, which is a
    # compiler bug and not a shape to guess at: the old branch's failure
    # mode (`@select_sql` an EMPTY string, so the next hop emitted
    # `SELECT  FROM memberships …`) was silent until something forced
    # the query. Raise instead.
    def select(*specs)
      raise ArgumentError, "select: no columns (a block form reached the projection)" if specs.empty?
      spawn.append_select_specs!(specs)
    end

    def append_select_specs!(specs)
      unload_records
      joined = format_select_specs(specs)
      @select_sql = @select_sql.nil? ? joined : "#{@select_sql}, #{joined}"
      self
    end

    def select_specs!(specs)
      unload_records
      @select_sql = format_select_specs(specs)
      self
    end

    def format_select_specs(specs)
      owner = from_names_table? ? "#{quoted_table}." : ""
      cols = []
      specs.each do |spec|
        cols << (spec.is_a?(Symbol) ? "#{owner}#{ActiveRecord.adapter.quote_column_name(spec.to_s)}" : spec.to_s)
      end
      cols.join(", ")
    end
    private :format_select_specs

    # Rails' `reselect(*args)`: the projection replaced by these columns
    # (query_methods.rb `reselect!` assigns `select_values`).
    def reselect(*specs)
      raise ArgumentError, "The method .reselect() must contain arguments." if specs.empty?
      spawn.select_specs!(specs)
    end

    # Rails' `QueryMethods#distinct(value = true)`: any truthy value
    # turns DISTINCT on (`distinct(:name)` is not a column list; it is
    # `distinct(true)`), `false` turns it off.
    def distinct(value = true)
      spawn.distinct!(value)
    end

    # Rails' `optimizer_hints("INDEX(t i)")`: written into the SELECT as
    # `/*+ … */`, which MySQL's optimizer reads and SQLite takes for a comment.
    def optimizer_hints(*hints)
      spawn.optimizer_hints!(*hints)
    end

    def optimizer_hints!(*hints)
      unload_records
      hints.each do |hint|
        text = hint.to_s.strip
        next if text.empty?
        @optimizer_hints = @optimizer_hints.empty? ? text : "#{@optimizer_hints} #{text}"
      end
      self
    end

    # Rails' `annotate(*comments)`: SQL comments written after the query
    # (`SELECT … /* comment */`). `annotate!` takes the union with the
    # comments already given (`annotate_values |= args`) and keeps them as
    # given; they are sanitized only where the SQL is written, as arel's
    # `visit_Arel_Nodes_Comment` does. The list is replaced, never
    # mutated, so a spawned copy shares it safely.
    def annotate(*comments)
      raise ArgumentError, "The method .annotate() must contain arguments." if comments.empty?
      spawn.annotate!(*comments)
    end

    def annotate!(*comments)
      unload_records
      merged = copy_string_list(@annotations)
      comments.each { |comment| merged << comment unless merged.include?(comment) }
      @annotations = merged
      self
    end

    # Rails' `annotate_values`: the comments `annotate` was given.
    def annotate_values
      copy_string_list(@annotations)
    end

    def distinct!(value = true)
      unload_records
      @distinct = value ? true : false
      self
    end

    # Rails' `Relation#all`: the relation itself, as a new relation, so a
    # chain written for a class (`Widget.all`) also reads on a scope or an
    # association reader (`owner.widgets.active.all`).
    def all
      eager_rows_loaded? ? unloaded_spawn : spawn
    end

    # `includes`/`preload`/`eager_load` — eager-load hints. The specs
    # (Symbols, or Hashes for nested includes like `story: :user`) are
    # recorded here and executed by `to_a`, which hands them to the
    # model's synthesized `preload_associations` (batched `IN` loads
    # into the `_preload_<assoc>` caches). Models without a synthesized
    # override inherit Base's no-op and stay lazy (correct, just N+1).
    # The JOINs written, and each one an `includes` implies because a condition names its association (Rails'
    # `references_eager_loaded_tables?`), which preloading alone leaves out of the query.
    def rendered_joins
      return @joins if @includes.length == 0
      out = copy_string_list(@joins)
      # Not every name the SQL qualifies by: only a hash condition (`"name".`) or `references(:name)` joins in Rails.
      # The model's own table qualifies its hash conditions; that names no association.
      # `references(:assoc)` joins the association's unaliased table (so `ORDER BY columns.position` resolves);
      # a hash condition `where(assoc: { ... })` keeps the `"assoc".` marker for the aliased join.
      named = strip_select_subqueries(@wheres.join(" ")).gsub("#{quoted_table}.", "")
      @references.each { |name| named = named + " \"__ref_" + name + "\"." }
      copy_string_list(@model._eager_load_joins(@includes, named, @joins.join(" "))).each do |join|
        out << join unless out.include?(join)
      end
      out
    end

    # Remove parenthesized `(SELECT ...)` subqueries before scanning WHERE SQL
    # for `"table".` eager-load references so `IN (SELECT "components"."id" ...)`
    # does not trigger a spurious outer `LEFT OUTER JOIN "components"`.
    def strip_select_subqueries(sql)
      return sql unless sql.include?("(")
      out = +""
      i = 0
      n = sql.length
      in_quote = false
      while i < n
        ch = sql[i].to_s
        if in_quote
          out << ch
          if ch == "'"
            if i + 1 < n && sql[i + 1].to_s == "'"
              out << "'"
              i = i + 2
              next
            end
            in_quote = false
          end
          i = i + 1
          next
        end
        if ch == "'"
          in_quote = true
          out << ch
          i = i + 1
          next
        end
        if ch == "("
          j = i + 1
          while j < n && (sql[j].to_s == " " || sql[j].to_s == "\t" || sql[j].to_s == "\n")
            j = j + 1
          end
          head = sql[j, 7].to_s.upcase
          if head == "SELECT " || head == "SELECT\n" || head == "SELECT\t"
            depth = 1
            k = j
            sub_quote = false
            while k < n && depth > 0
              sc = sql[k].to_s
              if sub_quote
                if sc == "'"
                  if k + 1 < n && sql[k + 1].to_s == "'"
                    k = k + 2
                    next
                  end
                  sub_quote = false
                end
              elsif sc == "'"
                sub_quote = true
              elsif sc == "("
                depth = depth + 1
              elsif sc == ")"
                depth = depth - 1
              end
              k = k + 1
            end
            out << "()"
            i = k
            next
          end
        end
        out << ch
        i = i + 1
      end
      out
    end

    def includes(*names)
      spawn.include_names!(names)
    end

    def preload(*names)
      spawn.include_names!(names)
    end

    def include_names!(names)
      unload_records
      own_includes
      names.each { |n| @includes << n }
      self
    end

    # `skip_preloading!` — load the rows without running the recorded
    # `includes`/`preload` specs. The specs stay on the relation, so a
    # caller can apply them later, to just the records it needs, with
    # `preload_associations`. campfire's message pages load this way and
    # preload only the messages its fragment cache missed.
    def skip_preloading!
      unload_records
      @skip_preloading = true
      self
    end

    # `preload_associations(records)` — run this relation's recorded
    # preload specs against `records`, loaded here or anywhere else, the
    # batched `IN` loads `load_records` would have run on its own rows.
    def preload_associations(records)
      @model.preload_associations(records, @includes, self) if @includes.length > 0
      records
    end

    def eager_load(*names)
      spawn.include_names!(names)
    end

    # Not ignored: a string condition on an included table joins it only once `references` names it, as in Rails.
    def references(*names)
      spawn.reference_names!(names)
    end

    def reference_names!(names)
      unload_records
      own_references
      names.each { |n| @references << n.to_s }
      self
    end

    def reference_names
      @references
    end

    # Rails' `references_values |= other.references_values`, for `or`, `and` and `merge`.
    def merge_reference_names!(other)
      other.reference_names.each do |n|
        unless @references.include?(n)
          own_references
          @references << n
        end
      end
      nil
    end

    # `merge(other)` — fold another relation's WHEREs, the other clauses
    # that select rows (`merge_row_selection!`) and its ORDER BY in.
    def merge(other)
      spawn.merge!(other)
    end

    def merge!(other)
      unload_records
      drop_conditions_replaced_by!(other)
      # Each clause comes with the columns it is about, so `unscope(where: :discarded_at)`
      # still finds it here. SQL has none: a range is compiled to it, and could be about any.
      columns = other.where_columns
      other.where_clauses.each_with_index do |w, i|
        push_where_cols(w, columns[i])
        @opaque_wheres = true if columns[i].empty?
      end
      @opaque_wheres = true if other.opaque_wheres?
      # What a record built through the other one starts with, for a relation on the same table.
      @scope_attributes = @scope_attributes.merge(other.scope_attributes) if other.table_sql == @table
      merge_reference_names!(other)
      merge_row_selection!(other)
      merge_orders!(other)
      other_select = other.select_sql_value
      unless other_select.nil?
        @select_sql = @select_sql.nil? ? other_select : "#{@select_sql}, #{other_select}"
      end
      mark_null! if other.null_relation?
      @none = true if other.explicit_none?
      self
    end

    # Rails' `WhereClause#merge`: a condition of the other relation takes the place of this one's on the same column.
    # A clause in SQL, or one an `or` made, names no column and stays; so does one on another table's column of that name.
    def drop_conditions_replaced_by!(other)
      return if @wheres.empty? || other.table_sql != @table
      replaced = []
      other.where_columns.each_with_index do |names, i|
        # Not one predicate over several columns, which replaces neither's own.
        next if names.include?("")
        names.each { |name| replaced << name if on_own_column?(other.where_clauses[i], name) }
      end
      return if replaced.empty?
      own_lists
      i = @wheres.length - 1
      while i >= 0
        names = @where_cols[i]
        # An empty list's clause is `1=0`, which does not say whose column it is: with a join it may be the other table's, and stays.
        own = @where_null[i] ? @joins.empty? : on_own_column?(@wheres[i], names[0])
        if own && names.length == 1 && replaced.include?(names[0])
          @wheres.delete_at(i)
          @where_cols.delete_at(i)
          @where_null.delete_at(i)
        end
        i -= 1
      end
      # An empty list's condition answered no row by itself; the one in its place may.
      if @null && !@none && @where_null.none?
        @null = false
        # Not the empty rows kept while no row could answer.
        unload_records
      end
      nil
    end

    def on_own_column?(clause, name)
      clause.include?("#{quoted_table}.#{ActiveRecord.adapter.quote_column_name(name)}")
    end

    def merge_row_selection!(other)
      other.join_clauses.each do |j|
        unless join_already_present?(j)
          own_joins
          @joins << j
        end
      end
      other.group_clauses.each do |g|
        unless @groups.include?(g)
          own_groups
          @groups << g
        end
      end
      other.having_clauses.each do |h|
        unless @havings.include?(h)
          own_havings
          @havings << h
        end
      end
      other.cte_clauses.each do |c|
        unless @ctes.include?(c)
          own_ctes
          @ctes << c
        end
      end
      @distinct = true if other.distinct_value
      @limit = other.limit_value unless other.limit_value.nil?
      @offset = other.offset_value unless other.offset_value.nil?
      nil
    end

    # Rails' `Merger#merge_multi_values`: the other relation's orderings
    # follow this one's, each term once (`order!`), so a query can order
    # rows ahead of a scope's own ordering and merge the scope's back
    # after; a reordered other replaces this one's (`reorder!`). A String term here is unqualified (it reads the
    # receiver's output alias), so another table's would sort this
    # relation by the wrong column: that merge raises rather than order
    # the rows wrongly.
    def merge_orders!(other)
      theirs = other.order_clauses
      if other.reordering?
        @orders = []
        @reordering = true
      end
      return nil if theirs.empty?
      unless other.table_sql == @table
        raise NotImplementedError, "merge: the ordering of a relation on #{other.table_sql} cannot be applied to one on #{@table}"
      end
      theirs.each do |o|
        unless @orders.include?(o)
          own_orders
          @orders << o
        end
      end
      nil
    end

    # A `has_many :through`'s through-association scope, folded into this
    # relation the way Rails' `AssociationScope#add_constraints` folds a
    # non-head reflection's scope into the query it builds: the scope's
    # WHERE clauses and its orderings join, the orderings after this
    # relation's own (`item.order_values | scope.order_values`, walked from
    # the chain's far end, leaves the head's first), and the rest of the
    # scope — a limit, an offset, a select, a from, a join, a hint — stays
    # behind. `other` is that scope evaluated on the through model's
    # own relation (`Relation.new(Through, false)`, Rails' `klass.unscoped`),
    # so its hash conditions already name the through table and its order
    # terms are that table's bare columns.
    #
    # The terms are qualified here because the caller's query is a JOIN:
    # an unqualified column would resolve against whichever table has it.
    # Rails arrives at the same shape through the through reflection's
    # aliased table. A hash ordering of several columns comes as one
    # clause (`"position" ASC, "id" ASC`), so each comma-separated term
    # is qualified on its own. A scope whose body answers nil is Rails'
    # `scope.instance_exec(owner, &block) || scope` falling back to the
    # unscoped relation: nothing to merge. What a scope does to its own
    # query with `unscope` (`beds.fallow`) is not carried onto this one.
    def merge_through_scope(other)
      return self if other.nil?
      unload_records
      other.where_clauses.each do |w|
        push_where(w)
        @opaque_wheres = true
      end
      other.order_clauses.each do |o|
        # A clause with parentheses or a quoted literal is an expression
        # (`COALESCE(a, b)`), whose commas are not term separators: kept whole.
        clauses = o.include?("(") || o.include?("'") ? [o] : o.split(",")
        clauses.each do |clause|
          term = qualify_order_term(clause.strip, other.table_sql)
          unless @orders.include?(term)
            own_orders
            @orders << term
          end
        end
      end
      self
    end

    # An ordering term of another relation, qualified so it names that
    # relation's table in the JOINed query: `position ASC` on the through
    # table becomes `beds.position ASC`, and the QUOTED column a hash
    # `order(position: :desc)` renders (`"position" DESC`) becomes
    # `"beds"."position" DESC`. A term that is already qualified, or that
    # is an expression rather than a column, is kept as written.
    def qualify_order_term(term, table)
      raw = term.to_s
      words = raw.split(" ")
      return raw if words.length == 0 || words.length > 4
      col = words[0].to_s
      qualified = ""
      if col.match?(/\A[A-Za-z_][A-Za-z0-9_]*\z/)
        qualified = "#{table}.#{col}"
      elsif col.match?(/\A"[A-Za-z_][A-Za-z0-9_]*"\z/)
        qualified = "#{ActiveRecord.adapter.quote_column_name(table)}.#{col}"
      else
        return raw
      end
      return qualified if words.length == 1
      idx = 1
      out = qualified
      if idx < words.length
        dir_word = words[idx].to_s
        dir = dir_word.upcase
        if dir == "ASC" || dir == "DESC"
          out = "#{out} #{dir_word}"
          idx += 1
        end
      end
      if idx + 1 < words.length && words[idx].to_s.upcase == "NULLS"
        pos_word = words[idx + 1].to_s
        pos = pos_word.upcase
        if pos == "FIRST" || pos == "LAST"
          out = "#{out} #{words[idx]} #{pos_word}"
          idx += 2
        end
      end
      idx == words.length ? out : raw
    end

    def where_clauses
      @wheres
    end

    def order_clauses
      @orders
    end

    def reordering?
      @reordering
    end

    def table_sql
      @table
    end

    def having_clauses
      @havings
    end

    def join_clauses
      @joins
    end

    def group_clauses
      @groups
    end

    def cte_clauses
      @ctes
    end

    def distinct_value
      @distinct
    end

    def select_sql_value
      @select_sql
    end

    # `rel.arel` — the relation reified as its SELECT text, for the
    # `.arel.exists` correlated-subquery idiom
    # (`where.not(HiddenStory.….arel.exists)`). Captures the SQL at the
    # call: later chain mutations don't flow into it (matches lowered
    # usage, where `.arel` ends its chain).
    def arel
      Arel::SelectManager.new(bound_sql)
    end

    def none
      spawn.none!
    end

    def none!
      # push_where_cols takes ownership of all three predicate lists.
      unload_records
      push_where_cols("(1 = 0)", [], true)
      @none = true
      mark_null!
      self
    end

    def loaded?
      !@null && !@records.nil?
    end

    # `reload` — drop the loaded records and read them again, as Rails does here and not at the next read.
    def reload
      drop_started
      unload_records
      load
    end

    # Rails' `reset` — drop the loaded records without re-querying immediately.
    def reset
      drop_started
      unload_records
      self
    end

    # An owner's list, read again, has only its rows: Rails' target is reset, the records started on it with the rest.
    def drop_started
      owner = @inverse_owner
      name = @inverse_name
      owner._drop_started(name) if !owner.nil? && !name.nil? && @whole_list.equal?(self)
    end

    # Rails' `load` — force the query now and memoize the records.
    def load
      to_a
      self
    end

    # Rails' `load_async` schedules the query on a background pool and
    # answers the relation; the first read waits for the rows. Loading
    # now is the same observable answer — this runtime has no async
    # executor to overlap the query with, and lobsters' story page
    # (`@story.comments…load_async`) reads the records a few lines on.
    def load_async
      load
    end

    # An eager load's records, handed to the relation that would have
    # gone and fetched them. A `has_many :through` reader answers a
    # Relation (the join lives on the intermediate table, so there is no
    # direct-fk query to materialize), while `includes(:tags)` preloads
    # through `_preload_tags` into the owner's cache ivar — this is the
    # seam between the two: the reader builds its joined relation and
    # seeds the loaded-records memo with what the preload already
    # fetched, so no query runs and the declared return type stays
    # Relation on every path through the reader.
    #
    # `loaded` is a separate argument because the cache cannot answer
    # the question: every association ivar starts `[]` in `initialize`,
    # which is indistinguishable from an association that loaded and
    # found nothing. False is a plain no-op.
    #
    # Chaining on afterwards drops the seed like any other chain method
    # (`where`/`order`/… all clear `@records`), so a caller that
    # narrows a preloaded relation re-queries rather than filtering a
    # stale set — Rails' behavior for a loaded relation, and the reason
    # the join conditions stay on the relation instead of this method
    # answering the bare Array.
    def preloaded(records, loaded)
      @records = records if loaded
      @list_target = records if loaded
      self
    end

    # The records `held` on the owner and not saved yet come after the list's rows, as Rails merges them into what it loads: once
    # it loads them, for a finder reads none. The list of an owner not saved is what the owner holds.
    def _with_held(held)
      return self if held.nil? || held.empty?
      owner = @inverse_owner
      rows = @records
      if rows.nil? && !owner.nil? && owner.new_record?
        @records = held.dup
        return self
      end
      return self if rows.nil?
      waiting = held.select { |record| record.new_record? && !in_rows?(rows, record) }
      @records = rows_with(rows, waiting) unless waiting.empty?
      self
    end

    def in_rows?(rows, record)
      rows.any? { |row| row.equal?(record) }
    end

    def any_unsaved?(rows)
      rows.any? { |record| record.new_record? }
    end

    # The rows in hand and then those added to the list, in an array of its own.
    def rows_with(rows, added)
      rows + added
    end

    # What the owner of this list, and not of a part of it, holds of it unsaved. The owner is asked each time: it may have
    # saved a record since, let go of it, or been given one by another reading of the list.
    def waiting_records
      owner = @inverse_owner
      name = @inverse_name
      return [] if owner.nil? || name.nil? || !@whole_list.equal?(self)
      owner._waiting_in_list(name)
    end

    # Before a finder asks the database: an owner's list with a record not saved yet reads its rows for them, as Rails'
    # `find_from_target?` says. Called only where there is an owner: the read `lower/shared_relation.rs` compiles on its own has
    # none, and has not this method.
    def load_waiting
      loaded_records if @records.nil? && !waiting_records.empty?
      nil
    end

    # Not `preloaded`: a batch's rows are no list of an owner's, to which a record made through the batch would go.
    def take_rows(rows)
      @records = rows
      self
    end

    # An owner's list, just asked `where(key => owner.id)`: with no id it has no
    # rows (`null_scope?` in Rails), where `key: nil` finds the rows whose key is
    # NULL. The key is read off this relation, not off the owner again: an owner
    # that is a call (`Cart.create!.items`) runs once. A key `where` did not
    # record says nothing of the owner.
    def _null_without(key, type = nil)
      @owner_key = key
      @owner_type = type
      return self unless @scope_attributes.fetch(key, true).nil?
      @unsaved_owner = true
      none!
    end

    # Rails creates nothing through the list of an owner that is not saved: a
    # new one, given an id or not, and one destroyed. It is asked when a record
    # is created, not when the list was read, unless the owner had no key then.
    def refuse_unsaved_owner
      owner = list_owner
      unsaved = @unsaved_owner
      unsaved = true if !owner.nil? && !owner.persisted?
      raise RecordNotSaved, "You cannot call create unless the parent is saved" if unsaved
    end

    # The record whose has_many this relation was built off, nil for any other relation.
    def list_owner
      @inverse_owner
    end

    def list_name
      @inverse_name
    end

    # Save a record created through this relation, and answer whether it was: the list it was built off knows what to
    # save with it.
    def save_in_list(record, bang)
      owner = list_owner
      name = list_name
      saved = bang
      if !owner.nil? && !name.nil?
        # Before the save, as Rails sets the inverse: what the save counts for the owner is counted on the one in hand.
        owner._set_inverse_from_queries(name, [record])
        saved = owner._save_in_list(name, record, bang)
      elsif bang
        record.save!
      else
        saved = record.save
      end
      if saved
        hold_in_list(record)
      else
        start_in_list(record)
      end
      saved
    end

    # A record started through an owner's list is the owner's to save, as Rails' `AssociationRelation#_new` builds it on the
    # association.
    def start_in_list(record)
      owner = list_owner
      name = list_name
      return record if owner.nil? || name.nil?
      held = owner._start_in_list(name, record, false)
      rows = @records
      @records = rows_with(rows, [record]) if held && !rows.nil? && @whole_list.equal?(self)
      record
    end

    # Not left to the next read: rows already loaded are not read again.
    def hold_in_list(record)
      target = @list_target
      return if target.nil?
      target << record
      # After a bulk write the owner's list and the reloaded query can differ.
      # Reapply the query's scope rather than appending a row it may exclude.
      unload_records unless @list_target.equal?(@records)
    end

    # A relation built off `owner`'s has_many `name` (`owner.items.where(…)`)
    # seats `owner` on each row it loads, through the association's inverse,
    # and leaves the owner's own target alone, as Rails' `AssociationRelation`
    # sets the inverse from queries. Chains keep it, as they keep an
    # AssociationRelation. The owner's model answers which inverse that is
    # (`_set_inverse_from_queries`), so the owner stays its own class there.
    def _inversed_from(owner, name)
      @inverse_owner = owner
      @inverse_name = name
      @list_seeds = @scope_attributes
      @whole_list = self
      self
    end

    # The rows with what `owner` holds of the association, or the relation itself while it holds nothing.
    def _merged_with_held(owner, held)
      return self if held.nil? || held.empty?
      owner._merge_target(to_a, held)
    end

    # Whether this is an owner's list that runs `through:` a join, and the whole of it. Narrowed, it is a clone, and Rails
    # then deletes the records themselves.
    def joined_list?
      owner = @inverse_owner
      name = @inverse_name
      return false if owner.nil? || name.nil? || !@whole_list.equal?(self)
      owner._joins_list?(name)
    end

    # `owner.tags << tag` on such a list: a saved owner saves each record that is new or changed with the row that joins it,
    # all of them or none, and a new owner holds them for its own save.
    def push_to_list(records)
      owner = list_owner
      name = list_name
      return self if owner.nil? || name.nil?
      rows = @records
      rows = [] if rows.nil? && owner.new_record?
      @model.transaction do
        records.each do |record|
          if !owner.new_record?
            owner._save_in_list(name, record, true)
          elsif !owner._start_in_list(name, record, true)
            raise NotImplementedError, "a record pushed onto #{name} of an unsaved owner is not held for its save"
          end
        end
      end
      @records = rows_with(rows, records) unless rows.nil?
      self
    end

    # Rails' `delete_records` for a has_many `through:`: the rows that join `records` to the owner go, and the records stay.
    # How many went. `how` is the call: `:delete`, which the list's `dependent:` decides, `:destroy`, which runs the rows' own
    # callbacks, `:delete_all` or `:destroy_all`.
    def take_off_list(records, how)
      owner = @inverse_owner
      name = @inverse_name
      return 0 if owner.nil? || name.nil?
      ids = []
      records.each { |record| ids << record._primary_key_value unless record.new_record? }
      left = 0
      @model.transaction { left = owner._leave_list(name, records, ids, how) }
      rows = @records
      @records = owner._without(rows, records) unless rows.nil?
      left
    end

    # `owner.tags.delete(tag)` and `owner.tags.destroy(tag)`: the records taken off the list.
    def delete_from_list(records)
      take_off_list(records, :delete)
      records
    end

    def destroy_from_list(records)
      take_off_list(records, :destroy)
      records
    end

    # Rails' `CollectionProxy#clear`, which no other relation has.
    def clear
      unless joined_list?
        raise NotImplementedError, "#{@inverse_name}.clear: this list's join is not one that can be written here" if @whole_list.equal?(self)
        raise NoMethodError, "undefined method 'clear' for an instance of ActiveRecord::Relation"
      end
      delete_all
      self
    end

    # The rows of a join, one owner's, that hold `ids` under `key`. Each one to destroy goes to the block first.
    def leave_rows(key, ids, destroy)
      return 0 if ids.length == 0
      rows = where(key => ids)
      return rows.delete_all unless destroy
      left = rows.to_a
      left.each do |row|
        yield row if block_given?
        row.destroy
      end
      left.length
    end

    # The model class this relation queries — Rails' Relation#klass
    # (lobsters' Search switches on it to pick per-model joins).
    def klass
      @model
    end

    # Rails' `alias model klass`; lobsters' moderator pages read the table name off whichever relation they filter.
    def model
      @model
    end

    # Rails' relation answers its model's class methods; ancestry reads
    # `scope.primary_key` off the relation it is handed.
    def primary_key
      @model.primary_key
    end

    # ---- cache_key / cache_version / cache_key_with_version ---------
    #
    # Rails' "Collection Caching" (`active_record/relation.rb`): the
    # fragment-cache key a jbuilder `json.cache!` wraps around a whole
    # collection (`lower::jbuilder_to_library::walk_cached_template`,
    # roundhouse 981ce8e30). Jbuilder's `cache!(key=nil, options={})`
    # takes `key` as a plain positional parameter
    # (`jbuilder/jbuilder_template.rb`), so Ruby evaluates the key
    # expression as an ordinary method-call ARGUMENT before `cache!`
    # ever reads `@context.controller.perform_caching` — a call like
    # `json.cache!([@widgets.cache_key_with_version], …) do … end` must
    # answer a String whether or not
    # `ActionView::ViewHelpers.jbuilder_caching?` is true that render.
    # Without these three methods the call raised `NoMethodError` on
    # every render of a view whose `cache!` key touches a collection,
    # caching on or off.
    #
    # NOT byte-identical to Rails' digest. Rails hashes `to_sql` with
    # `ActiveSupport::Digest` (OpenSSL SHA-256 by a Rails 7+ app's
    # default) — a value no SQL text generated by THIS runtime could
    # ever reproduce anyway, since the query strings differ from
    # Arel's. There is also no PLAIN hexdigest primitive here shared by
    # every target that actually runs a Rails app (the ruby family and
    # spinel; ActiveRecord has no runtime at all under the strict
    # targets — see the module comment): `MessageDigest`
    # (`message_digest.rbs`), ruby-family/spinel only too, exposes only
    # KEYED HMACs. `query_digest_hex` below keys `hmac_sha256_hex` with
    # a FIXED, public constant instead of inventing a non-cryptographic
    # hash — real SHA-256, collision-resistant, no new runtime
    # primitive, costs the strict targets nothing (they have no
    # ActiveRecord runtime to pay it in).
    #
    # The version string is `"<count>-<max-updated-at-seconds.fraction>"`
    # rather than Rails' `<count>-<timestamp.to_fs(:usec)>`: `strftime`
    # with a microsecond directive and `Time#usec` are not proven on
    # every Time this runtime ships (Spinel's own Time is a compiler
    # built-in, outside this tree). `Time#to_f` IS — confirmed directly
    # against the installed Spinel compiler (roundhouse #1034,
    # CodeRabbit: `to_i` truncates to whole seconds, so two writes
    # inside the same second answered the same version where Rails'
    # finer timestamp would differ) — and keeps sub-second precision
    # `to_i` dropped, at the cost of the digits past the decimal point
    # not matching Rails' own `to_fs(:usec)` rendering (still not exact
    # parity; just no longer the SAME second colliding).
    def cache_key(timestamp_column = "updated_at")
      timestamp_column = timestamp_column.to_s
      @cache_keys ||= {}
      tbl = @model.table_name
      digest = query_digest_hex(to_sql)
      # `+ ""` hands the caller a fresh String, not the memo's own
      # (Spinel refuses a typed String container whose Strings another
      # name can change in place, matz/spinel#9258; the same copy-out
      # idiom as #1115). Ruby answers the same characters either way.
      (@cache_keys[timestamp_column] ||= "#{tbl}/query-#{digest}") + ""
    end

    def cache_version(timestamp_column = "updated_at")
      timestamp_column = timestamp_column.to_s
      @cache_versions ||= {}
      # Fresh copy out of the memo, as `cache_key` above.
      (@cache_versions[timestamp_column] ||= compute_cache_version(timestamp_column)) + ""
    end

    # Guards `@model.schema_columns.include?` BEFORE calling `maximum`
    # (roundhouse #1034, CodeRabbit): `maximum` (`extreme`) raises
    # `ArgumentError` for a column the model's schema doesn't have,
    # which is exactly the "no updated_at column" case this method's
    # own `cache_version` doc comment already promises answers nil —
    # a model with no timestamp column raised on every
    # `cache_key_with_version` call instead, caching on or off (`cache!`
    # evaluates its key eagerly either way). Rails answers a count-only
    # version here; `size.to_s` is that.
    #
    # A GROUPED relation refuses rather than silently answering a wrong
    # version (roundhouse #1034, CodeRabbit): `maximum` on a grouped
    # relation answers a Hash (`extreme` -> `grouped_extreme`, one
    # extreme per group), and `Hash#to_f` raises `NoMethodError` below
    # — not useful by itself, but also not something to paper over.
    # Real Rails' `compute_cache_version` has no GROUP BY case either:
    # its own aggregate SQL would answer one row PER GROUP and its
    # `rows.first` picks an arbitrary one, which is not a contract
    # worth reproducing (which group "wins" depends on the database's
    # own unspecified row order). `cache_key_with_version` is a
    # whole-collection identity; a grouped relation does not have one.
    #
    # A LIMITED/OFFSET relation answers over the WINDOW, not the whole
    # relation (roundhouse #1034, CodeRabbit): `maximum`'s aggregate collapses to one row regardless of a LIMIT
    # on the OUTER query — neither answers "how many rows, and the
    # latest timestamp, ON THIS PAGE". Real Rails' own
    # `compute_cache_version` special-cases exactly this
    # (`has_limit_or_offset?` wraps the window in a subquery first);
    # `windowed_cache_version` below is the same idea.
    def compute_cache_version(timestamp_column)
      if @groups.length > 0
        raise ArgumentError, "cache_version does not support a grouped relation"
      end
      has_column = @model.schema_columns.include?(timestamp_column.to_sym)
      return windowed_cache_version(timestamp_column, has_column) unless @limit.nil? && @offset.nil?
      size = count
      return size.to_s unless has_column
      timestamp = maximum(timestamp_column.to_sym)
      return size.to_s if timestamp.nil?
      epoch = timestamp.to_f
      "#{size}-#{epoch}"
    end
    private :compute_cache_version

    # `compute_cache_version`'s LIMIT/OFFSET case. `@orders` stays ON
    # the inner select — unlike `size`'s own windowed count (which
    # only needs how MANY rows are in the window and drops ordering as
    # a pure optimization), WHICH rows LIMIT/OFFSET keeps depends on
    # the order they are consumed in; computed in some other order,
    # the "latest" timestamp found would not actually be on this page.
    # `has_column` decides the projection up front — not a schema check
    # after the query runs, which would mean this already interpolated
    # a nonexistent column name into the SQL.
    #
    # Projects through `select(...)` (a spawned copy), not
    # `select_sql_with` on `self` directly: `select_sql_with` keeps an
    # EXISTING explicit `@select_sql` over the `default_cols` it is
    # handed, so calling it directly here would silently drop the
    # window projection on a relation that already had its own
    # `.select(...)` — the same reason `extreme` (`maximum`'s own
    # windowing) spawns through `select(projection)` instead of
    # touching `self`. DISTINCT gets the same primary-key substitution
    # `size`'s own windowed count already uses (`cols = @distinct ?
    # "<table>.<pk>" : "1 AS …"`): projecting only the timestamp under
    # DISTINCT would count distinct TIMESTAMPS, not distinct ROWS.
    #
    # Two shapes refuse rather than silently answering a wrong window
    # (roundhouse #1034, CodeRabbit round 3), same bounded policy as
    # the GROUP BY refusal above:
    #
    # - A custom FROM source (`from("widgets AS recent")`): the
    #   projection below always qualifies against `@table`, the
    #   model's REAL table name. Once `from` aliases it, nothing in
    #   the query's own FROM clause still answers to that name —
    #   `widgets.updated_at` against a FROM of `widgets AS recent`
    #   fails with an unknown-column error. Resolving it against
    #   whatever arbitrary alias (or subquery) the caller wrote is not
    #   worth the complexity. (`maximum`/`extreme` has this same
    #   `@table`-vs-`from_source` mistake for a custom `from` with NO
    #   window too — pre-existing, general-purpose code outside this
    #   PR; filed separately rather than folded in here.)
    # - An explicit `select(...)` combined with DISTINCT
    #   (`select(:name).distinct.order(:id).limit(2)`): the pk+
    #   timestamp substitution above replaces the caller's own
    #   projection, so DISTINCT no longer collapses on the SAME
    #   columns the real query would — a pk is already unique, so the
    #   substituted DISTINCT is a no-op and the window silently covers
    #   different rows than the real, narrower-projected query would
    #   return. (Distinct with NO explicit select is unaffected: the
    #   real projection is already the whole row, so collapsing on pk
    #   alone changes nothing.)
    def windowed_cache_version(timestamp_column, has_column)
      unless @from.nil?
        raise ArgumentError, "cache_version does not support a custom FROM source under a limit/offset window"
      end
      if @distinct && !@select_sql.nil?
        raise ArgumentError, "cache_version does not support an explicit select with distinct under a limit/offset window"
      end
      return "0" if @null
      unless has_column
        cols = @distinct ? key_sql : "1 AS __rh_cache_one"
        scoped = reselect(cols)
        sql = "SELECT COUNT(*) AS n FROM (#{scoped.bound_sql}) AS __rh_cache_window"
        rows = ActiveRecord.adapter.select_rows(sql)
        return "0" if rows.length == 0
        return rows[0]["n"].to_i.to_s
      end
      quoted = ActiveRecord.adapter.quote_column_name(timestamp_column)
      ts_select = "#{@table}.#{quoted} AS __rh_cache_ts"
      ts_select = "#{key_sql}, #{ts_select}" if @distinct
      scoped = reselect(ts_select)
      sql = "SELECT COUNT(*) AS n, MAX(__rh_cache_ts) AS maxts FROM (#{scoped.bound_sql}) AS __rh_cache_window"
      rows = ActiveRecord.adapter.select_rows(sql)
      return "0" if rows.length == 0
      size = rows[0]["n"].to_i
      raw = rows[0]["maxts"]
      return size.to_s if raw.nil?
      timestamp = cast_schema_value(raw, timestamp_column.to_sym)
      return size.to_s if timestamp.nil?
      "#{size}-#{timestamp.to_f}"
    end
    private :windowed_cache_version

    # Rails' `cache_key_with_version`: both halves joined. `cache_key`
    # already carries no count/timestamp (this runtime always takes
    # Rails 7's `collection_cache_versioning = true` shape), so the net
    # string is `"<table>/query-<digest>-<count>-<epoch>"` either way.
    def cache_key_with_version
      "#{cache_key}-#{cache_version}"
    end

    # A FIXED, PUBLIC key — not a secret, and must never change (see
    # `query_digest_hex` below). Scoped to this one use so a future
    # HMAC elsewhere in the runtime never reuses it by accident.
    CACHE_KEY_DIGEST_KEY = "roundhouse.active_record.relation.cache_key"

    # A collision-resistant digest, hex-encoded, over `str` (`to_sql`).
    #
    # Earlier this was a bounded multiply-add ROLLING hash (`h = (h *
    # 31 + byte) % modulus`), dropped for a real reason, not merely
    # style (roundhouse #1034, CodeRabbit): it collided trivially.
    # `"Aa"` and `"BB"` hash identically — `65 * 31 + 97 == 66 * 31 +
    # 66` — so two equal-length queries differing only by those filter
    # VALUES answered the same `cache_key`, and if their versions also
    # matched (plausible for two single-row lookups on a table with no
    # `updated_at`), `cache_key_with_version` served one query's cached
    # fragment for the other — silently wrong data, not a crash.
    #
    # `MessageDigest.hmac_sha256_hex` (`message_digest.rbs`) is the only
    # digest both CRuby and Spinel ship here (OpenSSL / `sp_crypto`
    # FFI respectively), but it is a KEYED HMAC with no plain-hexdigest
    # sibling — so this keys it with the FIXED public constant above
    # rather than inventing a non-cryptographic hash. SHA-256 under a
    # constant key has no practical collisions at fragment-cache sizes
    # (unlike the rolling hash above, which had one in two bytes), and
    # needs no new runtime primitive on either target.
    def query_digest_hex(str)
      MessageDigest.hmac_sha256_hex(CACHE_KEY_DIGEST_KEY, str)
    end
    private :query_digest_hex

    # ---- terminals --------------------------------------------------

    # Loads once, then serves the memoized records (see the class
    # comment). Hands back a shallow copy each call — Rails' `to_a`
    # contract — so a caller sorting or appending to the result can't
    # corrupt the cache; the record objects themselves stay shared.
    def to_a
      cached = @records
      return cached.dup unless cached.nil?
      return loaded_records.dup unless @inverse_owner.nil?
      records = load_records
      @records = records
      records.dup
    end

    # The rows, hydrated. With no explicit `select`, the projection is
    # the model's own column list and the model hydrates typed records
    # straight from the statement (`_hydrate_all`) — the positions are
    # fixed at compile time, so no String-keyed Hash per row. An
    # explicit `select` can project anything, and keeps the Hash path,
    # reading each row as `each_row` yields it (a Hash taken out of
    # `select_rows`' Array reaches Spinel's `from_raw` boxed). The
    # adapter goes through a local: Spinel emits a call to a block
    # method it never defined when the receiver is the
    # `class << self; attr_accessor` reader itself.
    # Recorded `includes` run here unless `skip_preloading!` is set.
    def load_records
      return [] if @null
      records = if @select_sql.nil? && @from.nil?
        @model._hydrate_all(select_sql_with(@model._columns_sql))
      else
        sql = if @select_sql.nil? && !from_names_table?
          if rendered_joins.length > 0 || from_contains_join?
            raise(ArgumentError.new("from(...) without select(...) cannot project wildcard columns over joins when FROM does not name #{@table}"))
          end
          select_sql_with("*")
        else
          bound_sql
        end
        hydrated = []
        adapter = ActiveRecord.adapter
        adapter.each_row(sql) { |row| hydrated << @model.instantiate(row) }
        hydrated
      end
      if @includes.length > 0 && !@skip_preloading && records.length > 0
        @model.preload_associations(records, @includes.dup, self)
      end
      records.each { |record| record.readonly! } if @readonly
      owner = @inverse_owner
      name = @inverse_name
      owner._set_inverse_from_queries(name, records) unless owner.nil? || name.nil?
      records
    end

    # The rows of this relation's model that `query`, an eager load, joins
    # to the parents of `ids`, in its order. Rails reads both sides in one
    # query; this is that query again, for these columns: its conditions,
    # joins and groups, without the window and the `distinct` that chose the
    # parents. This relation brings the model's default scope.
    def eager_rows(query, ids)
      keys = quoted_key_columns
      rows = query.except(:limit, :offset, :distinct, :select).where_keys(ids)
      rows.push_where("#{keys[0]} IS NOT NULL")
      @wheres.each { |clause| rows.push_where(clause) }
      @joins.each { |clause| rows.append_join_clauses!(clause) }
      # Ties in the order a preload gives them.
      rows.order_sql!(keys.join(", "))
      # Under names no app gives, as Rails' `t1_r0`: an ORDER BY name is the parents' column, or a `select`'s alias, and
      # PostgreSQL looks for it among the output columns first, where one without an alias goes by its own name.
      columns = @model._columns_sql.gsub(/("\."(?:[^"]|"")*" AS "?)/, "\\1__rh_")
      select = query.select_sql_value
      columns = "#{columns}, #{select}" unless select.nil?
      seen = {}
      kept = []
      @model._hydrate_all(rows.select_sql_with(columns)).each do |row|
        # A row another join repeats is one.
        next if seen.key?(row.id)
        seen[row.id] = true
        row._eager_row!
        row.readonly! if @readonly
        kept << row
      end
      @model.preload_associations(kept, @includes, self) if @includes.length > 0
      kept
    end

    # Whether the loaded records are the rows an eager load kept, which
    # may not be the whole association.
    def eager_rows_loaded?
      loaded = @records
      !loaded.nil? && loaded.any? { |row| row._eager_row? }
    end

    # Rails' `readonly`: the records it loads raise ReadOnlyRecord on
    # save or destroy; `readonly(false)` lifts it.
    def readonly(value = true)
      rel = unloaded_spawn
      rel.readonly_value!(value)
    end

    def readonly_value!(value)
      @readonly = value == true
      self
    end

    def lock_clause!(clause)
      unload_records
      @lock_clause = clause
      self
    end

    # Implicit array conversion — Rails delegates `to_ary` to the
    # loaded records, which is what lets `[story, relation].flatten`
    # splice the relation's records into the surrounding Array
    # (Array#flatten recurses into elements that respond to to_ary).
    # `relation.to_set` — Enumerable's, on the loaded records (campfire's
    # `Rooms::Direct.find_or_create_for(...).users.to_set`, comparing
    # direct-room members whatever their order).
    def to_set
      Set.new(to_a)
    end

    def to_ary
      to_a
    end

    # `relation == array` — Rails compares the LOADED RECORDS, and this
    # covers BOTH orders. Ruby's `Array#==` hands the comparison over to
    # the other operand whenever that operand answers `to_ary` (which
    # the method above does), so `[ message ] == Message.search("eel")`
    # arrives here as `relation == [ message ]`. Without it that
    # expression fell through to `Object#==` — reference identity
    # between an Array and a Relation, which is false for every input,
    # so `assert_equal <array>, <relation>` was an assertion no emitted
    # tree could pass. campfire's `message_searchable_test` is three
    # tests written entirely in that shape.
    #
    # Relation-to-relation compares records too, rather than Rails'
    # `to_sql` equality: two relations that differ only in how they were
    # BUILT are the same result set here, and the result set is what a
    # caller is asking about.
    #
    # PRIMARY KEYS, not `==` on the elements, and that is the whole
    # point rather than a shortcut. Rails answers this through
    # `ActiveRecord::Core#==`, where two objects are the same record
    # when they share a class and a saved id — a row read twice is two
    # objects. This runtime has no such `Base#==`: an operator
    # DEFINITION in `base.rb` reaches every strict target, and no
    # emitter renames one to its host's spelling (measured — python
    # wrote `def ==(self, other)` verbatim and every emitted tree
    # stopped at a SyntaxError). A relation's records are all one model
    # by construction, so comparing ids here is that rule with the class
    # half already decided. Record-to-record `==` remains identity, and
    # closing it means teaching each emitter the rename.
    def ==(other)
      mine = to_a
      theirs = other.is_a?(ActiveRecord::Relation) ? other.to_a : other
      return false if !theirs.is_a?(Array)
      return false if mine.length != theirs.length
      ids_of(mine) == ids_of(theirs)
    end

    # `filter { |r| … }` — Enumerable's filter over the loaded records.
    # `select { |r| … }` is Rails' other spelling of this method and
    # arrives here renamed (`relation_select_block`), which leaves the
    # projection `select(*specs)` above monomorphic.
    def filter
      out = []
      loaded_records.each { |x| out << x if yield x }
      out
    end

    # `relation.reject { … }` — Rails delegates it to the loaded records
    # and answers an Array, as `filter` does (#2466).
    def reject
      loaded_records.reject { |x| yield x }
    end

    # `relation + array` — Rails materializes and concatenates
    # (`to_a + other`), yielding a plain Array. The set operations
    # (`&`, `|`, `-`) are delegated to the loaded records the same
    # way (ActiveRecord::Delegation's array-method delegation);
    # lobsters intersects `story.tags & filtered_tags`.
    #
    # The other operand may be a Relation too — `filtered_tags` is
    # one — and Rails' Array operators take it through `to_ary`, so it
    # is loaded here the way `==` below loads it; handed over as is, a
    # Relation reached Array#& and raised TypeError. Membership is by
    # PRIMARY KEY for the reason `==` gives: Rails' `Array#&` asks the
    # records' `eql?`/`hash`, which ActiveRecord::Core answers by class
    # and id, and this runtime has no such `Base#==` — a row loaded by
    # each side is two objects, and identity would intersect them to
    # nothing. Like Array's, `&` and `|` drop repeats; `-` does not.
    def +(other)
      to_a + set_operand(other)
    end

    def &(other)
      id_filter(to_a, operand_ids(other), true)
    end

    def |(other)
      to_a + id_filter(set_operand(other), ids_of(to_a), false)
    end

    def -(other)
      id_filter(to_a, operand_ids(other), false)
    end

    # The records whose id is (`keep`) or is not in `ids`.
    def id_filter(records, ids, keep)
      records.select { |r| ids.include?(r._primary_key_value) == keep }
    end

    def set_operand(other)
      other.is_a?(ActiveRecord::Relation) ? other.to_a : other
    end

    def operand_ids(other)
      ids_of(set_operand(other))
    end

    def ids_of(records)
      records.map { |r| r._primary_key_value }
    end

    # Loaded: scan the cache. Unloaded: exists?(id), not ids (ORDER BY).
    def include?(record)
      return false if record.nil?
      rid = record._primary_key_value
      return false if rid.nil?
      key = @model._cast_primary_key(rid)
      return false if key.nil?
      loaded = @records
      unless loaded.nil?
        return loaded.any? { |x| x._primary_key_value == key }
      end
      # A window over the rows: the key alone does not say whether the record is in it.
      return load_records.any? { |x| x._primary_key_value == key } unless @limit.nil? && @offset.nil? && @havings.empty?
      key_exists?(key)
    end

    # Memoized rows, not a dup. each/find_each return self.
    def loaded_records
      records = @records
      if records.nil?
        records = load_records
        waiting = waiting_records
        records = records + waiting unless waiting.empty?
        @records = records
      end
      records
    end

    def each
      records = loaded_records
      i = 0
      n = records.length
      while i < n
        yield records[i]
        i += 1
      end
      self
    end

    # `index_by { |r| key }` — the records as a Hash keyed by the
    # block's value, last write winning on duplicates (Rails'
    # contract; lobsters keys tag filters by id).
    def index_by
      h = {}
      loaded_records.each { |x| h[yield x] = x }
      h
    end

    # `find_each` — Rails batches in primary-key order, the scope's own
    # order ignored (8.1 `batches.rb`, `order:` :asc or :desc); one load
    # in that order walks the same rows. Loop duplicated from `each`: a
    # nested `{ |x| yield x }` left `x` as TyVar under Bar A.
    def find_each(order: :asc)
      return self unless block_given?
      ensure_batch_order!(order)
      records = batch_records(order)
      i = 0
      n = records.length
      while i < n
        yield records[i]
        i += 1
      end
      self
    end

    # `find_in_batches` — Rails yields successive Arrays of `batch_size`
    # rows in primary-key order, as `find_each` walks them. Campfire's
    # unread fanout / push paths call this on memberships.
    def find_in_batches(batch_size: 1000, order: :asc)
      ensure_batch_order!(order)
      # (Rails' `LIMIT 0` reads no batch, and SQLite's `LIMIT -1` all of them in one)
      return self if batch_size == 0
      records = batch_records(order)
      size = batch_size < 0 ? records.length : batch_size
      i = 0
      n = records.length
      while i < n
        batch = []
        j = i
        while j < n && j < i + size
          batch << records[j]
          j += 1
        end
        yield batch
        i = j
      end
      self
    end

    # The relation Rails' batches walk: its rows by primary key, whatever order the scope gave (it logs that it
    # ignores it), within the scope's limit.
    # The rows Rails' batches walk: by primary key, whatever order the scope gave (it logs that it ignores it), within
    # the scope's limit; a loaded relation's own records, sorted so, with what was changed on them.
    # (an Array of directions, one per cursor column, is not taken: the cursor here is the primary key alone)
    def ensure_batch_order!(order)
      return if order == :asc || order == :desc
      raise ArgumentError, ":order must be :asc or :desc or an array consisting of :asc or :desc, got #{order.inspect}"
    end

    def batch_records(order)
      # (the query's term quotes the key, as `order(id: :asc)` does: a key named after an SQL keyword reads bare as syntax)
      by_key = key_order_hash(order == :desc ? :desc : :asc)
      query = format_order_hash(by_key)
      loaded = @records
      return batch_query(query) if loaded.nil?
      # (copied as `order_parts!` copies its loaded cache: built by pushes, the copy has the records' own type)
      sorted = []
      i = 0
      while i < loaded.length
        sorted << loaded[i]
        i += 1
      end
      sort_in_place!(sorted, by_key.map { |column, way| "#{column} #{way}" }) ? sorted : batch_query(query)
    end

    def batch_query(term)
      rel = spawn
      rel.clear_ordering
      rel.reordered!
      rel.order_sql!(term).loaded_records
    end

    # Blockless in_batches writes for an unwindowed relation with one integer
    # primary key. Reapply the original filter on every page and do not use
    # OFFSET, since an update or a delete can shrink that filter.
    def write_in_batches(size, updates, deleting)
      raise ArgumentError, "Batch size must be positive" if size <= 0
      ordered = reorder_sql(key_order("ASC")).limit(size)
      keys = ordered.ids
      total = 0
      while !keys.empty?
        batch = spawn
        batch.where_args!(key_list_condition(keys), [])
        if deleting
          total += batch.delete_all
        else
          total += batch.update_all(updates)
        end
        unload_records
        return total if keys.length < size
        cursor = ActiveRecord.adapter.escape_value(keys[keys.length - 1])
        page = ordered.spawn
        page.where_args!("#{key_sql} > #{cursor}", [])
        keys = page.ids
      end
      total
    end

    private :write_in_batches

    # Without a block this relation stands for Rails' BatchEnumerator, whose bulk writes (`in_batches.delete_all`) answer alike.
    def in_batches(of: 1000, order: :asc)
      # Not an owner's whole list, whose `delete_all` takes the records off it: the batches delete the records.
      return spawn unless block_given?
      ensure_batch_order!(order)
      return self if of == 0
      loaded = !@records.nil?
      records = loaded ? batch_records(order) : []
      keys = loaded ? ids_of(records) : batch_keys(order)
      size = of < 0 ? keys.length : of
      i = 0
      while i < keys.length
        slice = []
        rows = []
        j = i
        while j < keys.length && j < i + size
          slice << keys[j]
          rows << records[j] if loaded
          j += 1
        end
        batch = where_keys(slice)
        # Not read again from the database: a loaded relation's records may hold changes not saved yet.
        batch.take_rows(rows) if loaded
        yield batch
        i = j
      end
      self
    end

    # Not the keys as read: a join gives a row's key once per joined row, and its batch would come up again.
    def batch_keys(order)
      rel = spawn
      rel.clear_ordering
      rel.reordered!
      rel.order_sql!(format_order_hash(key_order_hash(order == :desc ? :desc : :asc))).ids.uniq
    end

    # Via loaded_records (not to_a): no shallow Array copy of the
    # memoized rows. to_a keeps its Rails dup contract for callers that
    # mutate the returned array.
    def map
      loaded_records.map { |x| yield x }
    end

    def filter_map
      loaded_records.filter_map { |x| yield x }
    end

    def flat_map
      loaded_records.flat_map { |x| yield x }
    end

    def each_with_index
      return to_a.each_with_index unless block_given?
      records = loaded_records
      i = 0
      while i < records.length
        yield(records[i], i)
        i += 1
      end
      self
    end

    # Enumerable's `to_h { |rec| [k, v] }` over the materialized rows
    # (campfire's push pool test keys each subscription's badge by its
    # endpoint this way).
    def to_h
      loaded_records.to_h { |x| yield x }
    end

    # `collect` is Enumerable's second name for `map`, and Rails
    # relations answer it because they delegate the whole of Enumerable
    # to `to_a`. campfire's membership extension reaches it
    # (`Array(users).collect { … }` where `users` is a relation).
    # Duplicated rather than aliased: strict targets want a real
    # definition, not an alias, and a body forwarding to `map` would
    # have to forward the block too.
    def collect
      loaded_records.map { |x| yield x }
    end

    # `group_by { |rec| key }` — Enumerable's grouping over the
    # materialized rows (lobsters threads comments with
    # `@comments.group_by(&:parent_comment_id)`). fetch-then-insert
    # rather than `Hash.new { [] }` (no default-proc portability) or
    # `[]=`-chaining on a maybe-missing key.
    def group_by
      out = {}
      loaded_records.each do |rec|
        k = yield rec
        arr = out.fetch(k, nil)
        if arr.nil?
          arr = []
          out[k] = arr
        end
        arr << rec
      end
      out
    end

    # `partition { |r| … }` — Enumerable's two-way split over the
    # materialized rows, `[matching, rest]`. campfire's account page
    # writes `@administrators, @members = users.partition(&:administrator?)`
    # straight off a `User.where(...)`.
    def partition
      loaded_records.partition { |x| yield x }
    end

    # `detect { |r| … }` — Enumerable's first match, nil when none.
    # (`find` answers this too, when it is given a block.)
    def detect
      to_a.detect { |x| yield x }
    end

    # `sort_by { |r| key }` — Enumerable's sort over the materialized
    # rows. Distinct from `order`, which is SQL: this one sorts by a
    # value the block computes in Ruby, which is why campfire reaches
    # for it to sort direct rooms by their room's `updated_at`.
    def sort_by
      return to_a.sort_by unless block_given?
      to_a.sort_by { |x| yield x }
    end

    # `sort` — Rails delegates it to the loaded records, ordered by their
    # `<=>` (AR core compares ids, in the Ruby-family overlays). The
    # block form is not here yet.
    def sort
      to_a.sort
    end

    # `inject(initial) { |acc, x| ... }` — the accumulator form the
    # corpus uses (vote-hash batchers). The no-initial and Symbol forms
    # aren't modeled; callers pass an explicit seed.
    def inject(initial)
      acc = initial
      to_a.each { |x| acc = yield(acc, x) }
      acc
    end

    def reduce(initial)
      acc = initial
      to_a.each { |x| acc = yield(acc, x) }
      acc
    end

    # `each_with_object(memo) { |r, memo| … }` — Enumerable's fold that
    # threads one mutable memo and answers it. lobsters builds its vote
    # lookup tables this way straight off a query
    # (`Vote.where(…).select(…).each_with_object({}) { |v, memo| … }`,
    # on every comment listing).
    def each_with_object(memo)
      to_a.each { |x| yield(x, memo) }
      memo
    end

    def first
      # (a loaded relation answers its own first record, as Rails' `find_nth_with_limit` does: a query would drop its edits)
      load_waiting unless @inverse_owner.nil?
      loaded = @records
      return row_at(loaded, 0) unless loaded.nil?
      prior = @limit
      # `limit(0)` and `limit(-1)` have no first row: Rails asks for the smaller of the two limits, and for none below one.
      return nil if !prior.nil? && prior <= 0
      first_row
    end

    # One row of the table, whatever this relation's own limit is.
    def one_row
      prior = @limit
      @limit = 1
      rows = to_a
      @limit = prior
      # The one-row load must NOT stay memoized: `@records` is the
      # loaded-relation cache a later `each`/`map` reads, and a cache
      # holding the single row `first` asked for would answer those with
      # one row out of many. Same terminal rule as `pluck`.
      unload_records
      rows.length == 0 ? nil : rows[0]
    end

    # `take` leaves the order to the database and replaces the relation's limit.
    def take
      load_waiting unless @inverse_owner.nil?
      loaded = @records
      return row_at(loaded, 0) unless loaded.nil?
      one_row
    end

    # `take(n)`, which the lowering writes under this name: the rows as an Array.
    def take_n(n)
      load_waiting unless @inverse_owner.nil?
      return loaded_records.first(n) unless @records.nil?
      limit(n).to_a
    end

    # `take!` — `take`, raising `RecordNotFound` when there is no row, as
    # Rails' FinderMethods#take! does (`take || raise_record_not_found_exception!`).
    def take!
      record = take
      raise RecordNotFound.new("Couldn't find #{@model.name}", @model.name, @model.primary_key) if record.nil?
      record
    end

    # `first!` — like `first`, but raises `RecordNotFound` (→ 404 in the
    # dispatch layer) instead of returning nil when the relation is empty.
    def first!
      record = first
      raise RecordNotFound.new("Couldn't find #{@model.name}", @model.name, @model.primary_key) if record.nil?
      record
    end

    def last!
      record = last
      raise RecordNotFound.new("Couldn't find #{@model.name}", @model.name, @model.primary_key) if record.nil?
      record
    end

    def last
      rows = last_n(1)
      rows.length == 0 ? nil : rows[0]
    end

    # Rails' ordinal finders (finder_methods.rb): `second` … `fifth` are
    # `find_nth(index)`, `second_to_last` / `third_to_last` are
    # `find_nth_from_last(index)`, and each bang form raises
    # RecordNotFound where the plain one answers nil.
    def second
      find_nth(1)
    end

    def third
      find_nth(2)
    end

    def fourth
      find_nth(3)
    end

    def fifth
      find_nth(4)
    end

    def second_to_last
      find_nth_from_last(2)
    end

    def third_to_last
      find_nth_from_last(3)
    end

    def second!
      found_or_raise(second)
    end

    def third!
      found_or_raise(third)
    end

    def fourth!
      found_or_raise(fourth)
    end

    def fifth!
      found_or_raise(fifth)
    end

    def second_to_last!
      found_or_raise(second_to_last)
    end

    def third_to_last!
      found_or_raise(third_to_last)
    end

    # Rails' `raise_record_not_found_exception!` with no ids, as `first!`.
    def found_or_raise(record)
      raise RecordNotFound.new("Couldn't find #{@model.name}", @model.name, @model.primary_key) if record.nil?
      record
    end

    # Rails' `find_nth(index)`: the record at that position of the
    # relation's own LIMIT/OFFSET window, in its order (the primary key
    # when it has none, as `ordered_relation` imposes). A loaded
    # relation answers from its rows.
    def find_nth(index)
      load_waiting unless @inverse_owner.nil?
      loaded = @records
      return row_at(loaded, index) unless loaded.nil?
      cap = @limit
      unless cap.nil?
        return nil if cap <= index
      end
      start = @offset
      rel = ordered_spawn
      rel.offset!(start.nil? ? index : start + index)
      rel.limit!(1)
      rows = rel.to_a
      rows.length == 0 ? nil : rows[0]
    end

    # Rails' `find_nth_from_last(index)`: a loaded or LIMIT/OFFSET-windowed
    # relation answers from its rows; otherwise the order reversed,
    # OFFSET index - 1, and its first row.
    def find_nth_from_last(index)
      load_waiting unless @inverse_owner.nil?
      loaded = @records
      return row_from_end(loaded, index) unless loaded.nil?
      return row_from_end(ordered_spawn.to_a, index) unless @limit.nil? && @offset.nil?
      reversed = []
      if @orders.empty?
        reversed << key_order("DESC")
      else
        @orders.each { |term| reversed << reverse_order_term(term) }
      end
      rel = unloaded_spawn
      rel.clear_ordering
      reversed.each { |term| rel.order_sql!(term) }
      rel.offset!(index - 1)
      rel.first
    end

    # Rails' `ordered_relation`: this relation, ordered by its primary key
    # when it has no order of its own.
    def ordered_spawn
      rel = unloaded_spawn
      rel.order_sql!(key_order("ASC")) if @orders.empty? && !@model.primary_key.nil?
      rel
    end

    # What `composite_key.rb` reads: typing a file knows only the instance variables the file itself assigns.
    def key_model
      @model
    end

    def key_table
      @table
    end

    # The key as SQL. `composite_key.rb` answers these for a key of several columns.
    def key_sql
      qualified_column_sql(@model.primary_key)
    end

    def key_order(direction)
      column_order(@model.primary_key, direction)
    end

    def column_order(name, direction)
      "#{qualified_column_sql(name)} #{direction}"
    end

    def qualified_column_sql(name)
      "#{quoted_table}.#{ActiveRecord.adapter.quote_column_name(name)}"
    end

    # The rows of a key or of several, as `where(primary_key => key)` writes them.
    def key_condition(key)
      column_predicate(@model.primary_key.to_s, key)
    end

    def key_list_condition(keys)
      # Not `keys.map { … }`: Spinel takes the adapter's String for another kind in one of the blocks it compiles.
      quoted = []
      i = 0
      while i < keys.length
        quoted << ActiveRecord.adapter.escape_value(keys[i]).to_s
        i += 1
      end
      "#{key_sql} IN (#{quoted.join(", ")})"
    end

    def where_keys(key)
      where({ @model.primary_key.to_s.to_sym => key })
    end

    def key_exists?(key)
      exists?(key)
    end

    def listed_keys(ids)
      ids.map { |each_id| each_id.inspect }.join(", ")
    end

    def key_order_hash(direction)
      { @model.primary_key.to_s.to_sym => direction }
    end

    # The key as `scoped_write_where` compares it, names it in the subquery, and selects it there under a window.
    def key_row_sql
      key_names_sql
    end

    def quoted_key_columns
      ["#{quoted_table}.#{ActiveRecord.adapter.quote_column_name(@model.primary_key)}"]
    end

    def key_names_sql
      ActiveRecord.adapter.quote_column_name(@model.primary_key)
    end

    def windowed_key_sql
      "#{key_sql} AS #{key_names_sql}"
    end

    # A scan can follow an index in a different order from the primary key.
    # Apply the implicit order only to this read, leaving the caller's relation alone.
    def first_row
      ordered_spawn.one_row
    end

    # `rows[index]`. A helper, as `loaded_tail` is, so the loaded rows
    # read as the narrowed `Array[Base]` rather than `@records`' own type.
    def row_at(rows, index)
      rows[index]
    end

    # `rows[-index]`, nil past the front.
    def row_from_end(rows, index)
      at = rows.length - index
      at < 0 ? nil : rows[at]
    end

    # Rails' `first(n)` / `last(n)` — the COUNTED forms, which answer an
    # Array of up to n records where the bare forms answer one record or
    # nil. Split into their own names rather than overloaded onto
    # `first`/`last` with an optional arg: the return type differs by
    # arity, which a strict target cannot express on one method (see the
    # monomorphize-polymorphic-APIs rule). `scope_chain` renames the call
    # site once it has PROVEN the receiver is a relation, so an Array
    # receiver keeps `Array#first(n)` — lobsters' `split.first(words * 2)`
    # must not be rewritten.
    #
    # Loaded: the head of the rows in hand. A smaller `limit` the chain
    # already has stays (`limit(1).first(2)` is one record), and a count or
    # a limit below one asks for nothing: `LIMIT -1` would be every row.
    def first_n(n)
      n = sql_limit(n)
      load_waiting unless @inverse_owner.nil?
      loaded = @records
      unless loaded.nil?
        return loaded_head(loaded, n)
      end
      prior = @limit
      count = capped_limit(prior, n)
      return loaded_head([], 0) if count <= 0
      first_rows(count)
    end

    def first_rows(count)
      rel = ordered_spawn
      rel.limit!(count)
      rel.to_a
    end

    # Last n in relation order (Rails does not reverse the page).
    # Unloaded and unwindowed: reverse ORDER BY, LIMIT n, reverse rows.
    # Loaded or already LIMIT/OFFSET: in-memory tail of that window.
    # Rails' `reverse_order`: each term the other way, and the key last first where there is none.
    def reverse_order
      rel = spawn
      rel.reverse_order!
      rel
    end

    def reverse_order!
      own_lists
      own_orders
      reversed = []
      reversed << key_order("DESC") if @orders.empty?
      @orders.each { |term| reversed << reverse_order_term(term) }
      @orders = reversed
      unload_records
      self
    end

    def last_n(n)
      n = sql_limit(n)
      load_waiting unless @inverse_owner.nil?
      loaded = @records
      unless loaded.nil?
        return loaded_tail(loaded, n)
      end
      unless @limit.nil? && @offset.nil?
        return to_a.last(n)
      end
      prior_limit = @limit
      prior_orders = copy_string_list(@orders)
      if @orders.empty?
        own_orders
        @orders << key_order("DESC")
      else
        @orders = prior_orders.map { |term| reverse_order_term(term) }
      end
      @limit = n
      rows = to_a
      @limit = prior_limit
      @orders = prior_orders
      unload_records
      out = []
      i = rows.length - 1
      while i >= 0
        out << rows[i]
        i -= 1
      end
      out
    end

    # The first n of an already-loaded page.
    def loaded_head(loaded, n)
      out = []
      i = 0
      while i < n && i < loaded.length
        out << loaded[i]
        i += 1
      end
      out
    end

    # `n` rows of a page that already has a limit: the smaller of the two.
    def capped_limit(limit, n)
      return n if limit.nil?
      limit < n ? limit : n
    end

    # The last n of an already-loaded page, still in relation order.
    def loaded_tail(loaded, n)
      start = loaded.length - n
      start = 0 if start < 0
      out = []
      i = start
      while i < loaded.length
        out << loaded[i]
        i += 1
      end
      out
    end

    # `sole`'s loaded-relation reading: the first two (or fewer) of an
    # already-loaded page, still in relation order — the loaded-cache
    # counterpart to `loaded_tail`, and every `loaded`-touching step of
    # it (the cap, the indexing loop) lives in THIS top-level helper
    # rather than inline in `sole` itself. `@records`'s own ivar type
    # carries an untyped/poly component, and `sole` also assigns the
    # unloaded branch's `to_a` Array to a `rows` local of its own;
    # splitting the loaded branch's work out to a call boundary, same
    # as `loaded_tail`, gives `loaded` here its own concrete `Array
    # [Base]` type from the narrowed (non-nil) argument rather than
    # carrying that poly residue into `sole`'s body, which is what the
    # ceiling tests on this runtime's type precision caught.
    def loaded_sole_rows(loaded)
      cap = loaded.length < 2 ? loaded.length : 2
      out = []
      i = 0
      while i < cap
        out << loaded[i]
        i += 1
      end
      out
    end

    # `sole`'s unloaded-probe size: `min(2, limit)`, nil meaning the
    # usual 2, clamped at 0 or above. A top-level helper rather than a
    # local computed inline in `sole` with an if/else (one arm the
    # literal `2`, the other derived from `@limit`): merging those two
    # origins into one local left it an unresolved type variable where
    # `sole` assigns it back to `@limit` — same `Integer? -> Integer`
    # call-boundary fix as `loaded_head`, above.
    def sole_probe_limit(limit)
      return 2 if limit.nil?
      return 0 if limit < 0
      return 2 if limit > 2
      limit
    end

    # With a block, the loaded records the block answers truthy for, as
    # Rails' `count` hands a block to the records.
    def count
      if block_given?
        n = 0
        loaded_records.each { |x| n += 1 if yield x }
        return n
      end
      return 0 if @null
      return windowed_count unless @limit.nil? && @offset.nil?
      count_rows(bound_count_sql)
    end

    # Rails' `count` over a LIMIT/OFFSET window: the rows of that window, counted from a subquery as
    # `build_count_subquery` does, its ORDER BY dropped.
    def windowed_count
      return 0 if @limit == 0
      # DISTINCT needs the key or explicit projection. Otherwise a constant
      # yields one result per matching row even for an aggregate select.
      cols = @distinct ? distinct_count_columns : "1 AS one"
      inner = projected_sql(cols, @distinct, [])
      count_rows("SELECT COUNT(*) AS n FROM (#{inner}) AS subquery_for_count")
    end

    # The `n` a `SELECT COUNT(…) AS n` answers.
    def count_rows(sql)
      rows = ActiveRecord.adapter.select_rows(sql)
      rows.length == 0 ? 0 : rows[0]["n"].to_i
    end

    # `count(:col)` / `count("distinct user_id")`: Rails' COUNT over that column, which skips NULLs. Not `count`'s optional
    # argument: a call is resolved by its arity on Spinel. A word is a column of this table; anything else is SQL, as
    # Rails' `aggregate_column` reads a name no attribute has.
    def count_of(column)
      raise NotImplementedError, "count(#{column.inspect}) on a grouped relation" unless @groups.empty?
      name = column.to_s
      # Not the String "all": only the Symbol is Rails' `*`; the String is SQL, as `aggregate_column` reads it.
      return count if column.is_a?(Symbol) && name == "all"
      return 0 if @null
      raw = name.match?(/[^A-Za-z0-9_]/)
      term = raw ? name : aggregate_column(name)
      # Not twice: a String that says DISTINCT itself takes the relation's off (Rails' `distinct_select?`); a Symbol is a column.
      dist = @distinct && !(column.is_a?(String) && name.match?(/\bdistinct[\s(]/i)) ? "DISTINCT " : ""
      return windowed_count_of(term, dist) unless @limit.nil? && @offset.nil?
      count_rows(append_group_having(append_join_where("#{cte_prefix}SELECT COUNT(#{dist}#{term}) AS n FROM #{from_source}")))
    end

    # Rails' `count(column)` over a window: the column as `count_column` in a subquery that keeps the ORDER BY and window.
    def windowed_count_of(term, dist)
      return 0 if @limit == 0
      # Not `* AS count_column`: a wildcard counts the window's rows.
      return windowed_count if term == "*"
      # Qualify order terms as a join may hold a column of the same name.
      orders = @orders.map { |t| qualified_order(t) }
      inner = projected_sql("#{dist}#{term} AS count_column", false, orders)
      count_rows("SELECT COUNT(count_column) AS n FROM (#{inner}) AS subquery_for_count")
    end

    # An ORDER BY term on one of this table's columns, qualified by the table as Rails writes `order(:id)`; any other as given.
    def qualified_order(term)
      raw = term.to_s
      words = raw.strip.split(/\s+/)
      return raw if words.length == 0 || words.length > 4
      first = words[0].to_s
      return raw if first.include?(".")
      col = first.start_with?("\"") && first.end_with?("\"") && first.length >= 2 ? first[1, first.length - 2].to_s : first
      return raw unless col.match?(/\A[A-Za-z_][A-Za-z0-9_]*\z/) && @model.schema_columns.include?(col.to_sym)
      qualify_order_term(words.join(" "), @table)
    end

    # `sum(:col)` / `sum("<sql expr>")` — SQL SUM over the relation, as
    # Rails writes it (`SELECT SUM("bids"."amount") FROM "bids" …`). No
    # rows sum to NULL, which reads as 0, as Rails casts it.
    # Returns Float: lobsters' hotness math is float arithmetic. On an
    # integer column the lowering calls `sum_integer` instead.
    def sum(expr)
      raise NotImplementedError, "sum(#{expr.inspect}) on a grouped relation" unless @groups.empty?
      return 0.0 if @null
      rows = ActiveRecord.adapter.select_rows(sum_sql(expr))
      rows.length == 0 ? 0.0 : rows[0]["n"].to_f
    end

    # `sum(:col)` on an integer column, which Rails answers as an Integer.
    def sum_integer(expr)
      raise NotImplementedError, "sum(#{expr.inspect}) on a grouped relation" unless @groups.empty?
      return 0 if @null
      rows = ActiveRecord.adapter.select_rows(sum_sql(expr))
      rows.length == 0 ? 0 : rows[0]["n"].to_i
    end

    # `sum(name)` of a column the program picks as it runs. `integers` lists the table's integer columns, `",id,score,"`: the
    # model holds no such list, and PostgreSQL adds bigints as a numeric. Of SQL, what the database adds it up to.
    def sum_value(expr, integers)
      column = extreme_cast_column(expr.to_s)
      return sum_integer(expr) if !column.nil? && integers.include?(",#{column},")
      return sum_decimal(expr) if !column.nil? && @model.schema_decimal_columns.include?(column)
      # The CRuby overlay's answers a grouped relation with a Hash.
      return sum(expr) unless @groups.empty?
      return 0 if @null
      rows = ActiveRecord.adapter.select_rows(sum_sql(expr))
      rows.length == 0 || rows[0]["n"].nil? ? 0 : rows[0]["n"]
    end

    # `average(:col)`: nil with no rows to average. A Float, as `sum` is; CRuby makes it Rails' BigDecimal.
    def average(expr)
      raise NotImplementedError, "average(#{expr.inspect}) on a grouped relation" unless @groups.empty?
      return nil if @null
      # A limit or an offset can leave no row.
      rows = ActiveRecord.adapter.select_rows(sum_sql(expr, "AVG"))
      rows.empty? ? nil : rows[0]["n"]&.to_f
    end

    # `sum(:col)` on a decimal column, which Rails answers as a BigDecimal.
    def sum_decimal(expr)
      raise NotImplementedError, "sum(#{expr.inspect}) on a grouped relation" unless @groups.empty?
      column = extreme_cast_column(expr.to_s)
      raise ArgumentError, "unknown aggregate column: #{expr}" if column.nil?
      return @model._decimal_value(column, 0) if @null
      rows = ActiveRecord.adapter.select_rows(sum_sql(expr))
      total = rows.length == 0 ? nil : rows[0]["n"]
      @model._decimal_value(column, total.nil? ? 0 : total)
    end

    def sum_sql(expr, function = "SUM")
      name = expr.to_s
      term = expr.is_a?(Symbol) ? aggregate_column(name) : name
      # A distinct relation sums distinct values, as Rails writes `SUM(DISTINCT …)`; not twice when the String says it.
      dist = @distinct && !(expr.is_a?(String) && name.match?(/\bdistinct[\s(]/i)) ? "DISTINCT " : ""
      sql = "#{cte_prefix}SELECT #{function}(#{dist}#{term}) AS n FROM #{from_source}"
      joins = rendered_joins
      sql = "#{sql} #{joins.join(" ")}" if joins.length > 0
      sql = "#{sql} WHERE #{@wheres.join(" AND ")}" if @wheres.length > 0
      # Rails keeps the window on the aggregate (its ORDER BY it drops):
      # `LIMIT 0`, or an OFFSET past the one row, reads no row, which sums to 0.
      sql = "#{sql} LIMIT #{@limit.nil? ? 9223372036854775807 : @limit}" unless @limit.nil? && @offset.nil?
      sql = "#{sql} OFFSET #{@offset}" unless @offset.nil?
      sql
    end
    private :sum_sql

    # `minimum(:column)` / `maximum(:column)` — SQL extrema over the
    # current relation. The aggregate replaces the projection and ordering,
    # while the relation's filters, grouping and pagination remain in place.
    def minimum(expr)
      extreme(expr, "MIN")
    end

    def maximum(expr)
      extreme(expr, "MAX")
    end

    def extreme(expr, function)
      # Grouped extrema answer a Hash (possibly empty); ungrouped null is nil.
      return {} if @null && @groups.length > 0
      return nil if @null
      raw = expr.to_s
      if raw.include?(".")
        col_ident = sql_ident(raw)
        return grouped_extreme(col_ident, function) if @groups.length > 0
        projection = "#{function}(#{quote_qualified_ident(col_ident)}) AS value"
      else
        column = raw.to_sym
        raise ArgumentError, "unknown aggregate column: #{expr}" unless @model.schema_columns.include?(column)
        return grouped_extreme(column.to_s, function) if @groups.length > 0
        projection = "#{function}(#{aggregate_column(column.to_s)}) AS value"
      end
      projection = "#{@select_sql}, #{projection}" if @havings.length > 0 && !@select_sql.nil?
      scoped = reselect(projection)
      scoped.clear_ordering
      rows = ActiveRecord.adapter.select_rows(scoped.bound_sql)
      return nil if rows.length == 0
      value = rows[0]["value"]
      cast_col = extreme_cast_column(raw)
      cast_col.nil? ? value : cast_schema_value(@model.decode_plucked(cast_col, value), cast_col)
    end
    private :extreme

    # Grouped calculations return a key-to-extreme Hash, as Rails does.
    # Aliasing each group expression keeps both scalar keys and composite
    # Array keys stable even when a group expression is qualified.
    def grouped_extreme(column, function)
      names = []
      selects = []
      @groups.each_with_index do |group, index|
        name = "__rh_group_#{index}"
        names << name
        selects << "#{group} AS #{name}"
      end
      col_sql = column.include?(".") ? quote_qualified_ident(column) : aggregate_column(column)
      selects << "#{function}(#{col_sql}) AS value"
      selects.unshift(@select_sql) if @havings.length > 0 && !@select_sql.nil?
      scoped = reselect(selects.join(", "))
      scoped.clear_ordering
      rows = ActiveRecord.adapter.select_rows(scoped.bound_sql)
      cast_col = extreme_cast_column(column)
      grouped = {}
      rows.each do |row|
        key_values = []
        names.each_with_index do |name, index|
          value = row[name]
          group = @groups[index]
          group_column = schema_group_column(group)
          key_values << (group_column.nil? ? value : cast_schema_value(@model.decode_plucked(group_column, value), group_column))
        end
        key = names.length == 1 ? key_values[0] : key_values
        grouped[key] = cast_col.nil? ? row["value"] : cast_schema_value(@model.decode_plucked(cast_col, row["value"]), cast_col)
      end
      grouped
    end
    private :grouped_extreme

    def extreme_cast_column(column)
      if column.include?(".")
        parts = column.split(".", 2)
        table_name = @model.table_name.to_s
        return nil unless parts[0] == @table || parts[0] == table_name
        sym = parts[1].to_sym
        @model.schema_columns.include?(sym) ? sym : nil
      else
        sym = column.to_sym
        @model.schema_columns.include?(sym) ? sym : nil
      end
    end
    private :extreme_cast_column

    # Recover a model-column group key only from a bare or explicitly
    # model-qualified identifier. Arbitrary SQL and joined-table columns
    # remain untyped rather than borrowing a coincidentally named schema field.
    def schema_group_column(group)
      expression = group.strip
      table_name = @model.table_name.to_s
      quoted_table = "\"#{table_name.gsub("\"", "\"\"")}\""
      prefixes = ["#{@table}.", "#{table_name}.", "#{quoted_table}."]
      column = nil
      prefixes.each do |prefix|
        if expression.start_with?(prefix)
          column = expression[prefix.length..]
          break
        end
      end
      column = expression if column.nil?
      # A single quoted identifier may contain dots and escaped quotes.
      # Never decode a qualified pair like "alias"."column" as one name.
      if column.match?(/\A"(?:[^"]|"")+"\z/)
        column = column[1...-1].gsub("\"\"", "\"")
      elsif !column.match?(/\A[A-Za-z_][A-Za-z0-9_]*\z/)
        return nil
      end
      candidate = column.to_sym
      @model.schema_columns.include?(candidate) ? candidate : nil
    end
    private :schema_group_column

    # Raw aggregate rows need the same schema-selected conversions as
    # hydrated model fields; otherwise SQLite returns temporal values as text.
    def cast_schema_value(value, column)
      return nil if value.nil?
      unless column.nil?
        return ActiveSupport.cast_boolean(value) if @model.schema_boolean_columns.include?(column)
        return ActiveSupport.parse_db_time(value) if @model.schema_time_columns.include?(column)
        return cast_schema_date(value) if @model.schema_date_columns.include?(column)
        return @model._decimal_value(column, value) if @model.schema_decimal_columns.include?(column)
      end
      value
    end
    private :cast_schema_value

    # `_read_attribute`'s, of a slot's stored text.
    def _attribute_value(value, column)
      cast_schema_value(value, column)
    end

    # Not `ActiveSupport.parse_db_date`: Spinel has it only with the Date package, which redefines this; a date-free app has no date column.
    def cast_schema_date(value)
      value
    end
    private :cast_schema_date

    # `async_count(column_name = nil)` — Rails' `count` as an
    # `ActiveRecord::Promise`, run at once as Rails runs it with no async
    # executor. A grouped relation's value is the Hash its grouped count
    # is. `:all` and the primary key count every row (a key is never
    # NULL); counting another column's non-NULL values is Rails'
    # `COUNT(column)`, which `count` here does not take yet.
    # The primary key is counted whatever the relation selects, as Rails'
    # `count(:id)` replaces the projection: a distinct `select(:name)`
    # answers its distinct keys (`COUNT(DISTINCT id)`), not its names.
    def async_count(column = nil)
      unless column.nil? || column.to_s == "all" || column.to_s == primary_key
        raise NotImplementedError, "async_count(#{column.inspect}): only :all and the primary key are counted here"
      end
      return except(:select).async_count if !column.nil? && column.to_s == primary_key && !@select_sql.nil?
      Promise::Complete.new(@groups.empty? ? count : group_count)
    end

    # `group(:col).count` — Rails hands back a Hash of group-key =>
    # COUNT. The group_count lowering renames the grouped chain's
    # terminal to this method, so the scalar `count` keeps its
    # Integer return (no polymorphic count). Multiple group expressions
    # use Array keys; a single expression keeps scalar keys.
    # HAVING and DISTINCT ride the same SQL
    # as `to_sql` so the Hash only contains surviving groups, and a
    # distinct projection counts distinct values per group (#343).
    def group_count
      return {} if @null
      windowed = !(@limit.nil? && @offset.nil?)
      if @distinct && windowed && !@select_sql.nil?
        raise NotImplementedError, "a grouped count of a distinct select with a limit"
      end
      # Not the subquery below: its outer rows hold no column the order names. Rails counts the distinct keys too.
      return group_count_of(primary_key.to_sym) if @distinct && @select_sql.nil? && (windowed || !@orders.empty?)
      key = @groups.join(", ")
      names = []
      selects = []
      survivors_selects = []
      survivor_names = []
      @groups.each_with_index do |group, index|
        name = "__rh_group_#{index}"
        survivor_name = "__rh_survivor_#{index}"
        names << name
        selects << "#{group} AS #{name}"
        survivor_names << survivor_name
        survivors_selects << "#{group} AS #{survivor_name}"
      end
      projection = selects.join(", ")
      group_names = names.join(", ")
      # DISTINCT uses a subquery so a multi-column / aliased `select`
      # never lands inside SQLite's one-expression COUNT(DISTINCT …).
      # HAVING filters groups on the original grouped relation first
      # (source columns and aggregates), then distinct-count rows that
      # belong to survivors. Non-distinct keeps `@select_sql` so HAVING
      # can name selected aliases, matching `count_sql`.
      sql = if @distinct
        inner = append_join_where(
          "#{cte_prefix}SELECT DISTINCT #{distinct_count_columns}, #{projection} FROM #{from_source}"
        )
        if @havings.length > 0
          survivors = append_group_having(
            append_join_where("#{cte_prefix}SELECT #{survivors_selects.join(", ")} FROM #{from_source}")
          )
          key_tuple = names.length == 1 ? key : "(#{key})"
          clause = "#{key_tuple} IN (SELECT #{survivor_names.join(", ")} FROM (#{survivors}) AS __rh_surv)"
          inner = if @wheres.length > 0
            "#{inner} AND #{clause}"
          else
            "#{inner} WHERE #{clause}"
          end
        end
        "SELECT #{group_names}, COUNT(*) AS count_all FROM (#{inner}) AS __rh_gc GROUP BY #{group_names}"
      else
        # Not `n`: Rails names it `count_all`, which an app's own `order("count_all DESC")` reads.
        proj = if @select_sql.nil?
          "#{projection}, COUNT(*) AS count_all"
        else
          "#{@select_sql}, #{projection}, COUNT(*) AS count_all"
        end
        append_window(append_group_having(
          append_join_where("#{cte_prefix}SELECT #{proj} FROM #{from_source}")
        ))
      end
      h = {}
      rows = ActiveRecord.adapter.select_rows(sql)
      rows.each do |row|
        h[grouped_key(row)] = row["count_all"].to_i
      end
      h
    end

    # The key a grouped row answers: its one group's value, or an Array of them.
    def grouped_key(row)
      key_values = []
      @groups.each_with_index do |group, index|
        value = row["__rh_group_#{index}"]
        group_column = schema_group_column(group)
        key_values << (group_column.nil? ? value : cast_schema_value(@model.decode_plucked(group_column, value), group_column))
      end
      key_values.length == 1 ? key_values[0] : key_values
    end
    private :grouped_key

    # `group(:col).sum(:n)` / `.count(:n)`: Rails' Hash of group-key => aggregate. Not `sum`'s and `count_of`'s own
    # answer: the grouped terminal is renamed (`lower::group_count`), so each keeps one return type.
    def group_sum(expr)
      h = {}
      return h if @null
      column = extreme_cast_column(expr.to_s)
      decimal = !column.nil? && @model.schema_decimal_columns.include?(column)
      ActiveRecord.adapter.select_rows(grouped_aggregate_sql("SUM", expr)).each do |row|
        total = row[grouped_alias("SUM", expr)]
        h[grouped_key(row)] = decimal ? @model._decimal_value(column.to_s.to_sym, total.nil? ? 0 : total) : total.to_f
      end
      h
    end

    def group_sum_integer(expr)
      h = {}
      return h if @null
      ActiveRecord.adapter.select_rows(grouped_aggregate_sql("SUM", expr)).each do |row|
        h[grouped_key(row)] = row[grouped_alias("SUM", expr)].to_i
      end
      h
    end

    def group_count_of(column)
      if column.is_a?(Symbol) && column.to_s == "all"
        # Rails counts DISTINCT primary key for `distinct.count(:all)` even when
        # `select(...)` is present (`SELECT COUNT(DISTINCT "t"."id")`).
        return group_count_of(primary_key.to_sym) if @distinct
        return group_count
      end
      h = {}
      return h if @null
      ActiveRecord.adapter.select_rows(grouped_aggregate_sql("COUNT", column)).each do |row|
        h[grouped_key(row)] = row[grouped_alias("COUNT", column)].to_i
      end
      h
    end

    # Rails' `execute_grouped_calculation`: the order and window stay on the grouped query, a HAVING keeps the
    # projection it may name, and DISTINCT moves into the aggregate.
    def grouped_aggregate_sql(function, expr)
      name = expr.to_s
      # Not every Symbol: `:"items.id"` names its table already.
      term = name.match?(/\A[A-Za-z_][A-Za-z0-9_]*\z/) ? aggregate_column(name) : name
      # Not twice: a String that says DISTINCT itself takes the relation's off (Rails' `distinct_select?`).
      dist = @distinct && !(expr.is_a?(String) && name.match?(/\bdistinct[\s(]/i)) ? "DISTINCT " : ""
      selects = []
      projection = @select_sql
      selects << projection if @havings.length > 0 && !projection.nil?
      selects << "#{function}(#{dist}#{term}) AS #{grouped_alias(function, expr)}"
      @groups.each_with_index { |group, index| selects << "#{group} AS __rh_group_#{index}" }
      prior_distinct = @distinct
      @select_sql = selects.join(", ")
      @distinct = false
      sql = select_sql_with("")
      @select_sql = projection
      @distinct = prior_distinct
      sql
    end
    private :grouped_aggregate_sql

    # Rails' `column_alias_for` (`sum_amount`), which an app's own `order("sum_amount DESC")` names.
    def grouped_alias(function, expr)
      words = "#{function} #{expr}".downcase.gsub("*", "all").gsub(/[^a-z0-9_]+/, "_")
      words.sub(/_+\z/, "")[0, 63].to_s
    end
    private :grouped_alias

    # Loaded: cache length. Unloaded: exists? (SELECT 1 LIMIT 1).
    def empty?
      return true if @null
      r = @records
      r.nil? ? waiting_records.empty? && !exists? : r.length == 0
    end

    # With a block, whether the block answers truthy for a loaded record,
    # as Rails' `any?` hands a block to the records.
    def any?
      return false if @null
      if block_given?
        found = false
        loaded_records.each { |x| found = true if !found && yield(x) }
        return found
      end
      r = @records
      r.nil? ? !waiting_records.empty? || exists? : r.length > 0
    end

    # Rails loads for blank?; empty? keeps the existence probe.
    # lower::blank folds typed sites; these cover untyped dispatch.
    def blank?
      empty?
    end

    def present?
      !empty?
    end

    def presence
      empty? ? nil : self
    end

    # Enumerable#none? without a block is empty? (uses the loaded cache).
    # With one, the block decides over the loaded records, as `any?`.
    def none?
      if block_given?
        found = false
        loaded_records.each { |x| found = true if !found && yield(x) }
        return !found
      end
      empty?
    end

    # Exactly one row. Unloaded: SELECT 1 LIMIT 2. With a block, exactly
    # one loaded record the block answers truthy for; the block is not
    # asked again after a second one, as Enumerable's `one?` stops.
    def one?
      if block_given?
        n = 0
        loaded_records.each { |x| n += 1 if n < 2 && yield(x) }
        return n == 1
      end
      r = @records
      return r.length == 1 unless r.nil?
      probe_existence(2) == 1
    end

    # More than one row. Unloaded: SELECT 1 LIMIT 2. With a block, more
    # than one loaded record the block answers truthy for, asking no
    # further once a second one has.
    def many?
      if block_given?
        n = 0
        loaded_records.each { |x| n += 1 if n < 2 && yield(x) }
        return n > 1
      end
      r = @records
      return r.length > 1 unless r.nil?
      probe_existence(2) > 1
    end

    # Block form of Enumerable#all? over the materialized rows (the
    # runtime `Base.where` fallback returns a Relation, and dynamic
    # call-sites treat it as the array Rails hands back).
    def all?
      ok = true
      loaded_records.each { |x| ok = false unless yield x }
      ok
    end

    # Hash conditions share where's predicate builder; scalar conditions
    # select the primary key. Unloaded: exists_sql (SELECT 1 LIMIT 1).
    # No argument asks for any row; `exists?(nil)` is false, as Rails'
    # `return false if !conditions`. The argument is a splat so "absent"
    # and `nil` stay distinct without an untyped default.
    def exists?(*conditions)
      raise ArgumentError, "wrong number of arguments (given #{conditions.length}, expected 0..1)" if conditions.length > 1
      return false if @null
      return false if @limit == 0
      if conditions.empty?
        return saved_row? unless @inverse_owner.nil? || @records.nil?
        r = @records
        return r.length > 0 unless r.nil?
        return probe_existence(1) > 0
      end
      id = conditions[0]
      # Rails' `return false if !conditions` — only nil/false are falsy.
      return false if id.nil? || id == false
      # `exists?(["title = ?", title])`: a statement and its values, not a list of keys.
      return where(id[0], *id.drop(1)).exists? if id.is_a?(Array) && id[0].is_a?(String)
      own_lists
      # Popped for the same reason `find` and `find_by` pop: a terminal
      # that answered a question must not narrow the relation it was
      # asked on.
      sql = if id.is_a?(Hash)
        hash_conditions(id)
      else
        # Rails' `where(primary_key => id)`: the key casts as a hash
        # condition's value does.
        column_predicate(@model.primary_key.to_s, id)
      end
      push_where(sql) unless sql.empty?
      begin
        probe_existence(1) > 0
      ensure
        pop_where unless sql.empty?
      end
    end

    # Whether a row in hand is in the database, and not one its owner has yet to save.
    def saved_row?
      loaded_records.any? { |record| !record.new_record? }
    end

    # How many probe rows `exists_sql(n)` returns. Shared by `exists?`,
    # `one?`, and `many?` so cardinality questions never hydrate.
    def probe_existence(n)
      return 0 if @null
      return 0 if @limit == 0
      ActiveRecord.adapter.select_rows(bound_exists_sql(n)).length
    end

    # `count > n` without a COUNT(*): same FROM/JOIN/WHERE as
    # `count_sql` (LIMIT/OFFSET/ORDER ignored), then `LIMIT 1 OFFSET n`.
    # Does not mutate the relation — `offset(n).exists?` would, and a
    # loaded `exists?` would ignore that offset.
    def more_than?(n)
      return false if @null
      return true if n < 0
      # Not the probe below over a window: it reads past LIMIT/OFFSET, where `count` counts within them.
      return windowed_count > n unless @limit.nil? && @offset.nil?
      sql = "#{cte_prefix}SELECT 1 AS one FROM #{from_source}"
      joins = rendered_joins
      sql = "#{sql} #{joins.join(" ")}" if joins.length > 0
      sql = "#{sql} WHERE #{@wheres.join(" AND ")}" if @wheres.length > 0
      sql = "#{sql} LIMIT 1 OFFSET #{n}"
      ActiveRecord.adapter.select_rows(sql).length > 0
    end

    def length
      loaded_records.length
    end

    # Rails' `Relation#size`: length when loaded, else `count` (which counts a LIMIT/OFFSET window).
    def size
      r = @records
      return r.length unless r.nil?
      count + waiting_records.length
    end

    # `delete_all` — bulk DELETE scoped by the accumulated WHEREs and
    # the relation's ORDER BY / LIMIT / OFFSET (`scoped_write_where`).
    # Rails contract: no callbacks, no per-row loads, returns the
    # affected-row count.
    def delete_all
      # Ahead of `none`: a list whose scope says so has no rows, and may have records that wait for its owner's save.
      return take_off_list(to_a, :delete_all) if joined_list?
      # Not `@null`: Rails answers 0 early only for `none`, so `distinct.where(id: []).delete_all` still raises.
      return 0 if @none
      unsupported = []
      unsupported << "distinct" if @distinct
      unsupported << "with" if @ctes.length > 0
      raise ActiveRecordError, "delete_all doesn't support #{unsupported.join(", ")}" if unsupported.length > 0
      return 0 if @null
      sql = "DELETE FROM #{quoted_table}#{scoped_write_where(true)}"
      ActiveRecord.adapter.execute_ddl(sql)
      affected = ActiveRecord.adapter.changes
      unload_records
      affected
    end

    # `destroy_all` — load the scoped records and destroy each one, so
    # `before_destroy` / `after_destroy` and any dependent-association
    # cleanup RUN. Deliberately not `delete_all` with a different name:
    # Rails draws exactly this line, and campfire depends on the
    # callback half (`Search#trim_recent_searches` prunes a user's
    # search history through it). The Array of destroyed records is
    # Rails' return value too.
    def destroy_all
      records = to_a
      if joined_list?
        take_off_list(records, :destroy_all)
      else
        records.each { |r| r.destroy }
      end
      records
    end

    # `destroy_by(conditions)` — Rails' `where(conditions).destroy_all`,
    # and spelled as exactly that so the callback contract `destroy_all`
    # documents above carries over unchanged. campfire's
    # `Room#memberships.revoke_from` is the caller.
    def destroy_by(conditions)
      where(conditions).destroy_all
    end

    # `delete_by(conditions)` — `destroy_by`'s callback-skipping twin,
    # the same line Rails draws between `destroy_all` and `delete_all`.
    def delete_by(conditions)
      where(conditions).delete_all
    end

    # Rails' `Relation#delete(id_or_array)` (relation.rb), which Querying
    # hands `Model.delete(id)` to: `where(primary_key => id_or_array)
    # .delete_all`, so one DELETE of the rows of those keys under this
    # relation's own conditions, no callbacks, and the count deleted. Nil
    # or `[]` deletes nothing. Rails wraps a single key on a composite
    # primary key (`where_keys`).
    def delete(id_or_array)
      return 0 if id_or_array.nil? || (id_or_array.is_a?(Array) && id_or_array.empty?)
      where_keys(id_or_array).delete_all
    end

    # `update_all(...)` — bulk UPDATE scoped by the accumulated WHEREs.
    # Hash form (`update_all(user_id: 3)`) escapes values, except an Arel
    # node, which is SQL as Rails' `_substitute_values` keeps it (an
    # `Arel.sql` fragment in parentheses, as its Grouping writes it, and a
    # column with its table and name each quoted, as the target is);
    # String form (`update_all("hits = hits + 1")`) is trusted verbatim,
    # same as Rails; Array form (`update_all(["credits = credits - ?", n])`)
    # is that String with its binds escaped in, as Rails'
    # `sanitize_sql_for_assignment` writes it: `?` (an Array as its list)
    # or `:name` from a Hash. Returns the affected-row count.
    def update_all(updates)
      raise ArgumentError, "Empty list of attributes to change" if updates.respond_to?(:empty?) && updates.empty?
      return 0 if @null
      set_sql = if updates.is_a?(Array)
        # The binds `where` substitutes: positional `?` (an Array bind as
        # its quoted list) and named `:name` from a trailing Hash.
        substitute_binds(updates[0].to_s, updates.drop(1))
      elsif updates.is_a?(Hash)
        parts = []
        updates.each do |key, val|
          written = if val.is_a?(Arel::Nodes::SqlLiteral)
            "(#{val})"
          elsif val.is_a?(Arel::Attribute)
            column = val.to_s.split(".", 2)
            "#{ActiveRecord.adapter.quote_column_name(column[0])}.#{ActiveRecord.adapter.quote_column_name(column[1])}"
          elsif val.is_a?(Arel::Nodes::Node)
            val.to_s
          else
            @model._written_sql(key, val)
          end
          parts.push("\"#{key.to_s.gsub("\"", "\"\"")}\" = #{written}")
        end
        # Only for the Hash form, as in Rails: SQL text is written as given.
        lock = @model._lock_column
        unless lock == "" || updates.key?(lock.to_sym) || updates.key?(lock)
          parts.push(@model._lock_bump_sql)
        end
        parts.join(", ")
      else
        updates.to_s
      end
      # Quote raw metadata, not `_table_sql`, which may already be quoted.
      table = ActiveRecord.adapter.quote_column_name(@model.table_name)
      sql = "UPDATE #{table} SET #{set_sql}#{scoped_write_where(false)}"
      ActiveRecord.adapter.execute_ddl(sql)
      affected = ActiveRecord.adapter.changes
      unload_records
      # An owner's list is read again, as Rails' `update_all` resets it: the records in hand have what was there before.
      reset if @whole_list.equal?(self)
      affected
    end

    # What a bulk write gives every row. Rails refuses one on an owner's list that runs `through:` a join, or on a part of it.
    def bulk_attributes
      owner = @inverse_owner
      name = @inverse_name
      if !owner.nil? && !name.nil? && owner._joins_list?(name)
        raise ArgumentError, "Bulk insert or upsert is currently not supported for has_many through association"
      end
      scope_attributes
    end

    # Rails' bulk writes on a relation: what the relation sets on a new
    # record (`where(tenant_id: 8)`) goes into every row.
    def insert_all(rows, unique_by: nil, returning: nil, record_timestamps: nil)
      result = @model._insert_rows(rows, bulk_attributes, true, unique_by, returning, record_timestamps)
      reset
      result
    end

    def insert_all!(rows, returning: nil, record_timestamps: nil)
      result = @model._insert_rows(rows, bulk_attributes, false, nil, returning, record_timestamps)
      reset
      result
    end

    def insert(attrs, unique_by: nil, returning: nil, record_timestamps: nil)
      insert_all([attrs], unique_by: unique_by, returning: returning, record_timestamps: record_timestamps)
    end

    def insert!(attrs, returning: nil, record_timestamps: nil)
      insert_all!([attrs], returning: returning, record_timestamps: record_timestamps)
    end

    def upsert_all(rows, unique_by: nil, on_duplicate: nil, update_only: nil, returning: nil, record_timestamps: nil)
      result = @model._upsert_rows(rows, bulk_attributes, unique_by, on_duplicate, update_only, returning, record_timestamps)
      reset
      result
    end

    def upsert(attrs, unique_by: nil, on_duplicate: nil, update_only: nil, returning: nil, record_timestamps: nil)
      upsert_all([attrs], unique_by: unique_by, on_duplicate: on_duplicate, update_only: update_only, returning: returning, record_timestamps: record_timestamps)
    end

    # `touch_all(:col)` — Rails' bulk touch: `updated_at` (when the table
    # has one) and the named column set to the current time, by one
    # UPDATE scoped like `update_all`, no callbacks. lobsters marks its
    # inbox read this way after every inbox page (`@notifications
    # .where(read_at: nil).touch_all(:read_at)`). One column rather than
    # Rails' `*names`: that is every corpus call, and a splat of names
    # would reach the SQL untyped.
    def touch_all(name = nil)
      return 0 if @null
      now = ActiveRecord.adapter.escape_value(ActiveSupport.db_now)
      parts = []
      parts.push("updated_at = #{now}") if @model.schema_columns.include?(:updated_at)
      parts.push("#{name} = #{now}") unless name.nil?
      return 0 if parts.empty?
      parts.push(@model._lock_bump_sql) unless @model._lock_column == ""
      update_all(parts.join(", "))
    end

    # The WHERE clause a bulk WRITE takes — the one place `delete_all`
    # and `update_all` differ from every read on this class.
    #
    # A read appends `@joins` to its FROM; SQL has no such place in a
    # DELETE or an UPDATE, and dropping the join while KEEPING the
    # conditions that name it emits a statement about a table that is
    # not in the query. campfire's `User#deactivate` runs
    # `memberships.without_direct_rooms.delete_all`, whose scope is
    # `joins(:room).where.not(room: { type: "Rooms::Direct" })`, and it
    # produced `DELETE FROM memberships WHERE … AND NOT (room.type =
    # 'Rooms::Direct')` — "no such column: room.type".
    #
    # Rails answers the same way: scope the write by a subquery on the
    # primary key, which is where the join CAN live. The `IN (SELECT …)`
    # form is what SQLite supports (it has no `DELETE … USING`), and it
    # is portable to every adapter this runtime might grow.
    #
    # The relation's window goes the same way. Rails' `compile_update` /
    # `compile_delete` carry its ORDER BY, LIMIT and OFFSET, and the
    # SQLite and PostgreSQL visitors (`ToSql#prepare_update_statement`)
    # move them into that key subquery, so `owner.items.limit(3)
    # .update_all(...)` writes three rows, not every row the WHERE
    # matches. The key keeps its own name as an alias: a String ordering
    # term is unqualified (`order("id")` is `ORDER BY id`) and reads
    # resolve it against the aliases `_columns_sql` gives every column,
    # so under a JOIN the subquery needs the same aliases: a joined table
    # can have a column of the same name (`created_at`), which a bare
    # term would leave ambiguous. There the window runs over the model's
    # whole aliased projection, as a read does, and the keys are taken
    # from that.
    #
    # Returns "" for the unscoped case so an unconditional `delete_all`
    # still emits a bare `DELETE FROM <table>` — Rails' truncate-shaped
    # statement, not a subquery over every row.
    def scoped_write_where(group_joined)
      windowed = @orders.length > 0 || !@limit.nil? || !@offset.nil?
      # Not `@joins` alone: an `includes` a condition or `references` names joins too, as a read renders it.
      joined = rendered_joins.length > 0
      # Not either one alone: Rails' `has_group_by_and_having?` ignores a GROUP BY or a HAVING without the other.
      grouped = @groups.length > 0 && @havings.length > 0
      return "" if @wheres.length == 0 && !joined && !windowed && !grouped
      if !joined && !windowed && !grouped
        return " WHERE #{@wheres.join(" AND ")}"
      end
      if windowed && joined
        inner = append_window(append_group_having(append_join_where("SELECT #{@model._columns_sql} FROM #{@table}")))
        return " WHERE #{key_row_sql} IN (SELECT #{key_names_sql} FROM (#{inner}) AS __rh_window)"
      end
      key = windowed ? windowed_key_sql : key_sql
      inner = append_join_where("SELECT #{key} FROM #{@table}")
      # Not for every statement: Rails writes a joined UPDATE as `UPDATE … FROM`, which drops a lone GROUP BY; its DELETE keeps it.
      inner = append_group_having(inner) if grouped || windowed || group_joined
      inner = append_window(inner)
      " WHERE #{key_row_sql} IN (#{inner})"
    end

    # `pluck(*cols)` projects raw values, with an Array per row when
    # more than one column is requested.
    #
    # THE PROJECTION IS RESTORED, and that is not housekeeping. `pluck`
    # is a TERMINAL: Rails builds it a query of its own and leaves the
    # receiver alone, so the same relation can be plucked and then
    # loaded. Leaving `users.id AS v` behind meant the NEXT `to_a` on
    # that object hydrated whole records out of a one-column row —
    # every field blank, every id 0, no error anywhere. campfire's
    # `Rooms::Direct.find_or_create_for` does exactly that: `find_for`
    # plucks the user ids, then hands the SAME relation to `grant_to`,
    # which built memberships for user 0.
    #
    # An `Arel.sql` fragment is the caller's own projection, past the
    # column check as in `order`, and a single one can name several
    # columns, so that form takes its row width from the result as Rails
    # does: one column plucks scalars, more pluck rows.
    def pluck(*cols)
      return [] if @null
      return pluck_sql(cols) if cols.any? { |col| written_projection?(col) }
      columns = cols.length == 0 ? @model.schema_columns : cols
      # Plain distinct column names need no `AS v0` alias: SQLite/PG row keys
      # are the column names themselves, matching Rails' `SELECT "t"."c1", "t"."c2"`.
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
      schema_col_names = @model.schema_columns.map { |s| s.to_s }
      unambiguous = true
      seen_idx = 0
      while seen_idx < plain_keys.length
        k = plain_keys[seen_idx].to_s
        if k.empty? || !schema_col_names.include?(k)
          unambiguous = false
          break
        end
        j = 0
        while j < seen_idx
          if plain_keys[j].to_s == k
            unambiguous = false
            break
          end
          j += 1
        end
        break unless unambiguous
        seen_idx += 1
      end
      projections = []
      raw_projections.each_with_index do |col_sql, index|
        projections << (unambiguous ? col_sql : "#{col_sql} AS v#{index}")
      end
      rows = ActiveRecord.adapter.select_rows(pluck_projection_sql(projections))
      if columns.length == 1
        col0 = columns[0]
        cast0 = schema_group_column(col0.to_s)
        first_key = unambiguous ? plain_keys[0].to_s : "v0"
        return rows.map { |row| cast_schema_value(@model.decode_plucked(cast0.nil? ? col0 : cast0, row[first_key]), cast0) }
      end
      casts = columns.map { |col| schema_group_column(col.to_s) }
      rows.map do |row|
        values = []
        columns.each_with_index do |col, index|
          row_key = unambiguous ? plain_keys[index].to_s : "v#{index}"
          cast = casts[index]
          values << cast_schema_value(@model.decode_plucked(cast.nil? ? col : cast, row[row_key]), cast)
        end
        values
      end
    end

    # A projection that goes into the SQL as written: an `Arel.sql` fragment, or a String of the forms Rails takes past
    # `disallow_raw_sql!`. A lone name is neither, so that it is qualified and quoted; anything else is refused there.
    def written_projection?(col)
      return true if col.is_a?(Arel::Nodes::SqlLiteral)
      return false unless col.is_a?(String)
      text = col.to_s
      return false if text.match?(/\A[A-Za-z_][A-Za-z0-9_]*(\.[A-Za-z_][A-Za-z0-9_]*)?\z/)
      written_columns?(text)
    end

    # Rails' `column_name_matcher`, but for `column_reference?`'s functions: names, qualified or quoted, and functions of one,
    # each with an alias or not, between commas. Not that regexp: it calls its own groups, which not every target's engine has.
    def written_columns?(text)
      # `strip` drops a NUL at an end, and SQLite reads the statement up to one.
      return false if text.include?("\0")
      items = text.split(",", -1)
      return false if items.empty?
      items.all? { |item| written_column?(item.strip) }
    end

    def written_column?(item)
      words = item.split(/\s+/)
      return false if words.empty? || words.length > 3
      return false if words.length == 3 && words[1].to_s.upcase != "AS"
      return false if words.length > 1 && !words[words.length - 1].to_s.match?(/\A([A-Za-z0-9_]+|"[A-Za-z0-9_]+")\z/)
      column_reference?(words[0].to_s)
    end

    # `name`, `table.name`, either part quoted, or a function of one. Not a function of nothing or of a number, which Rails takes:
    # `order(params[:sort])` with `pg_sleep(9)` would hold the connection.
    def column_reference?(text)
      return true if text == "RANDOM()" || text == "random()"
      rest = text
      while rest.end_with?(")")
        open = rest.index("(")
        return false if open.nil? || !rest[0, open].to_s.match?(/\A[A-Za-z0-9_]+\z/)
        rest = rest[open + 1, rest.length - open - 2].to_s
      end
      return false if rest != text && !rest.match?(/\A"?[A-Za-z_]/)
      rest.match?(/\A([A-Za-z0-9_]+\.|"[A-Za-z0-9_]+"\.)?([A-Za-z0-9_]+|"[A-Za-z0-9_]+")\z/)
    end

    def pluck_projection_sql(projections)
      projected_sql(projections.join(", "), @distinct, @orders)
    end

    # One `pluck` column as SQL.
    def pluck_column_sql(col)
      name = sql_ident(col)
      # Same rule as `schema::pluck_argument`. A real `id` column is
      # what `pluck(:id)` selects. `:id` aliases the primary key only
      # when that column is absent, which is also why a bare `pluck`
      # must not rename `id` and project the key twice.
      if name == "id" && !@model.schema_columns.include?(:id)
        name = @model.primary_key.to_s
      end
      # `sql_ident` accepts a reserved word. Quote after substitution,
      # each part of a qualified name on its own.
      if name.include?(".")
        table, column = name.split(".", 2)
        "#{ActiveRecord.adapter.quote_column_name(table)}.#{ActiveRecord.adapter.quote_column_name(column)}"
      else
        # Bare where the FROM source is not this table, as in `aggregate_column`.
        quoted = ActiveRecord.adapter.quote_column_name(name)
        from_names_table? ? "#{quoted_table}.#{quoted}" : quoted
      end
    end

    # `pluck` with an `Arel.sql` fragment among its columns. Rows are Hashes
    # keyed by column name, so result columns sharing a name arrive as one
    # value: Rails answers both (`a.id, b.id`), and this raises rather than
    # return a row with a column missing.
    #
    # Each value decodes as `pluck` decodes it, in result order: a plain
    # column through the alias it was given, anything else by its result
    # column name, as Rails casts a fragment's columns.
    def pluck_sql(cols)
      projections = []
      plain = {}
      expected = 0
      cols.each_with_index do |col, index|
        if written_projection?(col)
          sql = col.to_s
          projections << sql
          expected += sql_projection_width(sql)
        else
          projections << "#{pluck_column_sql(col)} AS v#{index}"
          plain["v#{index}"] = col.to_s
          expected += 1
        end
      end
      rows = ActiveRecord.adapter.select_rows(pluck_projection_sql(projections))
      rows.map do |row|
        values = []
        row.each do |name, value|
          column = plain.key?(name) ? plain[name] : name
          values << cast_schema_value(@model.decode_plucked(column, value), schema_group_column(column))
        end
        if values.length < expected
          raise ArgumentError, "pluck expected #{expected} columns but the row has #{values.length}: result columns share a name, give them distinct names with AS"
        end
        values.length == 1 ? values[0] : values
      end
    end

    # How many result columns a projection list names, one top-level item
    # at a time. A comma inside parentheses, brackets or a quoted string
    # separates nothing here.
    def sql_projection_width(sql)
      width = 0
      depth = 0
      quote = ""
      start = 0
      i = 0
      while i < sql.length
        ch = sql[i]
        if quote != ""
          quote = "" if ch == quote
        elsif ch == "'" || ch == "\"" || ch == "`"
          quote = ch
        elsif ch == "(" || ch == "["
          depth += 1
        elsif ch == ")" || ch == "]"
          depth -= 1
        elsif ch == "," && depth == 0
          width += sql_item_width(sql[start, i - start].to_s.strip)
          start = i + 1
        end
        i += 1
      end
      width + sql_item_width(sql[start, sql.length - start].to_s.strip)
    end

    # One projection item's columns. A `*` is this model's columns only
    # when this table is all it can expand: over a join, or for another
    # table, its width is not known here, so a collapsed duplicate behind
    # it could not be seen and the projection is refused.
    def sql_item_width(item)
      return 1 unless item == "*" || item.end_with?(".*")
      if item == "*"
        if @joins.length > 0
          raise ArgumentError, "pluck cannot count the columns of * over a join, so a column sharing a name could not be seen; list the columns"
        end
        return @model.schema_columns.length
      end
      table = sql_unquoted(item[0, item.length - 2].to_s)
      return @model.schema_columns.length if table == sql_unquoted(@table)
      raise ArgumentError, "pluck cannot count the columns of #{item}, so a column sharing a name could not be seen; list the columns"
    end

    # An identifier without its surrounding `"` or backtick quotes.
    def sql_unquoted(name)
      return name if name.length < 2
      first = name[0]
      return name unless first == "\"" || first == "`"
      name[1, name.length - 2].to_s
    end

    # `pick(*cols)` — Rails' `limit(1).pluck(*cols).first`: a value or
    # row from the first result, or nil when the relation matches nothing.
    # Lobsters reads every Keystore counter through it.
    def pick(*cols)
      prior = @limit
      begin
        @limit = 1
        rows = pluck(*cols)
      ensure
        @limit = prior
      end
      rows.length == 0 ? nil : rows[0]
    end

    # `ids` — primary keys, cast through the model's key type. Reads
    # `@model.primary_key` (not a hard-coded `id` column) and casts the
    # way `find` does, so uuid / string keys survive (#310).
    def ids
      key_values
    end

    def key_values
      return [] if @null
      load_waiting unless @inverse_owner.nil?
      cached = @records
      unless cached.nil?
        # `preloaded` may seed integer primary keys, not only records.
        return cached.map { |row| row.is_a?(Base) ? row._primary_key_value : row }
      end
      prior = @select_sql
      key = ActiveRecord.adapter.quote_column_name(@model.primary_key)
      @select_sql = from_names_table? ? "#{@table}.#{key} AS v" : "#{key} AS v"
      rows = ActiveRecord.adapter.select_rows(bound_sql)
      @select_sql = prior
      rows.map { |row| @model._cast_primary_key(row["v"]) }
    end

    # `find(id)` — the row with that primary key, RAISING
    # `RecordNotFound` when there is none. That raise is Rails' whole
    # distinction between `find` and the `find_by` below it, and it is
    # what turns a missing record into a 404 instead of a nil that
    # NoMethodErrors somewhere later. This answered nil until now, and
    # campfire's autocomplete is where that showed: `Current.user.rooms
    # .find(params[:room_id]).users` on a room the user is not a member
    # of read "undefined method 'users' for nil" — the test asserting
    # `assert_raises ActiveRecord::RecordNotFound` on exactly that
    # request.
    #
    # The id predicate is POPPED afterwards: like `pluck`, this is a
    # terminal, and a `WHERE id = 3` left on the relation would silently
    # narrow every later use of it to that one row. Popped BEFORE the
    # raise for the same reason — an exception a caller rescues must not
    # leave the relation altered.
    #
    # The messages are Rails 8.1's (`raise_record_not_found_exception!`)
    # minus the ` [WHERE ...]` suffix Rails appends for a scoped
    # relation: Rails renders it from Arel with `?` binds, while the
    # wheres here are SQL text with the values already filled in, so
    # the suffix could not match. An unscoped relation's message is
    # exactly Rails'.
    #
    # With a block it is Enumerable's `find`, over the loaded records; a
    # fallback given beside it is not called.
    def find(id = nil)
      return loaded_records.detect { |x| yield x } if block_given?
      return friendly_find(id) if @friendly
      find_primary_key(id)
    end

    # `Model.friendly` / `relation.friendly` (friendly_id's `all.extending(
    # FriendlyId::FinderMethods)`): from here on `find` is friendly_id's
    # finder. The flag rides the relation through its chain, as the
    # extension does in Rails (`Article.friendly.includes(:x).find(s)`,
    # `Article.with_discarded.friendly.find(s)`). Only a model that
    # declared `friendly_id` (lower::friendly_id) has the class-side
    # configuration `friendly_find` reads; any other raises there.
    def friendly
      rel = spawn
      rel.friendly!
    end

    def friendly!
      @friendly = true
      self
    end

    # friendly_id 5.x `FinderMethods#find` for one id, in the gem's order:
    #
    #   1. anything but a String (Integer, nil, Array, ...) is
    #      `unfriendly_id?`, so the plain find: `find(nil)` is "without an
    #      ID", `find(3)` is the primary key. A String is never unfriendly
    #      ("123" answers nil, not true, to `friendly_id?`; neither
    #      short-circuits).
    #   2. `find_by(slug_column => id)`; with `:history`, then the newest
    #      `friendly_id_slugs` row for (sluggable_type, slug), joined to
    #      this relation, so its other conditions still apply.
    #   3. no match, and the String could be a primary key
    #      (`potential_primary_key?`): the plain find, which raises
    #      Rails' own not-found for a missing row. A "123" slug beats the
    #      row with id 123, as in the gem.
    #   4. otherwise RecordNotFound with the gem's message.
    #
    # Not modeled: `find(id, allow_nil: true)` and `find(a, b)` (the
    # gem's `args.count != 1` pass-through).
    def friendly_find(id = "")
      return find_primary_key(id) unless id.is_a?(String)
      record = friendly_first(id)
      return record unless record.nil?
      return find_primary_key(id) if FriendlyIdFinder.potential_primary_key?(id, @model._string_primary_key)
      column = @model._friendly_slug_column
      raise RecordNotFound.new("can't find record with friendly id: #{id.inspect}", @model.name, column, id)
    end

    # `first_by_friendly_id`: the slug column, then (history) the slug
    # table. `find_by` pops its predicate, so the relation is unchanged.
    #
    # `.to_s` before `.to_sym`: on a model without friendly_id the base
    # `_friendly_slug_column` only raises, and Spinel reads a raise-only
    # class method called through a class value as nil. That model never
    # reaches here (it has no `friendly`), but the program must still
    # compile.
    def friendly_first(id = "")
      record = find_by({ @model._friendly_slug_column.to_s.to_sym => id })
      return record unless record.nil?
      return nil unless @model._friendly_history
      friendly_history_first(id)
    end

    # history.rb `slug_table_record`: this relation joined to
    # `friendly_id_slugs`, restricted to (this model's type, the slug),
    # newest slug row first, projecting the model's columns. The join,
    # predicate and ordering are popped again; the projection and limit
    # restored: a terminal must not alter the relation it was asked on.
    def friendly_history_first(id = "")
      own_lists
      prior_select = @select_sql
      prior_limit = @limit
      @select_sql = nil
      @limit = 1
      own_joins
      @joins << "INNER JOIN friendly_id_slugs ON friendly_id_slugs.sluggable_id = #{@table}.#{@model.primary_key}"
      push_where("friendly_id_slugs.sluggable_type = #{ActiveRecord.adapter.escape_value(@model.name)} AND friendly_id_slugs.slug = #{ActiveRecord.adapter.escape_value(id)}")
      own_orders
      @orders << "friendly_id_slugs.id DESC"
      begin
        rows = load_records
      ensure
        own_orders
        @orders.pop
        pop_where
        own_joins
        @joins.pop
        @select_sql = prior_select
        @limit = prior_limit
      end
      rows.length == 0 ? nil : rows[0]
    end

    def find_primary_key(id)
      find_single_key(id)
    end

    def find_single_key(id)
      # Rails compacts the ids first, so `find(nil)` has none: the
      # "without an ID" form, with no id, as `Base.find(nil)` raises.
      raise RecordNotFound.new("Couldn't find #{@model.name} without an ID", @model.name, @model.primary_key) if id.nil?
      return find_ids(id) if id.is_a?(Array)
      key = @model._cast_primary_key(id)
      # A PostgreSQL uuid key casts as `find_by` and `exists?` cast it
      # (Rails' OID::Uuid, ActiveRecord::UuidCast): canonical, or "" for
      # a value that is no uuid, which finds no row without a query.
      uuid_key = uuid_query_column?(@model.primary_key.to_s)
      key = ActiveRecord::UuidCast.cast_text(id) if uuid_key
      record = nil
      unless uuid_key && key == ""
        prior_limit = @limit
        own_lists
        push_where("#{@table}.#{@model.primary_key} = #{bind_literal(key)}")
        begin
          @limit = 1
          rows = load_records
          record = rows.length == 0 ? nil : rows[0]
        ensure
          @limit = prior_limit
          pop_where
        end
      end
      if record.nil?
        raise RecordNotFound.new("Couldn't find #{@model.name} with '#{@model.primary_key}'=#{id.inspect}", @model.name, @model.primary_key, id)
      end
      record
    end

    # `find(ids)` where the program goes on to read a list.
    def find_list(ids)
      found = find_primary_key(ids)
      # As the record itself answers what is asked of the list next.
      raise NoMethodError, "undefined method 'each' for an instance of #{@model.name}" unless found.is_a?(Array)
      found
    end

    # Array form: deduplicate BEFORE the column cast, as Rails does.
    # Unordered relations follow the requested IDs (after slicing by
    # offset/limit); explicitly ordered relations follow their SQL order.
    # Read directly rather than through to_a: its loaded cache belongs to
    # the original relation and must neither mask nor remember this filter.
    def find_ids(ids)
      ids = ids.uniq
      return [] if ids.empty?
      return [find_single_key(ids[0])] if ids.length == 1 && !@model.composite_primary_key?
      prior_limit = @limit
      prior_offset = @offset
      prior_select = @select_sql
      expected = ids.length
      if @orders.empty?
        ids = ids[prior_offset || 0, prior_limit || ids.length] || []
        expected = ids.length
      else
        expected = prior_limit if !prior_limit.nil? && expected > prior_limit
        expected = ids.length - prior_offset if !prior_offset.nil? && ids.length - prior_offset < expected
      end
      keys = ids.map { |id| @model._cast_primary_key(id) }
      own_lists
      push_where(keys.empty? ? "1=0" : key_list_condition(keys))
      begin
        if @orders.empty?
          @limit = nil
          @offset = nil
        end
        @select_sql = "#{prior_select}, #{key_sql}" unless prior_select.nil?
        rows = load_records
      ensure
        @limit = prior_limit
        @offset = prior_offset
        @select_sql = prior_select
        pop_where
      end
      if rows.length != expected
        listed = listed_keys(ids)
        raise RecordNotFound.new("Couldn't find all #{Inflector.pluralize_word(@model.name, 2)} with '#{@model.primary_key}': (#{listed}) (found #{rows.length} results, but was looking for #{expected}).", @model.name, @model.primary_key, ids)
      end
      if @orders.empty?
        keys.map { |key| rows.find { |row| row._primary_key_value == key } }
      else
        rows
      end
    end

    # A TERMINAL, so its predicate is POPPED — the same rule `find`
    # above spells out, and omitting it here cost campfire its entire
    # room page. `find_messages` asks `messages.find_by(id:
    # params[:message_id])` to decide between two pagings and then
    # pages THE SAME relation; on a plain `/rooms/1` the id is nil, so
    # the probe left `WHERE id IS NULL` behind and `last_page` answered
    # zero rows against a room holding a hundred. The page still came
    # back 200, complete and well-formed, with an empty message list —
    # which is exactly the failure the app's own tests cannot see.
    #
    # Borrow a predicate for a terminal (`find_by` / `find_sole_by`):
    # push via `add_condition`, run the body, then restore `@wheres`,
    # `@null`, and `@records` so empty IN cannot stick NullRelation and
    # a loaded relation keeps its memo whether the body returns or raises.
    # An owner's list is a part of it meanwhile: a record waiting on it is
    # no row that matches.
    def with_borrowed_condition(conditions)
      prior_null = @null
      prior_records = @records
      prior_list = @whole_list
      @whole_list = nil
      pushed = false
      begin
        # (inside the ensure: a refused predicate raises after add_condition has cleared @records)
        pushed = add_condition(conditions, [], false)
        yield
      ensure
        pop_where if pushed
        @null = prior_null
        @records = prior_records
        @whole_list = prior_list
      end
    end

    # `add_condition` answers whether it pushed — a nil or empty
    # condition pushes nothing — so the pop is guarded by that rather
    # than issued unconditionally.
    def find_by(conditions)
      with_borrowed_condition(conditions) { take }
    end

    # `find_by!` — `find_by` that raises `RecordNotFound` on no match.
    def find_by!(conditions)
      record = find_by(conditions)
      raise RecordNotFound.new("Couldn't find #{@model.name}", @model.name, @model.primary_key) if record.nil?
      record
    end

    # `sole` (Rails 7.0) — the relation's one record: `RecordNotFound`
    # when it matches none, `SoleRecordExceeded` when it matches more.
    # Rails reads `first(2)` and checks the size, so one query of at
    # most two rows tells the three cases apart.
    #
    # A LOADED relation decides from the memoized `@records` instead of
    # re-querying — Rails' own `first(2)` reads the loaded Array once
    # `loaded?` — so a caller that already has the page in memory (an
    # eager-loaded association, a prior `each`) costs no second trip to
    # the database.
    #
    # Unloaded, `first_n` cannot serve the probe: it always asks for
    # its own `n`, which would override a SMALLER existing `@limit`
    # (`limit(1).sole` must probe 1 row, not 2, so two matching rows
    # settle as the first one rather than `SoleRecordExceeded`; a
    # `limit(0)` relation must probe 0 and always read as
    # `RecordNotFound`), and it unconditionally clears `@records`
    # afterward, which would discard a cache this branch never had to
    # begin with. So the probe borrows and restores `@limit` itself,
    # capped at the relation's own limit (nil meaning the usual 2,
    # clamped at 0 or above), and restores `@records` to nil — what it
    # was, since this branch only runs when the relation is unloaded —
    # rather than to whatever the probe's own LIMIT happened to cache.
    def sole
      load_waiting unless @inverse_owner.nil?
      loaded = @records
      unless loaded.nil?
        rows = loaded_sole_rows(loaded)
        raise RecordNotFound.new("Couldn't find #{@model.name}", @model.name, @model.primary_key) if rows.length == 0
        raise SoleRecordExceeded, "Wanted only one #{@model.name}" if rows.length > 1
        return rows[0]
      end
      prior_limit = @limit
      begin
        @limit = sole_probe_limit(prior_limit)
        rows = to_a
      ensure
        @limit = prior_limit
      end
      unload_records
      raise RecordNotFound.new("Couldn't find #{@model.name}", @model.name, @model.primary_key) if rows.length == 0
      raise SoleRecordExceeded, "Wanted only one #{@model.name}" if rows.length > 1
      rows[0]
    end

    # `find_sole_by(conditions)` — Rails' `where(conditions).sole`.
    # Shares `with_borrowed_condition` with `find_by` so empty IN cannot
    # sticky-null the receiver after the sole probe (which may raise).
    def find_sole_by(conditions)
      with_borrowed_condition(conditions) { sole }
    end

    # NO `new` HERE, AND NOT BY OVERSIGHT. Rails builds records through
    # a relation (`User.active_bots.new`), but under spinel this class's
    # constructor is already `sp_Relation_new`, so an instance method of
    # that name emits a second definition of the same C symbol and the
    # program does not compile (`conflicting types for
    # 'sp_Relation_new'`). One landed briefly and turned every spinel
    # job red. Both forms are served by a call-site rewrite in
    # lower::scope_chain instead — the association one inside a threaded
    # class-method body, the scope one on the relation receiver itself
    # (`User.active_bots.new` -> `User.new(User.active_bots
    # .scope_attributes)`). Ledgered in docs/pipeline/runtime.md.

    # `first_or_initialize` — the first matching row, or a new unsaved
    # record carrying the relation's equality conditions, as Rails builds
    # it (`Domain.where(domain: name).first_or_initialize` is a Domain
    # named `name`; lobsters saves it with the story that names it).
    def first_or_initialize(attributes = {}, &block)
      record = first
      return record if !record.nil?
      made = new_in_scope(attributes)
      yield made if block_given?
      start_in_list(made)
    end

    # Rails' `first_or_create(attributes)`: `first || create(attributes, &block)`.
    def first_or_create(attributes = {}, &block)
      record = first
      return record if !record.nil?
      refuse_unsaved_owner
      created = new_in_scope(attributes)
      yield created if block_given?
      save_in_list(created, false)
      created
    end

    def first_or_create!(attributes = {}, &block)
      record = first
      return record if !record.nil?
      refuse_unsaved_owner
      created = new_in_scope(attributes)
      yield created if block_given?
      save_in_list(created, true)
      created
    end

    # A new record of the relation's: a given value wins over its scope's. A list's is its owner's, whatever it is given, and no list
    # holds it yet. In an owner's list no computed default waits, as Rails' `build_record` reads what the record changes.
    def new_in_scope(attributes)
      owner = list_owner
      given = scope_attributes.merge(attributes)
      return @model.new(given) if owner.nil?
      made = @model.new(with_owner_key(with_owner_key(given, @owner_key), @owner_type))
      keep_owner(made, @owner_key)
      keep_owner(made, @owner_type)
      name = list_name
      owner._own_in_list(name, made) unless name.nil?
      made._take_late_defaults
      made
    end

    # `given` with the owner's `key` last, over what the caller gave: the record's `after_initialize` reads it, as in Rails.
    def with_owner_key(given, key)
      return given if key.nil? || !scope_attributes.key?(key)
      given.reject { |name, _| name.to_s == key.to_s }.merge({ key => scope_attributes.fetch(key, nil) })
    end

    # The list's owner stands over whatever was given, as Rails assigns it once more (`Association#initialize_attributes`).
    def keep_owner(made, key)
      return nil if key.nil?
      value = scope_attributes.fetch(key, nil)
      made[key] = value unless value.nil? || made[key] == value
      nil
    end

    # Rails' `find_or_create_by` — the first row matching `conditions`,
    # or a saved new record carrying them. campfire's `Search.record` is
    # `find_or_create_by(query: query).touch`, reached through
    # `user.searches`, and the SCOPE is the point: the created row must
    # belong to that user, which is what `scope_attributes` carries.
    #
    # The caller's own conditions go on the OUTSIDE of the merge, which
    # is Rails' order — an explicit value wins over the scope's. Same
    # rule `scope_chain::merge_scope_attributes` applies at lower time
    # for the plain constructors; here the merge is the runtime's,
    # because the query half needs the same conditions anyway.
    #
    # Reading `scope_attributes` AFTER the find is safe: `find_by`
    # appends to `@wheres`, and only `where_scope` ever writes the
    # create-seed slot.
    def find_or_create_by(conditions, lookup_keys = {}, &block)
      record = find_by(lookup_conditions(conditions, lookup_keys))
      return record if !record.nil?
      refuse_unsaved_owner
      created = new_in_scope(conditions)
      # Rails' `create(attributes, &block)`: the new record handed to the block before it is saved.
      yield created if block_given?
      save_in_list(created, false)
      created
    end

    def create(conditions = {})
      refuse_unsaved_owner
      created = new_in_scope(conditions)
      save_in_list(created, false)
      created
    end

    def create!(conditions = {})
      refuse_unsaved_owner
      created = new_in_scope(conditions)
      save_in_list(created, true)
      created
    end

    # Rails' `find_or_create_by!`: `find_by(attributes) ||
    # create!(attributes)`. A block is the lowering's statement form
    # (`lower::first_or_create`); the runtime method takes none.
    def find_or_create_by!(conditions, lookup_keys = {}, &block)
      record = find_by(lookup_conditions(conditions, lookup_keys))
      return record if !record.nil?
      refuse_unsaved_owner
      created = new_in_scope(conditions)
      # Rails' `create(attributes, &block)`: the new record handed to the block before it is saved.
      yield created if block_given?
      save_in_list(created, true)
      created
    end

    # Rails' `find_or_initialize_by`: `find_by(attributes) ||
    # new(attributes)`, the new record unsaved and carrying the
    # relation's scope attributes and the given ones.
    def find_or_initialize_by(conditions, lookup_keys = {}, &block)
      record = find_by(lookup_conditions(conditions, lookup_keys))
      return record if !record.nil?
      built = new_in_scope(conditions)
      yield built if block_given?
      start_in_list(built)
    end

    # `lookup_keys`: the column of each association key (`owner: :owner_id`). The record is built of the conditions as
    # written, whose association writer keeps the record given.
    def lookup_conditions(conditions, lookup_keys)
      return conditions if lookup_keys.empty?
      renamed = {}
      conditions.each { |key, value| renamed[lookup_keys.fetch(key, key)] = value }
      renamed
    end

    def build(conditions)
      built = new_in_scope(conditions)
      # As in a list: an association's `build` comes here too.
      built._take_late_defaults
      start_in_list(built)
    end

    # ---- SQL composition --------------------------------------------

    # Rails' `to_sql`: the SELECT with every value written in, which is
    # what a caller printing or splicing the SQL expects. Terminals here
    # read `bound_sql` instead, whose hash-condition values are still
    # marked for binding (see `bind_literal`).
    def to_sql
      Relation.inline_sql(bound_sql)
    end

    def bound_sql
      select_sql_with("#{quoted_table}.*")
    end

    # This relation rendered as a CONDITION value — `where(id: other)`
    # and `excluding(other)` both put one relation inside another, and a
    # subquery must project exactly ONE column. Rails projects the
    # primary key when no explicit `select` was given; `to_sql`'s
    # `<table>.*` is right at top level and wrong here, and sqlite says
    # so out loud: "sub-select returns 5 columns - expected 1".
    def to_subquery_sql
      select_sql_with("#{quoted_table}.#{ActiveRecord.adapter.quote_column_name(@model.primary_key)}")
    end

    # Shared body. `default_cols` is the projection when the caller
    # never said `select(...)`; an explicit one always wins.
    def select_sql_with(default_cols)
      cols = @select_sql.nil? ? default_cols : @select_sql
      projected_sql(cols, @distinct, @orders)
    end

    # A terminal can replace the projection or ordering for one read. Keep
    # these inputs local even while building SQL and calling the adapter.
    def projected_sql(cols, unique, orders)
      distinct = unique ? "DISTINCT " : ""
      hints = @optimizer_hints.empty? ? "" : "/*+ #{@optimizer_hints} */ "
      sql = "#{cte_prefix}SELECT #{hints}#{distinct}#{cols} FROM #{from_source}"
      sql = append_group_having(append_join_where(sql))
      sql = append_ordered_window(sql, orders)
      sql = "#{sql} #{@lock_clause}" unless @lock_clause == ""
      @annotations.each { |comment| sql = "#{sql} /* #{sql_comment(comment)} */" }
      sql
    end

    # ORDER BY + LIMIT + OFFSET — shared by reads and the key subquery
    # a windowed bulk write takes (`scoped_write_where`).
    def append_window(sql)
      append_ordered_window(sql, @orders)
    end

    def append_ordered_window(sql, orders)
      sql = "#{sql} ORDER BY #{orders.join(", ")}" if orders.length > 0
      if !@limit.nil?
        sql = "#{sql} LIMIT #{@limit}"
      elsif !@offset.nil?
        # SQLite needs LIMIT even for offset-only pagination, and
        # PostgreSQL refuses SQLite's `LIMIT -1`: the largest bigint is
        # no limit to both.
        sql = "#{sql} LIMIT 9223372036854775807"
      end
      sql = "#{sql} OFFSET #{@offset}" unless @offset.nil?
      sql
    end

    # Rails' `sanitize_as_sql_comment` (abstract/quoting.rb): the
    # comment's own surrounding `/*`, `/*+` and `*/` are dropped and any
    # inside it broken up, so it cannot end the comment early.
    def sql_comment(comment)
      text = comment.sub(/\A\s*\/\*\+?\s?/, "").sub(/\s?\*\/\s*\Z/, "")
      text.gsub("*/", "* /").gsub("/*", "/ *")
    end

    # JOIN + WHERE only — shared by count_sql / exists_sql so DISTINCT
    # and GROUP arms do not re-paste the ladder.
    def append_join_where(sql)
      joins = rendered_joins
      sql = "#{sql} #{joins.join(" ")}" if joins.length > 0
      sql = "#{sql} WHERE #{@wheres.join(" AND ")}" if @wheres.length > 0
      sql
    end

    def append_group_having(sql)
      sql = "#{sql} GROUP BY #{@groups.join(", ")}" if @groups.length > 0
      sql = "#{sql} HAVING #{@havings.join(" AND ")}" if @havings.length > 0
      sql
    end

    def count_sql
      Relation.inline_sql(bound_count_sql)
    end

    def bound_count_sql
      # DISTINCT / GROUP BY must count the result-set shape, not the
      # underlying rows (#343). Scalar `count` on a grouped relation
      # counts groups; the Hash form is `group_count`. LIMIT/OFFSET
      # stay off this SQL: `count` takes `windowed_count` for a window,
      # and `total_count` wants the unwindowed total.
      if !@groups.empty?
        # Keep an explicit projection so HAVING can name selected
        # aliases (`select("COUNT(*) AS n").having("n > 1")`).
        cols = @select_sql.nil? ? "1 AS one" : @select_sql
        # Not of the constant: it makes one row of every group.
        dist = @distinct && !@select_sql.nil? ? "DISTINCT " : ""
        inner = append_group_having(
          append_join_where("#{cte_prefix}SELECT #{dist}#{cols} FROM #{from_source}")
        )
        return "SELECT COUNT(*) AS n FROM (#{inner}) AS __rh_count"
      end
      if @distinct
        inner = append_join_where(
          "#{cte_prefix}SELECT DISTINCT #{distinct_count_columns} FROM #{from_source}"
        )
        return "SELECT COUNT(*) AS n FROM (#{inner}) AS __rh_count"
      end
      append_group_having(append_join_where("#{cte_prefix}SELECT COUNT(*) AS n FROM #{from_source}"))
    end

    # Projection COUNT(DISTINCT …) / `SELECT DISTINCT` use for a
    # distinct relation: an explicit `select` list when present, else
    # the primary key, qualified against the active FROM source.
    def distinct_count_columns
      if !@select_sql.nil?
        @select_sql
      elsif @from.nil?
        "#{@table}.#{@model.primary_key}"
      elsif @joins.length > 0
        # Bare pk is ambiguous once another joined table also has
        # that column (`from("parents").joins(...).distinct.count`).
        # Not the whole source when it is more than a name (`comments AS comments`): Rails qualifies by the table.
        src = from_source.to_s
        qualifier = src.include?(" ") || src.include?("(") ? @table : src
        "#{qualifier}.#{@model.primary_key}"
      else
        @model.primary_key.to_s
      end
    end

    # `SELECT 1 AS one … LIMIT n` for existence probes. Drops ORDER BY
    # and never hydrates. Keeps joins / WHERE / GROUP / HAVING / OFFSET.
    def exists_sql(n)
      Relation.inline_sql(bound_exists_sql(n))
    end

    def bound_exists_sql(n)
      # DISTINCT 1 collapses every row into one — `distinct.many?` would
      # always be false. Project the primary key so each distinct row
      # still occupies a probe slot under LIMIT n.
      cols = if @distinct
        "DISTINCT #{key_sql} AS one"
      else
        "1 AS one"
      end
      sql = append_group_having(
        append_join_where("#{cte_prefix}SELECT #{cols} FROM #{from_source}")
      )
      # Respect an existing relation LIMIT: many?/one? on limit(1) must
      # not look past the window.
      lim = capped_limit(@limit, n)
      sql = "#{sql} LIMIT #{lim}"
      sql = "#{sql} OFFSET #{@offset}" unless @offset.nil?
      sql
    end

    # ---- helpers ----------------------------------------------------

    # `WITH RECURSIVE a AS (…), b AS (…) ` or nothing.
    def cte_prefix
      return "" if @ctes.empty?
      "WITH RECURSIVE #{@ctes.join(", ")} "
    end

    # The FROM source: `from(...)`'s, else this model's table.
    def from_source
      src = @from
      src.nil? ? quoted_table : src
    end

    # This model's table, quoted as Rails writes it in FROM and in the
    # qualified columns of a hash condition (`"bids"."auction_id"`).
    # `@table` is the model's `_table_sql`, already quoted when its name
    # needs it (`"order"`).
    def quoted_table
      @table.start_with?("\"") ? @table : ActiveRecord.adapter.quote_column_name(@table)
    end

    # A calculation's column, as Rails' `aggregate_column` writes it: on
    # this model's table when the FROM source is (or names) that table,
    # else bare, so a subquery source (`from("(SELECT …) AS hi")`)
    # aggregates its own column.
    def aggregate_column(column)
      quoted = ActiveRecord.adapter.quote_column_name(column)
      from_names_table? ? "#{quoted_table}.#{quoted}" : quoted
    end

    # Rails' `table_name_matches?(from)`: the source, or the name a relation
    # given as the source goes by, names this table, as
    # `widgets` or `"widgets"` at the start or after whitespace that does
    # not follow `FROM` (so a subquery's own `FROM widgets` doesn't
    # count), and not as a `widgets.` qualifier. Case-insensitive, like
    # Rails' regexp, written out with `index` rather than a lookbehind.
    def from_names_table?
      return true if @from.nil?
      src = (@from_name || @from).to_s.downcase
      table = @model.table_name.to_s.downcase
      [table, "\"#{table}\""].each do |name|
        at = src.index(name)
        until at.nil?
          after = at + name.length
          bounded_left = name.start_with?("\"") || at == 0 || !word_char?(src[at - 1])
          bounded_right = name.start_with?("\"") || after >= src.length || !word_char?(src[after])
          not_qualifier = after >= src.length || src[after] != "."
          if bounded_left && bounded_right && not_qualifier
            return true if at == 0
            if src[at - 1].match?(/\s/)
              before = src[0, at - 1]
              return true unless before.end_with?("from")
            end
          end
          at = src.index(name, at + 1)
        end
      end
      false
    end

    # Whether a raw `@from` clause itself introduces a top-level JOIN outside
    # any parenthesized subquery (e.g. `"(SELECT ...) AS recent INNER JOIN labels ..."`),
    # where `SELECT *` would mix columns from joined tables.
    def from_contains_join?
      raw = @from
      return false if raw.nil?
      src = raw.downcase
      depth = 0
      in_single = false
      in_double = false
      i = 0
      len = src.length
      while i < len
        ch = src[i].to_s
        if in_single
          in_single = false if ch == "'"
        elsif in_double
          in_double = false if ch == "\""
        elsif ch == "'"
          in_single = true
        elsif ch == "\""
          in_double = true
        elsif ch == "("
          depth += 1
        elsif ch == ")"
          depth -= 1 if depth > 0
        elsif depth == 0 && ch == "j" && src[i, 4] == "join"
          left_ok = i == 0 || !word_char?(src[i - 1].to_s)
          right_ok = i + 4 >= len || !word_char?(src[i + 4].to_s)
          return true if left_ok && right_ok
        end
        i += 1
      end
      false
    end

    def word_char?(char)
      char.match?(/\A[a-z0-9_]\z/)
    end

    # A hash of conditions ANDed: `{is_deleted: false, user_id: 3}` ->
    # `is_deleted = 0 AND user_id = 3`. Array value -> `IN`, nil ->
    # `IS NULL`, nested Hash -> qualified `table.col = ...`.
    # The name `unscope(where:)` matches a hash condition on: the bare
    # column, whatever table it was written against (`"comments.col"`,
    # `comments: { col: }`). Rails matches by attribute name on any table,
    # so a joined table's predicate on the same column goes too.
    def hash_column_name(col)
      return col unless col.include?(".")
      col.split(".").last.to_s
    end

    def hash_conditions(hash)
      @hash_columns = []
      parts = []
      hash.each do |key, val|
        column = condition_column(key)
        if val.is_a?(Hash) && !own_column?(column)
          parts << table_conditions(column, val, @hash_columns)
        else
          parts << column_predicate(column, val)
          @hash_columns << hash_column_name(column)
          if val.is_a?(PolymorphicCondition)
            types = (val.value.is_a?(Relation) ? [val.value] : val.records).map { |one| polymorphic_type_of(one) }.uniq
            @hash_columns << val.type_column unless types.all? { |type| type == "" }
            # "" marks one predicate over the columns before it.
            @hash_columns << "" if types.length > 1
          end
        end
      end
      parts.join(" AND ")
    end

    # Conditions on a table the model's conditions name, as Rails' `expand_from_hash` reads them: none are `1=0`, and a
    # Hash under a name that is no column of the table is conditions on one more table (`story: { users: { … } }` after
    # `joins(story: :user)`). `columns` takes the names.
    def table_conditions(table, conditions, columns)
      return "1=0" if conditions.empty?
      # `"lamps.options" => { … }` names a table too, one no query has.
      raise StatementInvalid, "no such table: #{table}" if sql_ident(table).include?(".")
      parts = []
      conditions.each do |col, val|
        name = col.to_s
        named = val.is_a?(Hash) ? table_relation(table) : nil
        if !named.nil? && !named.own_column?(name)
          parts << named.table_conditions(name, val, columns)
        else
          qualified = "#{table}.#{name}"
          parts << column_predicate(qualified, val)
          columns << hash_column_name(qualified)
        end
      end
      parts.join(" AND ")
    end

    # A relation of the model whose table a condition names, or nil for one no association or the model itself has.
    def table_relation(table)
      other = @model._condition_model(table)
      return Relation.new(other, false) unless other.nil?
      table == @table ? self : nil
    end

    # Unqualified columns are qualified with this relation's own table
    # (as Rails does for hash conditions) so a condition survives `merge`
    # into a JOINed query where the bare name would be ambiguous —
    # `hidden_stories.user_id`, not `user_id`, after `joins(:hidings)`.
    # Each part is quoted, as `pluck` does: a column named after an SQL
    # keyword (`index`, `order`) is a syntax error bare.
    # A column of another table casts its values by the model the
    # condition is on, as this relation's own does by `@model`.
    def column_predicate(col, val)
      col = sql_ident(col)
      qcol = predicate_column_sql(col)
      return value_predicate(col, qcol, val) unless col.include?(".")
      table, name = col.split(".", 2)
      other = @model._condition_model(table.to_s)
      return value_predicate(col, qcol, val) if other.nil?
      Relation.new(other, false).value_predicate(name.to_s, qcol, val)
    end

    # Render the name independently of which model casts the value.
    def predicate_column_sql(col)
      col.include?(".") ? quote_qualified_ident(col) : qualified_column_sql(col)
    end
    private :predicate_column_sql

    def set_values(set)
      values = []
      set.each { |value| values << value }
      values
    end

    # `qcol` compared with a value, cast as `@model`'s `col`.
    def value_predicate(col, qcol, val)
      # A Set is an IN list, as an Array is; bound whole it matched no row.
      val = set_values(val) if val.is_a?(Set)
      # A coded column's value, or each of an Array's (an `IN` list), is what the coder dumps, as Rails' serialized type
      # casts it for the database.
      own = own_column_name(col)
      return coded_predicate(own, qcol, val) if coded_column?(own) && !val.is_a?(Relation)
      return hash_predicate(own, qcol, val) if val.is_a?(Hash) && own_column?(own)
      # (Rails finds the column in the model of the join; without its type, the Hash has no text to compare)
      if own.include?(".") && (val.is_a?(Hash) || (val.is_a?(Array) && holds_hash?(val)))
        raise NotImplementedError, "a Hash compared with #{own}, whose table no association of the model names, is not carried by this build"
      end
      scale = @model.schema_decimal_scales[own.to_sym]
      val = decimal_query_value(val, scale) unless scale.nil?
      if val.is_a?(Relation)
        # A relation value is Rails' subquery form —
        # `where(story_id: Tagging.where(...).select(:story_id))` →
        # `story_id IN (SELECT taggings.story_id FROM taggings …)`.
        # The inner relation renders inline; its values were escaped
        # as its own conditions were added. `to_subquery_sql`, not
        # `to_sql`: a relation with no explicit `select` must project
        # its primary key here, not every column.
        "#{qcol} IN (#{val.to_subquery_sql})"
      elsif val.is_a?(Array)
        if own_column?(own) && holds_hash?(val) && integer_query_limit(own) == 0 && !integer_enum?(own)
          return declared_integer?(own) ? integer_list_predicate(qcol, record_keys(val), 8) : hash_list_predicate(col, qcol, val)
        end
        enum_column?(own) ? enum_list_predicate(own, qcol, val) : list_predicate(col, qcol, val)
      elsif val.is_a?(Range)
        range_predicate(qcol, val)
      elsif val.nil?
        "#{qcol} IS NULL"
      elsif val.is_a?(Base)
        # A whole record under a (fk-renamed) key reads its id —
        # `where(user: user)` after the key lowered to `user_id`. The
        # static `v && v.id` narrowing was dropped in favor of this
        # runtime dispatch: hash values from untyped scope params can
        # be a record OR a collection, and only the runtime knows.
        # On a uuid column the id casts as any other value there does; an
        # unsaved record's is nil (`record_key`), which is `IS NULL`.
        if uuid_query_column?(col)
          key = record_key(val)
          return key.nil? ? "#{qcol} IS NULL" : uuid_value_predicate(qcol, key)
        end
        key = record_key(val)
        key.nil? ? "#{qcol} IS NULL" : "#{qcol} = #{bind_literal(key)}"
      elsif val.is_a?(PolymorphicCondition)
        polymorphic_predicate(col, qcol, val)
      elsif enum_column?(own)
        # An enum label held in a variable (the literal ones were cast
        # when the app was lowered): its stored value, and a label no
        # mapping names is nil, which Rails writes as `IS NULL`.
        stored = @model._enum_where_value(own, val)
        stored.nil? ? "#{qcol} IS NULL" : "#{qcol} = #{bind_literal(stored)}"
      else
        return uuid_value_predicate(qcol, val) if uuid_query_column?(col)
        limit = integer_query_limit(col)
        return integer_value_predicate(qcol, val, limit) if limit > 0
        "#{qcol} = #{bind_literal(column_bound_value(own, val))}"
      end
    end

    # A Hash compared with a column: the text an hstore or a json column stores for it. An integer column casts it to
    # nil, as Rails does, and an enum over one reads that nil as `IS NULL`. Any other stores no Hash, and one there
    # raises rather than leave the condition out.
    # SQLite compares that text, so the keys' order counts there; PostgreSQL compares an hstore or a jsonb by its pairs.
    def hash_predicate(col, qcol, val)
      name = col.to_sym
      type = @model.schema_column_types[name]
      # (not cast as a written value is: of `"a"` and `:a` PostgreSQL keeps the first here, a record the last)
      return "#{qcol} = #{bind_literal(@model.type_for_attribute(col).serialize(val))}" if type == :hstore
      if type == :json || type == :jsonb || @model.schema_json_coder_columns.include?(name)
        return "#{qcol} = #{bind_literal(ActiveSupport::JSON.encode_without_escape(val))}"
      end
      return "#{qcol} IS NULL" if integer_enum?(col)
      return "#{qcol} = NULL" if integer_query_limit(col) > 0 || declared_integer?(col)
      raise TypeError, "can't quote Hash"
    end

    def holds_hash?(vals)
      vals.any? { |x| x.is_a?(Hash) }
    end

    def record_keys(vals)
      vals.map { |x| x.is_a?(Base) ? record_key(x) : x }
    end

    # Rails' `IN` list, each value its own arm.
    def hash_list_predicate(col, qcol, vals)
      "(#{vals.map { |x| value_predicate(col, qcol, x) }.join(" OR ")})"
    end

    # ---- uuid query values --------------------------------------------
    #
    # A PostgreSQL uuid column casts its value as Rails' OID::Uuid does
    # (ActiveRecord::UuidCast): a uuid in any form Rails accepts is
    # bound canonical, and anything else is nil, `= NULL`, which matches
    # no row and whose negation matches none either. As written, a blank
    # or malformed String is a literal PostgreSQL rejects. The columns
    # are the model's emitted `schema_uuid_query_columns`, PostgreSQL
    # only: SQLite stores the column as text and Rails does not cast it.
    def uuid_query_column?(col)
      table_name = @model.table_name.to_s
      prefix = "#{table_name}."
      name = col.start_with?(prefix) ? col[prefix.length, col.length].to_s : col
      return false if name.include?(".")
      @model.schema_uuid_query_columns.include?(name.to_sym)
    end

    def uuid_value_predicate(qcol, val)
      cast = ActiveRecord::UuidCast.cast_text(val)
      cast.empty? ? "#{qcol} = NULL" : "#{qcol} = #{bind_literal(cast)}"
    end

    # Rails' ArrayHandler on a uuid column: nil is `IS NULL` and each
    # Range its own arm; one other value is an Equality (`= NULL` when it
    # is no uuid), and several a HomogeneousIn, which drops the values
    # that are no uuid and writes `IN (NULL)` when none is left.
    # A record's id. An unsaved record has none, which
    # Rails writes `IS NULL` (alone or as an IN list's nil arm); its
    # emitted id is "", which the cast would drop, so it reads as nil.
    def record_key(record)
      key = record._primary_key_value
      record.new_record? && key.to_s.empty? ? nil : key
    end

    def uuid_list_predicate(qcol, vals)
      scalars = []
      ranges = []
      has_nil = false
      vals.each do |x|
        if x.nil?
          has_nil = true
        elsif x.is_a?(Range)
          ranges << range_predicate(qcol, x)
        else
          scalars << x
        end
      end
      arms = []
      if scalars.length == 1
        arms << uuid_value_predicate(qcol, scalars[0])
      elsif scalars.length > 1
        kept = []
        scalars.each do |x|
          cast = ActiveRecord::UuidCast.cast_text(x)
          kept << cast unless cast.empty?
        end
        arms << "#{qcol} IN (#{kept.empty? ? "NULL" : escape_list(kept)})"
      end
      arms << "#{qcol} IS NULL" if has_nil
      ranges.each { |r| arms << r }
      return arms[0] if arms.length == 1
      "(#{arms.join(" OR ")})"
    end

    # ---- integer query values -----------------------------------------
    #
    # Rails casts a hash condition's value through the column's type
    # before it writes SQL (ActiveModel::Type::Integer#serialize, and
    # #serializable? for its range). Sent as given, a String reaches the
    # database: SQLite compares it loosely, and PostgreSQL rejects it
    # (`id = 'abc'` is SQLSTATE 22P02, `'99999999999999999999'` 22003).
    # For a plain integer column, then, as Rails:
    #
    #   "12", "12abc", " +12"   12, the String's to_i
    #   "abc", "", "_1"         `= NULL`: Rails binds nil, so the
    #                           condition and its negation match no row
    #   outside the column's    `1=0`, which `where.not` negates to
    #   limit bytes             every row, NULLs included
    #   true, false, 7.9        1, 0, 7
    #
    # The width is the model's emitted `schema_integer_query_limits`:
    # an enum, `attribute` or `normalizes` declaration has its own cast,
    # so its column is not there and keeps the path below.
    def integer_query_limit(col)
      table_name = @model.table_name.to_s
      prefix = "#{table_name}."
      name = col.start_with?(prefix) ? col[prefix.length, col.length].to_s : col
      return 0 if name.include?(".")
      limit = @model.schema_integer_query_limits[name.to_sym]
      limit.nil? ? 0 : limit
    end

    # A decimal column's condition value, rounded as the column's writer rounds it: compared as given, "1.239" missed the
    # row it had been stored in as 1.24.
    def decimal_query_value(val, scale)
      return val.map { |x| decimal_query_value(x, scale) } if val.is_a?(Array)
      return decimal_query_range(val, scale) if val.is_a?(Range)
      return val unless val.is_a?(String) || val.is_a?(Numeric)
      ActiveSupport.cast_decimal_to_scale(val, scale)
    end

    def decimal_query_range(range, scale)
      Range.new(decimal_query_value(range.begin, scale), decimal_query_value(range.end, scale), range.exclude_end?)
    end

    # One value's condition: Rails' Equality node, whose visitor writes
    # `1=0` for a value it cannot bind.
    def integer_value_predicate(qcol, val, limit)
      return "#{qcol} = NULL" if integer_query_null?(val)
      cast = integer_query_cast(val, limit)
      cast.valid ? "#{qcol} = #{bind_literal(cast.value)}" : "1=0"
    end

    # A value Rails' integer type serializes as nil: a String with no
    # number at its start (Helpers::Numeric's `/\A\s*[+-]?\d/`), a
    # NaN or infinite Float, or a Symbol, whose `to_i` raises and is
    # rescued to nil (Integer#cast_value; no Float here is below
    # infinity), as a Hash's is.
    def integer_query_null?(val)
      return true if val.is_a?(Symbol) || val.is_a?(Hash)
      if val.is_a?(String)
        i = ActiveRecord::IntegerKeyCast.number_start(val)
        sign = val[i, 1].to_s
        i += 1 if sign == "+" || sign == "-"
        return ActiveRecord::IntegerKeyCast.digit_value(val[i, 1].to_s) < 0
      end
      val.is_a?(Float) && !(val.abs < Float::INFINITY)
    end

    # A numeric value cast and range-checked: Rails' `value.to_i` (a
    # String's decimal prefix, a Float truncated, a Time's epoch
    # seconds), valid only within
    # the column's `limit` bytes. IntegerKeyCast already holds a
    # value to 8 bytes without converting text that overflows them.
    def integer_query_cast(val, limit)
      return ActiveRecord::IntegerKeyCast.new(false, 0) if val.is_a?(Symbol) || val.is_a?(Hash)
      return ActiveRecord::IntegerKeyCast.new(true, 1) if val == true
      return ActiveRecord::IntegerKeyCast.new(true, 0) if val == false
      # A Time is its epoch seconds (Rails' `to_i`), not its text's year.
      cast = val.is_a?(Time) ? ActiveRecord::IntegerKeyCast.parse(val.to_i) : ActiveRecord::IntegerKeyCast.parse(val)
      return cast unless cast.valid && limit < 8
      bound = 128
      (limit - 1).times { bound *= 256 }
      return ActiveRecord::IntegerKeyCast.new(false, 0) if cast.value >= bound || cast.value < -bound
      cast
    end

    # Rails' ArrayHandler: several values are a HomogeneousIn, which
    # drops each value it cannot bind and writes `IN (NULL)` when none is
    # left; a nil is `IS NULL` and each Range its own arm, all ORed. One
    # value is an Equality, so out of range it is `1=0`, which differs
    # from `IN (NULL)` under `where.not`.
    def integer_list_predicate(qcol, vals, limit)
      scalars = []
      ranges = []
      has_nil = false
      vals.each do |x|
        if x.nil?
          has_nil = true
        elsif x.is_a?(Range)
          ranges << range_predicate(qcol, x)
        else
          scalars << x
        end
      end
      kept = []
      scalars.each do |x|
        cast = integer_query_cast(x, limit)
        kept << cast.value if cast.valid
      end
      arms = []
      if scalars.length == 1 && kept.empty? && !integer_query_null?(scalars[0])
        arms << "1=0"
      elsif scalars.length > 0
        arms << "#{qcol} IN (#{kept.empty? ? "NULL" : escape_list(kept)})"
      end
      arms << "#{qcol} IS NULL" if has_nil
      ranges.each { |r| arms << r }
      return arms[0] if arms.length == 1
      "(#{arms.join(" OR ")})"
    end

    # Record elements read their id — Rails' IN-of-records form
    # (`where(comment: comments)`, lobsters Vote.comments_flags);
    # scalar elements escape as-is. An empty list is Rails' none
    # predicate (`1=0`): never `IN ()`. Pure — NullRelation is set by
    # `mark_null!` from `none` / lasting positive `where` only.
    # The rows of each of the records' types, as Rails' `PolymorphicArrayValue` groups them.
    def polymorphic_predicate(col, qcol, condition)
      value = condition.value
      type = "#{qcol[0, qcol.length - ActiveRecord.adapter.quote_column_name(own_column_name(col)).length]}#{ActiveRecord.adapter.quote_column_name(condition.type_column)}"
      if value.is_a?(Relation)
        return "(#{type} = #{bind_literal(value.polymorphic_type)} AND #{qcol} IN (#{value.to_subquery_sql}))"
      end
      parts = []
      records = []
      condition.records.each do |record|
        if record.is_a?(Relation)
          parts << "(#{type} = #{bind_literal(record.polymorphic_type)} AND #{qcol} IN (#{record.to_subquery_sql}))"
        else
          records << record
        end
      end
      names = records.map { |record| polymorphic_type_of(record) }
      return "1=0" if names.empty? && parts.empty?
      names.uniq.each do |name|
        keys = records.select { |record| polymorphic_type_of(record) == name }
        # A bare key is compared alone, as Rails does: any type's row with it matches.
        parts << (name == "" ? list_predicate(col, qcol, keys) : "(#{type} = #{bind_literal(name)} AND #{list_predicate(col, qcol, keys)})")
      end
      "(#{parts.join(" OR ")})"
    end

    # The condition as one on each column, as Rails keeps them: a merge replaces, and `unscope` takes out, one of the two.
    # None where the records are of several types, whose columns stand together.
    def polymorphic_columns(key, condition)
      value = condition.value
      records = value.is_a?(Relation) ? [value] : condition.records
      types = records.map { |record| polymorphic_type_of(record) }.uniq
      return [] if types.length > 1 || (records.length > 1 && records.any? { |record| record.is_a?(Relation) })
      keys = records.length == 1 ? records[0] : records
      of_key = { key.to_sym => keys }
      return [of_key] if types.empty? || types[0] == ""
      [{ condition.type_column.to_sym => types[0] }, of_key]
    end

    def polymorphic_type
      @model._polymorphic_type
    end

    # "" for nil or a bare key, which names no type.
    def polymorphic_type_of(record)
      return record.polymorphic_type if record.is_a?(Relation)
      record.is_a?(Base) ? record._polymorphic_type : ""
    end

    def list_predicate(col, qcol, val)
      uuid = uuid_query_column?(col)
      own = own_column_name(col)
      ids = val.map { |x| x.is_a?(Base) ? record_key(x) : column_bound_value(own, x) }
      limit = integer_query_limit(col)
      if ids.empty?
        "1=0"
      elsif uuid
        uuid_list_predicate(qcol, ids)
      elsif limit > 0
        integer_list_predicate(qcol, ids, limit)
      elsif ids.any? { |x| x.nil? || x.is_a?(Range) }
        array_with_ranges_predicate(qcol, ids)
      else
        "#{qcol} IN (#{escape_list(ids)})"
      end
    end

    # A hash condition's value as Rails casts it through the column's
    # type: a boolean against an integer column (`is_not_deleted
    # smallint`, `where(is_not_deleted: true)`) is 1 or 0, which
    # PostgreSQL's integer compares with and its TRUE does not, and what
    # was sent for a boolean column ("false") is that boolean. Every
    # other value, and a column of a table no association names, binds as given. The
    # boolean test comes first: `schema_column_types` builds its hash on
    # each call, and every `where(id: ids)` element passes through here.
    # An Integer, the usual value, returns before it: it is never `true`
    # or `false`, and comparing it with them is a YJIT side exit per
    # value (`Integer#==` is compiled only for two fixnums).
    def column_bound_value(col, val)
      return val if val.is_a?(Integer)
      return 1 if val == true && integer_column?(col)
      return 0 if val == false && integer_column?(col)
      return ActiveSupport.cast_boolean(val) if val.is_a?(String) && boolean_column?(col)
      val
    end

    # A value that is the coder's `object_class` (any value under a plain YAML coder, an Array under `type: Array`) is
    # one serialized value, compared whole (Rails' `force_equality?`). Otherwise
    # Rails' ArrayHandler over a serialized column: one element is that element's predicate (an Array again, so a
    # nested one-element Array unwraps), several an `IN` list of what the coder dumps each to.
    # Of an Array, the nils given are set aside before counting and add `IS NULL`; a value the coder dumps to nil
    # leaves the list (HomogeneousIn).
    def coded_predicate(col, qcol, val)
      # (Rails dumps a Range's bounds; read as an untyped value here, they would leave the runtime's typing)
      raise NotImplementedError, "a Range on serialized column #{col} is not carried by this build" if val.is_a?(Range)
      return coded_predicate(col, qcol, val._primary_key_value) if val.is_a?(Base)
      if val.is_a?(Array) && !@model._coded_forces_equality(col, val)
        given = val.compact.map { |x| x.is_a?(Base) ? x._primary_key_value : x }
        return coded_predicate(col, qcol, given[0]) if given.length == 1 && given.length == val.length
        return "#{qcol} IS NULL" if given.empty? && !val.empty?
        values_sql = if given.length == 1
          coded_predicate(col, qcol, given[0])
        else
          dumped = []
          given.each do |v|
            dumped.concat(@model._coded_where_values(col, v))
          end
          dumped = dumped.uniq
          # (HomogeneousIn keeps `IN (NULL)` when every value dumps to nil; an empty list would read as 1=0 and flip under NOT)
          dumped.empty? && !given.empty? ? "#{qcol} IN (NULL)" : list_predicate(col, qcol, dumped)
        end
        return values_sql if given.length == val.length
        return "(#{values_sql} OR #{qcol} IS NULL)"
      end
      dumped = @model._coded_where_values(col, val)
      return "#{qcol} IS NULL" if dumped.empty?
      return "#{qcol} = #{bind_literal(dumped[0])}" if dumped.length == 1
      list_predicate(col, qcol, dumped)
    end

    # `tasks.arguments` on Task's own relation is its `arguments`; a column of another table keeps its name.
    def own_column_name(col)
      return col unless col.include?(".")
      table, name = col.split(".", 2)
      table == @model.table_name.to_s ? name.to_s : col
    end

    def coded_column?(col)
      !col.include?(".") && @model.schema_coded_columns.include?(col.to_sym)
    end

    def enum_column?(col)
      !col.include?(".") && @model.schema_enum_columns.include?(col.to_sym)
    end

    def integer_enum?(col)
      !col.include?(".") && @model.schema_integer_enum_columns.include?(col.to_sym)
    end

    # `attribute :code, :integer` over a column of another type, which `schema_enum_columns` lists too.
    def declared_integer?(col)
      enum_column?(col) && integer_column?(col) && !integer_enum?(col)
    end

    # An Array on an enum column, cast element by element as Rails'
    # `ArrayHandler` does: a record is its id, nil and Range elements
    # keep their own arms, and of several other values the ones that
    # cast to nil (a label no mapping names) leave the `IN` list. When
    # all of them do, Rails writes `IN (NULL)`, which matches no row,
    # negated or not. A lone value is a scalar condition, so an unknown
    # one is `IS NULL`.
    def enum_list_predicate(col, qcol, val)
      cast = []
      stored = []
      record_keys(val).each do |x|
        if x.nil? || x.is_a?(Range)
          cast << x
        else
          stored << @model._enum_where_value(col, x)
        end
      end
      known = stored.compact
      return list_predicate(col, qcol, cast + stored) if stored.length < 2
      return list_predicate(col, qcol, cast + known) unless known.empty?
      return "#{qcol} IN (NULL)" if cast.empty?
      "(#{qcol} IN (NULL) OR #{list_predicate(col, qcol, cast)})"
    end

    def boolean_column?(col)
      !col.include?(".") && @model.schema_column_types[col.to_sym] == :boolean
    end

    def integer_column?(col)
      !col.include?(".") && @model.schema_column_types[col.to_sym] == :integer
    end

    # Rails' Range condition: `where(score: 5..9)` is `>=` and `<=`, an
    # exclusive end (`5...9`) is `<`, and an endless or beginless range
    # (`5..`, `..9`, `...9`) is the one comparison it has. An infinite
    # Float end is no bound, as in Rails, and a range with neither bound
    # matches every row (`1=1`). Rails writes `BETWEEN` for the inclusive
    # pair; `>= AND <=` is the same predicate and what the lowered
    # call sites already write. The bounds bind like a scalar's value.
    def range_predicate(qcol, range)
      bounds_predicate(qcol, range.begin, range.end, range.exclude_end?)
    end

    def bounds_predicate(qcol, lower, upper, exclusive)
      bounds_sql(qcol, range_bound_sql(lower), range_bound_sql(upper), exclusive)
    end

    def bounds_sql(qcol, lo, hi, exclusive)
      op = exclusive ? "<" : "<="
      if lo.nil?
        return "1=1" if hi.nil?
        return "#{qcol} #{op} #{hi}"
      end
      return "#{qcol} >= #{lo}" if hi.nil?
      "(#{qcol} >= #{lo} AND #{qcol} #{op} #{hi})"
    end

    # One end's bound literal, or nil for no bound (nil or an infinite
    # Float).
    def range_bound_sql(bound)
      return nil if bound.nil?
      return nil if bound.is_a?(Float) && bound.abs == Float::INFINITY
      bind_literal(bound)
    end

    # Rails' Array value holding a Range or a nil (`where(score: [3,
    # 6..9])`, `where(user_id: [1, nil])`): the scalars as one IN list, a
    # `nil` as IS NULL, and each Range as its own comparison, ORed. An
    # Array of scalars alone keeps the IN list above.
    def array_with_ranges_predicate(qcol, vals)
      scalars = []
      arms = []
      has_nil = false
      range_arms = []
      vals.each do |x|
        if x.nil?
          has_nil = true
        elsif x.is_a?(Range)
          range_arms << range_predicate(qcol, x)
        else
          scalars << x
        end
      end
      arms << "#{qcol} IN (#{escape_list(scalars)})" unless scalars.empty?
      arms << "#{qcol} IS NULL" if has_nil
      range_arms.each { |r| arms << r }
      "(#{arms.join(" OR ")})"
    end

    # For positional binds, split only the original `?` placeholders,
    # keeping escaped values verbatim. Preserve trailing empty parts so
    # missing binds leave their `?` intact. (`String#sub` used to search
    # already-inserted values, so a `?` or backslash in a bind leaked
    # into the next placeholder.)
    def substitute_binds(sql, args)
      first = args[0]
      return substitute_named_binds(sql, first) if args.length == 1 && first.is_a?(Hash)
      parts = sql.split("?", -1)
      result = parts[0].to_s
      index = 0
      while index < parts.length - 1
        if index < args.length
          value = args[index]
          value = set_values(value) if value.is_a?(Set)
          # Rails' `quote_bound_value`: an Array is its quoted elements joined, an empty one NULL, as the named binds do.
          result = result + (value.is_a?(Array) ? bound_list(value) : bound_text(value))
        else
          result = result + "?"
        end
        result = result + parts[index + 1].to_s
        index += 1
      end
      result
    end

    # Rails' named binds: `having("COUNT(*) = :size AND … IN (:user_ids)",
    # size: 2, user_ids: [3, 5])`, campfire's direct-room lookup
    # (basecamp/once-campfire#310). Each `:name` the Hash answers is
    # replaced by its escaped value, and an Array value by a
    # comma-separated list. A `::` cast is left alone, as is a name the
    # Hash does not have. Before this, the placeholders reached SQLite
    # unbound and read as NULL: every lookup missed and every Ping
    # created a new direct room.
    def substitute_named_binds(sql, binds)
      parts = sql.split(":", -1)
      out = parts[0].to_s
      index = 1
      while index < parts.length
        part = parts[index].to_s
        stop = 0
        # The second colon of a `::` has nothing between it and the first.
        if (index == 1 || !parts[index - 1].to_s.empty?) && named_bind_start?(part[0, 1].to_s)
          stop = 1
          stop += 1 while stop < part.length && named_bind_char?(part[stop, 1].to_s)
        end
        key = part[0, stop].to_s.to_sym
        if stop > 0 && binds.key?(key)
          value = binds[key]
          value = set_values(value) if value.is_a?(Set)
          # An empty list is NULL, as Rails' `quote_bound_value` writes it (and the positional `bound_list`).
          out = out + (value.is_a?(Array) ? (value.empty? ? "NULL" : escape_list(value)) : bound_text(value))
          out = out + part[stop, part.length - stop].to_s
        else
          out = out + ":" + part
        end
        index += 1
      end
      out
    end

    # One bind's SQL text, as Rails' `replace_bind_variable` writes it: a
    # Relation is its own SELECT (`where("tier IN (?)", Tier.where(…)
    # .select(:name))`), any other value its escaped literal.
    def bound_text(value)
      return value.to_sql if value.is_a?(Relation)
      ActiveRecord.adapter.escape_value(value)
    end

    def named_bind_start?(ch)
      (ch >= "a" && ch <= "z") || (ch >= "A" && ch <= "Z") || ch == "_"
    end

    def named_bind_char?(ch)
      named_bind_start?(ch) || (ch >= "0" && ch <= "9")
    end

    # `quote_bound_value`'s list: joined by "," with no space, which `to_sql` shows.
    def bound_list(vals)
      return "NULL" if vals.empty?
      escape_list(vals, ",")
    end

    def escape_list(vals, separator = ", ")
      out = []
      vals.each { |v| out << ActiveRecord.adapter.escape_value(v) }
      out.join(separator)
    end

    # ---- bound values -----------------------------------------------
    #
    # Rails binds a hash condition's value (`where(is_deleted: false)`
    # sends `is_deleted = ?`), and SQLite plans a bound statement
    # differently from one with the value written in. lobsters' comments
    # page is the case that made it matter: with `is_deleted = 0` and
    # `is_moderated = 0` inline, SQLite built a bloom filter over every
    # story before a LIMIT 20 scan, 61x the VM steps of Rails' bound
    # statement for the same rows.
    #
    # Conditions here are SQL text that `or`, `not`, `merge` and
    # subqueries splice together, so a value travels inside that text:
    # its escaped literal between \x01 and \x02. The adapter lifts the
    # marks to placeholders when it runs the read (`lift_binds`); every
    # other exit (`to_sql`, writes) drops them (`inline_sql`), which is
    # the SQL this class wrote before. A literal holding either control
    # byte is left unmarked, so a mark is always ours.
    #
    # Only these sites mark: hash-condition scalars and primary-key
    # lookups, the values Rails binds. String conditions
    # (`where("a = ?", x)`) and IN lists stay inline, as Rails writes
    # them.
    def bind_literal(val)
      Relation.marked_literal(val)
    end

    # The same mark for SQL written outside a Relation (a preload batch's
    # own SELECT), so the adapter binds those values as it binds this
    # Relation's.
    def self.marked_literal(val)
      text = ActiveRecord.adapter.escape_value(val)
      return text if text.include?("\x01") || text.include?("\x02")
      "\x01" + text + "\x02"
    end

    # The SQL with every mark replaced by its literal.
    def self.inline_sql(sql)
      return sql unless sql.include?("\x01")
      lift_binds(sql)[1].to_s
    end

    # `[bound, inline, kind, value, kind, value, …]`: `bound` has a `?`
    # where each liftable mark was, `inline` has the literal, and each
    # pair says how to bind one placeholder, in order — "i" an integer,
    # "s" a string. A mark holding any other literal (NULL, a float,
    # an X'' blob) stays inline in both. String literals, quoted
    # identifiers and comments, where inline user text can sit, are
    # copied whole, so a control byte inside one is never read as a
    # mark. The fast path below still skips quoted identifiers (a
    # model's column list has dozens; scanning each doubled the cost of
    # every hydrating read) — the scan path must still honor them so a
    # `--` or `/*` inside `"…"` is not treated as a comment that
    # swallows later marks (sql_identifiers InjectionPurchase).
    def self.lift_binds(sql)
      # Fast path: split at the marks, and know each mark sits outside a
      # string literal because the text before it holds an even number
      # of quotes (a literal opens and closes with one, and doubles any
      # inside). Comments, an odd count or a torn mark take the scan.
      return lift_binds_scan(sql) if sql.include?("--") || sql.include?("/*")
      pieces = sql.split("\x01", -1)
      out = ["", ""]
      head = pieces[0].to_s
      bound = [head]
      inline = [head]
      quotes = quote_count(head)
      i = 1
      while i < pieces.length
        piece = pieces[i].to_s
        close = piece.index("\x02")
        return lift_binds_scan(sql) if close.nil? || quotes % 2 == 1
        text = piece[0, close].to_s
        rest = piece[close + 1, piece.length - close - 1].to_s
        kind = bind_kind(text)
        if kind == ""
          bound << text
        else
          bound << "?"
          out << kind
          out << (kind == "s" ? text[1, text.length - 2].to_s.gsub("''", "'") : text)
        end
        inline << text
        bound << rest
        inline << rest
        quotes += quote_count(rest)
        i += 1
      end
      out[0] = bound.join
      out[1] = inline.join
      out
    end

    def self.quote_count(text)
      n = 0
      at = text.index("'")
      until at.nil?
        n += 1
        at = text.index("'", at + 1)
      end
      n
    end

    # The general lift: a scan that copies string literals, quoted
    # identifiers and comments whole.
    def self.lift_binds_scan(sql)
      out = ["", ""]
      bound = []
      inline = []
      # Each token's next position is searched once and reused until the
      # scan passes it: one pass over the text per token kind. `"` is
      # required so `--` / `/*` inside a quoted identifier are not
      # comments (see lift_binds); the fast path omits it on purpose.
      toks = ["'", "\"", "\x01", "--", "/*"]
      nexts = [-1, -1, -1, -1, -1]
      i = 0
      n = sql.length
      while i < n
        j = n
        t = 0
        while t < toks.length
          at = nexts[t]
          if at < i
            found = sql.index(toks[t], i)
            at = found.nil? ? n : found
            nexts[t] = at
          end
          j = at if at < j
          t += 1
        end
        if j > i
          seg = sql[i, j - i].to_s
          bound << seg
          inline << seg
        end
        break if j >= n
        ch = sql[j, 1].to_s
        k = n
        if ch == "\x01"
          close = sql.index("\x02", j + 1)
          k = close.nil? ? n : close + 1
          text = sql[j + 1, k - j - 2].to_s
          kind = bind_kind(text)
          if kind == ""
            bound << text
          else
            bound << "?"
            out << kind
            out << (kind == "s" ? text[1, text.length - 2].to_s.gsub("''", "'") : text)
          end
          inline << text
        else
          k = sql_token_end(sql, j, ch, n)
          seg = sql[j, k - j].to_s
          bound << seg
          inline << seg
        end
        i = k
      end
      out[0] = bound.join
      out[1] = inline.join
      out
    end

    # One past the end of the string literal, quoted identifier, or
    # comment opening at `j` (a doubled quote stays inside the token).
    def self.sql_token_end(sql, j, ch, n)
      if ch == "-"
        nl = sql.index("\n", j)
        return nl.nil? ? n : nl + 1
      end
      if ch == "/"
        close = sql.index("*/", j + 2)
        return close.nil? ? n : close + 2
      end
      k = j + 1
      while k < n
        at = sql.index(ch, k)
        return n if at.nil?
        return at + 1 unless sql[at + 1, 1].to_s == ch
        k = at + 2
      end
      n
    end

    # "i" for an integer literal that fits 64 bits, "s" for a plain
    # quoted string, "" for anything to leave inline.
    def self.bind_kind(text)
      len = text.length
      return "" if len == 0
      if text[0, 1].to_s == "'"
        return "" if len < 2 || text[len - 1, 1].to_s != "'"
        return "" if text[1, len - 2].to_s.gsub("''", "").include?("'")
        return "s"
      end
      digits = text[0, 1].to_s == "-" ? text[1, len - 1].to_s : text
      return "" if digits.length == 0 || digits.length > 18
      k = 0
      while k < digits.length
        c = digits[k, 1].to_s
        return "" if c < "0" || c > "9"
        k += 1
      end
      "i"
    end

    # Rails' `sanitize_limit`: `Integer(n)`. An integer, or a String
    # spelling one (surrounding space allowed), is that integer; a Float
    # truncates; anything else is the ArgumentError `Integer()` raises —
    # never text in the LIMIT clause.
    def sql_limit(n)
      return n.to_i if n.is_a?(Float)
      text = n.to_s.strip
      unless text.match?(/\A[+-]?\d+\z/)
        raise ArgumentError, "invalid value for Integer(): \"" + n.to_s + "\""
      end
      text.to_i
    end

    # An `order` hash's direction: Rails' `VALID_DIRECTIONS`, else the
    # ArgumentError `validate_order_args` raises.
    def order_direction(dir)
      d = dir.to_s
      return d.upcase if d == "asc" || d == "desc" || d == "ASC" || d == "DESC"
      raise ArgumentError, "Direction \"" + d + "\" is invalid. Valid directions are: " \
        "[:asc, :desc, :ASC, :DESC, \"asc\", \"desc\", \"ASC\", \"DESC\"]"
    end

    # An identifier written into SQL: `col` or `table.col`. This runtime
    # writes names bare, so anything else is ArgumentError rather than a
    # fragment.
    def sql_ident(name)
      c = name.to_s
      unless c.match?(/\A[A-Za-z_][A-Za-z0-9_]*(\.[A-Za-z_][A-Za-z0-9_]*)?\z/)
        raise ArgumentError, "SQL identifier \"" + c + "\" is not a column name"
      end
      c
    end

    # A string `order` argument: comma-separated `column_reference?`s, each
    # with an optional COLLATE and ASC/DESC, as Rails'
    # `column_name_with_order_matcher` takes them on SQLite. Static corpus strings (`"id desc"`,
    # `"category asc, tags.tag asc"`) pass; `order(params[:sort])` with
    # SQL does not.
    def order_string(s)
      bits = s.split(",", -1)
      raise ArgumentError, "Order \"" + s + "\" is not a column name" if bits.length == 0 || s.include?("\0")
      parts = []
      bits.each do |bit|
        words = bit.strip.split(/\s+/)
        term = words[0].to_s
        raise ArgumentError, "Order \"" + s + "\" is not a column name" unless column_reference?(term)
        at = 1
        if words.length > 2 && words[1].to_s.upcase == "COLLATE"
          raise ArgumentError, "Order \"" + s + "\" is not a column name" unless words[2].to_s.match?(/\A([A-Za-z0-9_]+|"[A-Za-z0-9_]+")\z/)
          term = "#{term} COLLATE #{words[2]}"
          at = 3
        end
        if words.length > at && words[at].to_s.upcase != "NULLS"
          term = "#{term} #{order_direction(words[at])}"
          at += 1
        end
        if words.length == at + 2 && words[at].to_s.upcase == "NULLS"
          null_pos = words[at + 1].to_s.upcase
          raise ArgumentError, "Order \"" + s + "\" is not a column name" unless null_pos == "FIRST" || null_pos == "LAST"
          term = "#{term} NULLS #{null_pos}"
          at += 2
        end
        raise ArgumentError, "Order \"" + s + "\" is not a column name" if words.length != at
        parts << term
      end
      parts.join(", ")
    end

    # `order(:col)` / `order("col DESC")` / `order(col: :desc)` /
    # `order(rooms: { updated_at: :desc })` — Rails' nested-hash form
    # for a table-qualified column (campfire's direct-room sidebar).
    # Nested values go through `sql_ident` + `order_direction` so a
    # request-steered hash cannot splice SQL.
    # A node is the caller's opt-in (`Arel.sql` with binds, a `Case`).
    # Its text is the ordering. A String still has to be a column name.
    def order_term(p)
      if p.is_a?(Hash)
        format_order_hash(p)
      elsif p.is_a?(Arel::Nodes::Node) || p.is_a?(Arel::Attribute)
        p.to_s
      elsif p.is_a?(Symbol) && from_names_table? && @model.schema_columns.include?(p)
        # Qualified as the Hash form is (`"comments"."id" ASC`, Rails' own text), so a
        # join cannot make it ambiguous. A String is kept as written.
        "#{quoted_table}.#{ActiveRecord.adapter.quote_column_name(p.to_s)} ASC"
      else
        order_string(p.to_s)
      end
    end

    # Isolated so `each` sees `Hash[Symbol, untyped]` keys as Symbol.
    # `order_term`'s Hash|String union does not narrow, and untyped
    # `col` interpolations blow the Bar B ceiling.
    # Names are quoted, as Rails quotes them: a column named after an SQL
    # keyword (`index`, `order`) is a syntax error bare, and a `table.col`
    # key quoted whole is one (unknown) name. A flat key naming one of
    # this table's columns is qualified by the table, as Rails writes it
    # (`"bids"."amount" DESC`), so a JOIN cannot make it ambiguous; any
    # other flat key (a select alias) stays bare. `order_column` reads
    # both back.
    def format_order_hash(h)
      parts = []
      h.each do |col, dir|
        if dir.is_a?(Hash)
          inner_col = dir.keys[0]
          parts << "#{quote_qualified_ident("#{sql_ident(col)}.#{sql_ident(inner_col)}")} #{order_direction(dir[inner_col])}"
        else
          name = sql_ident(col)
          quoted = if name.include?(".")
            quote_qualified_ident(name)
          elsif from_names_table? && @model.schema_columns.include?(name.to_sym)
            # A column of this table is qualified by it, as Rails'
            # `arel_column` writes `order(amount: :desc)`, when the FROM
            # source is that table (not a `from("(…) AS ranked")`).
            "#{quoted_table}.#{ActiveRecord.adapter.quote_column_name(name)}"
          else
            ActiveRecord.adapter.quote_column_name(name)
          end
          parts << "#{quoted} #{order_direction(dir)}"
        end
      end
      parts.join(", ")
    end

    # Quote the qualifier and column separately, including FROM aliases.
    def quote_qualified_ident(name)
      parts = name.split(".", 2)
      "#{ActiveRecord.adapter.quote_column_name(parts[0].to_s)}.#{ActiveRecord.adapter.quote_column_name(parts[1].to_s)}"
    end
  end
end
