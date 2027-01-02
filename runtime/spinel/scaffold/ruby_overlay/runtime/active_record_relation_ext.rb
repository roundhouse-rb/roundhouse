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
      return vals.join(separator) if vals.is_a?(Array) && vals.all?(Integer)
      out = []
      vals.each do |v|
        v = v._primary_key_value if v.is_a?(ActiveRecord::Base)
        out << ActiveRecord.adapter.escape_value(v)
      end
      out.join(separator)
    end

    # Public, as the shared method it replaces is.
    public

    # Fast-path homogeneous in-range Integer arrays in `list_predicate` before
    # the shared implementation allocates an intermediate mapped Array and calls
    # `column_bound_value` per element. Non-Array inputs, UUID columns, records,
    # nils, Ranges, Strings, and out-of-range Integers fall through unchanged.
    alias_method :rh_shared_list_predicate, :list_predicate

    def list_predicate(col, qcol, val)
      if val.instance_of?(Array)
        snap = val.frozen? ? val : val.dup
        return "1=0" if snap.empty?
        unless uuid_query_column?(col)
          limit = integer_query_limit(col)
          if limit > 0
            max = limit == 4 ? 2147483647 : 9223372036854775807
            min = -max - 1
            return "#{qcol} IN (#{snap.join(", ")})" if snap.all? { |x| x.instance_of?(Integer) && x >= min && x <= max }
          elsif snap.all? { |x| x.instance_of?(Integer) }
            return "#{qcol} IN (#{snap.join(", ")})"
          end
        end
        return rh_shared_list_predicate(col, qcol, snap)
      end
      rh_shared_list_predicate(col, qcol, val)
    end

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
        return "#{qcol} IN (#{vals.join(", ")})" if vals.all? { |x| x.instance_of?(Integer) && x >= min && x <= max }
      end
      rh_shared_integer_list_predicate(qcol, vals, limit)
    end

    # Rails' FROZEN_EMPTY_ARRAY / FROZEN_EMPTY_HASH: what a relation answers
    # for a list or scope-attributes hash nothing was added to.
    NO_LIST = [].freeze
    NO_HASH = {}.freeze

    # A page builds about ten relations, and most of a relation's twelve lists are never written. All start from
    # one empty list, marked shared as `spawn` marks a fork's, so the first write to a list copies it (`own_wheres`,
    # `own_orders`, …). `@annotations`, `@hash_columns`, and `@scope_attributes` are replaced on write, never mutated.
    def _start_lists
      @wheres = @where_cols = @where_null = @joins = @orders = @groups = NO_LIST
      @havings = @ctes = @includes = @references = @annotations = @hash_columns = NO_LIST
      @scope_attributes = NO_HASH
      share_lists
    end

    # The values a scope gives the records built in it. Merged with what a record is given itself, it keeps both: Rails
    # assigns the scope's first, and then the given ones in the order given (`pairs`: where a name is given twice, as a
    # String and as a Symbol). `owner_keys` names the columns that have the owner of the list the records are built in.
    class ScopeValues < Hash
      attr_accessor :scope, :given, :pairs, :owner_keys

      def merge(*others)
        given = others.first
        return super if others.length != 1 || block_given? || !given.respond_to?(:to_hash)
        merged = ScopeValues.new.update(self)
        merged.scope = self
        merged.owner_keys = owner_keys
        merged.given = []
        given = given.to_hash
        given.each do |name, value|
          name = name.to_s.to_sym
          merged.given.delete(name)
          merged.given << name
          merged[name] = value
        end
        merged.pairs = given.map { |name, value| [name.to_s.to_sym, value] } if merged.given.length != given.length
        merged
      end
    end

    def scope_attributes
      return @scope_attributes if @scope_attributes.empty?
      values = ScopeValues.new.update(@scope_attributes)
      values.owner_keys = [@owner_key, @owner_type].compact unless list_owner.nil?
      values
    end

    def copy_scope_attributes(attrs)
      return NO_HASH if attrs.nil? || attrs.empty?
      attrs.dup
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
        return where(conditions, *args).take
      end
      if conditions.nil? && !kwargs.empty?
        return where(kwargs).take
      end
      if conditions.is_a?(Hash)
        conds = kwargs.empty? ? conditions : conditions.merge(kwargs)
        return where(conds).take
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
      rec = new_in_scope(attrs.is_a?(Hash) ? attrs : {})
      yield(rec) if block_given?
      start_in_list(rec)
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

    alias_method :rh_shared_take, :take

    def take(limit = nil)
      return rh_shared_take if limit.nil?
      n = sql_limit(limit)
      raise ArgumentError, "attempt to take negative size" if n < 0
      loaded = @records
      return loaded.take(n) unless loaded.nil?
      return [] if n == 0
      limit(n).to_a
    end

    # Rails' `Calculations#pluck`: decode table-qualified column specs such as
    # `"columns.work"` or `"\"columns\".\"work\""` through the owning table's
    # model (`Column.decode_plucked(:work, raw)`) so SQLite boolean/temporal/JSON
    # columns from joined tables return typed Ruby values (`true`/`false`, etc.)
    # rather than raw `1`/`0` integers.
    QUALIFIED_COLUMN_RE = /\A[a-zA-Z_][a-zA-Z0-9_]*\.[a-zA-Z_][a-zA-Z0-9_]*\z/.freeze
    PLUCK_DECODE_PROBE = '["__rh_probe__"]'.freeze

    alias_method :rh_shared_pluck, :pluck

    def pluck(*cols)
      return [] if @null
      if cols.any? { |col| col.is_a?(Arel::Nodes::Node) || written_projection?(col) }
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
      sql = projected_sql(projections.join(", "), @distinct, @orders)
      decoders = columns.each_with_index.map do |col, idx|
        row_key = unambiguous ? plain_keys[idx] : "v#{idx}"
        _cruby_build_pluck_decoder(col, row_key)
      end
      ncols = columns.length
      if defined?(SqliteAdapter) && ActiveRecord.adapter == SqliteAdapter && defined?(Db) && Db.respond_to?(:_fetch_rows_with_meta)
        rows, stmt_cols, types = Db._fetch_rows_with_meta(sql)
        if stmt_cols.length == ncols
          return _cruby_decode_positional_rows(rows, decoders, types, ncols)
        end
      end
      rows = ActiveRecord.adapter.select_rows(sql)
      if ncols == 1
        target_model, target_col, col_type, first_key, raw_pass = decoders[0]
        return raw_pass ? rows.map { |row| row[first_key] } : rows.map { |row| _cruby_decode_plucked_typed(target_model, target_col, col_type, row[first_key]) }
      end
      rows.map do |row|
        values = Array.new(ncols)
        i = 0
        while i < ncols
          d = decoders[i]
          v = row[d[3]]
          values[i] = d[4] ? v : _cruby_decode_plucked_typed(d[0], d[1], d[2], v)
          i += 1
        end
        values
      end
    end

    alias_method :rh_shared_sql_projection_width, :sql_projection_width

    # Byte-scanning CRuby override of `sql_projection_width`: avoids allocating
    # a 1-character String per byte of multi-KB SQL projection expressions and
    # short-circuits single non-wildcard projections in O(1) C `include?`.
    # Restricts byte scanning to UTF-8 / US-ASCII / BINARY so encodings whose
    # multibyte trail bytes overlap ASCII delimiters (e.g. Shift_JIS) use the
    # shared character-by-character scanner.
    def sql_projection_width(sql)
      enc = sql.encoding
      return rh_shared_sql_projection_width(sql) unless enc == Encoding::UTF_8 || enc == Encoding::US_ASCII || enc == Encoding::ASCII_8BIT
      return 1 if !sql.include?(",") && !sql.include?("*")
      width = 0
      depth = 0
      quote = 0
      start = 0
      i = 0
      n = sql.bytesize
      while i < n
        b = sql.getbyte(i)
        if quote != 0
          quote = 0 if b == quote
        elsif b == 39 || b == 34 || b == 96 # ' " `
          quote = b
        elsif b == 40 || b == 91 # ( [
          depth += 1
        elsif b == 41 || b == 93 # ) ]
          depth -= 1
        elsif b == 44 && depth == 0 # ,
          width += sql_item_width(sql.byteslice(start, i - start).strip)
          start = i + 1
        end
        i += 1
      end
      width + sql_item_width(sql.byteslice(start, n - start).strip)
    end

    def _cruby_build_pluck_decoder(col, row_key, allow_probe: true)
      target_model, target_col = _cruby_pluck_decoder(col)
      col_type = if target_col.is_a?(Symbol)
        table_name = target_model.respond_to?(:table_name) ? target_model.table_name : nil
        _cruby_column_type(target_model, table_name, target_col)
      end
      custom_decode = if target_model.method(:decode_plucked).owner == ActiveRecord::Base.singleton_class
        false
      elsif target_model.respond_to?(:_rh_decode_plucked_cols) &&
            target_model.respond_to?(:_rh_decode_plucked_as_written) &&
            target_model.method(:decode_plucked) == target_model.method(:_rh_decode_plucked_as_written)
        !target_col.nil? && target_model._rh_decode_plucked_cols.key?(target_col)
      elsif !allow_probe || col_type == :json || col_type == :jsonb || col_type == :hstore ||
            (target_model.respond_to?(:schema_json_coder_columns) && target_model.schema_json_coder_columns.include?(target_col))
        true
      else
        begin
          !target_model.decode_plucked(target_col, PLUCK_DECODE_PROBE).equal?(PLUCK_DECODE_PROBE)
        rescue StandardError
          true
        end
      end
      raw_pass = !custom_decode && col_type != :boolean && col_type != :datetime && col_type != :date && col_type != :decimal
      [target_model, target_col, col_type, row_key, raw_pass]
    end
    private :_cruby_build_pluck_decoder

    def _cruby_decode_positional_rows(rows, decoders, types, ncols)
      n = rows.length
      return [] if n == 0
      is_blob = Array.new(ncols) { |idx| ct = types && types[idx]; !!(ct && ct.to_s.casecmp?("blob")) }
      out = Array.new(n)
      if ncols == 1
        target_model, target_col, col_type, _row_key, raw_pass = decoders[0]
        blob0 = is_blob[0]
        r = 0
        if raw_pass
          while r < n
            v = rows[r][0]
            if v.is_a?(String) && v.encoding == Encoding::BINARY && !blob0
              utf8 = v.dup.force_encoding(Encoding::UTF_8)
              v = utf8 if utf8.valid_encoding?
            end
            out[r] = v
            r += 1
          end
        else
          while r < n
            v = rows[r][0]
            if v.is_a?(String) && v.encoding == Encoding::BINARY && !blob0
              utf8 = v.dup.force_encoding(Encoding::UTF_8)
              v = utf8 if utf8.valid_encoding?
            end
            out[r] = _cruby_decode_plucked_typed(target_model, target_col, col_type, v)
            r += 1
          end
        end
        return out
      end
      all_raw = decoders.all? { |d| d[4] }
      r = 0
      if all_raw
        while r < n
          raw = rows[r]
          values = Array.new(ncols)
          i = 0
          while i < ncols
            v = raw[i]
            if v.is_a?(String) && v.encoding == Encoding::BINARY && !is_blob[i]
              utf8 = v.dup.force_encoding(Encoding::UTF_8)
              v = utf8 if utf8.valid_encoding?
            end
            values[i] = v
            i += 1
          end
          out[r] = values
          r += 1
        end
      else
        while r < n
          raw = rows[r]
          values = Array.new(ncols)
          i = 0
          while i < ncols
            v = raw[i]
            if v.is_a?(String) && v.encoding == Encoding::BINARY && !is_blob[i]
              utf8 = v.dup.force_encoding(Encoding::UTF_8)
              v = utf8 if utf8.valid_encoding?
            end
            d = decoders[i]
            values[i] = d[4] ? v : _cruby_decode_plucked_typed(d[0], d[1], d[2], v)
            i += 1
          end
          out[r] = values
          r += 1
        end
      end
      out
    end
    private :_cruby_decode_positional_rows

    alias_method :rh_shared_pluck_sql, :pluck_sql

    def pluck_sql(cols)
      unless defined?(SqliteAdapter) && ActiveRecord.adapter == SqliteAdapter && defined?(Db) && Db.respond_to?(:_fetch_rows_with_meta)
        return rh_shared_pluck_sql(cols)
      end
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
          plain["v#{index}"] = col
          expected += 1
        end
      end
      sql = projected_sql(projections.join(", "), @distinct, @orders)
      rows, stmt_cols, types = Db._fetch_rows_with_meta(sql)
      return [] if rows.empty?
      ncols = stmt_cols.length
      unique_cols = stmt_cols.uniq.length
      if ncols < expected || unique_cols < expected
        raise ArgumentError, "pluck expected #{expected} columns but the row has #{unique_cols}: result columns share a name, give them distinct names with AS"
      end
      decoders = Array.new(ncols) do |idx|
        name = stmt_cols[idx]
        col_spec = plain.key?(name) ? plain[name] : name
        _cruby_build_pluck_decoder(col_spec, name, allow_probe: false)
      end
      _cruby_decode_positional_rows(rows, decoders, types, ncols)
    end

    alias_method :rh_shared_count_rows, :count_rows
    alias_method :rh_shared_probe_existence, :probe_existence

    def count_rows(sql)
      unless defined?(SqliteAdapter) && ActiveRecord.adapter == SqliteAdapter && defined?(Db) && Db.respond_to?(:prepare)
        return rh_shared_count_rows(sql)
      end
      stmt = Db.prepare(sql)
      begin
        Db.step?(stmt) ? Db.column_int(stmt, 0) : 0
      ensure
        Db.finalize(stmt)
      end
    end

    def probe_existence(n)
      return 0 if @null
      return 0 if @limit == 0
      unless defined?(SqliteAdapter) && ActiveRecord.adapter == SqliteAdapter && defined?(Db) && Db.respond_to?(:prepare)
        return rh_shared_probe_existence(n)
      end
      stmt = Db.prepare(bound_exists_sql(n))
      found = 0
      begin
        found += 1 while found < n && Db.step?(stmt)
      ensure
        Db.finalize(stmt)
      end
      found
    end

    def _cruby_group_casts
      @groups.map { |g| schema_group_column(g) }
    end
    private :_cruby_group_casts

    def _cruby_decode_group_rows(sql, val_col_name, val_mode, cast_val_col = nil)
      rows, stmt_cols, types = Db._fetch_rows_with_meta(sql)
      return {} if rows.empty?
      group_casts = _cruby_group_casts
      gcount = @groups.length
      g_indices = Array.new(gcount) { |idx| stmt_cols.rindex("__rh_group_#{idx}") }
      v_idx = stmt_cols.rindex(val_col_name)
      return nil if v_idx.nil? || g_indices.any?(&:nil?)
      is_blob = Array.new(stmt_cols.length) { |idx| ct = types && types[idx]; !!(ct && ct.to_s.casecmp?("blob")) }
      out = {}
      n = rows.length
      r = 0
      while r < n
        raw = rows[r]
        if gcount == 1
          gi = g_indices[0]
          gv = raw[gi]
          if gv.is_a?(String) && gv.encoding == Encoding::BINARY && !is_blob[gi]
            utf8 = gv.dup.force_encoding(Encoding::UTF_8)
            gv = utf8 if utf8.valid_encoding?
          end
          gc = group_casts[0]
          key = gc.nil? ? gv : cast_schema_value(@model.decode_plucked(gc, gv), gc)
        else
          key = Array.new(gcount)
          j = 0
          while j < gcount
            gi = g_indices[j]
            gv = raw[gi]
            if gv.is_a?(String) && gv.encoding == Encoding::BINARY && !is_blob[gi]
              utf8 = gv.dup.force_encoding(Encoding::UTF_8)
              gv = utf8 if utf8.valid_encoding?
            end
            gc = group_casts[j]
            key[j] = gc.nil? ? gv : cast_schema_value(@model.decode_plucked(gc, gv), gc)
            j += 1
          end
        end
        vv = raw[v_idx]
        if vv.is_a?(String) && vv.encoding == Encoding::BINARY && !is_blob[v_idx]
          utf8 = vv.dup.force_encoding(Encoding::UTF_8)
          vv = utf8 if utf8.valid_encoding?
        end
        out[key] = case val_mode
        when :int then vv.to_i
        when :float then vv.to_f
        when :sum_auto then vv.nil? ? 0 : (vv.is_a?(Integer) || vv.is_a?(BigDecimal) ? vv : vv.to_f)
        when :extreme then cast_val_col.nil? ? vv : cast_schema_value(@model.decode_plucked(cast_val_col, vv), cast_val_col)
        else vv
        end
        r += 1
      end
      out
    end
    private :_cruby_decode_group_rows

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

    def unscope_where!
      @wheres = NO_LIST
      @where_cols = NO_LIST
      @where_null = NO_LIST
      @shared_wheres = true
      @opaque_wheres = false
      @scope_attributes = NO_HASH
      @null = @none
      push_where_cols("(1 = 0)", [], true) if @none
      unload_records
      self
    end

    def unscope_cruby_part!(part)
      case part
      when :where
        unscope_where!
      when :order
        @orders = NO_LIST
        @shared_orders = true
        unload_records
      when :limit, :offset
        unscope_part!(part)
      when :group
        @groups = NO_LIST
        @shared_groups = true
        unload_records
      when :having
        @havings = NO_LIST
        @shared_havings = true
        unload_records
      when :select
        @select_sql = nil
        unload_records
      when :distinct
        @distinct = false
        unload_records
      when :joins
        @joins = NO_LIST
        @shared_joins = true
        unload_records
      when :includes, :preload, :eager_load
        @includes = NO_LIST
        @shared_includes = true
        unload_records
      when :from
        @from = nil
        @from_name = nil
        unload_records
      when :lock
        @lock_clause = ""
        unload_records
      when :readonly
        @readonly = false
        unload_records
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

    # The scale of the decimal column an aggregate names, `false` when it names none.
    def _decimal_aggregate_scale(expr)
      column = extreme_cast_column(expr.to_s)
      return false if column.nil? || !@model.schema_decimal_columns.include?(column)
      @model.schema_decimal_scales[column]
    end
    private :_decimal_aggregate_scale

    alias_method :rh_shared_cast_schema_value, :cast_schema_value

    def cast_schema_value(value, column)
      unless value.nil? || column.nil? || !@model.schema_decimal_columns.include?(column)
        return ActiveSupport.cast_decimal_column(value, @model.schema_decimal_scales[column])
      end
      rh_shared_cast_schema_value(value, column)
    end
    private :cast_schema_value

    def sum(*args, &block)
      return to_a.sum(*args, &block) if block
      return to_a.sum if args.empty?
      expr = args[0]
      scale = _decimal_aggregate_scale(expr)
      return _float_sum(expr) if scale == false
      return _float_sum(expr).transform_values { |value| ActiveSupport.cast_decimal_column(value, scale) } if @groups.length > 0
      ActiveSupport.cast_decimal_column(@null ? 0 : _raw_sum(expr) || 0, scale)
    end

    def sum_decimal(expr)
      sum(expr)
    end

    # Not `_float_sum`: SQLite adds whole decimals as an Integer, whose last digits a Float drops.
    def _raw_sum(expr)
      unless defined?(SqliteAdapter) && ActiveRecord.adapter == SqliteAdapter && defined?(Db) && Db.respond_to?(:prepare)
        row = ActiveRecord.adapter.select_rows(sum_sql(expr))[0]
        return row && row["n"]
      end
      stmt = Db.prepare(sum_sql(expr))
      begin
        Db.step?(stmt) ? Db.column_decimal_opt(stmt, 0) : nil
      ensure
        Db.finalize(stmt)
      end
    end
    private :_raw_sum

    def _float_sum(expr)
      if @groups.length > 0
        return {} if @null
        return grouped_sum(expr, false)
      end
      return 0.0 if @null
      if defined?(SqliteAdapter) && ActiveRecord.adapter == SqliteAdapter && defined?(Db) && Db.respond_to?(:prepare)
        stmt = Db.prepare(sum_sql(expr))
        begin
          return Db.step?(stmt) ? Db.column_float(stmt, 0) : 0.0
        ensure
          Db.finalize(stmt)
        end
      end
      rh_shared_sum(expr)
    end
    private :_float_sum

    alias_method :rh_shared_average, :average

    # A decimal column's average is a BigDecimal, as the column's values are.
    def average(expr)
      value = rh_shared_average(expr)
      return value if value.nil? || !defined?(BigDecimal) || !@model.schema_decimal_columns.include?(extreme_cast_column(expr.to_s))
      BigDecimal(value, Float::DIG + 1)
    end

    def sum_integer(expr)
      if @groups.length > 0
        return {} if @null
        return grouped_sum(expr, true)
      end
      return 0 if @null
      if defined?(SqliteAdapter) && ActiveRecord.adapter == SqliteAdapter && defined?(Db) && Db.respond_to?(:prepare)
        stmt = Db.prepare(sum_sql(expr))
        begin
          return Db.step?(stmt) ? Db.column_int(stmt, 0) : 0
        ensure
          Db.finalize(stmt)
        end
      end
      rh_shared_sum_integer(expr)
    end

    def grouped_sum(expr, integer_only)
      sql = grouped_aggregate_sql("SUM", expr)
      alias_name = grouped_alias("SUM", expr)
      if defined?(SqliteAdapter) && ActiveRecord.adapter == SqliteAdapter && defined?(Db) && Db.respond_to?(:_fetch_rows_with_meta)
        fast = _cruby_decode_group_rows(sql, alias_name, integer_only ? :int : :sum_auto)
        return fast unless fast.nil?
      end
      grouped = {}
      ActiveRecord.adapter.select_rows(sql).each do |row|
        raw = row[alias_name]
        grouped[grouped_key(row)] = integer_only || raw.nil? ? raw.to_i : raw.is_a?(Integer) || raw.is_a?(BigDecimal) ? raw : raw.to_f
      end
      grouped
    end
    private :grouped_sum

    alias_method :rh_shared_group_count, :group_count
    alias_method :rh_shared_group_sum, :group_sum
    alias_method :rh_shared_group_sum_integer, :group_sum_integer
    alias_method :rh_shared_group_count_of, :group_count_of
    alias_method :rh_shared_extreme, :extreme

    def extreme(expr, function)
      if (defined?(Arel::Nodes::SqlLiteral) && expr.is_a?(Arel::Nodes::SqlLiteral)) ||
         (expr.is_a?(String) && expr.match?(/\A[A-Za-z_][A-Za-z0-9_]*\s*\([^;]*\)\z/))
        return {} if @null && @groups.length > 0
        return nil if @null
        raw = expr.to_s
        return grouped_extreme(raw, function, raw_expr: true) if @groups.length > 0
        projection = "#{function}(#{raw}) AS value"
        projection = "#{@select_sql}, #{projection}" if @havings.length > 0 && !@select_sql.nil?
        scoped = reselect(projection)
        scoped.clear_ordering
        rows = ActiveRecord.adapter.select_rows(scoped.bound_sql)
        return nil if rows.length == 0
        rows[0]["value"]
      else
        rh_shared_extreme(expr, function)
      end
    end
    private :extreme

    alias_method :rh_shared_grouped_extreme, :grouped_extreme

    def group_count
      return {} if @null
      unless defined?(SqliteAdapter) && ActiveRecord.adapter == SqliteAdapter && defined?(Db) && Db.respond_to?(:_fetch_rows_with_meta)
        return rh_shared_group_count
      end
      windowed = !(@limit.nil? && @offset.nil?)
      if @distinct && windowed && !@select_sql.nil?
        raise NotImplementedError, "a grouped count of a distinct select with a limit"
      end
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
          inner = @wheres.length > 0 ? "#{inner} AND #{clause}" : "#{inner} WHERE #{clause}"
        end
        "SELECT #{group_names}, COUNT(*) AS count_all FROM (#{inner}) AS __rh_gc GROUP BY #{group_names}"
      else
        proj = @select_sql.nil? ? "#{projection}, COUNT(*) AS count_all" : "#{@select_sql}, #{projection}, COUNT(*) AS count_all"
        append_window(append_group_having(
          append_join_where("#{cte_prefix}SELECT #{proj} FROM #{from_source}")
        ))
      end
      fast = _cruby_decode_group_rows(sql, "count_all", :int)
      fast.nil? ? rh_shared_group_count : fast
    end

    def group_sum(expr)
      return {} if @null
      return sum(expr) unless _decimal_aggregate_scale(expr) == false
      unless defined?(SqliteAdapter) && ActiveRecord.adapter == SqliteAdapter && defined?(Db) && Db.respond_to?(:_fetch_rows_with_meta)
        return rh_shared_group_sum(expr)
      end
      fast = _cruby_decode_group_rows(grouped_aggregate_sql("SUM", expr), grouped_alias("SUM", expr), :float)
      fast.nil? ? rh_shared_group_sum(expr) : fast
    end

    def group_sum_integer(expr)
      return {} if @null
      unless defined?(SqliteAdapter) && ActiveRecord.adapter == SqliteAdapter && defined?(Db) && Db.respond_to?(:_fetch_rows_with_meta)
        return rh_shared_group_sum_integer(expr)
      end
      fast = _cruby_decode_group_rows(grouped_aggregate_sql("SUM", expr), grouped_alias("SUM", expr), :int)
      fast.nil? ? rh_shared_group_sum_integer(expr) : fast
    end

    def group_count_of(column)
      if column.is_a?(Symbol) && column.to_s == "all"
        return group_count_of(primary_key.to_sym) if @distinct
        return group_count
      end
      return {} if @null
      unless defined?(SqliteAdapter) && ActiveRecord.adapter == SqliteAdapter && defined?(Db) && Db.respond_to?(:_fetch_rows_with_meta)
        return rh_shared_group_count_of(column)
      end
      fast = _cruby_decode_group_rows(grouped_aggregate_sql("COUNT", column), grouped_alias("COUNT", column), :int)
      fast.nil? ? rh_shared_group_count_of(column) : fast
    end

    def grouped_extreme(column, function, raw_expr: false)
      unless raw_expr || (defined?(SqliteAdapter) && ActiveRecord.adapter == SqliteAdapter && defined?(Db) && Db.respond_to?(:_fetch_rows_with_meta))
        return rh_shared_grouped_extreme(column, function)
      end
      selects = []
      @groups.each_with_index do |group, index|
        selects << "#{group} AS __rh_group_#{index}"
      end
      col_sql = if raw_expr
        column.to_s
      elsif column.include?(".")
        quote_qualified_ident(column)
      else
        aggregate_column(column)
      end
      selects << "#{function}(#{col_sql}) AS value"
      selects.unshift(@select_sql) if @havings.length > 0 && !@select_sql.nil?
      scoped = reselect(selects.join(", "))
      scoped.clear_ordering
      cast_col = raw_expr ? nil : extreme_cast_column(column)
      if defined?(SqliteAdapter) && ActiveRecord.adapter == SqliteAdapter && defined?(Db) && Db.respond_to?(:_fetch_rows_with_meta)
        fast = _cruby_decode_group_rows(scoped.bound_sql, "value", :extreme, cast_col)
        return fast unless fast.nil?
      end
      return rh_shared_grouped_extreme(column, function) unless raw_expr
      rows = ActiveRecord.adapter.select_rows(scoped.bound_sql)
      grouped = {}
      rows.each do |row|
        key = if @groups.length == 1
          row["__rh_group_0"]
        else
          (0...@groups.length).map { |i| row["__rh_group_#{i}"] }
        end
        grouped[key] = row["value"]
      end
      grouped
    end
    private :grouped_extreme

    # Rails' `ActiveRecord::Relation#first_or_create(attributes = nil, &block)`:
    # a record that is not valid is answered unsaved.
    def first_or_create(attributes = nil, &block)
      record = first
      return record unless record.nil?
      refuse_unsaved_owner
      created = new_in_scope(attributes || {})
      yield created if block_given?
      save_in_list(created, false)
      created
    end

    # Rails' `ActiveRecord::Relation#first_or_create!(attributes = nil, &block)`.
    def first_or_create!(attributes = nil, &block)
      record = first
      return record unless record.nil?
      refuse_unsaved_owner
      created = new_in_scope(attributes || {})
      yield created if block_given?
      save_in_list(created, true)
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

    # Flatten Array arguments passed to `select` / `reselect` (e.g.
    # `select(column_names - ["body"])`) on CRuby while keeping the shared
    # `relation.rb` / `relation.rbs` signature strictly typed for Spinel.
    alias_method :rh_shared_format_select_specs, :format_select_specs

    def format_select_specs(specs)
      rh_shared_format_select_specs(specs.flatten)
    end
    private :format_select_specs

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
        elsif defined?(Arel::Nodes::Join) && (spec.is_a?(Arel::Nodes::Join) || spec.is_a?(Arel::Nodes::SqlLiteral))
          joins!(spec.to_sql)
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
    # Resolve once per entry point so nested `where_args! -> add_condition ->
    # hash_conditions` calls do not re-scan and re-allocate the condition Hash.
    alias_method :rh_shared_where_args!, :where_args!

    def where_args!(condition, args)
      if condition.is_a?(Array) && args.empty?
        return self if condition.empty?
        condition, *args = condition if condition[0].is_a?(String)
      end
      resolved = resolve_belongs_to_conditions(condition)
      prev = @__rh_cond_resolved
      @__rh_cond_resolved = true
      begin
        rh_shared_where_args!(resolved, args)
      ensure
        @__rh_cond_resolved = prev
      end
    end

    alias_method :rh_shared_not, :not

    def not(condition = nil, *args)
      if condition.is_a?(Array) && args.empty?
        return spawn if condition.empty?
        condition, *args = condition if condition[0].is_a?(String)
      end
      rh_shared_not(resolve_belongs_to_conditions(condition), *args)
    end

    # `find_by`, `find_by!`, `find_or_initialize_by`, `find_or_create_by`, and
    # `exists?` borrow a predicate through `add_condition` directly, bypassing
    # `where_args!`. Resolving here too covers every finder entry point.
    alias_method :rh_shared_add_condition, :add_condition

    def add_condition(condition, args, negate)
      if condition.is_a?(Array) && args.empty?
        return false if condition.empty?
        condition, *args = condition if condition[0].is_a?(String)
      end
      return rh_shared_add_condition(condition, args, negate) if @__rh_cond_resolved
      resolved = resolve_belongs_to_conditions(condition)
      prev = @__rh_cond_resolved
      @__rh_cond_resolved = true
      begin
        rh_shared_add_condition(resolved, args, negate)
      ensure
        @__rh_cond_resolved = prev
      end
    end

    alias_method :rh_shared_hash_conditions, :hash_conditions

    def hash_conditions(hash)
      return rh_shared_hash_conditions(hash) if @__rh_cond_resolved
      rh_shared_hash_conditions(resolve_belongs_to_conditions(hash))
    end

    def resolve_belongs_to_conditions(condition)
      return condition unless condition.is_a?(Hash) && !condition.empty?
      # Unwrap `UnloadedCollectionProxy` / `CollectionProxy` values in hash
      # conditions (`where(meeting_id: @person.meetings)`) into their backing
      # `ActiveRecord::Relation` (or loaded Array) so `Relation#column_predicate`
      # emits an `IN (SELECT ...)` subquery instead of mis-casting the proxy.
      has_proxy = condition.any? do |_k, v|
        v.is_a?(ActiveRecord::Associations::UnloadedCollectionProxy) ||
          v.is_a?(ActiveRecord::Associations::CollectionProxy)
      end
      if has_proxy
        unwrapped = {}
        condition.each do |k, v|
          unwrapped[k] = if v.is_a?(ActiveRecord::Associations::UnloadedCollectionProxy)
            v._relation
          elsif v.is_a?(ActiveRecord::Associations::CollectionProxy)
            v.loaded? ? v.to_a : v._relation
          else
            v
          end
        end
        condition = unwrapped
      end
      cols = @model.respond_to?(:schema_columns) ? @model.schema_columns : nil
      if cols
        all_schema_syms = true
        condition.each_key do |k|
          if k.is_a?(Symbol)
            unless cols.include?(k)
              all_schema_syms = false
              break
            end
          else
            all_schema_syms = false
            break
          end
        end
        return condition if all_schema_syms
      end
      if @model.respond_to?(:reflect_on_association)
        rewritten = nil
        condition.each do |k, v|
          ks = k.is_a?(Symbol) ? k.name : k.to_s
          ksym = k.is_a?(Symbol) ? k : k.to_sym
          if !v.is_a?(Hash) && !ks.include?(".") && !(cols && cols.include?(ksym))
            refl = @model.reflect_on_association(ksym)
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
                unless condition.key?(type_key) || condition.key?(type_key.name)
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
      _expand_association_conditions(condition, cols)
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
      # Not nil passed on: a model's `as_json(options = {})` reads its own default then.
      options ? to_a.map { |rec| rec.as_json(options.dup) } : to_a.map { |rec| rec.as_json }
    end

    def to_json(*args)
      first = args.first
      if args.length == 1 && first.is_a?(Hash)
        escape = first.key?(:escape) ? first[:escape] : true
        as_json_opts = first.key?(:escape) ? first.reject { |k, _| k == :escape } : first
        payload = as_json_opts.empty? ? as_json : as_json(as_json_opts)
        return escape == false ? ActiveSupport::JSON.encode_without_escape(payload) : ActiveSupport::JSON.encode(payload)
      end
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
    # Lazy unloaded `has_many` proxy for CRuby: defers the folded `SELECT *`
    # loader block until iteration/array access, while SQL/Relation calls
    # (`where`, scopes, `group`, `count`, `sum`, `pick`, `pluck`, `exists?`,
    # `build`, `create`, `<<`) go straight to an owner-bound `Relation` without
    # ever hydrating every child row.
    HELD_ASSOC_SLOTS = {}

    def self._association_lazy(model, fk_col, owner_id, owner, assoc_name, cache_ivar, type_col = nil, type_val = nil, unscope_fk = false, owner_key_ivar = nil, &loader)
      if !owner.respond_to?(:persisted?) || !owner.persisted?
        return loader.call
      end
      slots = HELD_ASSOC_SLOTS[assoc_name] || (HELD_ASSOC_SLOTS[assoc_name.is_a?(String) ? -assoc_name : assoc_name] = [:"@__held_#{assoc_name}", :"__hold_#{assoc_name}", :"@#{assoc_name}_loaded"].freeze)
      held_ivar = slots[0]
      held = owner.instance_variable_defined?(held_ivar) ? owner.instance_variable_get(held_ivar) : nil
      if held && held.any?(&:new_record?)
        return loader.call
      end
      owner_id = nil if owner_id == 0 && owner.respond_to?(:new_record?) && owner.new_record?
      base = new(model) if model._read_through_relation?
      source = [model, base, fk_col, owner_id, type_col, type_val, unscope_fk, nil]
      ActiveRecord::Associations::UnloadedCollectionProxy.new(model, source, owner, assoc_name, cache_ivar, loader, owner_key_ivar)
    end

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
      # Associations without compiler-generated hold methods (`__hold_<name>`)
      # can still hold records pushed through `association(name).target` or
      # `_seat_inverse_has_many` in `@__held_<name>`. Merge them here so the
      # collection reader reflects held records just like a held association.
      if !owner.nil? && !assoc_name.nil?
        slots = HELD_ASSOC_SLOTS[assoc_name] || (HELD_ASSOC_SLOTS[assoc_name.is_a?(String) ? -assoc_name : assoc_name] = [:"@__held_#{assoc_name}", :"__hold_#{assoc_name}", :"@#{assoc_name}_loaded"].freeze)
        held_iv = slots[0]
        if owner.instance_variable_defined?(held_iv) && !owner.respond_to?(slots[1])
          held = owner.instance_variable_get(held_iv)
          if held.is_a?(Array) && !held.empty?
            loaded_iv = slots[2]
            unless owner.instance_variable_defined?(loaded_iv) && owner.instance_variable_get(loaded_iv)
              if rows.nil? || (rows.is_a?(Array) && rows.empty? && (!owner.respond_to?(:persisted?) || !owner.persisted?))
                rows = held
              elsif rows.is_a?(Array) && owner.respond_to?(:_merge_target)
                rows = owner._merge_target(rows, held)
              end
            end
          end
        end
      end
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
      @list_seeds = @scope_attributes
      @__assoc_owner = owner
      @__assoc_name = assoc_name
      @owner_key = @__assoc_fk = fk_col
      @owner_type = @__assoc_type_col = type_col
      @__assoc_type_val = type_val
      self
    end

    def _preload_association_records(rows)
      @records = rows
      self
    end

    # A list read through its reader's proxy is given its owner here.
    def list_owner
      @inverse_owner || @__assoc_owner
    end

    def list_name
      @inverse_name || @__assoc_name
    end

    # Collection-proxy builders/creators with optional args, block, and `<<`.
    def build(conditions = {}, &block)
      if conditions.is_a?(Array)
        return conditions.map { |c| build(c, &block) }
      end
      if @__assoc_owner && @__assoc_name
        if @__assoc_owner.respond_to?(:new_record?) && @__assoc_owner.new_record? && !@__assoc_owner.respond_to?(:"__hold_#{@__assoc_name}")
          raise NotImplementedError,
            "build through a detached association on unsaved #{@__assoc_owner.class}##{@__assoc_name} requires association holding"
        end
        rec = _new_in_list(conditions)
        yield rec if block
        return _add_to_list(rec)
      end
      rec = new_in_scope(conditions || {})
      yield rec if block
      start_in_list(rec)
    end
    alias_method :new, :build

    # A record of the attached owner's list, which is its owner's and not on the list yet.
    def _new_in_list(conditions)
      attrs = scope_attributes.merge(conditions || {})
      if @__assoc_fk && @__assoc_owner.respond_to?(:_primary_key_value)
        attrs.delete(@__assoc_fk.to_s)
        key = @__assoc_owner.class._list_key(@__assoc_name)
        attrs[@__assoc_fk] = key.nil? ? @__assoc_owner._primary_key_value : @__assoc_owner.read_attribute(key)
      end
      if @__assoc_type_col
        attrs.delete(@__assoc_type_col.to_s)
        attrs[@__assoc_type_col] = @__assoc_type_val
      end
      rec = @model.new(attrs)
      list_owner._own_in_list(list_name, rec)
      # Rails reads what the new record changes here, which runs its computed defaults.
      rec._take_late_defaults
      if @inverse_owner && @inverse_name && @inverse_owner.respond_to?(:_set_inverse_from_queries)
        @inverse_owner._set_inverse_from_queries(@inverse_name, [rec])
      elsif @__assoc_owner.respond_to?(:_set_inverse_from_queries)
        @__assoc_owner._set_inverse_from_queries(@__assoc_name, [rec])
      end
      rec
    end
    private :_new_in_list

    def _add_to_list(rec)
      if @__assoc_owner.respond_to?(:"__hold_#{@__assoc_name}")
        held = @__assoc_owner.public_send(:"__held_#{@__assoc_name}_list")
        @__assoc_owner.public_send(:"__hold_#{@__assoc_name}", rec) unless held.any? { |one| one.equal?(rec) }
      elsif @__assoc_owner.respond_to?(:_seat_inverse_has_many)
        @__assoc_owner._seat_inverse_has_many(@__assoc_name, rec)
      end
      # A part of the list already read does not show it, as in Rails.
      @records = @records + [rec] if @__assoc_root && @records && !@records.any? { |r| r.equal?(rec) }
      rec
    end
    private :_add_to_list

    def _create_through_assoc(conditions, bang, &block)
      if conditions.is_a?(Array)
        return conditions.map { |c| _create_through_assoc(c, bang, &block) }
      end
      refuse_unsaved_owner
      rec = new_in_scope(conditions || {})
      yield rec if block
      save_in_list(rec, bang)
      rec
    end
    private :_create_through_assoc

    alias_method :rh_shared_new_in_scope, :new_in_scope
    alias_method :rh_shared_save_in_list, :save_in_list

    # Whether the relation is an attached owner's list whose adds run no callbacks: the save of one with callbacks runs them around itself.
    def _attached_list?
      @__assoc_owner && @__assoc_name && !@__assoc_owner.respond_to?(:"__create_bang_#{@__assoc_name}")
    end
    private :_attached_list?

    def new_in_scope(attributes)
      _attached_list? ? _new_in_list(attributes) : rh_shared_new_in_scope(attributes)
    end

    # Rails adds a record that is created once it is saved, or known not to be valid, and not where its save raised.
    def save_in_list(rec, bang)
      unless _attached_list?
        saved = rh_shared_save_in_list(rec, bang)
        # Rails adds it to the association: a part of the list already read does not show it.
        unload_records if @whole_list.equal?(self)
        return saved
      end
      rec.instance_variable_set(:@__rh_creating_through_assoc, [@__assoc_owner, @__assoc_name])
      begin
        saved = rh_shared_save_in_list(rec, bang)
      ensure
        rec.remove_instance_variable(:@__rh_creating_through_assoc)
      end
      _add_to_list(rec)
      return saved unless saved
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
      saved
    end

    def hold_in_list(record)
      if @list_target.is_a?(ActiveRecord::Associations::CollectionProxy)
        @list_target._hold(record)
      elsif @list_target.is_a?(Array) && !@list_target.frozen?
        @list_target << record
      end
    end

    def create(conditions = {}, &block)
      _create_through_assoc(conditions, false, &block)
    end

    def create!(conditions = {}, &block)
      _create_through_assoc(conditions, true, &block)
    end

    def <<(*records)
      flat = records.flatten
      return push_to_list(flat) if joined_list?
      pushed = true
      begin
        if @__assoc_owner && @__assoc_name
          push_method = :"__push_all_#{@__assoc_name}"
          owner_unsaved = @__assoc_owner.respond_to?(:new_record?) && @__assoc_owner.new_record?
          if @__assoc_owner.respond_to?(push_method)
            pushed = !@__assoc_owner.public_send(push_method, flat).nil?
            return pushed ? self : nil
          elsif owner_unsaved
            raise NotImplementedError,
              "<< through a detached association on unsaved #{@__assoc_owner.class}##{@__assoc_name} requires association holding"
          end
        end
        attrs = scope_attributes
        owned = @__assoc_owner && @__assoc_name
        # Rails answers nil when one of them is not valid, and writes none; through another list it raises.
        @model.transaction do
          flat.each do |rec|
            attrs.each do |k, v|
              setter = :"#{k}="
              if rec.respond_to?(setter)
                rec.public_send(setter, v)
              else
                rec[k] = v
              end
            end
            next if owned ? rec.save : rec.save!
            pushed = false
            raise Rollback
          end
        end
      ensure
        unload_records
      end
      pushed ? self : nil
    end
    alias_method :push, :<<
    alias_method :append, :<<
    alias_method :concat, :<<

    # Rails' `CollectionProxy#delete` and `#destroy` take records or ids and answer the records. Any other relation takes ids.
    alias_method :rh_shared_delete, :delete
    alias_method :rh_shared_delete_all, :delete_all
    alias_method :rh_shared_destroy_all, :destroy_all

    def delete(*records)
      return delete_from_list(_listed(records)) if joined_list?
      return _leave_owner(_listed(records), _list_dependent) if @__assoc_root
      rh_shared_delete(records.length == 1 ? records[0] : records)
    end

    def destroy(*records)
      return destroy_from_list(_listed(records)) if joined_list?
      return _leave_owner(_listed(records), :destroy) if @__assoc_root
      method_missing(:destroy, *records)
    end

    # On a has_many's whole list, Rails' `delete_all` deletes the rows only as the association's `dependent:` says, or its
    # argument; else they stay, without their owner.
    def delete_all(dependent = nil)
      return rh_shared_delete_all unless @__assoc_root
      unless [nil, :nullify, :delete_all].include?(dependent)
        raise ArgumentError, "Valid values are :nullify or :delete_all"
      end
      dependent ||= _list_dependent == :nullify ? :nullify : :delete_all
      gone = _let_go(unloaded_spawn, dependent)
      @__assoc_owner.instance_variable_set(:"@__held_#{@__assoc_name}", nil)
      gone
    end

    alias_method :rh_shared_clear, :clear

    def clear
      return rh_shared_clear unless @__assoc_root
      delete_all
      self
    end

    # On that list, Rails' `destroy_all` destroys the rows, and lets go of what the owner holds unsaved with no callback.
    def destroy_all
      return rh_shared_destroy_all if !@__assoc_root || joined_list?
      gone = _leave_owner(to_a, :destroy)
      @__assoc_owner.instance_variable_set(:"@__held_#{@__assoc_name}", nil)
      gone
    end

    # A list may have a record not saved yet among its rows in hand, also one whose scope is SQL, which the shared method takes
    # for no owner's.
    alias_method :rh_shared_exists?, :exists?

    def exists?(*conditions)
      return saved_row? if conditions.empty? && @__assoc_owner && @records && !@null && @limit != 0
      rh_shared_exists?(*conditions)
    end

    def _listed(records)
      flat = records.flatten
      flat.any? { |record| record.is_a?(Integer) || record.is_a?(String) } ? find(flat) : flat
    end
    private :_listed

    def _list_dependent
      @__assoc_owner.class._list_dependent(@__assoc_name)
    end
    private :_list_dependent

    # Rails' `delete_records` for a has_many: each of `records` is destroyed, deleted, or left in its table without its owner.
    def _leave_owner(records, dependent)
      saved = records.reject(&:new_record?)
      @model.transaction do
        if dependent == :destroy
          saved.each(&:destroy!)
        elsif !saved.empty?
          _let_go(where(@model.primary_key => saved.map(&:_primary_key_value)), dependent)
        end
      end
      @records = @__assoc_owner._without(@records, records) if @records
      [:"@#{@__assoc_name}_cache", :"@__held_#{@__assoc_name}"].each do |list|
        kept = @__assoc_owner.instance_variable_get(list)
        @__assoc_owner.instance_variable_set(list, @__assoc_owner._without(kept, records)) if kept
      end
      records
    end
    private :_leave_owner

    # `rows` of the list deleted or left without their owner, whose `counter_cache:` column goes down with them; how many.
    def _let_go(rows, dependent)
      nullified = { @__assoc_fk => nil }
      nullified[@__assoc_type_col] = nil if @__assoc_type_col
      gone = dependent == :nullify ? rows.update_all(nullified) : rows.delete_all
      counter = _list_counter
      @__assoc_owner.increment!(counter, -gone) if counter && gone > 0
      gone
    end
    private :_let_go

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

    def _expand_association_conditions(hash, cols = nil)
      cols ||= @model.schema_columns
      out = nil
      hash.each do |k, v|
        ksym = k.is_a?(Symbol) ? k : k.to_sym
        if !cols.include?(ksym) && !v.is_a?(Hash)
          ks = k.is_a?(Symbol) ? k.name : k.to_s
          type_col = :"#{ks}_type"
          id_col = :"#{ks}_id"
          if cols.include?(type_col) && cols.include?(id_col)
            if v.is_a?(ActiveRecord::Base)
              out ||= _copy_prefix_hash(hash, k)
              out[type_col] = v.class.respond_to?(:base_class) ? v.class.base_class.name : v.class.name
              out[id_col] = v._primary_key_value
              next
            elsif v.nil?
              out ||= _copy_prefix_hash(hash, k)
              out[type_col] = nil
              out[id_col] = nil
              next
            elsif v.is_a?(Array) && !v.empty? && v.all? { |item| item.is_a?(ActiveRecord::Base) }
              types = v.map { |item| item.class.respond_to?(:base_class) ? item.class.base_class.name : item.class.name }.uniq
              if types.length == 1
                out ||= _copy_prefix_hash(hash, k)
                out[type_col] = types[0]
                out[id_col] = v.map(&:_primary_key_value)
                next
              end
            end
          elsif cols.include?(id_col)
            out ||= _copy_prefix_hash(hash, k)
            if v.is_a?(ActiveRecord::Base)
              out[id_col] = v._primary_key_value
            elsif v.is_a?(Array)
              out[id_col] = v.map { |item| item.is_a?(ActiveRecord::Base) ? item._primary_key_value : item }
            else
              out[id_col] = v
            end
            next
          end
        end
        out[k] = v if out
      end
      out || hash
    end

    def _copy_prefix_hash(hash, stop_key)
      copied = {}
      hash.each do |pk, pv|
        break if pk.equal?(stop_key)
        copied[pk] = pv
      end
      copied
    end
    private :_copy_prefix_hash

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
      if col.is_a?(Symbol)
        [@model, col]
      elsif col.is_a?(String) && /\A[A-Za-z_][A-Za-z0-9_]*\z/.match?(col)
        [@model, col.to_sym]
      else
        [@model, col]
      end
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
        scales = target_model.respond_to?(:schema_decimal_scales) ? target_model.schema_decimal_scales : nil
        ActiveSupport.cast_decimal_column(val, scales && scales[attr_sym])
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
      else
        if defined?(Arel::Nodes::Join) && (spec.is_a?(Arel::Nodes::Join) || spec.is_a?(Arel::Nodes::SqlLiteral))
          [spec.to_sql]
        end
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
      prev_batched = Thread.current[:__rh_instantiation_batched]
      Thread.current[:__rh_instantiation_batched] = true if listening
      begin
        records = super
      ensure
        Thread.current[:__rh_instantiation_batched] = prev_batched
      end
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

  # Level-wise cross-branch preloader for CRuby nested `includes` trees: merges
  # identical target models reached across sibling branches at the same depth
  # (e.g. `from_node: { parent: :items }, to_node: { parent: :items }`) into one
  # `IN (...)` batch per `(model, association)` and shares `bt_group` batches
  # across Hash branches with identical owners.
  module PreloaderBatch
    # `query` is the relation the root records come from, which an eager
    # load among their specs asks for its rows.
    def self.run(root_model, root_records, root_specs, query = nil, unique_roots: false)
      return nil if root_records.nil? || root_records.empty? || root_specs.nil? || root_specs.empty?
      frontier = [[root_model, root_records, root_specs]]
      is_root = true
      until frontier.empty?
        by_model = {}
        frontier.each do |entry|
          recs = entry[1]
          next if recs.nil? || recs.empty?
          root_cls = entry[0]
          homogeneous = true
          i = 0
          n = recs.length
          while i < n
            unless recs[i].instance_of?(root_cls)
              homogeneous = false
              break
            end
            i += 1
          end
          if homogeneous
            (by_model[root_cls] ||= []) << entry
          else
            recs.group_by(&:class).each do |cls, grp|
              (by_model[cls] ||= []) << [cls, grp, entry[2]]
            end
          end
        end
        next_frontier = []
        by_model.each do |model, entries|
          targets = if model.respond_to?(:_rh_preload_targets) &&
                       model.method(:_rh_preload_targets).owner == model.singleton_class
            model._rh_preload_targets
          end
          if targets.nil?
            entries.each do |entry|
              model.preload_associations(entry[1], entry[2], query) if model.respond_to?(:preload_associations)
            end
            next
          end
          bt_groups = if model.respond_to?(:_rh_preload_bt_groups) &&
                         model.method(:_rh_preload_bt_groups).owner == model.singleton_class
            model._rh_preload_bt_groups
          end
          assoc_owners = {}
          assoc_seen = {}
          assoc_nested_branches = {}
          eager_calls = []
          skip_dedup = is_root && unique_roots && entries.length == 1
          entries.each do |entry|
            recs = entry[1]
            next if recs.nil? || recs.empty?
            collect_specs(recs, entry[2], assoc_owners, assoc_seen, assoc_nested_branches, eager_calls, skip_dedup)
          end

          # Apply eager filters before ordinary batches so filtered caches are
          # retained and reused when collecting nested targets below.
          eager_calls.each do |call|
            model._eager_dispatch(call[2], call[0], call[1], query) if !query.nil? && model.respond_to?(:_eager_dispatch)
          end

          # Execute multi-association belongs_to groups sharing identical owners in one SQL query.
          consumed = {}
          if bt_groups && !bt_groups.empty?
            grouped_by_idx = {}
            assoc_owners.each_key do |sym|
              gidx = bt_groups[sym]
              (grouped_by_idx[gidx] ||= []) << sym unless gidx.nil?
            end
            grouped_by_idx.each do |gidx, syms|
              next if syms.length < 2
              # Partition by identical owner lists (preserving object identity) so we never
              # preload an association onto records whose branch did not ask for it.
              owner_buckets = []
              syms.each do |sym|
                owners = assoc_owners[sym]
                bucket = owner_buckets.find { |b| same_owner_list?(b[0], owners) }
                if bucket
                  bucket[1] << sym
                else
                  owner_buckets << [owners, [sym]]
                end
              end
              owner_buckets.each do |owners, group_syms|
                next if group_syms.length < 2
                group_method = :"_preload_batch_bt_group_#{gidx}"
                next unless model.respond_to?(group_method)
                model.public_send(group_method, owners, group_syms)
                group_syms.each do |sym|
                  consumed[sym] = true
                  branches = assoc_nested_branches[sym]
                  next if branches.nil? || branches.empty?
                  enqueue_nested_branches(next_frontier, targets[sym], sym, owners, nil, branches)
                end
              end
            end
          end

          assoc_owners.each do |sym, owners|
            next if consumed[sym]
            branches = assoc_nested_branches[sym]
            batch_method = :"_preload_batch_#{sym}"
            if targets.key?(sym) && model.respond_to?(batch_method)
              loaded = model.public_send(batch_method, owners)
              next if branches.nil? || branches.empty?
              enqueue_nested_branches(next_frontier, targets[sym], sym, owners, loaded, branches)
            elsif model.respond_to?(:_preload_dispatch)
              if branches.nil? || branches.empty?
                model._preload_dispatch(owners, sym, nil)
              else
                branches.each do |branch|
                  model._preload_dispatch(branch[0], sym, branch[1])
                end
              end
            end
          end
        end
        frontier = next_frontier
        query = nil
        is_root = false
      end
      nil
    end

    def self.enqueue_nested_branches(next_frontier, target_cls, sym, all_owners, batch_loaded, branches)
      if branches.length == 1 && !batch_loaded.nil? && same_owner_list?(branches[0][0], all_owners)
        return if batch_loaded.empty?
        push_frontier_targets(next_frontier, target_cls, batch_loaded, branches[0][1])
        return
      end
      branches.each do |branch|
        branch_owners = branch[0]
        branch_nested = branch[1]
        next if branch_nested.nil? || branch_nested.empty?
        branch_targets = if !batch_loaded.nil? && same_owner_list?(branch_owners, all_owners)
          batch_loaded
        else
          collect_loaded_targets(branch_owners, sym)
        end
        next if branch_targets.empty?
        push_frontier_targets(next_frontier, target_cls, branch_targets, branch_nested)
      end
    end
    private_class_method :enqueue_nested_branches

    def self.push_frontier_targets(next_frontier, target_cls, targets_list, nested_specs)
      if target_cls
        next_frontier << [target_cls, targets_list, nested_specs]
      else
        targets_list.group_by(&:class).each do |cls, grp|
          next_frontier << [cls, grp, nested_specs] if cls.respond_to?(:preload_associations)
        end
      end
    end
    private_class_method :push_frontier_targets

    def self.collect_specs(recs, specs, assoc_owners, assoc_seen, assoc_nested_branches, eager_calls, skip_dedup = false)
      specs.each do |spec|
        if spec.is_a?(Hash)
          spec.each do |name, nested|
            sym = name.is_a?(Symbol) ? name : name.to_sym
            if nested.is_a?(ActiveRecord::EagerFilter)
              eager_calls << [sym, nested, recs]
            else
              add_assoc_branch(sym, recs, nested, assoc_owners, assoc_seen, assoc_nested_branches, skip_dedup)
            end
          end
        elsif spec.is_a?(Array)
          collect_specs(recs, spec, assoc_owners, assoc_seen, assoc_nested_branches, eager_calls, skip_dedup)
        elsif !spec.nil?
          sym = spec.is_a?(Symbol) ? spec : spec.to_sym
          add_assoc_branch(sym, recs, nil, assoc_owners, assoc_seen, assoc_nested_branches, skip_dedup)
        end
      end
    end
    private_class_method :collect_specs

    def self.add_assoc_branch(sym, recs, nested, assoc_owners, assoc_seen, assoc_nested_branches, skip_dedup = false)
      owners = assoc_owners[sym]
      if owners.nil?
        if skip_dedup
          assoc_owners[sym] = recs
          assoc_seen[sym] = nil
        else
          seen = {}.compare_by_identity
          owners = []
          i = 0
          n = recs.length
          while i < n
            r = recs[i]
            unless seen.key?(r)
              seen[r] = true
              owners << r
            end
            i += 1
          end
          assoc_owners[sym] = owners
          assoc_seen[sym] = seen
        end
      elsif !owners.equal?(recs)
        seen = assoc_seen[sym]
        if seen.nil?
          seen = {}.compare_by_identity
          copied = owners.dup
          i = 0
          n = copied.length
          while i < n
            seen[copied[i]] = true
            i += 1
          end
          owners = copied
          assoc_owners[sym] = owners
          assoc_seen[sym] = seen
        end
        i = 0
        n = recs.length
        while i < n
          r = recs[i]
          unless seen.key?(r)
            seen[r] = true
            owners << r
          end
          i += 1
        end
      end
      unless nested.nil?
        branches = (assoc_nested_branches[sym] ||= [])
        nested_list = nested.is_a?(Array) ? nested : [nested]
        existing = branches.find { |b| same_owner_list?(b[0], recs) }
        if existing
          existing[1].concat(nested_list)
        else
          branches << [recs, nested_list.dup]
        end
      end
    end
    private_class_method :add_assoc_branch

    def self.same_owner_list?(a, b)
      return true if a.equal?(b)
      return false unless a.length == b.length
      i = 0
      n = a.length
      while i < n
        return false unless a[i].equal?(b[i])
        i += 1
      end
      true
    end
    private_class_method :same_owner_list?

    def self.collect_loaded_targets(owners, sym)
      cache_ivar = :"@#{sym}_cache"
      loaded_m = :"#{sym}_loaded?"
      seen = {}.compare_by_identity
      out = []
      owners.each do |r|
        t = if r.instance_variable_defined?(cache_ivar)
          r.instance_variable_get(cache_ivar)
        elsif r.respond_to?(loaded_m) && r.public_send(loaded_m)
          r.public_send(sym)
        end
        next if t.nil?
        items = if t.is_a?(Array)
          t
        elsif defined?(ActiveRecord::Relation) && t.is_a?(ActiveRecord::Relation)
          t.loaded? ? t.records : t.to_a
        else
          nil
        end
        if items
          i = 0
          n = items.length
          while i < n
            item = items[i]
            if !item.nil? && !seen.key?(item)
              seen[item] = true
              out << item
            end
            i += 1
          end
        else
          unless seen.key?(t)
            seen[t] = true
            out << t
          end
        end
      end
      out
    end
    private_class_method :collect_loaded_targets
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
    class UnloadedCollectionProxy
      include Enumerable
      attr_reader :_assoc_owner, :_assoc_name

      def initialize(model, relation_source, owner, assoc_name, cache_ivar, loader, owner_key_ivar = nil)
        @_model = model
        @_relation_source = relation_source
        @_assoc_owner = owner
        @_assoc_name = assoc_name
        @_cache_ivar = cache_ivar
        @_loader = loader
        @_owner_key_ivar = owner_key_ivar
        @_cached_relation = nil
        @_cached_relation_owner_id = nil
        @_loaded_proxy = nil
        @_inverse_owner = nil
        @_inverse_name = nil
      end

      def _inversed_from(owner, name)
        @_inverse_owner = owner
        @_inverse_name = name
        @_relation_source._inversed_from(owner, name) unless @_relation_source.is_a?(Array)
        @_cached_relation._inversed_from(owner, name) if @_cached_relation && @_cached_relation.respond_to?(:_inversed_from)
        self
      end

      def _relation
        # A list with a `primary_key:` loads as the Relation itself.
        return @_loaded_proxy.is_a?(ActiveRecord::Relation) ? @_loaded_proxy : @_loaded_proxy._relation if @_loaded_proxy
        source = @_relation_source
        return source unless source.is_a?(Array)
        # For unscoped lazy proxies, read the owner's current key so SQL
        # aggregates (`count`, `size`, `empty?`, `any?`) agree with `_loader`
        # even if the owner's key changes in place between calls.
        if @_owner_key_ivar && source[1].nil? && !@_assoc_owner.nil?
          live_id = @_assoc_owner.instance_variable_get(@_owner_key_ivar)
          live_id = nil if live_id == 0 && @_assoc_owner.respond_to?(:new_record?) && @_assoc_owner.new_record?
          return @_cached_relation if @_cached_relation && @_cached_relation_owner_id == live_id
          live_source = [source[0], source[1], source[2], live_id, source[4], source[5], source[6], source[7]]
          relation = ActiveRecord::Relation._association_relation(@_assoc_owner, @_assoc_name, live_source)
          inv_owner = @_inverse_owner || @_assoc_owner
          inv_name = @_inverse_name || @_assoc_name
          relation._inversed_from(inv_owner, inv_name) if inv_owner && inv_name && relation.respond_to?(:_inversed_from)
          @_cached_relation_owner_id = live_id
          return (@_cached_relation = relation)
        end
        relation = ActiveRecord::Relation._association_relation(@_assoc_owner, @_assoc_name, source)
        inv_owner = @_inverse_owner || @_assoc_owner
        inv_name = @_inverse_name || @_assoc_name
        relation._inversed_from(inv_owner, inv_name) if inv_owner && inv_name && relation.respond_to?(:_inversed_from)
        @_relation_source = relation
      end

      def _load
        return @_loaded_proxy if @_loaded_proxy
        has_captured_scope = !@_relation_source.is_a?(Array) || !@_relation_source[1].nil?
        if @_model._read_through_relation? || has_captured_scope
          rows = _relation.to_a
          proxy = ActiveRecord::Relation._association_proxy(
            @_model,
            @_relation_source.is_a?(Array) ? @_relation_source[2] : nil,
            @_relation_source.is_a?(Array) ? @_relation_source[3] : nil,
            @_assoc_owner,
            @_assoc_name,
            rows,
            @_cache_ivar
          )
          proxy.instance_variable_set(:@_relation_source, _relation)
          @_loaded_proxy = proxy
        else
          loaded = @_loader.call
          if @_inverse_owner && @_inverse_name && @_inverse_owner.respond_to?(:_set_inverse_from_queries)
            @_inverse_owner._set_inverse_from_queries(@_inverse_name, loaded)
          end
          @_loaded_proxy = loaded
        end
      end

      def loaded?
        !@_loaded_proxy.nil?
      end

      def target
        @_loaded_proxy ? @_loaded_proxy.to_a : []
      end

      def load
        _load
        self
      end

      def reset
        if @_loaded_proxy
          @_loaded_proxy.reset
          return self
        end
        @_relation_source.reset if !@_relation_source.is_a?(Array) && @_relation_source.respond_to?(:reset)
        if @_cached_relation
          @_cached_relation.reset if @_cached_relation.respond_to?(:reset)
          @_cached_relation = nil
          @_cached_relation_owner_id = nil
        end
        if @_assoc_owner
          loaded_ivar = :"@#{@_assoc_name}_loaded"
          @_assoc_owner.instance_variable_set(loaded_ivar, false) if @_assoc_owner.instance_variable_defined?(loaded_ivar)
          held_ivar = :"@__held_#{@_assoc_name}"
          @_assoc_owner.instance_variable_set(held_ivar, nil) if @_assoc_owner.instance_variable_defined?(held_ivar)
          @_assoc_owner._rh_set_batch_peers(nil) if @_assoc_owner.respond_to?(:_rh_set_batch_peers)
        end
        self
      end

      def reload
        reset
        @_loaded_proxy = nil
        _load
      end

      def _hold(record)
        @_loaded_proxy._hold(record) if @_loaded_proxy
      end

      def to_a
        _load.to_a
      end

      def to_ary
        _load.to_ary
      end

      def each(&block)
        return enum_for(:each) unless block
        _load.each(&block)
      end

      def sole
        return @_loaded_proxy.sole if @_loaded_proxy
        _relation.sole
      end

      def _held_unsaved_count
        return 0 unless @_assoc_owner
        unsaved_m = :"__held_#{@_assoc_name}_unsaved"
        return @_assoc_owner.public_send(unsaved_m).size if @_assoc_owner.respond_to?(unsaved_m)
        0
      end
      private :_held_unsaved_count

      def empty?
        return @_loaded_proxy.empty? if @_loaded_proxy
        return false if _held_unsaved_count > 0
        _relation.empty?
      end

      def blank?
        empty?
      end

      def present?
        !empty?
      end

      def any?(*args, &block)
        return @_loaded_proxy.any?(*args, &block) if @_loaded_proxy
        return _load.any?(*args, &block) if block || !args.empty?
        return true if _held_unsaved_count > 0
        _relation.any?
      end

      def none?(*args, &block)
        return @_loaded_proxy.none?(*args, &block) if @_loaded_proxy
        return _load.none?(*args, &block) if block || !args.empty?
        return false if _held_unsaved_count > 0
        _relation.none?
      end

      def size
        return @_loaded_proxy.size if @_loaded_proxy
        return _load.size if _held_unsaved_count > 0
        _relation.size
      end

      def length
        _load.length
      end

      def count(*args, &block)
        return _load.count(*args, &block) if block
        if args.empty?
          _relation.count
        elsif args.length == 1 && (args[0].is_a?(Symbol) || args[0].is_a?(String))
          _relation.count_of(args[0])
        else
          _load.count(*args)
        end
      end

      def exists?(*args)
        _relation.exists?(*args)
      end

      def sum(*args, &block)
        return _load.sum(*args, &block) if block
        return _load.sum if args.empty?
        if args.length == 1 && (args[0].is_a?(Symbol) || args[0].is_a?(String) || (defined?(Arel::Nodes::Node) && args[0].is_a?(Arel::Nodes::Node)))
          return _relation.sum(*args)
        end
        _load.sum(*args)
      end

      def pick(*cols)
        return @_loaded_proxy.pick(*cols) if @_loaded_proxy
        return _load.pick(*cols) if _held_unsaved_count > 0
        _relation.pick(*cols)
      end

      def pluck(*cols)
        return @_loaded_proxy.pluck(*cols) if @_loaded_proxy
        return _load.pluck(*cols) if _held_unsaved_count > 0
        _relation.pluck(*cols)
      end

      def ids
        return @_loaded_proxy.ids if @_loaded_proxy
        return _load.ids if _held_unsaved_count > 0
        _relation.ids
      end

      def select(*specs, &block)
        return _load.select(&block) if specs.empty? && block_given?
        _relation.select(*specs)
      end

      def find(*args, &block)
        return _load.find(*args, &block) if block
        if args.length == 1
          _relation.find(args[0])
        elsif args.length > 1
          _relation.find(args)
        else
          _relation.find
        end
      end

      def first(*args)
        return @_loaded_proxy.first(*args) if @_loaded_proxy
        return _load.first(*args) if _held_unsaved_count > 0
        return [] if args.length == 1 && args[0].is_a?(Integer) && args[0] <= 0
        _relation.first(*args)
      end

      def last(*args)
        return @_loaded_proxy.last(*args) if @_loaded_proxy
        return _load.last(*args) if _held_unsaved_count > 0
        return [] if args.length == 1 && args[0].is_a?(Integer) && args[0] <= 0
        _relation.last(*args)
      end

      def take(*args)
        return @_loaded_proxy.take(*args) if @_loaded_proxy
        return _load.take(*args) if _held_unsaved_count > 0
        _relation.take(*args)
      end

      def [](*args)
        _load[*args]
      end

      def ==(other)
        _load == other
      end

      def eql?(other)
        _load.eql?(other)
      end

      def include?(elem)
        _load.include?(elem)
      end

      def inspect
        _load.inspect
      end

      def to_s
        _load.to_s
      end

      def as_json(*args)
        _load.as_json(*args)
      end

      def to_json(*args)
        _load.to_json(*args)
      end

      def <<(*records)
        _load.<<(*records).nil? ? nil : self
      end
      alias_method :push, :<<
      alias_method :append, :<<
      alias_method :concat, :<<

      # Of the rows it read, when it did: the relation alone would leave them in this list.
      def delete(*records)
        (@_loaded_proxy || _relation).delete(*records)
      end

      def destroy(*records)
        (@_loaded_proxy || _relation).destroy(*records)
      end

      def clear
        delete_all
        self
      end

      def delete_all(*args)
        return @_loaded_proxy.delete_all if @_loaded_proxy && args.empty?
        res = _relation.delete_all(*args)
        @_loaded_proxy = nil
        res
      end

      def destroy_all
        return @_loaded_proxy.destroy_all if @_loaded_proxy
        res = _relation.destroy_all
        @_loaded_proxy = nil
        res
      end

      def build(*args, **kwargs, &block)
        kwargs.empty? ? _load.build(*args, &block) : _load.build(*args, **kwargs, &block)
      end

      def new(*args, **kwargs, &block)
        build(*args, **kwargs, &block)
      end

      def create(*args, **kwargs, &block)
        kwargs.empty? ? _load.create(*args, &block) : _load.create(*args, **kwargs, &block)
      end

      def create!(*args, **kwargs, &block)
        kwargs.empty? ? _load.create!(*args, &block) : _load.create!(*args, **kwargs, &block)
      end

      # What a compiled `create { |record| … }` calls, here and on the rows below.
      def save_in_list(record, bang)
        _load.save_in_list(record, bang)
      end

      def first_or_create(*args, **kwargs, &block)
        kwargs.empty? ? _load.first_or_create(*args, &block) : _load.first_or_create(*args, **kwargs, &block)
      end

      def first_or_create!(*args, **kwargs, &block)
        kwargs.empty? ? _load.first_or_create!(*args, &block) : _load.first_or_create!(*args, **kwargs, &block)
      end

      def find_or_create_by(*args, **kwargs, &block)
        kwargs.empty? ? _load.find_or_create_by(*args, &block) : _load.find_or_create_by(*args, **kwargs, &block)
      end

      def find_or_create_by!(*args, **kwargs, &block)
        kwargs.empty? ? _load.find_or_create_by!(*args, &block) : _load.find_or_create_by!(*args, **kwargs, &block)
      end

      def create_or_find_by(*args, **kwargs, &block)
        kwargs.empty? ? _load.create_or_find_by(*args, &block) : _load.create_or_find_by(*args, **kwargs, &block)
      end

      def create_or_find_by!(*args, **kwargs, &block)
        kwargs.empty? ? _load.create_or_find_by!(*args, &block) : _load.create_or_find_by!(*args, **kwargs, &block)
      end

      def scope
        _relation.unloaded_spawn
      end

      def transaction(**options, &block)
        _relation.transaction(**options, &block)
      end

      def method_missing(name, *args, **kwargs, &block)
        if ActiveRecord::Relation.method_defined?(name) || @_model.respond_to?(name)
          rel = _relation
          return kwargs.empty? ? rel.public_send(name, *args, &block) : rel.public_send(name, *args, **kwargs, &block)
        end
        loaded = _load
        if loaded.respond_to?(name)
          return kwargs.empty? ? loaded.public_send(name, *args, &block) : loaded.public_send(name, *args, **kwargs, &block)
        end
        rel = _relation
        if rel.respond_to?(name)
          return kwargs.empty? ? rel.public_send(name, *args, &block) : rel.public_send(name, *args, **kwargs, &block)
        end
        super
      end

      def respond_to_missing?(name, include_private = false)
        ActiveRecord::Relation.method_defined?(name) ||
          @_model.respond_to?(name) ||
          Array.method_defined?(name) ||
          super
      end
    end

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

      # Not `<<`, which saves the record, nor a read of the rows again, which loses what is changed in them. The Relation
      # behind may hold the read's rows in an Array of its own.
      def _hold(record)
        source = @_relation_source
        rows = source.is_a?(Array) ? source.last : source.instance_variable_get(:@records)
        push = Array.instance_method(:<<)
        push.bind_call(self, record) unless frozen?
        push.bind_call(rows, record) if rows.is_a?(Array) && !rows.equal?(self) && !rows.frozen?
      end

      # Built before the proxy is frozen: it could not be kept after, and a `reset` would be lost with it.
      def freeze
        _relation
        super
      end

      def sole
        if length == 0
          model = _relation.model
          raise ActiveRecord::RecordNotFound.new("Couldn't find #{model.name}", model.name, model.primary_key)
        elsif length > 1
          model = _relation.model
          raise ActiveRecord::SoleRecordExceeded, "Wanted only one #{model.name}"
        end
        self[0]
      end

      # A copy shares the Relation, so a record written through one is seen by the other.
      def initialize_copy(other)
        super
        @_relation_source = other._relation
      end

      # A copy, as Rails' is: what is done to it is not done to the list.
      def to_a
        Array.new(self)
      end
      alias_method :to_ary, :to_a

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
        return super(*args, &block) if block
        return super() if args.empty?
        if args.length == 1 && (args[0].is_a?(Symbol) || args[0].is_a?(String) || (defined?(Arel::Nodes::Node) && args[0].is_a?(Arel::Nodes::Node)))
          return _relation.sum(*args)
        end
        super(*args)
      end

      def pick(*cols)
        if _in_memory_pluck_columns?(cols)
          return super(*cols)
        end
        _relation.pick(*cols)
      end

      def pluck(*cols)
        if _in_memory_pluck_columns?(cols)
          return super(*cols)
        end
        _relation.pluck(*cols)
      end

      def _in_memory_pluck_columns?(cols)
        !cols.empty? &&
          cols.all? { |c| c.is_a?(Symbol) || (c.is_a?(String) && /\A[a-zA-Z_]\w*\z/.match?(c)) } &&
          any? { |r| r.respond_to?(:new_record?) && r.new_record? }
      end
      private :_in_memory_pluck_columns?

      def excluding(*records)
        _relation.excluding(*records)
      end

      def without(*records)
        _relation.without(*records)
      end

      def sole
        _relation.sole
      end

      def find_sole_by(*args, **kwargs)
        kwargs.empty? ? _relation.find_sole_by(*args) : _relation.find_sole_by(*args, **kwargs)
      end

      def maximum(expr)
        _relation.maximum(expr)
      end

      def minimum(expr)
        _relation.minimum(expr)
      end

      def take(limit = nil)
        return self[0] if limit.nil?
        super(limit)
      end

      # `Array#first` raises for a count below zero, where Rails' `first` answers none.
      def first(limit = nil)
        return self[0] if limit.nil?
        super(limit < 0 ? 0 : limit)
      end

      def as_json(options = nil)
        options ? map { |rec| rec.as_json(options.dup) } : map { |rec| rec.as_json }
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

      def save_in_list(record, bang)
        saved = _relation.save_in_list(record, bang)
        Array.instance_method(:push).bind_call(self, record) unless any? { |r| r.equal?(record) }
        saved
      end

      # Not left to the relation: it saves the record without this list, which would be empty for the next call and make another.
      def first_or_create(attributes = nil, &block)
        first || _stored_first || create(attributes || {}, &block)
      end

      def first_or_create!(attributes = nil, &block)
        first || _stored_first || create!(attributes || {}, &block)
      end

      def <<(*records)
        flat = records.flatten
        begin
          pushed = _relation.<<(*flat)
        ensure
          _reset_owner_cache!
        end
        flat.each do |rec|
          Array.instance_method(:push).bind_call(self, rec) unless any? { |r| r.equal?(rec) }
        end
        pushed.nil? ? nil : self
      end

      alias_method :push, :<<
      alias_method :append, :<<
      alias_method :concat, :<<

      # Not `Array`'s, which would take the records off this list alone.
      def delete(*records)
        _without(_relation.delete(*records))
      end

      def destroy(*records)
        _without(_relation.destroy(*records))
      end

      def clear
        delete_all
        self
      end

      def _without(gone)
        off = gone.to_h { |record| [record, true] }
        Array.instance_method(:reject!).bind_call(self) { |record| off.key?(record) } unless frozen?
        gone
      end
      private :_without

      def delete_all(dependent = nil)
        begin
          _relation.delete_all(dependent)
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
          rec = _relation.find_or_create_by(conditions, &block)
          # Not one it found: Rails leaves the list it holds as it was read.
          Array.instance_method(:push).bind_call(self, rec) if rec.previously_new_record? && rec.persisted? && none? { |r| r.equal?(rec) }
          rec
        ensure
          _reset_owner_cache!
        end
      end

      def find_or_create_by!(conditions = {}, &block)
        begin
          rec = _relation.find_or_create_by!(conditions, &block)
          # Not one it found: Rails leaves the list it holds as it was read.
          Array.instance_method(:push).bind_call(self, rec) if rec.previously_new_record? && rec.persisted? && none? { |r| r.equal?(rec) }
          rec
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

      def scope
        _relation.unloaded_spawn
      end

      def transaction(**options, &block)
        _relation.transaction(**options, &block)
      end

      def reload
        _reset_owner_cache!
        _drop_started
        _relation.unload_records
        Array.instance_method(:replace).bind_call(self, _relation.to_a)
        self
      end

      # Rails' target is reset, and the records started on it go with the rest.
      def _drop_started
        @_assoc_owner._drop_started(@_assoc_name) unless @_assoc_owner.nil? || @_assoc_name.nil?
      end
      private :_drop_started

      def reset
        _reset_owner_cache!
        _drop_started
        _relation.unload_records
        # Not left empty for the next read to fill, as Rails does: a splat or `other + proxy` reads an Array without calling it.
        Array.instance_method(:replace).bind_call(self, _relation.to_a) unless frozen?
        self
      end

      def upsert_all(rows, unique_by: nil, on_duplicate: nil, update_only: nil, returning: nil, record_timestamps: nil)
        begin
          _relation.upsert_all(rows, unique_by: unique_by, on_duplicate: on_duplicate, update_only: update_only, returning: returning, record_timestamps: record_timestamps)
        ensure
          _reset_owner_cache!
        end
      end

      def upsert(attrs, unique_by: nil, on_duplicate: nil, update_only: nil, returning: nil, record_timestamps: nil)
        begin
          _relation.upsert(attrs, unique_by: unique_by, on_duplicate: on_duplicate, update_only: update_only, returning: returning, record_timestamps: record_timestamps)
        ensure
          _reset_owner_cache!
        end
      end

      def insert_all(rows, unique_by: nil, returning: nil, record_timestamps: nil)
        begin
          _relation.insert_all(rows, unique_by: unique_by, returning: returning, record_timestamps: record_timestamps)
        ensure
          _reset_owner_cache!
        end
      end

      def insert_all!(rows, returning: nil, record_timestamps: nil)
        begin
          _relation.insert_all!(rows, returning: returning, record_timestamps: record_timestamps)
        ensure
          _reset_owner_cache!
        end
      end

      def insert(attrs, unique_by: nil, returning: nil, record_timestamps: nil)
        begin
          _relation.insert(attrs, unique_by: unique_by, returning: returning, record_timestamps: record_timestamps)
        ensure
          _reset_owner_cache!
        end
      end

      def insert!(attrs, returning: nil, record_timestamps: nil)
        begin
          _relation.insert!(attrs, returning: returning, record_timestamps: record_timestamps)
        ensure
          _reset_owner_cache!
        end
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

      # Not only this list's rows: Rails asks the table when the list was not loaded, and here each one is read as it is made.
      def _stored_first
        relation = _relation.spawn
        relation.unload_records
        relation.first
      end

      def _reset_owner_cache!
        return if @_assoc_owner.nil? || @_assoc_name.nil?
        loaded_ivar = :"@#{@_assoc_name}_loaded"
        cache_ivar = :"@#{@_assoc_name}_cache"
        @_assoc_owner.instance_variable_set(loaded_ivar, false) if @_assoc_owner.instance_variable_defined?(loaded_ivar)
        @_assoc_owner.instance_variable_set(cache_ivar, nil) if @_assoc_owner.instance_variable_defined?(cache_ivar)
        @_assoc_owner._rh_set_batch_peers(nil) if @_assoc_owner.respond_to?(:_rh_set_batch_peers)
      end
    end
  end

  # Ruby's `Array` answers any Array as it is, and a list is one here: `Array(post.tags)` is a copy in Rails, whose `delete` and
  # `<<` write no row.
  module ListCopies
    private

    def Array(value)
      Associations::CollectionProxy === value ? value.to_a : super
    end
  end
  ::Object.include(ListCopies)
  ::Kernel.singleton_class.prepend(Module.new { def Array(value) = Associations::CollectionProxy === value ? value.to_a : super })

  class Base
    # What taking a record off this model's has_many `name` does with it: its `dependent:`, or `:nullify`. A model with one that
    # says so answers it (generated), and the column of a `primary_key:` one, nil for the rest.
    def self._list_dependent(name)
      :nullify
    end

    def self._list_key(name)
      nil
    end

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

    def self.unscope_parts(parts)
      all.unscope_parts(parts)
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
        klass = self
        while klass && klass != ActiveRecord::Base && klass < ActiveRecord::Base
          refl = klass.rh_shared_reflect_on_association(name)
          unless refl.nil?
            refl._target_class_name = klass._association_class_name(name)
            return refl
          end
          klass = klass.superclass
        end
        nil
      end

      def reflect_on_all_associations(macro = nil)
        chain = []
        klass = self
        while klass && klass != ActiveRecord::Base && klass < ActiveRecord::Base
          chain << klass
          klass = klass.superclass
        end
        by_name = {}
        chain.reverse_each do |ancestor|
          ancestor._association_names.each do |name|
            refl = ancestor.rh_shared_reflect_on_association(name)
            next if refl.nil?
            refl._target_class_name = ancestor._association_class_name(name)
            by_name[refl.name] = refl
          end
        end
        all = by_name.values
        return all if macro.nil?
        want = macro.to_sym
        all.select { |r| r.macro == want }
      end
    end
  end

  # Allow both compiled lambda-arg `after_commit(-> { ... })` and dynamic
  # block-form `connection.current_transaction.after_commit { ... }` /
  # `after_rollback { ... }` on CRuby.
  class Transaction
    def after_commit(work = nil, &block)
      cb = work || block
      ActiveRecord::Base._after_commit(cb) unless cb.nil?
      nil
    end

    def after_rollback(work = nil, &block)
      cb = work || block
      ActiveRecord::Base._after_rollback(cb) unless cb.nil?
      nil
    end

    # Rails 7.2's `current_transaction.joinable?`.
    def joinable?
      depth = Db._txn_depth
      depth > 0 && ActiveRecord::Base._txn_parent_joinable?(depth)
    end

    # Rails 7.2/8's `current_transaction.open?`: true inside an open joinable
    # transaction; false on Rails' NullTransaction (no active transaction or
    # non-joinable test wrapper).
    def open?
      joinable?
    end
  end

  class Base
    unless respond_to?(:while_preventing_writes)
      def self.__rh_pg_scopes
        held = Fiber[:rh_pg_db_scopes]
        held && held[0].equal?(Thread.current) ? held[1] : []
      end

      def self.__rh_pg_with_scope(role_sym, shard_sym, prevent_bool)
        outer = Fiber[:rh_pg_db_scopes]
        stack = __rh_pg_scopes
        frame = [role_sym, shard_sym, prevent_bool].freeze
        Fiber[:rh_pg_db_scopes] = [Thread.current, (stack + [frame]).freeze].freeze
        yield
      ensure
        Fiber[:rh_pg_db_scopes] = outer
      end

      def self.while_preventing_writes(enabled = true, &block)
        __rh_pg_with_scope(current_role, nil, enabled ? true : false, &block)
      end

      def self.current_preventing_writes
        stack = __rh_pg_scopes
        stack.empty? ? false : (stack[-1][2] == true)
      end

      def self.connected_to(role: nil, shard: nil, prevent_writes: false, &block)
        raise ArgumentError, "must provide a `shard` and/or `role`." if role.nil? && shard.nil?
        role_sym = role.nil? ? nil : role.to_sym
        shard_sym = shard.nil? ? nil : shard.to_sym
        prevent_bool = (prevent_writes ? true : false) || role_sym == :reading
        __rh_pg_with_scope(role_sym, shard_sym, prevent_bool, &block)
      end

      def self.connected_to?(role:, shard: :default)
        current_role == role.to_sym && current_shard == shard.to_sym
      end

      def self.current_role
        stack = __rh_pg_scopes
        i = stack.length - 1
        while i >= 0
          return stack[i][0] unless stack[i][0].nil?
          i -= 1
        end
        :writing
      end

      def self.current_shard
        stack = __rh_pg_scopes
        i = stack.length - 1
        while i >= 0
          return stack[i][1] unless stack[i][1].nil?
          i -= 1
        end
        :default
      end

      def self.default_shard
        :default
      end
    end

    class RollbackCallback
      def initialize(work)
        @work = work
      end

      def call
        @work.call
      end
    end

    # Rails 7.2's `current_transaction.after_rollback`: registers work to run
    # only if the current joinable transaction rolls back. Outside a joinable
    # transaction (Rails' NullTransaction), this is a no-op.
    def self._after_rollback(work)
      depth = Db._txn_depth
      if depth > 0 && _txn_parent_joinable?(depth)
        Db._txn_callbacks << RollbackCallback.new(work)
      end
      nil
    end

    def self._run_after_commits_from(from)
      held = Db._txn_callbacks
      return nil if held.length <= from
      work = held[from, held.length - from]
      held.pop while held.length > from
      work.each { |w| w.call unless w.is_a?(RollbackCallback) }
      nil
    end

    def self._run_after_rollbacks_from(from)
      held = Db._txn_callbacks
      return nil if held.length <= from
      work = held[from, held.length - from]
      held.pop while held.length > from
      work.each { |w| w.call if w.is_a?(RollbackCallback) }
      nil
    end
  end

  if defined?(::PgConn) && !defined?(::RoundhousePgPreventWritesGuard)
    module ::RoundhousePgPreventWritesGuard
      TXN_VERB = /\A(?:BEGIN|START\s+TRANSACTION|COMMIT|END|ROLLBACK|ABORT|SAVEPOINT|RELEASE|SET\s+(?:LOCAL\s+|SESSION\s+)?(?:TRANSACTION|CONSTRAINTS))\b/i
      COMMIT_VERB = /\A(?:COMMIT|END)\b/i
      WRITE_VERB = /\A(?:INSERT|UPDATE|DELETE|MERGE|REPLACE|TRUNCATE|CREATE|DROP|ALTER|GRANT|REVOKE|VACUUM|REINDEX|CLUSTER|REFRESH|COMMENT|LOCK|CALL|DO)\b/i

      @non_txn_write_epoch = 0
      @write_epoch_lock = Mutex.new

      def self.non_txn_write_epoch
        @write_epoch_lock.synchronize { @non_txn_write_epoch }
      end

      def self.bump_non_txn_write_epoch!
        @write_epoch_lock.synchronize { @non_txn_write_epoch += 1 }
      end

      def self.pg_ident_start?(b)
        (b >= 65 && b <= 90) || (b >= 97 && b <= 122) || b == 95 || b >= 128
      end

      def self.pg_ident_cont?(b)
        pg_ident_start?(b) || (b >= 48 && b <= 57)
      end

      def self.skip_pg_dollar_quote(bytes, i)
        len = bytes.bytesize
        return nil unless bytes.getbyte(i) == 36
        j = i + 1
        if j < len && bytes.getbyte(j) == 36
          tag_end = j + 1
        elsif j < len && pg_ident_start?(bytes.getbyte(j))
          j += 1
          j += 1 while j < len && pg_ident_cont?(bytes.getbyte(j))
          return nil unless j < len && bytes.getbyte(j) == 36
          tag_end = j + 1
        else
          return nil
        end
        tag = bytes.byteslice(i, tag_end - i)
        close_pos = bytes.index(tag, tag_end)
        close_pos ? close_pos + tag.bytesize : len
      end

      def self.skip_pg_block_comment(bytes, i)
        len = bytes.bytesize
        depth = 1
        i += 2
        while i < len && depth > 0
          b = bytes.getbyte(i)
          if b == 47 && i + 1 < len && bytes.getbyte(i + 1) == 42
            depth += 1
            i += 2
          elsif b == 42 && i + 1 < len && bytes.getbyte(i + 1) == 47
            depth -= 1
            i += 2
          else
            i += 1
          end
        end
        i
      end

      def self.strip_pg_leading_trivia(sql)
        bytes = sql.to_s.b
        len = bytes.bytesize
        i = 0
        while i < len
          b = bytes.getbyte(i)
          if b == 32 || b == 9 || b == 10 || b == 13 || b == 12 || b == 11
            i += 1
          elsif b == 45 && i + 1 < len && bytes.getbyte(i + 1) == 45
            nl = bytes.index("\n", i + 2)
            i = nl ? nl + 1 : len
          elsif b == 47 && i + 1 < len && bytes.getbyte(i + 1) == 42
            i = skip_pg_block_comment(bytes, i)
          else
            break
          end
        end
        i == 0 ? bytes : bytes.byteslice(i, len - i)
      end

      def self.strip_pg_literals_and_comments(bytes)
        len = bytes.bytesize
        out = String.new(capacity: len, encoding: Encoding::ASCII_8BIT)
        i = 0
        prev_ident = false
        while i < len
          b = bytes.getbyte(i)
          if b == 45 && i + 1 < len && bytes.getbyte(i + 1) == 45
            nl = bytes.index("\n", i + 2)
            i = nl ? nl + 1 : len
            out << " "
            prev_ident = false
          elsif b == 47 && i + 1 < len && bytes.getbyte(i + 1) == 42
            i = skip_pg_block_comment(bytes, i)
            out << " "
            prev_ident = false
          elsif !prev_ident && (b == 69 || b == 101) && i + 1 < len && bytes.getbyte(i + 1) == 39
            i += 2
            while i < len
              c = bytes.getbyte(i)
              if c == 92
                i += 2
              elsif c == 39
                if i + 1 < len && bytes.getbyte(i + 1) == 39
                  i += 2
                else
                  i += 1
                  break
                end
              else
                i += 1
              end
            end
            out << " "
            prev_ident = false
          elsif b == 39
            i += 1
            while i < len
              if bytes.getbyte(i) == 39
                if i + 1 < len && bytes.getbyte(i + 1) == 39
                  i += 2
                else
                  i += 1
                  break
                end
              else
                i += 1
              end
            end
            out << " "
            prev_ident = false
          elsif b == 34
            i += 1
            while i < len
              if bytes.getbyte(i) == 34
                if i + 1 < len && bytes.getbyte(i + 1) == 34
                  i += 2
                else
                  i += 1
                  break
                end
              else
                i += 1
              end
            end
            out << " "
            prev_ident = false
          elsif !prev_ident && b == 36 && (after = skip_pg_dollar_quote(bytes, i))
            i = after
            out << " "
            prev_ident = false
          else
            out << b
            prev_ident = pg_ident_cont?(b) || b == 36
            i += 1
          end
        end
        out
      end

      CTE_WRITE_VERBS = %w[INSERT UPDATE DELETE MERGE REPLACE].freeze

      def self.split_top_level_statements(sanitized)
        stmts = []
        depth = 0
        start = 0
        len = sanitized.bytesize
        i = 0
        while i < len
          b = sanitized.getbyte(i)
          if b == 40 # '('
            depth += 1
          elsif b == 41 # ')'
            depth -= 1 if depth > 0
          elsif b == 59 && depth == 0 # ';'
            stmts << sanitized.byteslice(start, i - start)
            start = i + 1
          end
          i += 1
        end
        stmts << sanitized.byteslice(start, len - start) if start < len
        stmts
      end

      def self.with_write_tokens?(tokens)
        n = tokens.length
        i = 0
        return false unless i < n && tokens[i].upcase == "WITH"
        i += 1
        i += 1 if i < n && tokens[i].upcase == "RECURSIVE"
        loop do
          # CTE name
          return false if i >= n
          i += 1
          # Optional CTE column list: (col1, col2, ...)
          if i < n && tokens[i] == "("
            depth = 1
            i += 1
            while i < n && depth > 0
              depth += 1 if tokens[i] == "("
              depth -= 1 if tokens[i] == ")"
              i += 1
            end
          end
          # AS [NOT] [MATERIALIZED] ( <cte_body> )
          return false unless i < n && tokens[i].upcase == "AS"
          i += 1
          i += 1 if i < n && tokens[i].upcase == "NOT"
          i += 1 if i < n && tokens[i].upcase == "MATERIALIZED"
          return false unless i < n && tokens[i] == "("
          body_start = i + 1
          depth = 1
          i += 1
          while i < n && depth > 0
            depth += 1 if tokens[i] == "("
            depth -= 1 if tokens[i] == ")"
            i += 1
          end
          body_end = i - 1
          if body_start < body_end
            first_tok = tokens[body_start].upcase
            return true if CTE_WRITE_VERBS.include?(first_tok)
            return true if first_tok == "WITH" && with_write_tokens?(tokens[body_start...body_end])
          end
          if i < n && tokens[i] == ","
            i += 1
            next
          end
          # Optional PG SEARCH / CYCLE clauses before the next CTE or main query
          while i < n && %w[SEARCH CYCLE].include?(tokens[i].upcase)
            i += 1
            while i < n && tokens[i] != "," && !%w[SELECT VALUES INSERT UPDATE DELETE MERGE REPLACE WITH].include?(tokens[i].upcase)
              if tokens[i] == "("
                depth = 1
                i += 1
                while i < n && depth > 0
                  depth += 1 if tokens[i] == "("
                  depth -= 1 if tokens[i] == ")"
                  i += 1
                end
              else
                i += 1
              end
            end
          end
          if i < n && tokens[i] == ","
            i += 1
            next
          end
          # Main statement verb after the last CTE
          return false if i >= n
          main_verb = tokens[i].upcase
          return true if CTE_WRITE_VERBS.include?(main_verb)
          return with_write_tokens?(tokens[i..]) if main_verb == "WITH"
          return false
        end
      end

      def self.write_statement?(stmt)
        s = stmt.lstrip
        return false if s.empty? || s.match?(TXN_VERB)
        return true if s.match?(WRITE_VERB)
        return s.match?(/\ACOPY\b.*\bFROM\b/im) if s.match?(/\ACOPY\b/i)
        return false unless s.match?(/\AWITH\b/i)
        tokens = s.scan(/[(),]|[[:alnum:]_$]+/)
        with_write_tokens?(tokens)
      end

      def self.write_sql?(sql)
        return false if sql.is_a?(String) && sql.start_with?("SELECT ") && !sql.include?(";")
        sanitized = strip_pg_literals_and_comments(sql.to_s.b)
        split_top_level_statements(sanitized).any? { |stmt| write_statement?(stmt) }
      end

      def self.note_committed_write!(sql, conn)
        return unless conn.status == PG::PQTRANS_IDLE
        if sql.is_a?(String) && sql.start_with?("SELECT ", "ROLLBACK", "BEGIN", "SAVEPOINT", "RELEASE", "SET ") && !sql.include?(";")
          return
        end
        sanitized = strip_pg_literals_and_comments(sql.to_s.b)
        changed = split_top_level_statements(sanitized).any? do |stmt|
          s = stmt.lstrip
          !s.empty? && (s.match?(COMMIT_VERB) || write_statement?(s))
        end
        bump_non_txn_write_epoch! if changed
      end

      def self.check!(sql)
        if ActiveRecord::Base.current_preventing_writes && write_sql?(sql)
          raise ActiveRecord::ReadOnlyError, "Write query attempted while in readonly mode: #{sql}"
        end
      end

      def simple(sql)
        ::RoundhousePgPreventWritesGuard.check!(sql)
        begin
          super
        ensure
          ::RoundhousePgPreventWritesGuard.note_committed_write!(sql, self)
        end
      end

      def run(st)
        ::RoundhousePgPreventWritesGuard.check!(st.sql) if st.respond_to?(:sql)
        begin
          super
        ensure
          ::RoundhousePgPreventWritesGuard.note_committed_write!(st.sql, self) if st.respond_to?(:sql)
        end
      end
    end
    ::PgConn.prepend(::RoundhousePgPreventWritesGuard)
    if defined?(::Db) && !::Db.respond_to?(:_non_txn_write_epoch)
      ::Db.define_singleton_method(:_non_txn_write_epoch) do
        ::RoundhousePgPreventWritesGuard.non_txn_write_epoch
      end
    end
  end
  class Connection
    ForeignKeyDefinition = Struct.new(:from_table, :to_table, :column, :primary_key, :on_delete, :on_update) unless const_defined?(:ForeignKeyDefinition)

    def postgresql_adapter?
      defined?(Db) && Db.respond_to?(:adapter_name) && Db.adapter_name.to_s == "postgresql"
    end

    def pg_truthy?(val)
      val == true || val == 1 || val.to_s == "t" || val.to_s == "true" || val.to_s == "1"
    end

    def pg_unquote_ident(ident)
      text = ident.to_s.strip
      if text.length >= 2 && text.start_with?('"') && text.end_with?('"')
        text[1..-2].gsub('""', '"')
      else
        text
      end
    end

    def pg_table_filter(table, class_alias = "c", namespace_alias = "n")
      raw = table.to_s.strip
      if (m = raw.match(/\A(?:"((?:[^"]|"")+)"|([^."]+))\.(?:"((?:[^"]|"")+)"|([^."]+))\z/))
        schema = m[1] ? m[1].gsub('""', '"') : m[2]
        rel = m[3] ? m[3].gsub('""', '"') : m[4]
        "#{namespace_alias}.nspname = #{quote(schema)} AND #{class_alias}.relname = #{quote(rel)}"
      else
        "#{class_alias}.relname = #{quote(pg_unquote_ident(raw))} AND pg_catalog.pg_table_is_visible(#{class_alias}.oid)"
      end
    end

    def tables
      if postgresql_adapter?
        return select_rows(
          "SELECT c.relname FROM pg_catalog.pg_class c " \
          "JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace " \
          "WHERE c.relkind IN ('r', 'p') AND n.nspname = ANY(current_schemas(false)) " \
          "AND pg_catalog.pg_table_is_visible(c.oid) " \
          "ORDER BY c.relname"
        ).map { |row| row[0].to_s }
      end
      select_rows("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name").map { |row| row[0].to_s }
    end

    alias_method :__rh_shared_data_source_exists?, :data_source_exists? if method_defined?(:data_source_exists?)

    def data_source_exists?(name)
      if postgresql_adapter?
        return !select_value(
          "SELECT 1 FROM pg_catalog.pg_class c " \
          "JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace " \
          "WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f') AND #{pg_table_filter(name)} LIMIT 1"
        ).nil?
      end
      if respond_to?(:__rh_shared_data_source_exists?, true)
        __rh_shared_data_source_exists?(name)
      else
        !select_value("SELECT 1 FROM sqlite_master WHERE type IN ('table', 'view') AND name = #{quote(name.to_s)}").nil?
      end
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

    def insert(sql, name = nil, pk = nil, id_value = nil, _sequence_name = nil, binds = [])
      if postgresql_adapter? && id_value.nil?
        sql_s = sql.to_s
        if pk && !sql_s.match?(/\bRETURNING\b/i) && (binds.nil? || binds.empty?)
          return select_value("#{sql_s.sub(/;\s*\z/, "")} RETURNING #{quote_column_name(pk)}")
        end
        exec_update(sql, name, binds)
        return defined?(Db) && Db.respond_to?(:last_insert_rowid) ? Db.last_insert_rowid : nil
      end
      exec_update(sql, name, binds)
      id_value || select_value("SELECT last_insert_rowid()")
    end

    def foreign_keys(table)
      if postgresql_adapter?
        rows = select_rows(
          "SELECT con.oid, t2.relname, a1.attname, a2.attname, con.confdeltype, con.confupdtype " \
          "FROM pg_catalog.pg_constraint con " \
          "JOIN pg_catalog.pg_class t1 ON t1.oid = con.conrelid " \
          "JOIN pg_catalog.pg_namespace n1 ON n1.oid = t1.relnamespace " \
          "JOIN pg_catalog.pg_class t2 ON t2.oid = con.confrelid " \
          "JOIN LATERAL unnest(con.conkey, con.confkey) WITH ORDINALITY AS cols(att1, att2, ord) ON true " \
          "JOIN pg_catalog.pg_attribute a1 ON a1.attrelid = con.conrelid AND a1.attnum = cols.att1 " \
          "JOIN pg_catalog.pg_attribute a2 ON a2.attrelid = con.confrelid AND a2.attnum = cols.att2 " \
          "WHERE con.contype = 'f' AND #{pg_table_filter(table, 't1', 'n1')} " \
          "ORDER BY con.conname, cols.ord"
        )
        grouped = {}
        rows.each do |row|
          oid = row[0]
          entry = (grouped[oid] ||= [row[1].to_s, [], [], row[4].to_s, row[5].to_s])
          entry[1] << row[2].to_s
          entry[2] << row[3].to_s
        end
        return grouped.values.map do |to_table, cols, pks, del_code, upd_code|
          col_val = cols.length == 1 ? cols[0] : cols
          pk_val = pks.length == 1 ? pks[0] : pks
          ForeignKeyDefinition.new(
            table.to_s,
            to_table,
            col_val,
            pk_val,
            normalize_pg_fk_action(del_code),
            normalize_pg_fk_action(upd_code)
          )
        end
      end
      rows = select_rows("PRAGMA foreign_key_list(#{quote(table.to_s)})")
      rows.map do |row|
        on_del = normalize_fk_action(row[6])
        on_upd = normalize_fk_action(row[5])
        ForeignKeyDefinition.new(table.to_s, row[2].to_s, row[3].to_s, row[4].to_s, on_del, on_upd)
      end
    end

    def normalize_pg_fk_action(code)
      case code.to_s
      when "c" then :cascade
      when "n" then :nullify
      when "r" then :restrict
      else nil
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
      col_def = +"#{quote_column_name(col_name)} #{sql_type}"
      col_def << " DEFAULT " << quote_default_for_ddl(default, type) unless default.equal?(NO_DEFAULT)
      col_def << " NOT NULL" if null == false
      fk_sql = nil
      fk_to_table = nil
      fk_pk = nil
      fk_on_delete = nil
      fk_on_update = nil
      if foreign_key
        fk_opts = foreign_key.is_a?(Hash) ? foreign_key : {}
        fk_to_table = (fk_opts[:to_table] || fk_opts["to_table"] || ActiveSupport::Inflector.pluralize(ref_name.to_s)).to_s
        fk_pk = (fk_opts[:primary_key] || fk_opts["primary_key"] || "id").to_s
        fk_on_delete = fk_action_sql(fk_opts[:on_delete] || fk_opts["on_delete"])
        fk_on_update = fk_action_sql(fk_opts[:on_update] || fk_opts["on_update"])
        fk_sql = +" REFERENCES #{quote_table_name(fk_to_table)} (#{quote_column_name(fk_pk)})"
        fk_sql << " ON DELETE #{fk_on_delete}" if fk_on_delete
        fk_sql << " ON UPDATE #{fk_on_update}" if fk_on_update
        prev_ddl = @__rh_in_ddl_alter
        @__rh_in_ddl_alter = true
        begin
          alter_table(table) {}
        ensure
          @__rh_in_ddl_alter = prev_ddl
        end
      end
      # SQLite refuses `ALTER TABLE ... ADD COLUMN ... DEFAULT <non-NULL> REFERENCES ...`
      # whenever `PRAGMA foreign_keys = ON`, and `PRAGMA foreign_keys = OFF` is a no-op
      # inside a transaction. Rebuild the table atomically so non-NULL defaults work
      # under enabled foreign keys without disabling cascades across migrations.
      if !postgresql_adapter? && foreign_key && !default.equal?(NO_DEFAULT) && !default.nil? && select_value("PRAGMA foreign_keys").to_i == 1
        table_str = table.to_s
        rebuild_sqlite_table_for_constraint(table_str, preserve_views: true) do |ddl, tmp_table, resolved_table|
          hdr = ddl.match(/\ACREATE\s+(?:TEMP(?:ORARY)?\s+)?TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?(?:(?:"(?:[^"]|"")*"|`(?:[^`]|``)*`|\[[^\]]*\]|[^\s(.]+)\.)?(?:"(?:[^"]|"")*"|`(?:[^`]|``)*`|\[[^\]]*\]|[^\s(]+)\s*\(/i)
          open_idx = hdr ? (hdr.end(0) - 1) : ddl.index("(")
          close_idx = open_idx && matching_paren_index(ddl, open_idx)
          raise ArgumentError, "Cannot parse CREATE TABLE SQL for #{resolved_table}" if close_idx.nil?
          ref_target = fk_to_table.downcase(:ascii) == resolved_table.downcase(:ascii) ? tmp_table : fk_to_table
          rebuild_fk = +" REFERENCES #{quote_table_name(ref_target)} (#{quote_column_name(fk_pk)})"
          rebuild_fk << " ON DELETE #{fk_on_delete}" if fk_on_delete
          rebuild_fk << " ON UPDATE #{fk_on_update}" if fk_on_update
          insert_column_before_table_constraints(ddl, open_idx, close_idx, "#{col_def}#{rebuild_fk}")
        end
      else
        execute("ALTER TABLE #{quote_table_name(table)} ADD COLUMN #{col_def}#{fk_sql}")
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

    def remove_reference(table, ref_name, type: nil, foreign_key: false, index: true, polymorphic: false, **_options)
      col_name = "#{ref_name}_id"
      if index
        idx_cols = polymorphic ? ["#{ref_name}_type", col_name] : [col_name]
        idx_name = polymorphic ? "index_#{table}_on_#{ref_name}" : "index_#{table}_on_#{col_name}"
        remove_index(table, idx_cols, name: idx_name, if_exists: true)
      end
      remove_column(table, col_name, if_exists: true)
      remove_column(table, "#{ref_name}_type", if_exists: true) if polymorphic
      nil
    end
    alias_method :remove_belongs_to, :remove_reference

    private

    def insert_column_before_table_constraints(ddl, open_idx, close_idx, col_sql)
      item_starts = [open_idx + 1]
      depth = 0
      in_quote = nil
      i = open_idx + 1
      while i < close_idx
        ch = ddl[i]
        if in_quote
          if in_quote == "]"
            in_quote = nil if ch == "]"
          elsif ch == in_quote
            if ddl[i + 1] == in_quote
              i += 1
            else
              in_quote = nil
            end
          end
        elsif ch == "-" && ddl[i + 1] == "-"
          nl = ddl.index("\n", i + 2)
          i = nl ? nl : close_idx
        elsif ch == "/" && ddl[i + 1] == "*"
          ce = ddl.index("*/", i + 2)
          i = ce ? (ce + 1) : close_idx
        elsif ch == "'" || ch == '"' || ch == "`"
          in_quote = ch
        elsif ch == "["
          in_quote = "]"
        elsif ch == "("
          depth += 1
        elsif ch == ")"
          depth -= 1 if depth > 0
        elsif ch == "," && depth == 0
          item_starts << (i + 1)
        end
        i += 1
      end
      constraint_pos = item_starts.find do |pos|
        slice = ddl[pos...close_idx].lstrip
        slice.match?(/\A(?:CONSTRAINT\b|PRIMARY\s+KEY\b|UNIQUE\b|CHECK\b|FOREIGN\s+KEY\b)/i)
      end
      if constraint_pos
        "#{ddl[0...constraint_pos]} #{col_sql},#{ddl[constraint_pos..]}"
      else
        "#{ddl[0...close_idx]}, #{col_sql}#{ddl[close_idx..]}"
      end
    end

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

  # Note: association-name expansion for `where(assoc: record)` (both standard
  # `<assoc>_id` and polymorphic `<assoc>_type` + `<assoc>_id`) is handled in a
  # single pass by `Relation#resolve_belongs_to_conditions` above.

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
         @limit.nil? && @offset.nil?
        held_iv = :"@__held_#{@__assoc_name}"
        if @__assoc_owner.instance_variable_defined?(held_iv)
          held = @__assoc_owner.instance_variable_get(held_iv)
          if held.is_a?(Array) && !held.empty? && @__assoc_owner.respond_to?(:_merge_target)
            rows = @__assoc_owner._merge_target(rows, held)
            @records = rows
          end
        end
        # A new owner's list reads rows by a `primary_key:` column that is set, and is read again after its save.
        return rows if @__assoc_owner.respond_to?(:new_record?) && @__assoc_owner.new_record?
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
      col = _list_counter
      return nil unless col
      base = @__assoc_owner.public_send(col).to_i
      unsaved_m = :"__held_#{@__assoc_name}_unsaved"
      unsaved = @__assoc_owner.respond_to?(unsaved_m) ? @__assoc_owner.public_send(unsaved_m).size : 0
      base + unsaved + waiting_records.length
    end
    private :_cached_counter_count

    # The owner's column that counts this list's rows (`counter_cache:`), nil when it has none.
    def _list_counter
      return nil unless @__assoc_fk && @model.respond_to?(:_association_counter_caches) &&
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
      col if col && @__assoc_owner.respond_to?(col)
    end
    private :_list_counter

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
        held_iv = :"@__held_#{@__assoc_name}"
        if @__assoc_owner.instance_variable_defined?(held_iv)
          if @__assoc_root
            @__assoc_owner.instance_variable_set(held_iv, nil)
          else
            held = @__assoc_owner.instance_variable_get(held_iv)
            if held.is_a?(Array) && res.is_a?(Array) && !res.empty?
              destroyed_ids = {}
              res.each { |r| destroyed_ids[r.object_id] = true }
              remaining = held.reject { |r| destroyed_ids[r.object_id] }
              @__assoc_owner.instance_variable_set(held_iv, remaining.empty? ? nil : remaining)
            end
          end
        end
      end
      res
    end

    def initialize_copy(other)
      super
      @__assoc_root = false
    end
  end
  # Rails 8.1 `includes(:belongs_to_assoc)` + `joins(:belongs_to_assoc)` (or
  # `order`/`where` referencing the joined table): project the joined
  # `belongs_to` columns inline in the single SELECT query and hydrate
  # `_preload_<assoc>` directly from the row instead of issuing a second
  # `WHERE id IN (...)` preload query.
  module RelationEagerLoadBelongsTo
    EAGER_JOINS = {}
    EAGER_EXTRA_COLS = {}
    EAGER_MODEL_DIRECT_NCOLS = {}

    # Whether the association's own join stands among the joins, alone on its table. Not any join that names the table:
    # under an alias, or with a condition added, its columns are not the association's record.
    def joins_as_association?(refl, target)
      return false if target.table_name == @model.table_name
      own = _rh_association_joins(refl)
      written = @joins.map { |j| bare_join(j) }
      written.count { |j| j.match?(/\b#{Regexp.escape(target.table_name)}\b/i) } == 1 && own.length == 1 && written.include?(own[0])
    end

    # The target's default scope stands in it, as a condition beside the key.
    def _rh_association_joins(refl)
      EAGER_JOINS[[@model, refl.name]] ||= @model.all.joins(refl.name).instance_variable_get(:@joins).map { |j| bare_join(j) }
    end
    private :_rh_association_joins

    def bare_join(join)
      join.to_s.delete("\"").strip.sub(/\A(?:INNER |LEFT OUTER |LEFT )?JOIN/i, "JOIN")
    end
    private :bare_join
    private :joins_as_association?

    def _rh_resolve_belongs_to_join_alias(refl, target)
      tgt_tbl = target.table_name.to_s
      src_tbl = @model.table_name.to_s
      fk = (refl.respond_to?(:foreign_key) && refl.foreign_key ? refl.foreign_key : "#{refl.name}_id").to_s
      pk = (refl.respond_to?(:association_primary_key) && refl.association_primary_key ? refl.association_primary_key : target.primary_key).to_s
      return nil if tgt_tbl.empty? || src_tbl.empty? || fk.empty? || pk.empty?

      # Not under a scope or another condition: the joined row is then not always the association's record.
      return nil if (refl.respond_to?(:scope) && refl.scope) || _rh_association_joins(refl).any? { |join| join.match?(/\bAND\b/i) }
      matched_aliases = []
      join_re = /(?:INNER|LEFT(?:\s+OUTER)?)\s+JOIN\s+"?#{Regexp.escape(tgt_tbl)}"?(?:\s+(?:AS\s+)?"?([A-Za-z_][A-Za-z0-9_]*)"?)?\s+ON\s+(.+?)(?=\s+(?:INNER|LEFT|RIGHT|FULL|CROSS)?\s*JOIN\b|\z)/im
      @joins.each do |clause|
        # A subquery's own joins are not the outer SELECT's to read.
        return nil if clause.to_s.match?(/\(\s*SELECT\b/i)
        clause.to_s.scan(join_re) do |alias_cap, on_expr|
          al = alias_cap && !alias_cap.empty? ? alias_cap : tgt_tbl
          # Ignore SQL keywords accidentally captured as alias (e.g. ON)
          al = tgt_tbl if al.casecmp?("ON")
          lhs_a = /\A\s*\(?\s*"?#{Regexp.escape(al)}"?\s*\.\s*"?#{Regexp.escape(pk)}"?\s*=\s*"?#{Regexp.escape(src_tbl)}"?\s*\.\s*"?#{Regexp.escape(fk)}"?\s*\)?\s*\z/i
          rhs_a = /\A\s*\(?\s*"?#{Regexp.escape(src_tbl)}"?\s*\.\s*"?#{Regexp.escape(fk)}"?\s*=\s*"?#{Regexp.escape(al)}"?\s*\.\s*"?#{Regexp.escape(pk)}"?\s*\)?\s*\z/i
          if on_expr.match?(lhs_a) || on_expr.match?(rhs_a)
            matched_aliases << al unless matched_aliases.include?(al)
          end
        end
      end
      matched_aliases.length == 1 ? matched_aliases[0] : nil
    end

    def _rh_direct_eager_ncols(klass)
      return false unless klass.respond_to?(:_rh_direct_hydration_blocked?) && !klass._rh_direct_hydration_blocked?
      cached = EAGER_MODEL_DIRECT_NCOLS[klass]
      return cached unless cached.nil?
      ncols = if klass.method_defined?(:_hydrate_from_row) &&
                 klass.respond_to?(:schema_columns) &&
                 klass.respond_to?(:_columns_sql)
        cols = klass.schema_columns
        csql = klass._columns_sql
        !cols.empty? && csql.is_a?(String) && (csql.count(",") + 1 == cols.length) ? cols.length : false
      else
        false
      end
      EAGER_MODEL_DIRECT_NCOLS[klass] = ncols if klass.name
      ncols
    end
    private :_rh_direct_eager_ncols

    def _rh_eager_extra_cols_sql(sym, target, join_alias)
      adapter = ActiveRecord.adapter
      key = [adapter, target, sym, join_alias]
      cached = EAGER_EXTRA_COLS[key]
      return cached unless cached.nil?
      q_tbl = adapter.quote_column_name(join_alias)
      prefix = "__rh_el_#{sym}__"
      cols = target.schema_columns
      parts = Array.new(cols.length)
      i = 0
      while i < cols.length
        c = cols[i].to_s
        qc = adapter.quote_column_name(c)
        parts[i] = "#{q_tbl}.#{qc} AS \"#{prefix}#{c}\""
        i += 1
      end
      sql = parts.join(", ").freeze
      EAGER_EXTRA_COLS[key] = sql if target.name
      sql
    end
    private :_rh_eager_extra_cols_sql

    def _rh_hydrate_eager_rows(sql, base_ncols, direct_specs)
      rows = ::Db._fetch_rows(sql)
      n = rows.length
      return [] if n == 0
      expected_total = base_ncols
      spec_len = direct_specs.length
      si = 0
      while si < spec_len
        expected_total += direct_specs[si][1]
        si += 1
      end
      return nil unless rows[0].length == expected_total

      records = Array.new(n)
      hydrated_targets = Array.new(spec_len) { {} }
      i = 0
      while i < n
        row = rows[i]
        rec = @model.allocate._hydrate_from_row(row.slice(0, base_ncols))
        si = 0
        while si < spec_len
          sp = direct_specs[si]
          off = sp[0]
          pk_val = row[off + sp[4]]
          if pk_val.nil?
            rec.public_send(sp[3], nil)
          else
            cache = hydrated_targets[si]
            associated = cache[pk_val]
            if associated.nil?
              associated = sp[2].allocate._hydrate_from_row(row.slice(off, sp[1]))
              cache[pk_val] = associated
            end
            rec.public_send(sp[3], associated)
          end
          si += 1
        end
        records[i] = rec
        i += 1
      end
      if n >= 2 && n <= ActiveRecord::Base::RH_BATCH_PEERS_MAX
        i = 0
        while i < n
          records[i]._rh_set_batch_peers(records)
          i += 1
        end
      end
      records
    end
    private :_rh_hydrate_eager_rows

    def load_records
      return super if @null || @skip_preloading || @includes.empty? || !@from.nil? || !@group.nil? || @distinct
      return super unless @model.respond_to?(:reflect_on_association)
      return super if @joins.empty?
      eager_specs = []
      remaining_includes = []
      @includes.each do |spec|
        if spec.is_a?(Symbol) || spec.is_a?(String)
          sym = spec.to_sym
          refl = @model.reflect_on_association(sym)
          target = refl && refl.macro == :belongs_to && !refl.polymorphic? ? refl.klass : nil
          preload_m = :"_preload_#{sym}"
          if target && target.respond_to?(:table_name) && target.respond_to?(:schema_columns) &&
             !target.schema_columns.empty? && @model.method_defined?(preload_m) &&
             (join_alias = joins_as_association?(refl, target) ? target.table_name : _rh_resolve_belongs_to_join_alias(refl, target))
            eager_specs << [sym, target, preload_m, join_alias]
            next
          end
        end
        remaining_includes << spec
      end
      return super if eager_specs.empty?

      sqlite_direct = @select_sql.nil? &&
                      defined?(::SqliteAdapter) && ActiveRecord.adapter == ::SqliteAdapter &&
                      defined?(::Db) && ::Db.respond_to?(:_fetch_rows)
      base_ncols = sqlite_direct ? _rh_direct_eager_ncols(@model) : false
      direct_specs = nil
      extra_sql_parts = Array.new(eager_specs.length)
      if base_ncols
        direct_specs = Array.new(eager_specs.length)
        offset = base_ncols
        ei = 0
        while ei < eager_specs.length
          sym, target, preload_m, join_alias = eager_specs[ei]
          extra_sql_parts[ei] = _rh_eager_extra_cols_sql(sym, target, join_alias)
          tgt_ncols = _rh_direct_eager_ncols(target)
          pk_idx = tgt_ncols ? target.schema_columns.index { |c| c.to_s == target.primary_key.to_s } : nil
          if tgt_ncols && !pk_idx.nil?
            direct_specs[ei] = [offset, tgt_ncols, target, preload_m, pk_idx]
            offset += tgt_ncols
          else
            direct_specs = nil
            break
          end
          ei += 1
        end
        if direct_specs.nil?
          while ei < eager_specs.length
            sym, target, _preload_m, join_alias = eager_specs[ei]
            extra_sql_parts[ei] = _rh_eager_extra_cols_sql(sym, target, join_alias)
            ei += 1
          end
        end
      else
        ei = 0
        while ei < eager_specs.length
          sym, target, _preload_m, join_alias = eager_specs[ei]
          extra_sql_parts[ei] = _rh_eager_extra_cols_sql(sym, target, join_alias)
          ei += 1
        end
      end

      base_select = @select_sql.nil? ? @model._columns_sql : @select_sql
      full_select = "#{base_select}, #{extra_sql_parts.join(", ")}"
      prev_select = @select_sql
      @select_sql = nil
      sql = begin
        select_sql_with(full_select)
      ensure
        @select_sql = prev_select
      end

      records = direct_specs ? _rh_hydrate_eager_rows(sql, base_ncols, direct_specs) : nil
      if records.nil?
        spec_maps = eager_specs.map do |sym, target, preload_m, _join_alias|
          [sym, target, preload_m, "__rh_el_#{sym}__", target.primary_key.to_s]
        end
        records = []
        hydrated_targets = Array.new(spec_maps.length) { {} }
        ActiveRecord.adapter.each_row(sql) do |row|
          base_row = {}
          assoc_rows = Array.new(spec_maps.length) { {} }
          row.each do |k, v|
            ks = k.to_s
            matched_idx = nil
            if ks.start_with?("__rh_el_")
              spec_maps.each_with_index do |entry, idx|
                pfx = entry[3]
                if ks.start_with?(pfx)
                  assoc_rows[idx][ks[pfx.length..]] = v
                  matched_idx = idx
                  break
                end
              end
            end
            base_row[k] = v if matched_idx.nil?
          end
          rec = @model.instantiate(base_row)
          spec_maps.each_with_index do |entry, idx|
            _sym, target, preload_m, _pfx, pk = entry
            arow = assoc_rows[idx]
            pk_val = arow[pk]
            if pk_val.nil?
              rec.public_send(preload_m, nil)
            else
              cache = hydrated_targets[idx]
              associated = cache[pk_val] ||= target.instantiate(arow)
              rec.public_send(preload_m, associated)
            end
          end
          records << rec
        end
      end

      if !remaining_includes.empty? && !records.empty?
        @model.preload_associations(records, remaining_includes, self)
      end
      records.each { |record| record.readonly! } if @readonly
      owner = @inverse_owner
      name = @inverse_name
      owner._set_inverse_from_queries(name, records) unless owner.nil? || name.nil?
      records
    end
  end
  Relation.prepend(RelationEagerLoadBelongsTo)

  Relation.prepend(RelationAssociationRootCaching)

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

    # Of a record that is not new, only the owners its save gave it: Rails counts it off the ones it left in their rows alone.
    def _adjust_loaded_parent_counter_caches(delta, given_alone = false)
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
        if cc && !cc.empty? && (!given_alone || saved_change_to_attribute?(fks[i]))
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
                if owner._has_dirty_baseline?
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

    def _invalidate_auto_cached_parents(was_new)
      creating = was_new && instance_variable_defined?(:@__rh_creating_through_assoc) ? instance_variable_get(:@__rh_creating_through_assoc) : nil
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
            # The owner adds it to the list itself (`__save_new_<name>`).
            next if owner.instance_variable_get(:"@__saving_#{assoc_name}").equal?(self)
            cache_iv = :"@#{assoc_name}_cache"
            if owner.instance_variable_defined?(cache_iv)
              loaded = owner.instance_variable_get(cache_iv)
              next if !destroyed? && loaded.is_a?(Array) && loaded.any? { |r| r.equal?(self) }
            end
            owner.instance_variable_set(:"@#{assoc_name}_loaded", false)
          end
        end
      end
    end
    private :_invalidate_auto_cached_parents

    def __track_saved_changes(was_new)
      res = super
      _adjust_loaded_parent_counter_caches(1, !was_new)
      _invalidate_auto_cached_parents(was_new)
      res
    end

    def destroy
      was_persisted = persisted?
      _rh_set_batch_peers(nil) if respond_to?(:_rh_set_batch_peers)
      res = super
      if was_persisted && destroyed?
        _adjust_loaded_parent_counter_caches(-1)
        _invalidate_auto_cached_parents(false)
        _rh_clear_destroyed_associations if respond_to?(:_rh_clear_destroyed_associations)
      end
      res
    end
  end
  Base.prepend(AutoCachedAssocInvalidation)

  class Relation
    def scope
      self
    end

    def transaction(**options, &block)
      @model.transaction(**options, &block)
    end

    SPLIT_JOIN_TOKEN_RE = /--[^\n]*|\/\*.*?\*\/|\/\*.*\z|'(?:''|[^'])*(?:'|\z)|"(?:""|[^"])*(?:"|\z)|\(|\)| (?:INNER|LEFT OUTER|LEFT|RIGHT OUTER|CROSS) JOIN /m
    LEADING_JOIN_RE = /\A\s*(?:INNER|LEFT OUTER|LEFT|RIGHT OUTER|CROSS)\z/
    SELECT_SUBQUERY_RE = /\([ \t\r\n]*SELECT[ \t\r\n]/i
    SELECT_SUBQUERY_B_RE = Regexp.new('\([ \t\r\n]*SELECT[ \t\r\n]'.b, Regexp::IGNORECASE)

    # Zero-alloc CRuby override of `Relation#strip_select_subqueries` avoiding
    # per-character String allocations when scanning WHERE SQL for eager-load
    # table references.
    def strip_select_subqueries(sql)
      return sql unless sql.include?("(")
      matched = sql.valid_encoding? ? SELECT_SUBQUERY_RE.match?(sql) : SELECT_SUBQUERY_B_RE.match?(sql.b)
      return sql unless matched

      out = nil
      i = 0
      last = 0
      n = sql.bytesize
      in_quote = false
      while i < n
        b = sql.getbyte(i)
        if in_quote
          if b == 39 # '\''
            if i + 1 < n && sql.getbyte(i + 1) == 39
              i += 2
              next
            end
            in_quote = false
          end
          i += 1
          next
        end
        if b == 39 # '\''
          in_quote = true
          i += 1
          next
        end
        if b == 40 # '('
          j = i + 1
          while j < n
            jb = sql.getbyte(j)
            break unless jb == 32 || jb == 9 || jb == 10 || jb == 13
            j += 1
          end
          if j + 7 <= n
            h6 = sql.getbyte(j + 6)
            if (h6 == 32 || h6 == 9 || h6 == 10 || h6 == 13) &&
               ((sql.getbyte(j) | 32) == 115) &&     # 's'
               ((sql.getbyte(j + 1) | 32) == 101) && # 'e'
               ((sql.getbyte(j + 2) | 32) == 108) && # 'l'
               ((sql.getbyte(j + 3) | 32) == 101) && # 'e'
               ((sql.getbyte(j + 4) | 32) == 99) &&  # 'c'
               ((sql.getbyte(j + 5) | 32) == 116)    # 't'
              depth = 1
              k = j + 7
              sub_quote = false
              while k < n && depth > 0
                sb = sql.getbyte(k)
                if sub_quote
                  if sb == 39
                    if k + 1 < n && sql.getbyte(k + 1) == 39
                      k += 2
                      next
                    end
                    sub_quote = false
                  end
                elsif sb == 39
                  sub_quote = true
                elsif sb == 40
                  depth += 1
                elsif sb == 41
                  depth -= 1
                end
                k += 1
              end
              out ||= String.new(capacity: n, encoding: sql.encoding)
              out << sql.byteslice(last, i - last) if i > last
              out << "()"
              last = k
              i = k
              next
            end
          end
        end
        i += 1
      end
      return sql if out.nil?
      out << sql.byteslice(last, n - last) if last < n
      out
    end

    # Fast CRuby override of `Relation#split_join_clauses` avoiding per-char
    # String allocations when splitting SQL join fragments.
    def split_join_clauses(frag)
      first_join = frag.index(" JOIN ")
      if first_join.nil? ||
         (frag.index(" JOIN ", first_join + 6).nil? &&
          (first_join == 0 || (first_join <= 24 && LEADING_JOIN_RE.match?(frag[0, first_join]))))
        piece = frag.strip
        return [] if piece.empty?
        return [frag.include?("--") ? "#{piece}\n" : piece]
      end

      out = []
      start = 0
      paren_depth = 0
      pos = 0
      n = frag.length
      while pos < n
        m = SPLIT_JOIN_TOKEN_RE.match(frag, pos)
        break unless m
        tok = m[0]
        m_start = m.begin(0)
        m_end = m.end(0)
        if tok == "("
          paren_depth += 1
        elsif tok == ")"
          paren_depth -= 1 if paren_depth > 0
        elsif paren_depth == 0 && m_start > start && tok.start_with?(" ")
          raw_piece = frag[start, m_start - start]
          piece = raw_piece.strip
          out << (raw_piece.include?("--") ? "#{piece}\n" : piece) unless piece.empty?
          start = m_start + 1
        end
        pos = m_end
      end
      if start < n
        raw_tail = frag[start, n - start]
        tail = raw_tail.strip
        out << (raw_tail.include?("--") ? "#{tail}\n" : tail) unless tail.empty?
      end
      out
    end

    # Direct positional partial-SELECT hydration on CRuby SQLite: avoids
    # per-row String-keyed Hash construction (`each_row`), `<Model>Row.from_raw`,
    # and per-row `_note_unloaded` scans on queries such as `Model.select(...)`.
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
        if defined?(SqliteAdapter) && ActiveRecord.adapter == SqliteAdapter &&
           @model.respond_to?(:_rh_hydrate_specs) && Db.respond_to?(:_current_row)
          @model._hydrate_selected_all(sql)
        else
          hydrated = []
          adapter = ActiveRecord.adapter
          adapter.each_row(sql) { |row| hydrated << @model.instantiate(row) }
          hn = hydrated.length
          if hn >= 2 && hn <= ActiveRecord::Base::RH_BATCH_PEERS_MAX
            hi = 0
            while hi < hn
              hydrated[hi]._rh_set_batch_peers(hydrated)
              hi += 1
            end
          end
          hydrated
        end
      end
      if @includes.length > 0 && !@skip_preloading && records.length > 0
        if @model.respond_to?(:_rh_preload_targets) &&
           @model.method(:_rh_preload_targets).owner == @model.singleton_class &&
           @includes.any? { |s| s.is_a?(Hash) || s.is_a?(Array) }
          ActiveRecord::PreloaderBatch.run(@model, records, @includes.dup, self, unique_roots: true)
        else
          @model.preload_associations(records, @includes.dup, self)
        end
      end
      records.each { |record| record.readonly! } if @readonly
      owner = @inverse_owner
      name = @inverse_name
      owner._set_inverse_from_queries(name, records) unless owner.nil? || name.nil?
      records
    end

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

    alias_method :_shared_merge_orders!, :merge_orders! if method_defined?(:merge_orders!) && !method_defined?(:_shared_merge_orders!)

    def merge_orders!(other)
      return _shared_merge_orders!(other) if other.table_sql == @table
      theirs = other.order_clauses
      if other.reordering?
        @orders = []
        @orders_shared = false
        @reordering = true
      end
      return nil if theirs.empty?
      theirs.each do |clause_group|
        _split_order_terms(clause_group).each do |clause|
          term = qualify_order_term(clause.strip, other.table_sql)
          unless @orders.include?(term)
            own_orders
            @orders << term
          end
        end
      end
      nil
    end

    def _split_order_terms(sql)
      return [sql] unless sql.include?(",")
      terms = []
      buf = +""
      depth = 0
      quote = nil
      i = 0
      while i < sql.length
        ch = sql[i]
        if quote
          buf << ch
          if ch == quote
            if sql[i + 1] == quote
              buf << quote
              i += 2
              next
            end
            quote = nil
          end
        elsif ch == "'" || ch == "\""
          quote = ch
          buf << ch
        elsif ch == "("
          depth += 1
          buf << ch
        elsif ch == ")"
          depth -= 1 if depth > 0
          buf << ch
        elsif ch == "," && depth == 0
          terms << buf
          buf = +""
        else
          buf << ch
        end
        i += 1
      end
      terms << buf unless buf.empty?
      terms.empty? ? [sql] : terms
    end
  end

  class Base
    def self.create_with(value)
      all.create_with(value)
    end
  end
end

# A PostgreSQL numeric read by no column of a model (`select("price * 2 AS dbl")`) is a BigDecimal in Rails too.
if defined?(Db) && Db.respond_to?(:numeric_value)
  def Db.numeric_value(v)
    ActiveSupport.cast_decimal_column(v, nil)
  end
end
