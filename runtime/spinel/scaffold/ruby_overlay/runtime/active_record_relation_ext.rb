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

    # Rails' FROZEN_EMPTY_ARRAY: what a relation answers for a list nothing was added to.
    NO_LIST = [].freeze

    # A page builds about ten relations, and most of a relation's twelve lists are never written. All start from
    # one empty list, marked shared as `spawn` marks a fork's, so the first write to a list copies it (`own_wheres`,
    # `own_orders`, …). `@annotations` and `@hash_columns` have no mark: a new list takes their place before each write.
    def _start_lists
      @wheres = @where_cols = @where_null = @joins = @orders = @groups = NO_LIST
      @havings = @ctes = @includes = @references = @annotations = @hash_columns = NO_LIST
      share_lists
    end

    # Rails' 2-argument `from(sql_string, subquery_name)`: delegate Relation
    # sources and 1-arg calls to the shared `from!` so `@from_name` and
    # `from_names_table?` stay intact, and wrap a String + subquery_name here.
    alias_method :rh_shared_from!, :from!

    def from!(source, subquery_name = nil)
      if !source.is_a?(ActiveRecord::Relation) && !subquery_name.nil? && !source.nil?
        unload_records
        @from_name = subquery_name.to_s
        quoted = ActiveRecord.adapter.quote_column_name(@from_name)
        @from = "(#{source}) #{quoted}"
        return self
      end
      rh_shared_from!(source, subquery_name)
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
      assocs.flatten.each { |assoc| _apply_missing_join!(assoc, "IS NULL") }
      self
    end

    def associated(*assocs)
      spawn.associated!(*assocs)
    end

    def associated!(*assocs)
      unload_records
      assocs.flatten.each { |assoc| _apply_missing_join!(assoc, "IS NOT NULL") }
      self
    end

    def _joined_table_names
      names = { @table.to_s.delete('"').downcase => true }
      @joins.each do |frag|
        text = frag.to_s
        text.scan(/\bJOIN\s+(?:(?:"[^"]+"|[A-Za-z_][A-Za-z0-9_]*)\.)?(?:"([^"]+)"|([A-Za-z_][A-Za-z0-9_]*))(?:\s+(?:AS\s+)?(?:"([^"]+)"|([A-Za-z_][A-Za-z0-9_]*)))?/i) do |qt, ut, qa, ua|
          table_name = (qt || ut).to_s.downcase
          alias_name = (qa || ua).to_s.downcase
          if !alias_name.empty? && alias_name != "on" && alias_name != "using"
            names[alias_name] = true
          elsif !table_name.empty?
            names[table_name] = true
          end
        end
        text.scan(/\)\s+(?:AS\s+)?(?:"([^"]+)"|([A-Za-z_][A-Za-z0-9_]*))\s+(?:ON|USING)\b/i) do |qa, ua|
          alias_name = (qa || ua).to_s.downcase
          names[alias_name] = true unless alias_name.empty?
        end
      end
      names
    end

    JOIN_BOUNDARY_RE = /\G(?:(?:LEFT|RIGHT|FULL)\s+(?:OUTER\s+)?|INNER\s+|CROSS\s+)?JOIN\b/i
    JOIN_CLAUSE_SCAN_RE = /'(?:''|[^'])*'|\b((?:(?:LEFT|RIGHT|FULL)\s+(?:OUTER\s+)?|INNER\s+|CROSS\s+)?JOIN)\b/i.freeze
    JOIN_CLAUSE_HEAD_RE = /\A(?:(?:LEFT|RIGHT|FULL)\s+(?:OUTER\s+)?|INNER\s+|CROSS\s+)?JOIN\s+(?:"([^"]+)"|([A-Za-z_][A-Za-z0-9_]*))(?:\s+(?:AS\s+)?(?:"([^"]+)"|([A-Za-z_][A-Za-z0-9_]*)))?\s+ON\s+/i

    def _parse_join_clauses(sql)
      text = sql.to_s
      return [] unless text.match?(/JOIN/i)
      starts = []
      text.scan(JOIN_CLAUSE_SCAN_RE) do
        m = Regexp.last_match
        starts << m.begin(1) if m[1]
      end
      return [] if starts.empty?

      clauses = []
      starts.each_with_index do |st, i|
        en = i + 1 < starts.length ? starts[i + 1] : text.length
        seg = text[st...en].strip
        hm = JOIN_CLAUSE_HEAD_RE.match(seg)
        next unless hm

        table_name = (hm[1] || hm[2]).to_s.downcase
        raw_alias = (hm[3] || hm[4] || hm[1] || hm[2]).to_s
        on_sql = seg[hm.end(0)..].to_s.strip
        clauses << { table: table_name, alias: raw_alias.downcase, raw_alias: raw_alias, on: on_sql }
      end
      clauses
    end

    def _normalize_join_on(on_sql, alias_map)
      parts = on_sql.to_s.split(/('[^']*(?:''[^']*)*')/)
      ordered_aliases = alias_map.sort_by { |k, _| -k.length }
      normalized = parts.each_with_index.map do |part, idx|
        next part if idx.odd?

        s = part.gsub(/"([A-Za-z_][A-Za-z0-9_]*)"/, '\1').downcase
        ordered_aliases.each do |al, ph|
          s = s.gsub(/\b#{Regexp.escape(al)}\./, "#{ph}.")
        end
        s.gsub(/\s+/, " ")
      end.join.strip

      # Canonicalize simple conjunctive `AND` predicates (no `OR` or parens
      # outside string literals) so `a = b AND c = d` matches `d = c AND b = a`.
      code_only = normalized.split(/('[^']*(?:''[^']*)*')/).each_with_index.select { |_, i| i.even? }.map(&:first).join(" ")
      return normalized if code_only.include?("(") || code_only.include?(")") || code_only =~ /\bor\b/

      conjuncts = []
      cur = +""
      normalized.split(/('[^']*(?:''[^']*)*')/).each_with_index do |part, idx|
        if idx.odd?
          cur << part
        else
          segs = part.split(/\band\b/)
          cur << segs.first.to_s
          segs[1..].to_a.each do |rest|
            conjuncts << cur.strip
            cur = +rest
          end
        end
      end
      conjuncts << cur.strip unless cur.strip.empty?

      conjuncts.map do |c|
        c_parts = c.split(/('[^']*(?:''[^']*)*')/)
        eq_count = c_parts.each_with_index.sum { |p, i| i.even? ? p.scan(/(?<![<>!=])=(?!=)/).length : 0 }
        if eq_count == 1
          left = +""
          right = nil
          c_parts.each_with_index do |p, i|
            if right
              right << p
            elsif i.odd?
              left << p
            elsif (m = p.match(/(?<![<>!=])=(?!=)/))
              left << p[0...m.begin(0)]
              right = +p[m.end(0)..]
            else
              left << p
            end
          end
          "#{left.strip} = #{right.strip}"
        else
          c
        end
      end.sort.join(" and ")
    end

    def _find_matching_join_alias(join_sql)
      target_hops = _parse_join_clauses(join_sql)
      return nil if target_hops.empty?

      existing_hops = @joins.flat_map { |frag| _parse_join_clauses(frag) }
      return nil if existing_hops.empty?

      match_step = lambda do |hop_idx, target_map, existing_map|
        t_hop = target_hops[hop_idx]
        t_map = target_map.merge(t_hop[:alias] => "__rh_hop_#{hop_idx}")
        t_norm = _normalize_join_on(t_hop[:on], t_map)
        existing_hops.each do |e_hop|
          next if existing_map.key?(e_hop[:alias])
          next unless e_hop[:table] == t_hop[:table]

          e_map = existing_map.merge(e_hop[:alias] => "__rh_hop_#{hop_idx}")
          next unless _normalize_join_on(e_hop[:on], e_map) == t_norm

          if hop_idx == target_hops.length - 1
            return e_hop[:raw_alias]
          else
            found = match_step.call(hop_idx + 1, t_map, e_map)
            return found if found
          end
        end
        nil
      end

      match_step.call(0, {}, {})
    end

    def _replace_sql_identifier(sql, old_ident, new_ident)
      sql.split(/('[^']*(?:''[^']*)*')/).each_with_index.map do |part, idx|
        idx.odd? ? part : part.gsub(old_ident, new_ident)
      end.join
    end

    def _apply_missing_join!(assoc, null_predicate)
      spec = @model.respond_to?(:_missing_join) ? @model._missing_join(assoc.to_sym) : nil
      raise ArgumentError, "Association named '#{assoc}' was not found on #{@model.name}" if spec.nil?
      join_sql = spec[0].dup
      pk_col = spec[1].dup
      assoc_name = assoc.to_s
      if @joins.include?(join_sql)
        # Exact join fragment already present.
      elsif (existing_alias = _find_matching_join_alias(join_sql))
        # Reuse an existing semantically matching association join (e.g.
        # `Post.joins(:comments).where.associated(:comments)`) so we apply the
        # null predicate to its identifier instead of appending a second join
        # that multiplies child rows.
        quoted_old = %("#{assoc_name}")
        quoted_existing = %("#{existing_alias}")
        pk_col = pk_col.gsub(quoted_old, quoted_existing)
      else
        used = _joined_table_names
        # Disambiguate the target association alias when `@table` or an earlier
        # join exposes the same table/alias name for a different relation.
        if used[assoc_name.downcase]
          idx = @joins.length
          fresh = "__rh_#{assoc_name}_#{idx}"
          while used[fresh.downcase]
            idx += 1
            fresh = "__rh_#{assoc_name}_#{idx}"
          end
          quoted_old = %("#{assoc_name}")
          quoted_new = %("#{fresh}")
          join_sql = _replace_sql_identifier(join_sql, quoted_old, quoted_new)
          pk_col = pk_col.gsub(quoted_old, quoted_new)
        end
        joins!(join_sql)
      end
      where_args!("#{pk_col} #{null_predicate}", [])
    end
    private :_joined_table_names, :_parse_join_clauses, :_normalize_join_on, :_find_matching_join_alias, :_replace_sql_identifier, :_apply_missing_join!

    # Rails' `QueryMethods#select`: with a block and no column specs, delegates
    # to `Enumerable#select` over the loaded records (`rel.select { |r| ... }`);
    # otherwise delegates to the SQL projection in the shared Relation.
    alias_method :rh_shared_select, :select

    def select(*specs, &block)
      return to_a.select(&block) if specs.empty? && block_given?
      rh_shared_select(*specs)
    end

    # Rails' `ActiveRecord::Relation#explain`: runs EXPLAIN QUERY PLAN (SQLite)
    # or EXPLAIN (PostgreSQL) on the relation's bound SQL and returns a readable plan.
    def explain
      sql = to_sql
      bound = bound_sql
      plan_sql = if defined?(Db) && Db.respond_to?(:adapter_name) && Db.adapter_name.to_s == "postgresql"
        "EXPLAIN #{bound}"
      else
        "EXPLAIN QUERY PLAN #{bound}"
      end
      rows = ActiveRecord.adapter.select_rows(plan_sql)
      lines = ["EXPLAIN for: #{sql}"]
      rows.each { |row| lines << Array(row).join("|") }
      lines.join("\n")
    end

    # Quote-aware named-bind substitution for both Symbol and String keys,
    # skipping single- and double-quoted SQL literals (with doubled-quote
    # escapes) and `::` casts so `:name` inside SQL strings is never rewritten.
    NAMED_BIND_SCAN = /'(?:''|[^'])*'|"(?:""|[^"])*"|::+|:([a-zA-Z_][a-zA-Z0-9_]*)/.freeze

    def substitute_named_binds(sql, binds)
      return sql unless sql.include?(":")
      sql.gsub(NAMED_BIND_SCAN) do |match|
        name = Regexp.last_match(1)
        if name.nil?
          match
        elsif binds.key?(key_sym = name.to_sym)
          ActiveRecord::Base._escape_sql_bind(binds[key_sym])
        elsif binds.key?(name)
          ActiveRecord::Base._escape_sql_bind(binds[name])
        else
          match
        end
      end
    end

    alias_method :rh_shared_find_by, :find_by

    def find_by(conditions = nil, *args, **kwargs)
      if conditions.is_a?(String) || conditions.is_a?(Array)
        return where(conditions, *args).limit(1).first
      end
      if conditions.nil? && !kwargs.empty?
        return where(kwargs).limit(1).first
      end
      if conditions.is_a?(Hash)
        conds = kwargs.empty? ? conditions : conditions.merge(kwargs)
        return where(conds).limit(1).first
      end
      rh_shared_find_by(conditions)
    end

    def find_by!(conditions = nil, *args, **kwargs)
      result = find_by(conditions, *args, **kwargs)
      raise RecordNotFound.new("Couldn't find #{@model.name}", @model.name, @model.primary_key) if result.nil?
      result
    end

    def first_or_initialize(attrs = nil, &block)
      found = first
      return found unless found.nil?
      merged = scope_attributes
      merged = merged.merge(attrs) if attrs.is_a?(Hash)
      rec = @model.new(merged)
      yield(rec) if block_given?
      rec
    end

    def extending(*modules, &block)
      rel = spawn
      modules.flatten.each { |m| rel.extend(m) }
      rel.extend(Module.new(&block)) if block_given?
      rel
    end

    # Rails' `FinderMethods#first(limit = nil)` and `#last(limit = nil)`:
    # the shared runtime splits counted forms into `first_n` / `last_n` for
    # strict targets, while dynamic call sites and tests invoke `first(n)` /
    # `last(n)` directly on CRuby.
    alias_method :rh_shared_first, :first

    def first(limit = nil)
      limit.nil? ? rh_shared_first : first_n(limit)
    end

    alias_method :rh_shared_last, :last

    def last(limit = nil)
      limit.nil? ? rh_shared_last : last_n(limit)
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
      if cols.any? { |col| col.is_a?(Arel::Nodes::Node) }
        mapped = cols.map do |c|
          if c.is_a?(Arel::Nodes::Node) && !c.is_a?(Arel::Nodes::SqlLiteral)
            Arel::Nodes::SqlLiteral.new(c.respond_to?(:to_sql) ? c.to_sql : c.to_s)
          else
            c
          end
        end
        return pluck_sql(mapped)
      end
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
      decoders = columns.each_with_index.map do |col, idx|
        target_model, target_col = _cruby_pluck_decoder(col)
        col_type = if target_col.is_a?(Symbol)
          table_name = target_model.respond_to?(:table_name) ? target_model.table_name : nil
          _cruby_column_type(target_model, table_name, target_col)
        end
        row_key = unambiguous ? plain_keys[idx] : "v#{idx}"
        [target_model, target_col, col_type, row_key]
      end
      if columns.length == 1
        target_model, target_col, col_type, first_key = decoders[0]
        return rows.map { |row| _cruby_decode_plucked_typed(target_model, target_col, col_type, row[first_key]) }
      end
      ncols = columns.length
      rows.map do |row|
        values = Array.new(ncols)
        i = 0
        while i < ncols
          target_model, target_col, col_type, row_key = decoders[i]
          values[i] = _cruby_decode_plucked_typed(target_model, target_col, col_type, row[row_key])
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
      return condition unless condition.is_a?(Hash) && !condition.empty?
      if @model.respond_to?(:reflect_on_association)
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
        condition = rewritten if rewritten
      end
      _expand_association_conditions(condition)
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
      if block
        to_a.find(*args, &block)
      elsif args.length == 1
        rh_shared_find(args[0])
      elsif args.length > 1
        rh_shared_find(args)
      else
        rh_shared_find(nil)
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
      saved_rel = if !owner_id.nil? && !owner.nil? && !assoc_name.nil? && owner.instance_variable_defined?(:@__rh_assoc_relations)
        rels = owner.instance_variable_get(:@__rh_assoc_relations)
        rels.is_a?(Hash) ? rels[assoc_name] : nil
      end
      rel = if owner_id.nil?
        base.none
      elsif saved_rel
        saved_rel.unloaded_spawn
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
      if conditions.is_a?(Array)
        return conditions.map { |c| build(c, &block) }
      end
      attrs = scope_attributes.merge(conditions || {})
      if @__assoc_owner && @__assoc_name
        hold_method = :"__hold_#{@__assoc_name}"
        owner_unsaved = @__assoc_owner.respond_to?(:new_record?) && @__assoc_owner.new_record?
        if owner_unsaved && !@__assoc_owner.respond_to?(hold_method)
          raise NotImplementedError,
            "build through a detached association on unsaved #{@__assoc_owner.class}##{@__assoc_name} requires association holding"
        end
        if !owner_unsaved && @__assoc_fk && @__assoc_owner.respond_to?(:_primary_key_value)
          attrs.delete(@__assoc_fk.to_s)
          attrs[@__assoc_fk] = @__assoc_owner._primary_key_value
        end
        if @__assoc_type_col
          attrs.delete(@__assoc_type_col.to_s)
          attrs[@__assoc_type_col] = @__assoc_type_val
        end
        rec = @model.new(attrs)
        if @inverse_owner && @inverse_name && @inverse_owner.respond_to?(:_set_inverse_from_queries)
          @inverse_owner._set_inverse_from_queries(@inverse_name, [rec])
        elsif @__assoc_owner.respond_to?(:_set_inverse_from_queries)
          @__assoc_owner._set_inverse_from_queries(@__assoc_name, [rec])
        end
        yield rec if block
        if @__assoc_owner.respond_to?(hold_method)
          @__assoc_owner.public_send(hold_method, rec)
        elsif @__assoc_owner.respond_to?(:_seat_inverse_has_many)
          @__assoc_owner._seat_inverse_has_many(@__assoc_name, rec)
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

    def _create_through_assoc(conditions, bang, &block)
      if conditions.is_a?(Array)
        return conditions.map { |c| _create_through_assoc(c, bang, &block) }
      end
      if @__assoc_owner && @__assoc_owner.respond_to?(:new_record?) && @__assoc_owner.new_record?
        raise ActiveRecord::RecordNotSaved, "You cannot call create unless the parent is saved"
      end
      rec = build(conditions, &block)
      saved = false
      rec.instance_variable_set(:@__rh_creating_through_assoc, [@__assoc_owner, @__assoc_name]) if @__assoc_owner && @__assoc_name
      begin
        saved = bang ? (rec.save!; true) : !!rec.save
      ensure
        rec.remove_instance_variable(:@__rh_creating_through_assoc) if rec.instance_variable_defined?(:@__rh_creating_through_assoc)
        if saved && @__assoc_owner && @__assoc_name
          loaded_iv = :"@#{@__assoc_name}_loaded"
          cache_iv = :"@#{@__assoc_name}_cache"
          if @__assoc_owner.instance_variable_defined?(loaded_iv) && @__assoc_owner.instance_variable_get(loaded_iv)
            cache = @__assoc_owner.instance_variable_defined?(cache_iv) ? @__assoc_owner.instance_variable_get(cache_iv) : nil
            if cache.is_a?(ActiveRecord::Associations::CollectionProxy)
              Array.instance_method(:push).bind_call(cache, rec) unless cache.any? { |r| r.equal?(rec) }
            elsif cache.is_a?(Array)
              unless cache.any? { |r| r.equal?(rec) }
                if cache.frozen?
                  @__assoc_owner.instance_variable_set(cache_iv, cache + [rec])
                else
                  cache << rec
                end
              end
            end
          end
        elsif !saved && bang
          if @__assoc_owner && @__assoc_name
            held_iv = :"@__held_#{@__assoc_name}"
            if @__assoc_owner.instance_variable_defined?(held_iv)
              held = @__assoc_owner.instance_variable_get(held_iv)
              held.reject! { |r| r.equal?(rec) } if held.is_a?(Array) && !held.frozen?
            end
          end
          @records = @records.reject { |r| r.equal?(rec) } if @records.is_a?(Array)
        elsif !(@__assoc_owner && @__assoc_name)
          unload_records
        end
      end
      rec
    end
    private :_create_through_assoc

    def create(conditions = {}, &block)
      _create_through_assoc(conditions, false, &block)
    end

    def create!(conditions = {}, &block)
      _create_through_assoc(conditions, true, &block)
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

    def _expand_association_conditions(hash)
      cols = @model.schema_columns
      changed = false
      out = {}
      hash.each do |k, v|
        ksym = k.to_sym
        if !cols.include?(ksym) && !v.is_a?(Hash)
          type_col = :"#{ksym}_type"
          id_col = :"#{ksym}_id"
          if cols.include?(type_col) && cols.include?(id_col)
            if v.is_a?(ActiveRecord::Base)
              changed = true
              out[type_col] = v.class.name
              out[id_col] = v._primary_key_value
            elsif v.nil?
              changed = true
              out[type_col] = nil
              out[id_col] = nil
            elsif v.is_a?(Array) && !v.empty? && v.all? { |item| item.is_a?(ActiveRecord::Base) }
              types = v.map { |item| item.class.name }.uniq
              if types.length == 1
                changed = true
                out[type_col] = types[0]
                out[id_col] = v.map(&:_primary_key_value)
              else
                out[k] = v
              end
            else
              out[k] = v
            end
          elsif cols.include?(id_col)
            changed = true
            if v.is_a?(ActiveRecord::Base)
              out[id_col] = v._primary_key_value
            elsif v.is_a?(Array)
              out[id_col] = v.map { |item| item.is_a?(ActiveRecord::Base) ? item._primary_key_value : item }
            else
              out[id_col] = v
            end
          else
            out[k] = v
          end
        else
          out[k] = v
        end
      end
      changed ? out : hash
    end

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
      col_type = if attr_sym.is_a?(Symbol)
        table_name = target_model.respond_to?(:table_name) ? target_model.table_name : nil
        _cruby_column_type(target_model, table_name, attr_sym)
      end
      _cruby_decode_plucked_typed(target_model, attr_sym, col_type, raw)
    end

    def _cruby_decode_plucked_typed(target_model, attr_sym, col_type, raw)
      val = target_model.decode_plucked(attr_sym, raw)
      return nil if val.nil?
      return val if col_type.nil?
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
          if model.respond_to?(:"_preload_batch_#{name}") && !model.respond_to?(:"_preload_scoped_#{name}?")
            out = preload_scoped_direct_children(group, refl, name, loaded_m, setter_m, target_m, scope)
          elsif refl.macro == :has_one
            # Not read through its reader, which answers a record already found without `scope:`.
            raise NotImplementedError, "Preloader scope: is not supported for has_one :#{name}, which has a scope, `as:` or `through:` of its own"
          else
            # Scoped association (e.g. `has_many :active_cards, -> { ... }`):
            # merge the preloader scope onto the association's relation (or
            # CollectionProxy's underlying `_relation`) when available;
            # otherwise fall back to the batched FK query.
            assoc_relation = lambda do |val|
              if val.is_a?(ActiveRecord::Relation)
                val
              elsif val.respond_to?(:_relation) && val._relation.is_a?(ActiveRecord::Relation)
                val._relation
              else
                nil
              end
            end
            unloaded_persisted = group.reject { |r| r.public_send(loaded_m) || r._primary_key_value.nil? }
            sample_rel = unloaded_persisted.empty? ? nil : assoc_relation.call(unloaded_persisted[0].public_send(name))
            if sample_rel.is_a?(ActiveRecord::Relation)
              fk = refl.foreign_key.to_sym
              fk_str = fk.to_s
              where_cols = sample_rel.instance_variable_get(:@where_cols)
              sel_includes_fk = lambda do |rel_sel|
                rel_sel.nil? || rel_sel.include?("*") || rel_sel.match?(/\b#{Regexp.escape(fk_str)}\b/)
              end
              can_batch = refl.macro == :has_many &&
                refl.options[:through].nil? &&
                refl.options[:as].nil? &&
                refl.options[:primary_key].nil? &&
                !sample_rel.instance_variable_get(:@opaque_wheres) &&
                sample_rel.instance_variable_get(:@limit).nil? &&
                sample_rel.instance_variable_get(:@offset).nil? &&
                sample_rel.instance_variable_get(:@groups).empty? &&
                sample_rel.instance_variable_get(:@havings).empty? &&
                scope.instance_variable_get(:@limit).nil? &&
                scope.instance_variable_get(:@offset).nil? &&
                scope.instance_variable_get(:@groups).empty? &&
                scope.instance_variable_get(:@havings).empty? &&
                sel_includes_fk.call(sample_rel.instance_variable_get(:@select_sql)) &&
                sel_includes_fk.call(scope.instance_variable_get(:@select_sql)) &&
                where_cols.is_a?(Array) &&
                where_cols.count { |cols| cols.length == 1 && cols[0] == fk_str } == 1 &&
                where_cols.none? { |cols| cols.length > 1 && cols.include?(fk_str) }

              if can_batch
                ids = unloaded_persisted.map(&:_primary_key_value).uniq
                batched_rel = sample_rel.unscope(where: fk)
                batched_rel.instance_variable_set(:@inverse_owner, nil)
                batched_rel.instance_variable_set(:@inverse_name, nil)
                fetched = ids.any? ? batched_rel.where(fk => ids).merge(scope).to_a : []
                grouped = {}
                fetched.each do |rec|
                  k = rec.respond_to?(fk) ? rec.public_send(fk) : rec[fk]
                  (grouped[k] ||= []) << rec
                end
                out.concat(fetched)
                group.each do |r|
                  if r.public_send(loaded_m)
                    out.concat(r.public_send(target_m)) if r.respond_to?(target_m)
                  elsif r._primary_key_value.nil?
                    r.public_send(setter_m, [])
                  else
                    r.public_send(setter_m, grouped[r._primary_key_value] || [])
                  end
                end
              else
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
                    rel = r.equal?(unloaded_persisted[0]) ? sample_rel : assoc_relation.call(r.public_send(name))
                    rows = rel.is_a?(ActiveRecord::Relation) ? rel.merge(scope).to_a : []
                    r.public_send(setter_m, refl.macro == :has_many ? rows : rows.first)
                    out.concat(rows)
                  end
                end
              end
            else
              out = preload_scoped_direct_children(group, refl, name, loaded_m, setter_m, target_m, scope)
            end
          end
        end

        # Rails' Preloader applies `scope:` only at the root association; child
        # branches preload via each nested association's own target model.
        Preloading.records(out, [nested]) if !nested.nil? && !out.empty?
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

    # O(N) CRuby replacement for shared `Preloading.records`: groups records
    # by class in one pass instead of `records.take(i).any?` (O(N^2)).
    if defined?(ActiveRecord::Preloading)
      module ::ActiveRecord::Preloading
        def self.records(records, specs)
          return nil if records.nil? || records.empty?
          if records.length == 1
            records[0]._preload_as_group(records, specs)
            return nil
          end
          grouped = records.group_by(&:class)
          grouped.each_value do |group|
            group[0]._preload_as_group(group, specs)
          end
          nil
        end
      end
    end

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
        @_relation_source = relation
      end

      # Built before the proxy is frozen: it could not be kept after, and a `reset` would be lost with it.
      def freeze
        _relation
        super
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
        if block
          super(*args, &block)
        elsif args.length == 1
          _relation.find(args[0])
        elsif args.length > 1
          _relation.find(args)
        else
          _relation.find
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
        rec = _relation.create(conditions, &block)
        if rec.is_a?(Array)
          rec.each do |r|
            Array.instance_method(:push).bind_call(self, r) if r.respond_to?(:persisted?) && r.persisted? && !any? { |x| x.equal?(r) }
          end
        elsif rec.respond_to?(:persisted?) && rec.persisted? && !any? { |r| r.equal?(rec) }
          Array.instance_method(:push).bind_call(self, rec)
        end
        rec
      end

      def create!(conditions = {}, &block)
        rec = _relation.create!(conditions, &block)
        if rec.is_a?(Array)
          rec.each do |r|
            Array.instance_method(:push).bind_call(self, r) unless any? { |x| x.equal?(r) }
          end
        else
          Array.instance_method(:push).bind_call(self, rec) unless any? { |r| r.equal?(rec) }
        end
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
    # A model may have a `method` column, so the question is Kernel's own.
    KERNEL_METHOD = ::Kernel.instance_method(:method)
    private_constant :KERNEL_METHOD

    # `runtime/active_record/preloading.rb` answers false. Here a record can be given a reader (a stub, `extend`, a method
    # of its singleton class), and so can its class, as the program runs.
    def _reader_replaced?(declarer, reader)
      KERNEL_METHOD.bind_call(self, reader).owner != declarer
    end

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

    alias_method :__rh_shared_transaction_open?, :transaction_open? if method_defined?(:transaction_open?)

    def transaction_open?
      return Db.transaction_open? if @__rh_in_ddl_alter
      respond_to?(:__rh_shared_transaction_open?, true) ? __rh_shared_transaction_open? : Db.transaction_open?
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
        prev_ddl = @__rh_in_ddl_alter
        @__rh_in_ddl_alter = true
        begin
          alter_table(table) {}
        ensure
          @__rh_in_ddl_alter = prev_ddl
        end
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
    alias_method :add_belongs_to, :add_reference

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

  # Expand `where(assoc: record)` hashes on CRuby when `assoc` is not itself a
  # schema column, matching Rails' `PredicateBuilder` for polymorphic
  # (`<assoc>_type` + `<assoc>_id`) and standard `<assoc>_id` associations.
  module RelationRecordHashConditions
    def hash_conditions(hash)
      if hash.is_a?(Hash) && @model.respond_to?(:schema_columns)
        cols = @model.schema_columns
        needs_expand = hash.any? do |k, v|
          !cols.include?(k.to_sym) && (v.is_a?(ActiveRecord::Base) || v.nil?) && cols.include?(:"#{k}_id")
        end
        if needs_expand
          merged = {}
          hash.each do |k, v|
            ksym = k.to_sym
            if !cols.include?(ksym) && (v.is_a?(ActiveRecord::Base) || v.nil?) && cols.include?(:"#{k}_id")
              merged[:"#{k}_type"] = v.nil? ? nil : v.class.base_class.name if cols.include?(:"#{k}_type")
              merged[:"#{k}_id"] = v.nil? ? nil : v._primary_key_value
            else
              merged[k] = v
            end
          end
          return super(merged)
        end
      end
      super
    end
  end
  Relation.prepend(RelationRecordHashConditions)

  # Cache records loaded through an unrefined root `has_many` association
  # `Relation` onto its persisted owner (`owner._preload_<assoc>(rows)`), and
  # invalidate that cache on mutations (`unload_records`) or when a child
  # record is created referencing that owner (covering test-lowered
  # `owner.items.create!` -> `Item.create!(owner: owner)` rewrites). Derived/
  # filtered clones clear `@__assoc_root` in `initialize_copy` so `.where(...)`
  # / `.order(...)` queries never overwrite the owner's full association cache.
  module RelationAssociationRootCaching
    def _attach_association_owner(owner, assoc_name, fk_col = nil, type_col = nil, type_val = nil)
      super
      @__assoc_root = true
      self
    end

    def load_records
      rows = super
      if @__assoc_root && @__assoc_owner && @__assoc_name &&
         @limit.nil? && @offset.nil? &&
         !(@__assoc_owner.respond_to?(:new_record?) && @__assoc_owner.new_record?)
        held_iv = :"@__held_#{@__assoc_name}"
        if @__assoc_owner.instance_variable_defined?(held_iv)
          held = @__assoc_owner.instance_variable_get(held_iv)
          if held.is_a?(Array) && !held.empty? && @__assoc_owner.respond_to?(:_merge_target)
            rows = @__assoc_owner._merge_target(rows, held)
            @records = rows
          end
        end
        preload_m = :"_preload_#{@__assoc_name}"
        if @__assoc_owner.respond_to?(preload_m)
          saved = if @__assoc_owner.instance_variable_defined?(:@__rh_assoc_relations)
            @__assoc_owner.instance_variable_get(:@__rh_assoc_relations)
          end
          unless saved
            saved = {}
            @__assoc_owner.instance_variable_set(:@__rh_assoc_relations, saved)
          end
          saved[@__assoc_name] = unloaded_spawn
          @__assoc_owner.public_send(preload_m, rows)
          auto = if @__assoc_owner.instance_variable_defined?(:@__rh_auto_cached_assocs)
            @__assoc_owner.instance_variable_get(:@__rh_auto_cached_assocs)
          end
          unless auto
            auto = {}
            @__assoc_owner.instance_variable_set(:@__rh_auto_cached_assocs, auto)
          end
          auto[@__assoc_name] = @model
        end
      end
      rows
    end

    def _cached_counter_count
      return nil unless @__assoc_root && @records.nil? && @__assoc_owner && @__assoc_name &&
                        @__assoc_fk && @joins.empty? && @wheres.length <= 1 &&
                        @group.nil? && !@distinct && @limit.nil? && @offset.nil?
      return nil if @__assoc_owner.respond_to?(:new_record?) && @__assoc_owner.new_record?
      return nil unless @model.respond_to?(:_association_counter_caches) &&
                        @model.respond_to?(:_association_foreign_keys) &&
                        @model.respond_to?(:_association_class_names)
      fks = @model._association_foreign_keys
      ccs = @model._association_counter_caches
      classes = @model._association_class_names
      fk_str = @__assoc_fk.to_s
      owner_cls = @__assoc_owner.class
      col = nil
      i = 0
      while i < fks.length
        cc = ccs[i]
        if fks[i] == fk_str && cc && !cc.empty?
          cls_name = classes[i]
          if cls_name.nil? || cls_name.empty? || owner_cls.name == cls_name ||
             (owner_cls.respond_to?(:base_class) && owner_cls.base_class.name == cls_name)
            col = cc.to_sym
            break
          end
        end
        i += 1
      end
      return nil unless col && @__assoc_owner.respond_to?(col)
      base = @__assoc_owner.public_send(col).to_i
      unsaved_m = :"__held_#{@__assoc_name}_unsaved"
      unsaved = @__assoc_owner.respond_to?(unsaved_m) ? @__assoc_owner.public_send(unsaved_m).size : 0
      base + unsaved
    end
    private :_cached_counter_count

    def size
      c = _cached_counter_count
      return c unless c.nil?
      super
    end

    def empty?
      c = _cached_counter_count
      return c == 0 unless c.nil?
      super
    end

    def any?(*args, &block)
      if args.empty? && block.nil?
        c = _cached_counter_count
        return c > 0 unless c.nil?
      end
      super
    end

    def unload_records
      res = super
      if @__assoc_root && @__assoc_owner && @__assoc_name
        @__assoc_owner.instance_variable_set(:"@#{@__assoc_name}_loaded", false)
      end
      res
    end

    def update_all(*args, **kwargs)
      res = kwargs.empty? ? super(*args) : super(*args, **kwargs)
      if @__assoc_owner && @__assoc_name
        @__assoc_owner.instance_variable_set(:"@#{@__assoc_name}_loaded", false)
      end
      res
    end

    def delete_all(*args)
      res = super
      if @__assoc_owner && @__assoc_name
        @__assoc_owner.instance_variable_set(:"@#{@__assoc_name}_loaded", false)
      end
      res
    end

    def destroy_all(*args)
      res = super
      if @__assoc_owner && @__assoc_name
        @__assoc_owner.instance_variable_set(:"@#{@__assoc_name}_loaded", false)
      end
      res
    end

    def initialize_copy(other)
      super
      @__assoc_root = false
    end
  end
  Relation.prepend(RelationAssociationRootCaching)

  # When a `Relation` already holds loaded `@records` (for example after
  # `inverse_of` seating or preloading), `first_n(n)` slices the loaded rows
  # without hitting SQL or unloading `@records`, matching `last_n(n)` and
  # Rails' `Relation#first(n)`.
  module RelationFirstNLoaded
    def first_n(n)
      return @records.first(sql_limit(n)) unless @records.nil?
      super
    end
  end
  Relation.prepend(RelationFirstNLoaded)

  module AutoCachedAssocInvalidation
    def _seat_inverse_has_many(assoc_name, child)
      return nil if child.nil?
      loaded_iv = :"@#{assoc_name}_loaded"
      return nil if instance_variable_defined?(loaded_iv) && instance_variable_get(loaded_iv)
      held_iv = :"@__held_#{assoc_name}"
      held = instance_variable_defined?(held_iv) ? instance_variable_get(held_iv) : nil
      if held.nil?
        held = []
        instance_variable_set(held_iv, held)
      end
      unless held.any? { |c| c.equal?(child) || (!c.new_record? && !child.new_record? && c.id == child.id) }
        held << child
      end
      nil
    end

    def _adjust_loaded_parent_counter_caches(delta)
      klass = self.class
      return unless klass.respond_to?(:_association_counter_caches) &&
                    klass.respond_to?(:_association_names) &&
                    klass.respond_to?(:_association_foreign_keys)
      ccs = klass._association_counter_caches
      names = klass._association_names
      fks = klass._association_foreign_keys
      i = 0
      while i < ccs.length
        cc = ccs[i]
        if cc && !cc.empty?
          cache_iv = :"@#{names[i]}_cache"
          if instance_variable_defined?(cache_iv)
            owner = instance_variable_get(cache_iv)
            fk_iv = :"@#{fks[i]}"
            fk_val = instance_variable_defined?(fk_iv) ? instance_variable_get(fk_iv) : nil
            if owner.is_a?(ActiveRecord::Base) && fk_val && owner.respond_to?(:_primary_key_value) && owner._primary_key_value == fk_val
              cc_iv = :"@#{cc}"
              if owner.instance_variable_defined?(cc_iv)
                cur = owner.instance_variable_get(cc_iv).to_i
                updated = [cur + delta, 0].max
                owner.instance_variable_set(cc_iv, updated)
                if owner.instance_variable_defined?(:@__last_saved_attributes) &&
                   !owner.instance_variable_get(:@__last_saved_attributes).nil?
                  owner.clear_attribute_change(cc.to_s)
                end
              end
            end
          end
        end
        i += 1
      end
    end
    private :_adjust_loaded_parent_counter_caches

    def __track_saved_changes(was_new)
      res = super
      if was_new
        _adjust_loaded_parent_counter_caches(1)
        creating = instance_variable_defined?(:@__rh_creating_through_assoc) ? instance_variable_get(:@__rh_creating_through_assoc) : nil
        instance_variables.each do |iv|
          next unless iv.to_s.end_with?("_cache")
          owner = instance_variable_get(iv)
          next unless owner.is_a?(ActiveRecord::Base)
          next unless owner.instance_variable_defined?(:@__rh_auto_cached_assocs)
          auto = owner.instance_variable_get(:@__rh_auto_cached_assocs)
          next unless auto.is_a?(Hash) && !auto.empty?
          auto.each do |assoc_name, target_klass|
            if is_a?(target_klass)
              next if creating && creating[0].equal?(owner) && creating[1] == assoc_name
              cache_iv = :"@#{assoc_name}_cache"
              if owner.instance_variable_defined?(cache_iv)
                loaded = owner.instance_variable_get(cache_iv)
                next if loaded.is_a?(Array) && loaded.any? { |r| r.equal?(self) }
              end
              owner.instance_variable_set(:"@#{assoc_name}_loaded", false)
            end
          end
        end
      end
      res
    end

    def destroy
      was_persisted = persisted?
      res = super
      _adjust_loaded_parent_counter_caches(-1) if was_persisted && destroyed?
      res
    end
  end
  Base.prepend(AutoCachedAssocInvalidation)

  class Relation
    def create_with(value)
      rel = spawn
      if value.nil?
        rel.instance_variable_set(:@scope_attributes, {})
      elsif value.is_a?(Hash)
        merged = rel.scope_attributes.dup
        value.each { |k, v| merged[k.to_sym] = v }
        rel.instance_variable_set(:@scope_attributes, merged)
      end
      rel
    end
  end

  class Base
    def self.create_with(value)
      all.create_with(value)
    end
  end
end
